//! The Identity Provider: the accounts of [`crate::http`] under `/identity/v1`, and what game servers that trust it
//! need from it.
//!
//! - `POST /identity/v1/tokens {"aud"}`: a signed-in launcher asks for an identity token addressed to one server
//!   (its public seat endpoint), which it hands that server to take a seat. With `[token] audiences`, only those
//!   servers: any other gets `403 AUDIENCE_NOT_ALLOWED` and keeps its own accounts.
//! - `GET /identity/v1/keys`: the keys tokens are signed with, for servers to check them.
//! - `GET /identity/v1/friends/names` with `Authorization: Bearer <identity token>`: the token's player's friends,
//!   for the server it was addressed to (the lobby gives the game its players' friends): `friends` by name, and
//!   `friendAccounts` the same with their account ids.
//! - `GET /identity/v1/status`: who this Identity Provider is, for a launcher and a server checking an address.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::http::{bearer, client_ip, error, member, no_store, registry_error, too_many, Accounts};
use crate::limits;
use crate::registry::RegistryError;
use crate::token::{valid_audience, Issuer, TokenError};

/// The prefix the Identity Provider serves everything under.
pub const PREFIX: &str = "/identity/v1";

#[derive(Clone)]
pub struct Provider {
    accounts: Accounts,
    issuer: Arc<Issuer>,
    /// The name players read ("Infinity Official").
    name: Arc<String>,
    /// The only servers tokens are signed for (empty: any).
    audiences: Arc<Vec<String>>,
}

impl Provider {
    pub fn new(accounts: Accounts, issuer: Issuer, name: impl Into<String>) -> Self {
        Self { accounts, issuer: Arc::new(issuer), name: Arc::new(name.into()), audiences: Arc::new(Vec::new()) }
    }

    /// Sign tokens only for these servers' public seat endpoints (`[token] audiences`); empty keeps any server.
    pub fn with_audiences(mut self, audiences: Vec<String>) -> Self {
        self.audiences = Arc::new(audiences);
        self
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    pub fn issuer(&self) -> &Issuer {
        &self.issuer
    }
}

pub fn router(provider: Provider) -> Router {
    let p = |path: &str| format!("{PREFIX}{path}");
    let own = Router::new()
        .route("/ping", get(|| async { StatusCode::NO_CONTENT }))
        .route(&p("/status"), get(status))
        .route(&p("/keys"), get(keys))
        .route(&p("/tokens"), post(token))
        .route(&p("/friends/names"), get(friend_names))
        .with_state(provider.clone());
    crate::http::router(provider.accounts.clone(), PREFIX)
        .merge(own)
        .merge(crate::discord::router(provider.accounts.clone(), PREFIX))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
}

/// Public and read-only, so any page may read it.
async fn status(State(s): State<Provider>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    let a = &s.accounts;
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, a.now()) {
        return too_many(w);
    }
    let privacy = a.privacy();
    let mut r = no_store(json!({
        "kind": "identity",
        "name": s.name.as_str(),
        "issuer": s.issuer.iss(),
        "version": product::get().version,
        "tokenTtlSecs": s.issuer.ttl_secs(),
        "privacy": {"version": privacy.version, "enforced": privacy.enforce},
    }));
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    r
}

async fn keys(State(s): State<Provider>) -> Response {
    let i = &s.issuer;
    let mut r = Json(json!({"issuer": i.iss(), "keys": [{"kid": i.kid(), "publicKey": i.public_key_b64()}]})).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, "public, max-age=300".parse().unwrap());
    r
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    /// The public seat endpoint of the server the token is for.
    aud: String,
}

/// A token for one server, for the signed-in launcher's player (consent first, when it is enforced).
async fn token(State(s): State<Provider>, h: HeaderMap, Json(b): Json<TokenBody>) -> Response {
    let a = &s.accounts;
    let (presence, who) = match member(a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("idtoken:{presence}"), limits::ID_TOKENS_PER_TOKEN, now) {
        return too_many(w);
    }
    if !valid_audience(&b.aud) {
        return error(StatusCode::BAD_REQUEST, "AUDIENCE_INVALID", "aud: the server's http(s)://host[:port]");
    }
    if !s.audiences.is_empty() && !s.audiences.contains(&b.aud) {
        return error(
            StatusCode::FORBIDDEN,
            "AUDIENCE_NOT_ALLOWED",
            "this Identity Provider's accounts play only on its own servers; this server keeps its own accounts",
        );
    }
    if let Err(r) = a.discord_gate(&who.name) {
        return r;
    }
    let Some(uid) = a.registry().uid_signed_in(&who.name, &who.pin_hash) else {
        return error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"); // deleted since `member`
    };
    let token = s.issuer.sign(&who.key, &uid, &who.name, &b.aud, now / 1000);
    no_store(json!({"token": token, "name": who.name, "aud": b.aud, "expiresAt": now / 1000 + s.issuer.ttl_secs()}))
}

/// The friends of the token's player, by name, for the server the token was addressed to.
async fn friend_names(State(s): State<Provider>, h: HeaderMap) -> Response {
    let a = &s.accounts;
    let unauthorized = |e: TokenError| error(StatusCode::UNAUTHORIZED, "TOKEN_INVALID", e);
    let Some(t) = bearer(&h) else { return unauthorized(TokenError::Malformed) };
    let claims = match s.issuer.verifier().verify(t, None, a.now() / 1000) {
        Ok(c) => c,
        Err(e) => return unauthorized(e),
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("fnames:{}", claims.sub), limits::FRIENDS_GET_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    if a.registry().banned_name(&claims.name) {
        return registry_error(RegistryError::Banned);
    }
    // By account, not by name: a token outlives its profile by a few minutes, and the name may be someone else's.
    let Some(uid) = claims.uid else { return unauthorized(TokenError::Malformed) };
    match a.registry().friends_of_uid(&uid) {
        Ok(Some(l)) => no_store(json!({
            "name": claims.name,
            "uid": uid,
            "friends": l.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            "friendAccounts": l.iter().map(|(name, uid)| json!({"name": name, "uid": uid})).collect::<Vec<_>>(),
        })),
        Ok(None) => unauthorized(TokenError::Expired),
        Err(e) => registry_error(e),
    }
}
