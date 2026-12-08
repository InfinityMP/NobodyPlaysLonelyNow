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
use axum::routing::{get, post};
use axum::{Json, Router};
use identity::http::{bearer, error, no_store, registry_error, too_many, Accounts, Seats};
use serde::Deserialize;
use serde_json::json;

pub use identity::http::{client_ip, system_clock, Clock};

use crate::limits::{self, Limiter};
use crate::presence::Presence;
use crate::privacy::Policy;
use crate::registry::{Registry, RegistryError};
use crate::roster::{Roster, RosterError};

pub const MAX_ROSTER_IDS: usize = 256;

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
}

impl AppState {
    pub fn new(
        roster: Roster,
        registry: Registry,
        lobby_tokens: Vec<String>,
        admin_token: Option<String>,
        clock: Clock,
    ) -> Self {
        let roster = Arc::new(Mutex::new(roster));
        let accounts = Accounts::new(registry, admin_token, clock, Arc::new(RosterSeats(roster.clone())));
        Self { roster, accounts, lobby_tokens: Arc::new(lobby_tokens) }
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
        .route(&p("/lobby/roster"), post(lobby_roster))
        .route(&p("/lobby/bans"), post(lobby_bans))
        .with_state(state.clone());
    identity::http::router(state.accounts.clone(), PREFIX).merge(seats).layer(DefaultBodyLimit::max(16 * 1024))
}

impl IntoResponse for RosterError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            RosterError::Name(_) => (StatusCode::BAD_REQUEST, "NAME_INVALID"),
            RosterError::NameTaken => (StatusCode::CONFLICT, "NAME_TAKEN"),
            RosterError::QueueFull => (StatusCode::SERVICE_UNAVAILABLE, "QUEUE_FULL"),
            RosterError::NotFound => (StatusCode::NOT_FOUND, "SESSION_NOT_FOUND"),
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
    let privacy = s.privacy();
    v["privacy"] = json!({"version": privacy.version, "enforced": privacy.enforce});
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
struct JoinBody {
    name: String,
    #[serde(default)]
    pin: String,
}

async fn create(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<JoinBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    let a = &s.accounts;
    if let Err(w) = s.limiter().lock().unwrap().take(&format!("join:{ip}"), limits::JOIN_PER_IP, now) {
        return too_many(w);
    }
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
    match roster.join(&name, now) {
        Ok(c) => {
            roster.set_ip(&c.view.session_id, &ip);
            let mut v = serde_json::to_value(&c.view).unwrap();
            v["sessionKey"] = json!(c.session_key);
            (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
        }
        Err(e) => e.into_response(),
    }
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

async fn leave(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> StatusCode {
    let now = s.now();
    s.roster.lock().unwrap().leave(&id, bearer(&h).unwrap_or(""), now);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RosterBody {
    session_ids: Vec<String>,
    /// Live lobbies per mode, e.g. {"race": 3}. Optional.
    #[serde(default)]
    lobbies: Option<std::collections::BTreeMap<String, usize>>,
    /// Each seat's lobby room by session id; a listed seat absent here is in no room. Optional
    /// (lobbies before 1.3.1 leave it out and rooms stay unknown).
    #[serde(default)]
    rooms: Option<std::collections::HashMap<String, crate::roster::RoomView>>,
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
    s.limiter().lock().unwrap().take(&token_key, limits::ROSTER_PER_TOKEN, s.now()).map_err(too_many)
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

/// The lobby reports the players it banned (name spoofing) and learns every ban in force.
async fn lobby_bans(State(s): State<AppState>, h: HeaderMap, Json(b): Json<LobbyBansBody>) -> Response {
    if let Err(r) = lobby_auth(&s, &h, "bans") {
        return r;
    }
    if b.bans.len() > MAX_BAN_BATCH {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_BAN_BATCH} bans"));
    }
    for ban in &b.bans {
        // Not a name a profile can have: nothing to ban (and never a reason to refuse the batch).
        if !crate::names::is_valid(&ban.name) {
            continue;
        }
        let reason = if ban.reason.trim().is_empty() { "name spoofing" } else { ban.reason.trim() };
        if let Err(e) = s.accounts.apply_ban(&ban.name, ban.ip.as_deref(), reason, &ban.detail) {
            return registry_error(e);
        }
    }
    match s.accounts.ban_view() {
        Ok((rev, _, _)) if b.rev.as_deref() == Some(rev.as_str()) => no_store(json!({"rev": rev})),
        Ok((rev, names, ips)) => no_store(json!({"rev": rev, "names": names, "ips": ips})),
        Err(e) => registry_error(e),
    }
}

async fn lobby_roster(State(s): State<AppState>, h: HeaderMap, Json(b): Json<RosterBody>) -> Response {
    if let Err(r) = lobby_auth(&s, &h, "roster") {
        return r;
    }
    if b.session_ids.len() > MAX_ROSTER_IDS {
        return error(StatusCode::BAD_REQUEST, "TOO_MANY", format!("at most {MAX_ROSTER_IDS} ids"));
    }
    let now = s.now();
    let (mut sessions, boot) = {
        let mut r = s.roster.lock().unwrap();
        if let Some(l) = &b.lobbies {
            r.report_lobbies(l, now);
        }
        if let Some(rooms) = &b.rooms {
            r.report_rooms(&b.session_ids, rooms, now);
        }
        (r.roster(&b.session_ids, now), r.boot_id().to_string())
    };
    // Accepted friends from the registry (one query, no roster lock held),
    // all of them, seated or not: the game maps the lobby's friend users onto
    // its friend list once per sign-in, so an offline friend must already be
    // there when they come online later.
    let keys: Vec<String> = sessions.iter().filter_map(|e| e.name.as_deref().map(crate::names::key)).collect();
    let pairs = match s.registry().friends_among(&keys) {
        Ok(p) => p,
        Err(e) => return registry_error(e),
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
