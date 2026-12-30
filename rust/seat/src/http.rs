// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The seat HTTP API. JSON in and out; a session
//! authenticates with `Authorization: Bearer <sessionKey>`, a lobby with one of
//! the configured lobby tokens.
//!
//! The server's accounts (profiles, the launcher's sign-in, friends, reports, bans) are served beside the seats by
//! [`identity::http`], under the same `/seat/v1` prefix.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use identity::http::{bearer, error, no_store, registry_error, stats_ok, too_many, Accounts, Seats};
use serde::Deserialize;
use serde_json::json;

pub use identity::http::{client_ip, system_clock, Clock};

use crate::limits::{self, Limiter};
use crate::modver::ModGate;
use crate::presence::Presence;
use crate::privacy::Policy;
use crate::registry::{Registry, RegistryError};
use crate::remote::Remote;
use crate::roster::{LobbyList, Roster, RosterError};

pub const MAX_ROSTER_IDS: usize = 256;
/// A roster call's body: that many ids, each with its room, and the list of lobbies.
const MAX_ROSTER_BODY: usize = 256 * 1024;

/// Seats asked for, per address, and lobby roster calls, per token. The accounts' limits are Identity's.
const JOIN_PER_IP: limits::Limit = limits::Limit { max: 30, window_ms: 60_000 };
const ROSTER_PER_TOKEN: limits::Limit = limits::Limit { max: 120, window_ms: 60_000 };

/// The prefix the seat API and its accounts are served under.
pub const PREFIX: &str = "/seat/v1";

/// What the accounts see of this server's seats.
struct RosterSeats(Arc<Mutex<Roster>>);

impl Seats for RosterSeats {
    fn state_of(&self, name: &str) -> Option<&'static str> {
        self.0.lock().unwrap().state_of(name)
    }
    fn changes(&self) -> u64 {
        self.0.lock().unwrap().changes()
    }
    fn ip_of(&self, name: &str) -> Option<String> {
        self.0.lock().unwrap().ip_of(name)
    }
    fn drop_name(&self, name: &str, now: u64) {
        self.0.lock().unwrap().drop_name(name, now);
    }
}

#[derive(Clone)]
pub struct AppState {
    roster: Arc<Mutex<Roster>>,
    accounts: Accounts,
    lobby_tokens: Arc<Vec<String>>,
    /// The Identity Provider whose accounts this server's players use; `None`: its own (local identity).
    remote: Option<Arc<Remote>>,
    /// The oldest mod that gets a seat ([`crate::modver`]).
    mods: Arc<ModGate>,
}

impl AppState {
    pub fn new(
        roster: Roster,
        registry: Registry,
        lobby_tokens: Vec<String>,
        admin_token: Option<String>,
        clock: Clock,
    ) -> Self {
        crate::name_identity();
        let roster = Arc::new(Mutex::new(roster));
        let accounts = Accounts::new(registry, admin_token, clock, Arc::new(RosterSeats(roster.clone())));
        Self { roster, accounts, lobby_tokens: Arc::new(lobby_tokens), remote: None, mods: Arc::new(ModGate::default()) }
    }

    /// Seats only for mods this gate lets online (default: every mod).
    pub fn with_mod_gate(mut self, mods: Arc<ModGate>) -> Self {
        self.mods = mods;
        self
    }

    pub fn mod_gate(&self) -> &Arc<ModGate> {
        &self.mods
    }

    /// Trust this Identity Provider for the players' accounts. The registry then keeps only this server's bans.
    pub fn with_remote(mut self, remote: Arc<Remote>) -> Self {
        self.remote = Some(remote);
        self
    }

    /// The token a status page on this machine reads `GET /seat/v1/lobbies` with. Without one only the admin's does.
    pub fn with_stats_token(mut self, token: Option<String>) -> Self {
        self.accounts = self.accounts.with_stats_token(token);
        self
    }

    pub fn remote(&self) -> Option<&Arc<Remote>> {
        self.remote.as_ref()
    }

    /// Serve this privacy policy (default: the built-in one, not enforced).
    pub fn with_privacy(mut self, policy: Policy) -> Self {
        self.accounts = self.accounts.with_privacy(policy);
        self
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    pub fn privacy(&self) -> &Policy {
        self.accounts.privacy()
    }

    pub fn registry(&self) -> &Arc<Registry> {
        self.accounts.registry()
    }

    pub fn limiter(&self) -> &Arc<Mutex<Limiter>> {
        self.accounts.limiter()
    }

    pub fn roster(&self) -> &Arc<Mutex<Roster>> {
        &self.roster
    }

    pub fn presence(&self) -> &Arc<Mutex<Presence>> {
        self.accounts.presence()
    }

    pub fn now(&self) -> u64 {
        self.accounts.now()
    }
}

pub fn router(state: AppState) -> Router {
    let p = |path: &str| format!("{PREFIX}{path}");
    let seats = Router::new()
        .route("/ping", get(|| async { StatusCode::NO_CONTENT }))
        .route(&p("/status"), get(status))
        .route(&p("/keys"), get(keys))
        .route(&p("/sessions"), post(create))
        .route(&p("/sessions/:id"), get(poll).delete(leave))
        .route(&p("/sessions/:id/identity"), axum::routing::put(session_identity))
        .route(&p("/sessions/:id/presence"), axum::routing::put(session_presence))
        .route(&p("/sessions/:id/game"), axum::routing::put(session_game))
        .route(&p("/sessions/:id/diag"), post(session_diag).layer(DefaultBodyLimit::max(crate::diag::MAX_BODY)))
        .route(&p("/lobbies"), get(lobbies))
        .route(&p("/lobby/roster"), post(lobby_roster).layer(DefaultBodyLimit::max(MAX_ROSTER_BODY)))
        .route(&p("/lobby/bans"), post(lobby_bans))
        .with_state(state.clone());
    let accounts = match &state.remote {
        None => identity::http::router(state.accounts.clone(), PREFIX),
        // Released launchers' account calls go on to the Identity Provider; the admin's stay here, for this
        // server's own bans.
        Some(remote) => {
            let forwarded = std::iter::once("/privacy".to_string()).chain(identity::http::PUBLIC_PATHS.iter().map(|path| p(path)));
            forwarded
                .fold(Router::new(), |r, path| r.route(&path, any(crate::remote::forward)))
                .with_state(remote.clone())
                .merge(identity::http::admin_router(state.accounts.clone(), PREFIX))
        }
    };
    identity::http::log_requests(accounts.merge(seats).layer(DefaultBodyLimit::max(16 * 1024)), "seat")
}

impl IntoResponse for RosterError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            RosterError::Name(_) => (StatusCode::BAD_REQUEST, "NAME_INVALID"),
            RosterError::NameTaken => (StatusCode::CONFLICT, "NAME_TAKEN"),
            RosterError::QueueFull => (StatusCode::SERVICE_UNAVAILABLE, "QUEUE_FULL"),
            RosterError::NotFound => (StatusCode::NOT_FOUND, "SESSION_NOT_FOUND"),
            RosterError::NoAccount => (StatusCode::FORBIDDEN, "ACCOUNT_REQUIRED"),
        };
        let mut r = error(status, code, &self);
        if matches!(self, RosterError::QueueFull) {
            r.headers_mut().insert(header::RETRY_AFTER, "30".parse().unwrap());
        }
        r
    }
}

/// Public and read-only, so any page may read it (the project site shows it).
async fn status(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, now) {
        return too_many(w);
    }
    let mut v = serde_json::to_value(s.roster.lock().unwrap().status(now)).unwrap();
    // Mods check it before they ask for a seat, and tell the player to update (decision D6).
    if let Some(min) = s.mods.min() {
        v["minModVersion"] = json!(min.as_str());
    }
    match &s.remote {
        None => {
            let privacy = s.privacy();
            v["privacy"] = json!({"version": privacy.version, "enforced": privacy.enforce});
        }
        // The players' accounts, and the policy they consent to, are the Identity Provider's.
        Some(remote) => {
            v["identity"] = json!(remote.url());
            if let Some(p) = remote.privacy() {
                v["privacy"] = json!({"version": p.version, "enforced": p.enforced});
            }
        }
    }
    let mut r = no_store(v);
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    r
}

async fn keys(State(s): State<AppState>) -> Response {
    let r = s.roster.lock().unwrap();
    let i = r.issuer();
    Json(json!({"keys": [{"kid": i.kid(), "publicKey": i.public_key_b64()}]})).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    pin: String,
    /// From the player's Identity Provider, addressed to this server (remote identity).
    #[serde(default)]
    identity_token: Option<String>,
    /// The mod's own version (mods before the version check send none).
    #[serde(default)]
    mod_version: Option<String>,
    /// What the mod runs on ([`crate::roster::platform`]). Whatever else is here is read as nothing, and refuses nobody a seat.
    #[serde(default)]
    platform: Option<serde_json::Value>,
    /// What the player's game plays with that others must share to meet it (a pack of tracks, say), as the mod or
    /// launcher names it: up to [`CONTENT_MAX`] hexadecimal digits. Absent or empty: none. Its tickets say it, and the
    /// game's server keeps the player with those whose tickets say the same.
    #[serde(default)]
    content: Option<serde_json::Value>,
}

/// The most hexadecimal digits a join's `content` has: a SHA-256.
const CONTENT_MAX: usize = 64;

/// How the Infinity SDK's module for the Switch names itself in every call. It says no `platform`.
const SWITCH_AGENT: &str = "infinity-switch-game";

impl JoinBody {
    fn platform(&self, h: &HeaderMap) -> Option<u8> {
        let said = self.platform.as_ref().and_then(crate::roster::platform);
        said.or_else(|| h.get(header::USER_AGENT).filter(|a| *a == SWITCH_AGENT).map(|_| crate::roster::SWITCH))
    }

    /// Its `content`, in lower case; empty when none (absent, null or ""). Anything but a string of hexadecimal digits,
    /// or too many, is refused: taken as none, the player would meet players whose content differs.
    fn content(&self) -> Result<String, Response> {
        let said = match &self.content {
            None | Some(serde_json::Value::Null) => "",
            Some(serde_json::Value::String(s)) => s.as_str(),
            Some(_) => "not a string",
        };
        if said.len() > CONTENT_MAX || !said.bytes().all(|b| b.is_ascii_hexdigit()) {
            let why = format!("content must be at most {CONTENT_MAX} hexadecimal digits");
            return Err(error(StatusCode::BAD_REQUEST, "CONTENT_INVALID", &why));
        }
        Ok(said.to_ascii_lowercase())
    }
}

/// Friends are read again with a session's fresh token at most this often.
const FRIENDS_REFRESH_MS: u64 = 60_000;

async fn create(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<JoinBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("join:{ip}"), JOIN_PER_IP, now) {
        return too_many(w);
    }
    if let Err(min) = s.mods.check(b.mod_version.as_deref()) {
        let name = product::get().name;
        let have = b.mod_version.as_deref().filter(|v| !v.is_empty() && v.len() <= 32 && v.bytes().all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)))
            .unwrap_or("an older version");
        return error(
            StatusCode::FORBIDDEN,
            "UPDATE_REQUIRED",
            &format!("Update {name} to play online: this server needs {} or newer, you have {have}. Offline play still works.", min.as_str()),
        );
    }
    let platform = b.platform(&h);
    let content = match b.content() {
        Ok(c) => c,
        Err(r) => return r,
    };
    match s.remote.clone() {
        Some(remote) => create_remote(&s, &remote, &ip, b, platform, &content, now).await,
        None if b.identity_token.is_some() => {
            error(StatusCode::BAD_REQUEST, "IDENTITY_LOCAL", "this server keeps its own accounts: sign in with name and PIN")
        }
        None => create_local(&s, &ip, b, platform, &content, now).await,
    }
}

/// A seat for an identity token addressed to this server, or for a released launcher's name and PIN, which the
/// Identity Provider exchanges for one. This server's own bans still apply; consent is the Identity Provider's (it
/// gives no token without it).
async fn create_remote(
    s: &AppState,
    remote: &Remote,
    ip: &str,
    b: JoinBody,
    platform: Option<u8>,
    content: &str,
    now: u64,
) -> Response {
    let token = match b.identity_token {
        Some(t) => t,
        None => match remote.sign_in(&b.name, &b.pin, ip).await {
            Ok(t) => t,
            Err(r) => return r,
        },
    };
    let claims = match remote.check(&token, now).await {
        Ok(c) => c,
        Err(e) => return error(StatusCode::UNAUTHORIZED, "TOKEN_INVALID", crate::remote::why(e)),
    };
    if let Err(r) = s.accounts.ban_gate(ip, &claims.name) {
        return r;
    }
    let platform = crate::remote::plays_on(&token).or(platform);
    let created = s.roster.lock().unwrap().join_with(&claims.name, Some(&claims.id), content, now);
    let c = match created {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let sid = c.view.session_id.clone();
    {
        let mut r = s.roster.lock().unwrap();
        r.set_ip(&sid, ip);
        r.set_platform(&sid, platform);
        r.set_identity(&sid, &token);
    }
    // The lobby gives the game its players' friends. Without them the seat still stands; a heartbeat's token tries
    // again.
    match remote.friend_names(&token).await {
        Ok(friends) => s.roster.lock().unwrap().set_friends(&sid, friends, now),
        Err(e) => eprintln!("seat: friends of {}: {e}", claims.name),
    }
    let mut v = serde_json::to_value(&c.view).unwrap();
    v["sessionKey"] = json!(c.session_key);
    (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
}

/// A seat for a name and PIN of this server's own registry.
async fn create_local(s: &AppState, ip: &str, b: JoinBody, platform: Option<u8>, content: &str, now: u64) -> Response {
    let a = &s.accounts;
    let ip = ip.to_string();
    if let Err(r) = a.pin_wait(&ip, &b.name, now) {
        return r;
    }
    if let Err(r) = a.ban_gate(&ip, &b.name) {
        return r;
    }
    // The name must be registered and the PIN must match.
    let (name, pin) = (b.name.clone(), b.pin.clone());
    let login = a.hashing(move |r| r.login(&name, &pin, now / 1000)).await;
    let name = match login {
        Ok(display) => display,
        Err(RegistryError::WrongPin) => {
            a.pin_failed(&ip, &b.name, now);
            return registry_error(RegistryError::WrongPin);
        }
        Err(e) => return registry_error(e),
    };
    if let Err(r) = a.privacy_gate(&name) {
        return r;
    }
    let mut roster = s.roster.lock().unwrap();
    match roster.join_with(&name, None, content, now) {
        Ok(c) => {
            roster.set_ip(&c.view.session_id, &ip);
            roster.set_platform(&c.view.session_id, platform);
            let mut v = serde_json::to_value(&c.view).unwrap();
            v["sessionKey"] = json!(c.session_key);
            (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// `GET /seat/v1/lobbies`: every live lobby with its players' gamertags, for a status page on this machine (it caches
/// and draws them). Loopback and the stats token ([`AppState::with_stats_token`]) or the admin's, never the public API.
async fn lobbies(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if !stats_ok(&s.accounts, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "stats token only");
    }
    let view = s.roster.lock().unwrap().lobbies(s.now());
    no_store(view)
}

async fn poll(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("poll:{id}"), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    let key = bearer(&h).unwrap_or("");
    match s.roster.lock().unwrap().touch(&id, key, now) {
        Ok(v) => no_store(v),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdentityBody {
    identity_token: String,
}

/// `PUT /seat/v1/sessions/:id/identity {"identityToken"}` (bearer: the session key): a seated launcher's fresh identity
/// token for its player. The server reads their friends with it again, at most once a minute (an earlier one is
/// taken and changes nothing). 204; 401 TOKEN_INVALID (expired, another server's, another player's); 404 under local
/// identity or for no such session.
async fn session_identity(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap, Json(b): Json<IdentityBody>) -> Response {
    let now = s.now();
    let Some(remote) = s.remote.clone() else {
        return error(StatusCode::NOT_FOUND, "IDENTITY_LOCAL", "this server keeps its own accounts");
    };
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("poll:{id}"), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    let (name, account, due) = {
        let mut r = s.roster.lock().unwrap();
        if let Err(e) = r.touch(&id, bearer(&h).unwrap_or(""), now) {
            return e.into_response();
        }
        (r.name_of(&id).map(crate::names::key), r.account_of(&id), r.friends_due(&id, now, FRIENDS_REFRESH_MS))
    };
    // The same name, and the same account when the seat has one: a name freed and taken again is another player.
    let same = |c: &infinity::token::Player| {
        name.as_deref() == Some(crate::names::key(&c.name).as_str()) && account.as_ref().is_none_or(|a| *a == c.id)
    };
    let claims = match remote.check(&b.identity_token, now).await {
        Ok(c) if same(&c) => c,
        Ok(_) => return error(StatusCode::UNAUTHORIZED, "TOKEN_INVALID", "identity token of another player"),
        Err(e) => return error(StatusCode::UNAUTHORIZED, "TOKEN_INVALID", crate::remote::why(e)),
    };
    {
        let mut r = s.roster.lock().unwrap();
        r.set_identity(&id, &b.identity_token);
        r.set_account(&id, Some(&claims.id));
    }
    if due {
        match remote.friend_names(&b.identity_token).await {
            Ok(friends) => s.roster.lock().unwrap().set_friends(&id, friends, now),
            Err(e) => eprintln!("seat: friends of {}: {e}", claims.name),
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct PresenceBody {
    data: String,
}

/// The most a game may show its player's friends.
const MAX_SHOWN: usize = 1024;

/// `PUT /seat/v1/sessions/:id/presence {"data"}` (bearer: the session key): what the game shows its player's friends of
/// where they are (a room to join, say), in the game's own text. It answers what the friends seated here show:
/// `{"friends": [{"name", "data"}]}`. Both must have the other as a friend, and nothing is kept once a seat ends.
async fn session_presence(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap, Json(b): Json<PresenceBody>) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("shown:{id}"), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    if b.data.len() > MAX_SHOWN || !b.data.bytes().all(|c| c.is_ascii_graphic()) {
        return error(StatusCode::BAD_REQUEST, "DATA_INVALID", format!("data: at most {MAX_SHOWN} printable characters"));
    }
    let name = {
        let mut r = s.roster.lock().unwrap();
        if let Err(e) = r.touch(&id, bearer(&h).unwrap_or(""), now) {
            return e.into_response();
        }
        if !r.show(&id, b.data) {
            return no_store(json!({"friends": []})); // still in line
        }
        crate::names::key(r.name_of(&id).unwrap_or(""))
    };
    let local = match &s.remote {
        Some(_) => None,
        None => match s.registry().friends_among(std::slice::from_ref(&name)) {
            Ok(pairs) => Some(pairs),
            Err(e) => return registry_error(e),
        },
    };
    let r = s.roster.lock().unwrap();
    let mutual = local.is_some();
    let friends: Vec<_> = local
        .unwrap_or_else(|| r.friend_pairs(std::slice::from_ref(&id)))
        .into_iter()
        .filter(|(key, _)| *key == name)
        .filter_map(|(_, friend)| r.seated(&friend))
        .filter(|(sid, _)| mutual || r.friend_pairs(std::slice::from_ref(sid)).iter().any(|(_, f)| crate::names::key(f) == name))
        .map(|(sid, friend)| json!({"name": friend, "data": r.shown(&sid)}))
        .collect();
    no_store(json!({"friends": friends}))
}

/// `PUT /seat/v1/sessions/:id/game {"map"}` (bearer: the session key): the game's own number of what the player plays on,
/// null outside a match; a game may have its own word for `map` ([`crate::roster::Words`]). It answers the rooms the player
/// may know of, for the game's own menu ([`crate::roster::RoomsView`]).
async fn session_game(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap, Json(b): Json<serde_json::Value>) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("game:{id}"), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    let mut r = s.roster.lock().unwrap();
    if let Err(e) = r.touch(&id, bearer(&h).unwrap_or(""), now) {
        return e.into_response();
    }
    let word = r.words().map;
    let map = match b.get(word) {
        // Refused, not taken as null: a server that was not told its game's own word would lose every map without a sign.
        None => return error(StatusCode::BAD_REQUEST, "DATA_INVALID", format!("an object with {word}, which may be null")),
        Some(serde_json::Value::Null) => None,
        Some(n) => match n.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Some(n),
            None => return error(StatusCode::BAD_REQUEST, "DATA_INVALID", format!("{word}: a number of 32 bits, or null")),
        },
    };
    r.play(&id, map);
    no_store(r.rooms_for(&id, now))
}

/// `POST /seat/v1/sessions/:id/diag {"kind", ...}` (bearer: the session key): what the player's game says went wrong for
/// them, which the seat writes to its log as one line with the player and their lobby room, and keeps nowhere else
/// ([`crate::diag`]). 204; 400 DATA_INVALID; 404 for no such session or key; 413 past [`crate::diag::MAX_BODY`]; 429 a
/// second report of the same player within a minute, or past 30 a minute from everyone (Retry-After).
async fn session_diag(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap, Json(b): Json<serde_json::Value>) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("diag-try:{id}"), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    let (name, room, platform) = {
        let mut r = s.roster.lock().unwrap();
        if let Err(e) = r.touch(&id, bearer(&h).unwrap_or(""), now) {
            return e.into_response();
        }
        (r.name_of(&id).unwrap_or("").to_string(), r.room_of(&id, now), r.platform_of(&id))
    };
    let (kind, report) = match crate::diag::check(b) {
        Ok(r) => r,
        Err(why) => return error(StatusCode::BAD_REQUEST, "DATA_INVALID", why),
    };
    // Per player, not per seat: a seat taken again starts no new minute.
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("diag:{}", crate::names::key(&name)), crate::diag::PER_PLAYER, now) {
        return too_many(w);
    }
    // And a few a minute from everyone together, so many accounts at once cannot flood the log.
    if let Err(w) = s.limiter().lock().unwrap().take("diag:*", crate::diag::ALL_PLAYERS, now) {
        return too_many(w);
    }
    println!("{}", crate::diag::line(&name, room.as_ref(), platform, &kind, &report));
    StatusCode::NO_CONTENT.into_response()
}

async fn leave(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> StatusCode {
    let now = s.now();
    s.roster.lock().unwrap().leave(&id, bearer(&h).unwrap_or(""), now);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RosterBody {
    session_ids: Vec<String>,
    /// Gamertags of players whose session the lobby does not know: the answer has the session of each one seated here,
    /// and says nothing of the others. Optional (older lobbies send none).
    #[serde(default)]
    names: Vec<String>,
    /// The same, by account id ([`crate::roster::Seated::account`]): for a lobby whose tickets name the account, not the
    /// session. Optional.
    #[serde(default)]
    accounts: Vec<String>,
    /// Live lobbies per mode, e.g. {"race": 3}. Optional.
    #[serde(default)]
    lobbies: Option<std::collections::BTreeMap<String, usize>>,
    /// Each seat's lobby room by session id; a listed seat absent here is in no room. Optional
    /// (lobbies before 1.3.1 leave it out and rooms stay unknown).
    #[serde(default)]
    rooms: Option<std::collections::HashMap<String, crate::roster::RoomView>>,
    /// The live lobbies one by one, for `GET /seat/v1/lobbies`. Optional (older lobbies send none).
    #[serde(default)]
    lobby_list: Option<LobbyList>,
}

/// Accepted friends per roster entry (the friends cap).
const MAX_ROSTER_FRIENDS: usize = 100;

/// A lobby call: one of the configured lobby tokens, within `bucket`'s rate limit.
#[allow(clippy::result_large_err)]
fn lobby_auth(s: &AppState, h: &HeaderMap, bucket: &str) -> Result<(), Response> {
    if s.lobby_tokens.is_empty() {
        return Err(error(StatusCode::FORBIDDEN, "ROSTER_DISABLED", "no lobby tokens configured"));
    }
    let ok = bearer(h).is_some_and(|t| s.lobby_tokens.iter().any(|k| k == t));
    if !ok {
        return Err(error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "bad lobby token"));
    }
    let token_key = format!("{bucket}:{}", bearer(h).unwrap_or(""));
    s.limiter().lock().unwrap().take(&token_key, ROSTER_PER_TOKEN, s.now()).map_err(too_many)
}

// ---- bans ------------------------------------------------------------------

/// Bans one lobby call may report.
pub const MAX_BAN_BATCH: usize = 32;

#[derive(Deserialize)]
struct LobbyBan {
    name: String,
    #[serde(default)]
    ip: Option<String>,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    detail: String,
}

#[derive(Deserialize)]
struct LobbyBansBody {
    #[serde(default)]
    bans: Vec<LobbyBan>,
    /// The revision the lobby has; the lists are left out when it is current.
    #[serde(default)]
    rev: Option<String>,
}

/// The lobby reports the players it banned (name spoofing) and learns every ban in force, and the players the
/// Identity Provider said no longer play ([`crate::recheck`]).
async fn lobby_bans(State(s): State<AppState>, h: HeaderMap, Json(b): Json<LobbyBansBody>) -> Response {
    if let Err(r) = lobby_auth(&s, &h, "bans") {
        return r;
    }
    if b.bans.len() > MAX_BAN_BATCH {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_BAN_BATCH} bans"));
    }
    for ban in &b.bans {
        let reason = if ban.reason.trim().is_empty() { "name spoofing" } else { ban.reason.trim() };
        // Not a name a profile can have: only its address, if any, is banned (never a reason to refuse the batch).
        if !crate::names::is_valid(&ban.name) {
            if let Some(ip) = ban.ip.as_deref().filter(|_| ban.name.trim().is_empty()) {
                if let Err(e) = s.accounts.apply_ip_ban(ip, reason, &ban.detail) {
                    return registry_error(e);
                }
            }
            continue;
        }
        if let Err(e) = s.accounts.apply_ban(&ban.name, ban.ip.as_deref(), reason, &ban.detail) {
            return registry_error(e);
        }
    }
    let (ended, ended_rev) = {
        let mut r = s.roster.lock().unwrap();
        (r.ended_names(s.now()), format!("{}.{}", r.boot_id(), r.ended_rev()))
    };
    match s.accounts.ban_view() {
        // Players the Identity Provider said no longer play are refused like banned names (never stored as bans):
        // their seat tickets stay good for hours.
        Ok((rev, _, _)) if b.rev.as_deref() == Some(format!("{rev}+{ended_rev}").as_str()) => no_store(json!({"rev": b.rev})),
        Ok((rev, mut names, ips)) => {
            names.extend(ended);
            no_store(json!({"rev": format!("{rev}+{ended_rev}"), "names": names, "ips": ips}))
        }
        Err(e) => registry_error(e),
    }
}

async fn lobby_roster(State(s): State<AppState>, h: HeaderMap, Json(b): Json<RosterBody>) -> Response {
    if let Err(r) = lobby_auth(&s, &h, "roster") {
        return r;
    }
    if b.session_ids.len() + b.names.len() + b.accounts.len() > MAX_ROSTER_IDS {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_ROSTER_IDS} ids, names and accounts"));
    }
    let now = s.now();
    let mut ids = b.session_ids;
    let (mut sessions, boot) = {
        let mut r = s.roster.lock().unwrap();
        if let Some(l) = &b.lobbies {
            r.report_lobbies(l, now);
        }
        if let Some(rooms) = &b.rooms {
            r.report_rooms(&ids, rooms, now);
        }
        if let Some(list) = b.lobby_list {
            r.report_list(list, now);
        }
        r.sweep(now);
        for name in &b.names {
            if let Some((sid, _)) = r.seated(name).filter(|(sid, _)| !ids.contains(sid)) {
                ids.push(sid);
            }
        }
        for account in &b.accounts {
            if let Some(sid) = r.seated_by_account(account).filter(|sid| !ids.contains(sid)) {
                ids.push(sid);
            }
        }
        (r.roster(&ids, now), r.boot_id().to_string())
    };
    // Accepted friends from the registry (one query, no roster lock held),
    // all of them, seated or not: the game maps the lobby's friend users onto
    // its friend list once per sign-in, so an offline friend must already be
    // there when they come online later.
    // Under remote identity, from the friends the Identity Provider gave each seat.
    let pairs = match &s.remote {
        Some(_) => s.roster.lock().unwrap().friend_pairs(&ids),
        None => {
            let keys: Vec<String> = sessions.iter().filter_map(|e| e.name.as_deref().map(crate::names::key)).collect();
            match s.registry().friends_among(&keys) {
                Ok(p) => p,
                Err(e) => return registry_error(e),
            }
        }
    };
    let r = s.roster.lock().unwrap();
    for e in sessions.iter_mut().filter(|e| e.alive) {
        let key = crate::names::key(e.name.as_deref().unwrap_or(""));
        let mut friends: Vec<crate::roster::RosterFriend> = pairs
            .iter()
            .filter(|(k, _)| *k == key)
            .map(|(_, friend)| match r.seated(friend) {
                Some((sid, name)) => crate::roster::RosterFriend { session_id: Some(sid), name, seated: true },
                None => crate::roster::RosterFriend { session_id: None, name: friend.clone(), seated: false },
            })
            .collect();
        friends.sort_by_key(|f| crate::names::key(&f.name));
        friends.dedup_by_key(|f| crate::names::key(&f.name));
        friends.truncate(MAX_ROSTER_FRIENDS);
        e.friends = friends;
    }
    no_store(json!({"bootId": boot, "sessions": sessions}))
}
