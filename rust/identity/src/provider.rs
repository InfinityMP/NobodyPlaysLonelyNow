// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The Identity Provider: the accounts of [`crate::http`] under `/identity/v1`, and what game servers that trust it
//! need from it.
//!
//! - `POST /identity/v1/tokens {"aud"}`: a signed-in launcher asks for an identity token addressed to one server
//!   (its public seat endpoint), which it hands that server to take a seat. With `[token] audiences`, only those
//!   servers: any other gets `403 AUDIENCE_NOT_ALLOWED` and keeps its own accounts.
//! - `GET /identity/v1/keys`: the keys tokens are signed with, for servers to check them.
//! - `POST /identity/v1/play-keys {"game"}`: a signed-in launcher asks for a play key, which it hands a game instead of the
//!   player's own key ([`crate::registry::Registry::add_play_key`]). `GET` lists them, `DELETE .../<id>` ends one.
//! - `GET /identity/v1/friends/names` with `Authorization: Bearer <identity token>`: the token's player's friends,
//!   for the server it was addressed to (the lobby gives the game its players' friends): `friends` by name, and
//!   `friendAccounts` the same with their account ids, for the servers of `[token] friend_ids_for` alone when it is set.
//! - `POST /identity/v1/seats/friends {"token", "among"}`: which of a server's own players are friends of one of them.
//! - `POST /identity/v1/accounts/gone {"accounts"}`: which of these accounts are no more, for a server or service that
//!   keeps something about its players and deletes it with their account.
//! - `GET /identity/v1/status`: who this Identity Provider is, for a launcher and a server checking an address
//!   (`discordSignIn`: the routes of [`crate::oauth`] are on).
//! - `POST /identity/v1/seats/check {"aud", "tokens"}`: a game server asks which of its seated players no longer play
//!   (see [`seats_check`]), every 30 s, and ends their seats.
//! - `GET /identity/v1/apps`: the games registered with this network ([`crate::apps`]); passes are signed for those alone.
//! - `PUT /identity/v1/snapshots/<game>`: the network's own game servers upload their stats ([`crate::snapshots`]).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::http::{bearer, client_ip, error, me, member, no_store, owner, plays, registry_error, too_many, Accounts};
use crate::limits;
use crate::presence::valid_game;
use crate::registry::{Registry, RegistryError};
use crate::token::{valid_audience, Issuer, Subject, TokenError};
use crate::usage::Usage;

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
    /// The only servers that learn the account ids of a player's friends (`None`: every server).
    friend_ids_for: Arc<Option<Vec<String>>>,
    /// How often it is reached by each of its names (`crate::usage`).
    usage: Arc<Usage>,
    /// Passes signed for no game, by server: where there are apps, those of released mods from before them.
    unnamed: Arc<Usage>,
    /// The network's game servers' stats snapshots (`crate::snapshots`); None: nobody uploads.
    snapshots: Option<Arc<crate::snapshots::Snapshots>>,
}

impl Provider {
    pub fn new(accounts: Accounts, issuer: Issuer, name: impl Into<String>) -> Self {
        Self {
            accounts,
            issuer: Arc::new(issuer),
            name: Arc::new(name.into()),
            audiences: Arc::default(),
            friend_ids_for: Arc::default(),
            usage: Arc::default(),
            unnamed: Arc::default(),
            snapshots: None,
        }
    }

    /// Give the account ids of a player's friends to these servers alone (`[token] friend_ids_for`); `None` keeps every
    /// server.
    pub fn with_friend_ids_for(mut self, servers: Option<Vec<String>>) -> Self {
        self.friend_ids_for = Arc::new(servers);
        self
    }

    /// Sign tokens only for these servers' public seat endpoints (`[token] audiences`); empty keeps any server.
    pub fn with_audiences(mut self, audiences: Vec<String>) -> Self {
        self.audiences = Arc::new(audiences);
        self
    }

    /// Take stats snapshots from these servers (`[snapshots]`).
    pub fn with_snapshots(mut self, snapshots: Option<crate::snapshots::Snapshots>) -> Self {
        self.snapshots = snapshots.map(Arc::new);
        self
    }

    pub fn snapshots(&self) -> Option<&crate::snapshots::Snapshots> {
        self.snapshots.as_deref()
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
        .route(&p("/play-keys"), get(play_keys).post(play_key))
        .route(&p("/play-keys/:id"), delete(play_key_remove))
        .route(&p("/friends/names"), get(friend_names))
        .route(&p("/seats/check"), post(seats_check))
        .route(&p("/seats/friends"), post(seats_friends))
        .route(&p("/accounts/gone"), post(accounts_gone))
        .route(&p("/admin/usage"), get(usage))
        .with_state(provider.clone());
    let all = crate::http::router(provider.accounts.clone(), PREFIX)
        .merge(own)
        .merge(crate::discord::router(provider.accounts.clone(), PREFIX))
        .merge(crate::oauth::router(provider.accounts.clone(), PREFIX))
        .merge(crate::pictures::router(provider.accounts.clone(), PREFIX))
        .merge(crate::web::router(provider.accounts.clone(), PREFIX))
        .merge(crate::site::router(provider.accounts.clone(), PREFIX))
        .merge(crate::crossplay::router(provider.accounts.clone(), PREFIX))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
        // after the 16 KiB limit: an app's image and its versions have their own, and so have snapshots (`[snapshots] max_bytes`)
        .merge(crate::site::upload_router(provider.accounts.clone(), PREFIX))
        .merge(crate::snapshots::router(provider.snapshots.clone(), PREFIX));
    crate::http::log_requests(crate::usage::counted(all, provider), "identity")
}

/// How often it was reached by each of its names, and by which clients ([`Usage::told`]): loopback, the stats token. Where
/// there are apps, `withoutGame` has the same of the passes that named no game, by server, and `withoutAppKey` of the sign-ins
/// that named no app.
async fn usage(State(s): State<Provider>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if !crate::http::stats_ok(&s.accounts, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "stats token only");
    }
    let mut told = s.usage.told(s.accounts.now());
    if let Some(apps) = s.accounts.apps() {
        told["withoutGame"] = s.unnamed.told(s.accounts.now());
        told["withoutAppKey"] = apps.keyless.told(s.accounts.now());
    }
    no_store(told)
}

impl Provider {
    pub(crate) fn usage(&self) -> &Usage {
        &self.usage
    }
}

/// The request's Host header: which of its names it was reached by.
pub(crate) fn host(h: &HeaderMap) -> Option<&str> {
    h.get(header::HOST).and_then(|v| v.to_str().ok())
}

/// Public and read-only, so any page may read it.
async fn status(State(s): State<Provider>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    let a = &s.accounts;
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, a.now()) {
        return too_many(w);
    }
    let privacy = a.privacy();
    let mut answer = json!({
        "kind": "identity",
        "name": s.name.as_str(),
        "issuer": s.issuer.name_for_host(host(&h)),
        "version": crate::program::get().version,
        "tokenTtlSecs": s.issuer.ttl_secs(),
        "privacy": {"version": privacy.version, "enforced": privacy.enforce},
        // players can make and recover a gamertag with a Discord login (`crate::oauth`)
        "discordSignIn": a.oauth().is_some(),
    });
    // Its games are registered: a sign-in begun with an app's key goes on there (`crate::apps`).
    if let Some(apps) = a.apps() {
        answer["site"] = json!(apps.site);
    }
    let mut r = no_store(answer);
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    r
}

async fn keys(State(s): State<Provider>, h: HeaderMap) -> Response {
    let i = &s.issuer;
    let iss = i.name_for_host(host(&h));
    let keys: Vec<_> = i.public_keys().into_iter().map(|(kid, key)| json!({"kid": kid, "publicKey": key})).collect();
    let mut answer = json!({"issuer": iss, "keys": keys});
    // A token names its game by the id kept here; a server whose game has another id finds out so.
    if !s.accounts.game_aliases().is_empty() {
        answer["gameAliases"] = json!(s.accounts.game_aliases());
    }
    let mut r = Json(answer).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, "public, max-age=300".parse().unwrap());
    r.headers_mut().insert(header::VARY, "Host".parse().unwrap());
    r
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    /// The public seat endpoint of the server the token is for.
    aud: String,
    /// The game it is for: the token then says so, and that game's servers alone take it. A play key's is always its own.
    #[serde(default)]
    game: Option<String>,
    /// The key of the app that asks ([`crate::apps`]), where `/presence` answers `"apps": true`: a copy of the game whose key
    /// has ended gets none.
    #[serde(default, rename = "appKey")]
    app_key: Option<String>,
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
    if b.game.as_deref().is_some_and(|g| !valid_game(g)) {
        return error(StatusCode::BAD_REQUEST, "GAME_INVALID", "game: 1-24 of a-z 0-9 -");
    }
    let game = b.game.map(|g| a.game_id(g));
    if let Err(r) = plays(a, &who, game.as_deref()) {
        return r;
    }
    let game = game.or_else(|| a.only_game(&who.pin_hash));
    if let Err(r) = a.discord_gate(&who.name) {
        return r;
    }
    let Some(uid) = a.registry().uid_signed_in(&who.name, &who.pin_hash) else {
        return error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"); // deleted since `member`
    };
    let ours = s.issuer.names().any(|n| n.eq_ignore_ascii_case(&b.aud));
    let asked = crate::apps::Pass { name: &who.name, uid: &uid, cred: &who.pin_hash, game: game.as_deref(), app_key: b.app_key.as_deref(), aud: &b.aud, ours };
    if let Err(r) = crate::apps::pass_gate(a, &asked) {
        return r.into();
    }
    if game.is_none() && a.apps().is_some() {
        s.unnamed.count(&b.aud, h.get(header::USER_AGENT).and_then(|v| v.to_str().ok()), now);
    }
    // Signed as the name it was asked by: a launcher or server that knows only the old name keeps seeing that one.
    let app = a.registry().app_of_cred(&who.name, &who.pin_hash);
    let subject = Subject { sub: &who.key, uid: &uid, name: &who.name, aud: &b.aud, game: game.as_deref(), app: app.as_deref() };
    let token = s.issuer.issue(s.issuer.name_for_host(host(&h)), &subject, now / 1000);
    no_store(json!({"token": token, "name": who.name, "aud": b.aud, "expiresAt": now / 1000 + s.issuer.ttl_secs()}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayKeyBody {
    game: Option<String>,
    /// For something of this game that nobody approved.
    #[serde(default)]
    testing: bool,
}

/// `POST /identity/v1/play-keys {"game"?}`: a key that plays that game (none named: every game) as the player and does
/// nothing to their account: `{"id", "key", "game"}`, the key shown once. It goes where a PIN goes. The launcher hands it
/// over instead of the key it signed in with itself. One that its player signed in to on the network's site has a play key
/// itself: it asks for one game each time (400 `GAME_INVALID` without) that is registered here (403 `APP_UNKNOWN`), and has
/// one key for each, the last it asked for; 403 with an `APP_` code while it is paused. 403 `KEY_LIMITED` for anyone else
/// signed in with a play key. With `"testing": true` only whoever tests that game gets one (403 `APP_TEST_ONLY`).
async fn play_key(State(s): State<Provider>, h: HeaderMap, Json(b): Json<PlayKeyBody>) -> Response {
    let a = &s.accounts;
    let (_, who) = match me(a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if b.game.as_deref().is_some_and(|g| !valid_game(g)) {
        return error(StatusCode::BAD_REQUEST, "GAME_INVALID", "game: 1-24 of a-z 0-9 -");
    }
    let game = b.game.map(|g| a.game_id(g));
    // Counted for each launcher: one that asks too often doesn't use up what the player's others may ask.
    let mut asks = format!("playkey:{}", who.key);
    if let Some(own) = Registry::play_key_of_cred(&who.pin_hash) {
        if let Err(r) = crate::apps::launcher_gate(a, &who.name, &who.pin_hash, game.as_deref()) {
            return r;
        }
        asks = format!("{asks}:{own}");
    }
    if b.testing {
        if let Err(r) = crate::apps::testing_gate(a, &who.name, game.as_deref()) {
            return r.into();
        }
    }
    if let Err(r) = a.privacy_gate(&who.name) {
        return r;
    }
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&asks, limits::PLAY_KEYS_PER_NAME, now) {
        return too_many(w);
    }
    match a.registry().add_play_key(&who.name, &who.pin_hash, game.as_deref(), now / 1000) {
        Ok((id, key)) => (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(json!({"id": id, "key": key, "game": game}))).into_response(),
        Err(RegistryError::NotFound) => error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"),
        Err(e) => registry_error(e),
    }
}

/// The player's play keys: `{"playKeys": [{"id", "game", "device", "app"?, "label"?, "parent"?, "created", "lastSeen"}]}`, the
/// latest used first. `parent`: the id of the launcher's key that made it.
/// `game`: null for one that plays every game. `device`: the id of the device it was made on, null for one signed in with the PIN.
async fn play_keys(State(s): State<Provider>, h: HeaderMap) -> Response {
    match owner(&s.accounts, &h) {
        Ok((_, who)) => no_store(json!({"playKeys": s.accounts.registry().play_keys(&who.name)})),
        Err(r) => r,
    }
}

/// A play key ends, and the sign-ins made with it. A game ends its own alone, an app that is a launcher those it made as well,
/// which end with its own too. 404 `KEY_NOT_FOUND`.
async fn play_key_remove(State(s): State<Provider>, h: HeaderMap, Path(id): Path<String>) -> Response {
    let a = &s.accounts;
    let (_, who) = match me(a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    match a.registry().end_play_key(&who.name, &who.pin_hash, &id) {
        Ok(()) => {
            a.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(RegistryError::NotFound) => error(StatusCode::NOT_FOUND, "KEY_NOT_FOUND", "no such key"),
        Err(e) => registry_error(e),
    }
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
        Ok(Some(l)) => {
            let mut answer = json!({"name": claims.name, "uid": uid, "friends": l.iter().map(|(name, _)| name).collect::<Vec<_>>()});
            // An account id is for life, and the same on every server: only the servers it was meant for get those of
            // people who never came to them.
            if s.friend_ids_for.as_ref().as_ref().is_none_or(|only| only.contains(&claims.aud)) {
                answer["friendAccounts"] = l.iter().map(|(name, uid)| json!({"name": name, "uid": uid})).collect();
            }
            no_store(answer)
        }
        Ok(None) => unauthorized(TokenError::Expired),
        Err(e) => registry_error(e),
    }
}

/// Accounts one `seats/friends` or `accounts/gone` may ask about (the 16 KiB body limit holds about 430).
pub const MAX_AMONG: usize = 400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeatsFriendsBody {
    /// The identity token the player brought, still in date.
    token: String,
    /// The account ids of the players the server has: from the tokens they brought.
    among: Vec<String>,
}

/// `POST /identity/v1/seats/friends {"token", "among"}`: which of a server's own players are friends of the one whose token
/// it is: `{"uid", "friends": [uid]}`, those of `among` who are. The server names the accounts, from their own tokens, so
/// it learns nothing of friends who never came. 401 `TOKEN_INVALID`; 400 `TOO_MANY` past [`MAX_AMONG`].
async fn seats_friends(State(s): State<Provider>, Json(b): Json<SeatsFriendsBody>) -> Response {
    let a = &s.accounts;
    let unauthorized = |e: TokenError| error(StatusCode::UNAUTHORIZED, "TOKEN_INVALID", e);
    let claims = match s.issuer.verifier().verify(&b.token, None, a.now() / 1000) {
        Ok(c) => c,
        Err(e) => return unauthorized(e),
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("fnames:{}", claims.sub), limits::FRIENDS_GET_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    if b.among.len() > MAX_AMONG {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_AMONG} accounts a call"));
    }
    if a.registry().banned_name(&claims.name) {
        return registry_error(RegistryError::Banned);
    }
    let Some(uid) = claims.uid else { return unauthorized(TokenError::Malformed) };
    match a.registry().which_are_friends(&uid, &b.among) {
        Ok(Some(friends)) => no_store(json!({"uid": uid, "friends": friends})),
        Ok(None) => unauthorized(TokenError::Expired),
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountsGoneBody {
    /// Account ids, from the tokens their players once brought.
    accounts: Vec<String>,
}

/// `POST /identity/v1/accounts/gone {"accounts"}`: `{"gone": [uid]}`, those that no account has any more, so that whoever
/// keeps something about a player can delete it too. It takes no token: a deleted account has none, and nobody guesses an
/// account id. One that is banned, or whose player is away, is not gone. An account deleted comes back when its player
/// signs in with the same Discord account again, so wait a day before you delete. 400 `TOO_MANY` past [`MAX_AMONG`].
async fn accounts_gone(State(s): State<Provider>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(b): Json<AccountsGoneBody>) -> Response {
    let a = &s.accounts;
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("gone:{}", client_ip(peer, &h)), limits::ACCOUNTS_GONE_PER_IP, a.now()) {
        return too_many(w);
    }
    if b.accounts.len() > MAX_AMONG {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_AMONG} accounts a call"));
    }
    match a.registry().which_are_gone(&b.accounts) {
        Ok(gone) => no_store(json!({"gone": gone})),
        Err(e) => registry_error(e),
    }
}

/// Identity tokens one seat check may carry (the 16 KiB body limit holds about 40).
pub const MAX_SEAT_CHECK: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeatsCheckBody {
    /// The asking server's public seat endpoint: every token must be addressed to it.
    aud: String,
    /// The identity token each seated player took their seat with (or a heartbeat's fresher one).
    tokens: Vec<String>,
}

/// `POST /identity/v1/seats/check {"aud", "tokens"}`: which of a server's seated players no longer play. The server
/// sends the identity token each of them gave it; one this Identity Provider signed for `aud`, however old, proves
/// the player sat there, so nobody can ask about a name they hold no token of. Answers `{"gone": [{"index", "name",
/// "reason"}], "unread": [index]}` for those whose account is gone (`PROFILE_NOT_FOUND`), is banned (`BANNED`), or may
/// otherwise take no token now ([`gone_reason`]); a token it cannot read (`unread`) is no one's. A new privacy policy
/// not yet accepted ends no seat: it is asked about at the next token. 400 `TOO_MANY_TOKENS` past
/// [`MAX_SEAT_CHECK`]; 403 `AUDIENCE_NOT_ALLOWED` for a server outside `[token] audiences`.
async fn seats_check(State(s): State<Provider>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(b): Json<SeatsCheckBody>) -> Response {
    let a = &s.accounts;
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("seatcheck:{}", client_ip(peer, &h)), limits::SEAT_CHECKS_PER_IP, a.now()) {
        return too_many(w);
    }
    if !valid_audience(&b.aud) {
        return error(StatusCode::BAD_REQUEST, "AUDIENCE_INVALID", "aud: the server's http(s)://host[:port]");
    }
    if !s.audiences.is_empty() && !s.audiences.contains(&b.aud) {
        return error(StatusCode::FORBIDDEN, "AUDIENCE_NOT_ALLOWED", "this Identity Provider's accounts play only on its own servers");
    }
    if b.tokens.len() > MAX_SEAT_CHECK {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY_TOKENS", format!("at most {MAX_SEAT_CHECK} tokens a check"));
    }
    let verifier = s.issuer.verifier();
    let (mut gone, mut unread) = (Vec::new(), Vec::new());
    for (index, t) in b.tokens.iter().enumerate() {
        let Some((claims, uid)) = verifier.verify_signed(t, Some(&b.aud)).ok().and_then(|c| c.uid.clone().map(|u| (c, u))) else {
            unread.push(index);
            continue;
        };
        if let Some(reason) = gone_reason(a, &uid) {
            gone.push(json!({"index": index, "name": claims.name, "reason": reason}));
        }
    }
    no_store(json!({"gone": gone, "unread": unread}))
}

/// Why the account `uid` may no longer play, if it may not: the refusals a token would get now, but consent.
fn gone_reason(a: &Accounts, uid: &str) -> Option<&'static str> {
    let Some(key) = a.registry().key_of_uid(uid) else { return Some("PROFILE_NOT_FOUND") };
    if a.registry().banned_name(&key) {
        return Some("BANNED");
    }
    a.discord_refusal(&key)
}
