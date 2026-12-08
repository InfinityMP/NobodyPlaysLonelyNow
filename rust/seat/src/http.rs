//! The seat HTTP API. JSON in and out; a session
//! authenticates with `Authorization: Bearer <sessionKey>`, a lobby with one of
//! the configured lobby tokens.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::limits::{self, Limiter};
use crate::presence::{Presence, Who};
use crate::privacy::Policy;
use crate::registry::{Registry, RegistryError};
use crate::roster::{Roster, RosterError};

pub const MAX_ROSTER_IDS: usize = 256;

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64)
}

/// Concurrent PIN hashes (each ~8 MiB and a few ms of one core).
const HASH_SLOTS: usize = 4;

#[derive(Clone)]
pub struct AppState {
    roster: Arc<Mutex<Roster>>,
    registry: Arc<Registry>,
    presence: Arc<Mutex<Presence>>,
    /// Bumped on every friendship change (the friends long-poll watches it).
    friend_changes: Arc<std::sync::atomic::AtomicU64>,
    /// Game invitations waiting for their recipient (name key -> [(from, data hex, at ms)]), kept a few minutes.
    invites: Arc<Mutex<std::collections::HashMap<String, Vec<(String, String, u64)>>>>,
    /// Argon2 hashes in flight (8 MiB each): a burst of registrations queues
    /// here instead of exhausting memory or the async workers.
    hashing: Arc<tokio::sync::Semaphore>,
    limiter: Arc<Mutex<Limiter>>,
    lobby_tokens: Arc<Vec<String>>,
    admin_token: Arc<Option<String>>,
    privacy: Arc<Policy>,
    clock: Clock,
}

impl AppState {
    pub fn new(
        roster: Roster,
        registry: Registry,
        lobby_tokens: Vec<String>,
        admin_token: Option<String>,
        clock: Clock,
    ) -> Self {
        Self {
            roster: Arc::new(Mutex::new(roster)),
            registry: Arc::new(registry),
            presence: Arc::new(Mutex::new(Presence::default())),
            friend_changes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            invites: Arc::new(Mutex::new(std::collections::HashMap::new())),
            hashing: Arc::new(tokio::sync::Semaphore::new(HASH_SLOTS)),
            limiter: Arc::new(Mutex::new(Limiter::default())),
            lobby_tokens: Arc::new(lobby_tokens),
            admin_token: Arc::new(admin_token),
            privacy: Arc::new(Policy::default()),
            clock,
        }
    }

    /// Serve this privacy policy (default: the built-in one, not enforced).
    pub fn with_privacy(mut self, policy: Policy) -> Self {
        self.privacy = Arc::new(policy);
        self
    }

    pub fn privacy(&self) -> &Policy {
        &self.privacy
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// Run a registry call that hashes or verifies a PIN on a blocking
    /// thread, at most HASH_SLOTS at once.
    async fn hashing<T: Send + 'static>(&self, f: impl FnOnce(&Registry) -> Result<T, RegistryError> + Send + 'static) -> Result<T, RegistryError> {
        let _permit = self.hashing.acquire().await.map_err(|e| RegistryError::Io(e.to_string()))?;
        let r = self.registry.clone();
        tokio::task::spawn_blocking(move || f(&r)).await.map_err(|e| RegistryError::Io(e.to_string()))?
    }

    pub fn limiter(&self) -> &Arc<Mutex<Limiter>> {
        &self.limiter
    }

    pub fn roster(&self) -> &Arc<Mutex<Roster>> {
        &self.roster
    }

    pub fn presence(&self) -> &Arc<Mutex<Presence>> {
        &self.presence
    }

    /// Anything a friends list shows changed since this number moved.
    fn epoch(&self) -> u64 {
        let r = self.roster.lock().unwrap().changes();
        let p = self.presence.lock().unwrap().changes();
        r + p + self.friend_changes.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn friends_changed(&self) {
        self.friend_changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ping", get(|| async { StatusCode::NO_CONTENT }))
        .route("/privacy", get(privacy_text))
        .route("/seat/v1/privacy", put(privacy_answer))
        .route("/seat/v1/status", get(status))
        .route("/seat/v1/keys", get(keys))
        .route("/seat/v1/profiles", post(register))
        .route("/seat/v1/profiles/:name", get(profile).delete(delete_profile))
        .route("/seat/v1/admin/profiles", get(admin_list).post(admin_action))
        .route("/seat/v1/sessions", post(create))
        .route("/seat/v1/sessions/:id", get(poll).delete(leave))
        .route("/seat/v1/presence", post(presence_sign_in).delete(presence_end))
        .route("/seat/v1/friends", get(friends_list).post(friend_request))
        .route("/seat/v1/invites", get(invites_take).post(invite_send))
        .route("/seat/v1/friends/:name/accept", post(friend_accept))
        .route("/seat/v1/friends/:name", delete(friend_remove))
        .route("/seat/v1/lobby/roster", post(lobby_roster))
        .route("/seat/v1/lobby/bans", post(lobby_bans))
        .route("/seat/v1/admin/bans", get(admin_bans).post(admin_ban_action))
        .route("/seat/v1/reports", get(report_get).post(report_file).delete(report_withdraw))
        .route("/seat/v1/admin/reports", get(admin_reports).post(admin_report_action))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(state)
}

fn error(status: StatusCode, code: &str, message: impl ToString) -> Response {
    (status, Json(json!({"error": {"code": code, "message": message.to_string()}}))).into_response()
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

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

fn no_store(body: impl serde::Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// Public and read-only, so any page may read it (the project site shows it).
async fn status(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, now) {
        return too_many(w);
    }
    let mut v = serde_json::to_value(s.roster.lock().unwrap().status(now)).unwrap();
    v["privacy"] = json!({"version": s.privacy.version, "enforced": s.privacy.enforce});
    let mut r = no_store(v);
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    r
}

// ---- privacy policy and consent ------------------------------------------------

/// The policy as Markdown. `ETag` is the quoted version (the SHA-256 of the text);
/// `If-None-Match` with it answers 304.
async fn privacy_text(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, s.now()) {
        return too_many(w);
    }
    let etag = format!("\"{}\"", s.privacy.version);
    let hit = h
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*"));
    let headers = [
        (header::ETAG, etag.clone()),
        (header::CACHE_CONTROL, "no-cache".to_string()),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".to_string()),
        (header::ACCESS_CONTROL_EXPOSE_HEADERS, "ETag".to_string()),
    ];
    if hit {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let mut r = (headers, s.privacy.text.clone()).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, "text/markdown; charset=utf-8".parse().unwrap());
    r
}

/// Whether `name` accepted the current policy.
fn privacy_accepted(s: &AppState, name: &str) -> bool {
    s.registry.privacy(name).is_some_and(|(v, _)| v == s.privacy.version)
}

/// 403 PRIVACY_REQUIRED while consent is enforced and `name` hasn't accepted the current policy.
fn privacy_gate(s: &AppState, name: &str) -> Result<(), Response> {
    if !s.privacy.enforce || privacy_accepted(s, name) {
        return Ok(());
    }
    let body = json!({"error": {
        "code": "PRIVACY_REQUIRED",
        "message": "accept this server's privacy policy first",
        "privacyVersion": s.privacy.version,
    }});
    Err((StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyBody {
    accepted: bool,
    #[serde(default)]
    version: Option<String>,
}

/// Accept the policy version the launcher showed, or withdraw consent.
async fn privacy_answer(State(s): State<AppState>, h: HeaderMap, Json(b): Json<PrivacyBody>) -> Response {
    let (token, who) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("privacy:{token}"), limits::PRIVACY_PER_TOKEN, now) {
        return too_many(w);
    }
    let version = match (b.accepted, b.version.as_deref()) {
        (false, _) => None,
        (true, None) => return error(StatusCode::BAD_REQUEST, "REQUEST_INVALID", "version is required to accept"),
        (true, Some(v)) if v != s.privacy.version => {
            let body = json!({"error": {
                "code": "PRIVACY_VERSION",
                "message": "the policy changed; show the current one",
                "privacyVersion": s.privacy.version,
            }});
            return (StatusCode::CONFLICT, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response();
        }
        (true, Some(v)) => Some(v.to_string()),
    };
    match s.registry.set_privacy(&who.name, version.as_deref(), now / 1000) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(RegistryError::NotFound) => error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"),
        Err(e) => registry_error(e),
    }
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

/// The client's address. Behind the Cloudflare tunnel every request comes
/// from loopback with CF-Connecting-IP set by Cloudflare; a direct request
/// is its peer address.
pub fn client_ip(peer: SocketAddr, h: &HeaderMap) -> String {
    if peer.ip().is_loopback() {
        if let Some(ip) = h.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
            return ip.trim().to_string();
        }
    }
    peer.ip().to_string()
}

/// `403 BANNED` for a banned profile name, or a caller whose address is banned (for 14 days
/// from the ban). The message is all a client is told.
#[allow(clippy::result_large_err)]
fn ban_gate(s: &AppState, ip: &str, name: &str) -> Result<(), Response> {
    if s.registry.banned_ip(ip, s.now() / 1000) || s.registry.banned_name(name) {
        return Err(registry_error(RegistryError::Banned));
    }
    Ok(())
}

fn too_many(wait_ms: u64) -> Response {
    let secs = wait_ms.div_ceil(1000).max(1);
    let mut r = error(
        StatusCode::TOO_MANY_REQUESTS,
        "RATE_LIMITED",
        format!("too many tries; wait {} min", secs.div_ceil(60)),
    );
    r.headers_mut().insert(header::RETRY_AFTER, secs.to_string().parse().unwrap());
    r
}

fn registry_error(e: RegistryError) -> Response {
    let (status, code) = match &e {
        RegistryError::Invalid(_) => (StatusCode::BAD_REQUEST, "NAME_INVALID"),
        RegistryError::Taken => (StatusCode::CONFLICT, "NAME_REGISTERED"),
        RegistryError::Reserved => (StatusCode::FORBIDDEN, "NAME_RESERVED"),
        RegistryError::NotFound => (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"),
        RegistryError::WrongPin => (StatusCode::UNAUTHORIZED, "PIN_WRONG"),
        RegistryError::Banned => (StatusCode::FORBIDDEN, "BANNED"),
        RegistryError::Friend(code, _) => {
            let status = match *code {
                "FRIEND_UNKNOWN" | "REQUEST_NOT_FOUND" => StatusCode::NOT_FOUND,
                "FRIEND_SELF" => StatusCode::BAD_REQUEST,
                _ => StatusCode::CONFLICT,
            };
            (status, *code)
        }
        RegistryError::Report(code, _) => {
            let status = match *code {
                "REPORT_UNKNOWN" | "REPORT_NOT_FOUND" => StatusCode::NOT_FOUND,
                "REPORT_ACTIVE" => StatusCode::CONFLICT,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, *code)
        }
        RegistryError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "REGISTRY_ERROR"),
    };
    error(status, code, e)
}

async fn create(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<JoinBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    let name_key = format!("name:{}", crate::names::key(&b.name));
    {
        let mut l = s.limiter.lock().unwrap();
        if let Err(w) = l.take(&format!("join:{ip}"), limits::JOIN_PER_IP, now) {
            return too_many(w);
        }
        let w = l
            .wait_ms(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now)
            .max(l.wait_ms(&name_key, limits::PIN_FAIL_PER_NAME, now));
        if w > 0 {
            return too_many(w);
        }
    }
    if let Err(r) = ban_gate(&s, &ip, &b.name) {
        return r;
    }
    // The name must be registered and the PIN must match.
    let (name, pin) = (b.name.clone(), b.pin.clone());
    let login = s.hashing(move |r| r.login(&name, &pin, now / 1000)).await;
    let name = match login {
        Ok(display) => display,
        Err(RegistryError::WrongPin) => {
            let mut l = s.limiter.lock().unwrap();
            l.record(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now);
            l.record(&name_key, limits::PIN_FAIL_PER_NAME, now);
            return registry_error(RegistryError::WrongPin);
        }
        Err(e) => return registry_error(e),
    };
    if let Err(r) = privacy_gate(&s, &name) {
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

#[derive(Deserialize)]
struct RegisterBody {
    name: String,
    /// The PIN to register with (a launcher restoring its expired profile);
    /// without it the server picks one.
    #[serde(default)]
    pin: Option<String>,
}

/// Register a free name. The PIN is in this answer only.
async fn register(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<RegisterBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    // Only successful registrations count: 3 new names per IP per hour.
    let wait = s.limiter.lock().unwrap().wait_ms(&format!("register:{ip}"), limits::REGISTER_PER_IP, now);
    if wait > 0 {
        return too_many(wait);
    }
    if let Err(r) = ban_gate(&s, &ip, &b.name) {
        return r;
    }
    let (name, pin) = (b.name.clone(), b.pin.clone());
    let result = s.hashing(move |r| r.register_with(&name, pin.as_deref(), now / 1000, false)).await;
    match result {
        Ok(pin) => {
            s.presence.lock().unwrap().end_name(&b.name);
            s.friends_changed();
            s.limiter.lock().unwrap().record(&format!("register:{ip}"), limits::REGISTER_PER_IP, now);
            (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(json!({"name": b.name, "pin": pin})))
                .into_response()
        }
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
struct PinBody {
    pin: String,
}

/// The owner deletes their profile (PIN required, wrong PINs rate-limited
/// like joins). Its live session, if any, ends.
async fn delete_profile(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    h: HeaderMap,
    Json(b): Json<PinBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    let name_key = format!("name:{}", crate::names::key(&name));
    {
        let mut l = s.limiter.lock().unwrap();
        let w = l
            .wait_ms(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now)
            .max(l.wait_ms(&name_key, limits::PIN_FAIL_PER_NAME, now));
        if w > 0 {
            return too_many(w);
        }
    }
    let (n, pin) = (name.clone(), b.pin.clone());
    let result = s.hashing(move |r| r.delete(&n, &pin, now / 1000)).await;
    match result {
        Ok(()) => {
            s.roster.lock().unwrap().drop_name(&name, now);
            s.presence.lock().unwrap().end_name(&name);
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(RegistryError::WrongPin) => {
            let mut l = s.limiter.lock().unwrap();
            l.record(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now);
            l.record(&name_key, limits::PIN_FAIL_PER_NAME, now);
            registry_error(RegistryError::WrongPin)
        }
        Err(e) => registry_error(e),
    }
}

/// Is a name registered? (Names are public; PINs never leave a register answer.)
async fn profile(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    h: HeaderMap,
) -> Response {
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, s.now()) {
        return too_many(w);
    }
    let now = s.now() / 1000;
    let r = &s.registry;
    no_store(json!({"name": name, "registered": r.exists(&name, now), "reserved": r.is_reserved(&name)}))
}

/// Admin calls: only from this machine (loopback, not through the tunnel)
/// and with the admin token.
fn admin_ok(s: &AppState, peer: SocketAddr, h: &HeaderMap) -> bool {
    let local = peer.ip().is_loopback() && !h.contains_key("cf-connecting-ip");
    let token = s.admin_token.as_ref().as_ref();
    local && token.is_some_and(|t| bearer(h) == Some(t.as_str()))
}

async fn admin_list(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    let list: Vec<_> = s
        .registry
        .list()
        .into_iter()
        .map(|(name, created, last_seen, reserved)| json!({"name": name, "created": created, "lastSeen": last_seen, "reserved": reserved}))
        .collect();
    no_store(json!({"profiles": list}))
}

#[derive(Deserialize)]
struct AdminBody {
    action: String, // register | reset-pin | release
    name: String,
}

async fn admin_action(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<AdminBody>,
) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    let now = s.now() / 1000;
    let name = b.name.clone();
    let result = match b.action.as_str() {
        "register" => s.hashing(move |r| r.register(&name, now, true).map(Some)).await,
        "reset-pin" => s.hashing(move |r| r.reset_pin(&name).map(Some)).await,
        "release" => s.registry.release(&b.name).map(|_| None),
        _ => return error(StatusCode::BAD_REQUEST, "BAD_ACTION", "action: register | reset-pin | release"),
    };
    match result {
        Ok(pin) => {
            s.presence.lock().unwrap().end_name(&b.name);
            s.friends_changed();
            no_store(json!({"name": b.name, "pin": pin}))
        }
        Err(e) => registry_error(e),
    }
}

async fn poll(State(s): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> Response {
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("poll:{id}"), limits::POLL_PER_SESSION, now) {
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
    s.limiter.lock().unwrap().take(&token_key, limits::ROSTER_PER_TOKEN, s.now()).map_err(too_many)
}

// ---- bans ------------------------------------------------------------------

/// Bans one lobby call may report.
pub const MAX_BAN_BATCH: usize = 32;

/// Ban a profile name for good, and for 14 days the address the lobby saw its game at and the
/// address its seat was taken from. Its seat and launcher presences end now: the lobby's roster
/// sees the seat dead, friends see it offline. Reporting the same ban again changes nothing but
/// the addresses' 14 days.
fn apply_ban(s: &AppState, name: &str, ip: Option<&str>, reason: &str, detail: &str) -> Result<(), RegistryError> {
    let now = s.now();
    let fresh = s.registry.ban_name(name, reason, detail, now / 1000)?;
    let seat_ip = s.roster.lock().unwrap().ip_of(name);
    for ip in ip.into_iter().chain(seat_ip.as_deref()) {
        s.registry.ban_ip(ip, name, reason, detail, now / 1000)?;
    }
    s.roster.lock().unwrap().drop_name(name, now);
    s.presence.lock().unwrap().end_name(name);
    s.friends_changed();
    if fresh {
        eprintln!("seat: banned {name} ({reason}; {detail})");
    }
    Ok(())
}

/// The bans in force, as a lobby enforces them, with a revision that moves with every change.
fn ban_view(s: &AppState) -> Result<(String, Vec<String>, Vec<serde_json::Value>), RegistryError> {
    let list = s.registry.bans(s.now() / 1000)?;
    let rev = format!("{}.{}", list.len(), list.iter().map(|b| b.id).max().unwrap_or(0));
    let names = list.iter().filter(|b| b.kind == "name").map(|b| b.value.clone()).collect();
    let ips = list.iter().filter(|b| b.kind == "ip").map(|b| json!({"ip": b.value, "expires": b.expires})).collect();
    Ok((rev, names, ips))
}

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
        if let Err(e) = apply_ban(&s, &ban.name, ban.ip.as_deref(), reason, &ban.detail) {
            return registry_error(e);
        }
    }
    match ban_view(&s) {
        Ok((rev, _, _)) if b.rev.as_deref() == Some(rev.as_str()) => no_store(json!({"rev": rev})),
        Ok((rev, names, ips)) => no_store(json!({"rev": rev, "names": names, "ips": ips})),
        Err(e) => registry_error(e),
    }
}

async fn admin_bans(State(s): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    match s.registry.bans(s.now() / 1000) {
        Ok(list) => no_store(json!({"bans": list})),
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
struct AdminBanBody {
    action: String, // ban | unban
    /// A profile name or an address.
    target: String,
    #[serde(default)]
    reason: String,
}

async fn admin_ban_action(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<AdminBanBody>,
) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    let target = b.target.trim();
    let is_ip = target.parse::<std::net::IpAddr>().is_ok();
    let reason = if b.reason.trim().is_empty() { "admin" } else { b.reason.trim() };
    let r = match b.action.as_str() {
        "unban" => s.registry.unban(target).map(|_| ()),
        "ban" if is_ip => match s.registry.ban_ip(target, "", reason, "", s.now() / 1000) {
            Ok(true) => Ok(()),
            Ok(false) => Err(RegistryError::Invalid("that address is never banned (loopback)".into())),
            Err(e) => Err(e),
        },
        "ban" if crate::names::is_valid(target) => apply_ban(&s, target, None, reason, ""),
        "ban" => Err(RegistryError::Invalid("a gamertag or an IP address".into())),
        _ => return error(StatusCode::BAD_REQUEST, "BAD_ACTION", "action: ban | unban"),
    };
    match r {
        Ok(()) => {
            s.friends_changed();
            no_store(json!({"target": target, "done": b.action}))
        }
        Err(RegistryError::NotFound) => error(StatusCode::NOT_FOUND, "BAN_NOT_FOUND", "no such ban"),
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
    let pairs = match s.registry.friends_among(&keys) {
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

// ---- launcher presence and friends ------------------------------------------

#[derive(Deserialize)]
struct PresenceBody {
    name: String,
    pin: String,
}

/// The launcher signs in with name + PIN (never takes a seat). Same PIN
/// limits as joins; the token then authenticates the friends API.
async fn presence_sign_in(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<PresenceBody>,
) -> Response {
    let now = s.now();
    let ip = client_ip(peer, &h);
    let name_key = format!("name:{}", crate::names::key(&b.name));
    {
        let mut l = s.limiter.lock().unwrap();
        if let Err(w) = l.take(&format!("presence:{ip}"), limits::PRESENCE_PER_IP, now) {
            return too_many(w);
        }
        let w = l
            .wait_ms(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now)
            .max(l.wait_ms(&name_key, limits::PIN_FAIL_PER_NAME, now));
        if w > 0 {
            return too_many(w);
        }
    }
    if let Err(r) = ban_gate(&s, &ip, &b.name) {
        return r;
    }
    let (name, pin) = (b.name.clone(), b.pin.clone());
    let login = s.hashing(move |r| r.login(&name, &pin, now / 1000).map(|n| (r.pin_hash(&n), n))).await;
    match login {
        Ok((Some(hash), display)) => {
            let token = s.presence.lock().unwrap().sign_in(&display, &hash, now);
            no_store(json!({
                "token": token,
                "name": display,
                "ttlMs": crate::presence::TTL_MS,
                "privacyAccepted": privacy_accepted(&s, &display),
                "privacyVersion": s.privacy.version,
                "privacyEnforced": s.privacy.enforce,
            }))
        }
        Ok((None, _)) => registry_error(RegistryError::NotFound),
        Err(RegistryError::WrongPin) => {
            let mut l = s.limiter.lock().unwrap();
            l.record(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now);
            l.record(&name_key, limits::PIN_FAIL_PER_NAME, now);
            registry_error(RegistryError::WrongPin)
        }
        Err(e) => registry_error(e),
    }
}

/// The launcher quits: offline at once.
async fn presence_end(State(s): State<AppState>, h: HeaderMap) -> StatusCode {
    if let Some(t) = bearer(&h) {
        s.presence.lock().unwrap().end(t);
    }
    StatusCode::NO_CONTENT
}

/// The presence behind the bearer token, still bound to the profile's
/// current PIN; else 401 (sign in again).
fn me(s: &AppState, h: &HeaderMap) -> Result<(String, Who), Response> {
    let unauthorized = || error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again");
    let token = bearer(h).ok_or_else(unauthorized)?.to_string();
    let who = s.presence.lock().unwrap().touch(&token, s.now()).ok_or_else(unauthorized)?;
    if s.registry.banned_name(&who.name) {
        s.presence.lock().unwrap().end_name(&who.name);
        return Err(registry_error(RegistryError::Banned));
    }
    if s.registry.pin_hash(&who.name).as_deref() != Some(who.pin_hash.as_str()) {
        s.presence.lock().unwrap().end(&token);
        return Err(unauthorized());
    }
    Ok((token, who))
}

/// [`me`], and consent to the current privacy policy when it is enforced (friends, reports).
fn member(s: &AppState, h: &HeaderMap) -> Result<(String, Who), Response> {
    let (token, who) = me(s, h)?;
    privacy_gate(s, &who.name)?;
    Ok((token, who))
}

#[derive(Deserialize)]
struct Since {
    since: Option<u64>,
}

/// How long a friends long-poll waits for a change.
const LONG_POLL_MS: u64 = 25_000;

/// Friends with their state, and requests both ways. With `?since=<cursor>`
/// from the last answer, waits (up to 25 s) until something changes.
async fn friends_list(State(s): State<AppState>, Query(q): Query<Since>, h: HeaderMap) -> Response {
    let (token, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("fget:{token}"), limits::FRIENDS_GET_PER_TOKEN, s.now()) {
        return too_many(w);
    }
    if let Some(since) = q.since {
        let until = s.now() + LONG_POLL_MS;
        while s.epoch() == since && s.now() < until {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        // Keep the presence fresh across the wait.
        s.presence.lock().unwrap().touch(&token, s.now());
    }
    let cursor = s.epoch();
    let lists = match s.registry.friend_lists(&who.name) {
        Ok(l) => l,
        Err(e) => return registry_error(e),
    };
    let now = s.now();
    let (r, p) = (s.roster.lock().unwrap(), s.presence.lock().unwrap());
    let mut friends: Vec<(u8, String, &str)> = lists
        .friends
        .into_iter()
        .map(|name| {
            let state = match r.state_of(&name) {
                Some("seated") => "playing",
                Some(_) => "online",
                None if p.online(&crate::names::key(&name), now) => "online",
                None => "offline",
            };
            let rank = match state { "playing" => 0, "online" => 1, _ => 2 };
            (rank, name, state)
        })
        .collect();
    friends.sort_by_key(|(rank, name, _)| (*rank, crate::names::key(name)));
    let list = |v: Vec<(String, u64)>| v.into_iter().map(|(name, since)| json!({"name": name, "since": since})).collect::<Vec<_>>();
    no_store(json!({
        "cursor": cursor,
        "friends": friends.into_iter().map(|(_, name, state)| json!({"name": name, "state": state})).collect::<Vec<_>>(),
        "incoming": list(lists.incoming),
        "outgoing": list(lists.outgoing),
    }))
}

#[derive(Deserialize)]
struct FriendBody {
    name: String,
}

/// Ask someone to be friends (or accept, if they asked first).
/// A game invitation (the game's invitation data, hex) to some friends, or to every
/// friend when `to` is empty. Only friends receive it; it waits for them up to `INVITE_TTL_MS`.
#[derive(Deserialize)]
struct InviteBody {
    #[serde(default)]
    to: Vec<String>,
    data: String,
}
const INVITE_TTL_MS: u64 = 5 * 60 * 1000;
const INVITE_MAX_HEX: usize = 1024;

async fn invite_send(State(s): State<AppState>, h: HeaderMap, Json(b): Json<InviteBody>) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("fadd:{}", who.key), limits::FRIEND_ADD_PER_NAME, now) {
        return too_many(w);
    }
    if b.data.is_empty() || b.data.len() > INVITE_MAX_HEX || !b.data.bytes().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "data: hex, at most 512 bytes").into_response();
    }
    let friends = match s.registry.friend_lists(&who.name) {
        Ok(l) => l.friends,
        Err(e) => return registry_error(e),
    };
    let wanted: Vec<String> = if b.to.is_empty() {
        friends
    } else {
        friends.into_iter().filter(|f| b.to.iter().any(|t| crate::names::key(t) == crate::names::key(f))).collect()
    };
    let mut inv = s.invites.lock().unwrap();
    for f in &wanted {
        let q = inv.entry(crate::names::key(f)).or_default();
        q.retain(|(from, _, at)| *from != who.name && now.saturating_sub(*at) < INVITE_TTL_MS);
        q.push((who.name.clone(), b.data.to_ascii_lowercase(), now));
        q.truncate(16);
    }
    s.friends_changed();   // wakes the recipients' friends long-poll
    no_store(json!({"sent": wanted}))
}

/// The invitations waiting for the caller (each given once).
async fn invites_take(State(s): State<AppState>, h: HeaderMap) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    let list = s.invites.lock().unwrap().remove(&who.key).unwrap_or_default();
    let list: Vec<_> = list
        .into_iter()
        .filter(|(_, _, at)| now.saturating_sub(*at) < INVITE_TTL_MS)
        .map(|(from, data, at)| json!({"from": from, "data": data, "at": at}))
        .collect();
    no_store(json!({"invites": list}))
}

async fn friend_request(State(s): State<AppState>, h: HeaderMap, Json(b): Json<FriendBody>) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("fadd:{}", who.key), limits::FRIEND_ADD_PER_NAME, now) {
        return too_many(w);
    }
    match s.registry.request_friend(&who.name, b.name.trim(), now / 1000) {
        Ok((outcome, name)) => {
            s.friends_changed();
            let state = match outcome {
                crate::registry::Requested::Pending => "pending",
                crate::registry::Requested::Accepted => "accepted",
            };
            no_store(json!({"name": name, "state": state}))
        }
        Err(RegistryError::NotFound) => error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"),
        Err(e) => registry_error(e),
    }
}

fn friend_act(s: &AppState, who: &Who) -> Result<(), Response> {
    s.limiter.lock().unwrap().take(&format!("fact:{}", who.key), limits::FRIEND_ACT_PER_NAME, s.now()).map_err(too_many)
}

async fn friend_accept(State(s): State<AppState>, Path(name): Path<String>, h: HeaderMap) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(r) = friend_act(&s, &who) {
        return r;
    }
    match s.registry.accept_friend(&who.name, &name, s.now() / 1000) {
        Ok(()) => {
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => registry_error(e),
    }
}

// ---- voice-chat abuse reports ------------------------------------------------

/// The caller's open report (`{"report": null}` when none).
async fn report_get(State(s): State<AppState>, h: HeaderMap) -> Response {
    let (token, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("rget:{token}"), limits::REPORT_GET_PER_TOKEN, s.now()) {
        return too_many(w);
    }
    match s.registry.open_report(&who.name) {
        Ok(r) => no_store(json!({"report": r})),
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
struct ReportBody {
    name: String,
    reason: String,
    #[serde(default)]
    details: String,
    #[serde(default)]
    kind: Option<String>,
}

/// File a report about a player's voice chat. One open report per profile;
/// 5 tries per profile and 10 per address a day.
async fn report_file(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<ReportBody>,
) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    {
        let ip = client_ip(peer, &h);
        let mut l = s.limiter.lock().unwrap();
        let w = l
            .wait_ms(&format!("report:{}", who.key), limits::REPORT_PER_NAME, now)
            .max(l.wait_ms(&format!("reportip:{ip}"), limits::REPORT_PER_IP, now));
        if w > 0 {
            return too_many(w);
        }
        l.record(&format!("report:{}", who.key), limits::REPORT_PER_NAME, now);
        l.record(&format!("reportip:{ip}"), limits::REPORT_PER_IP, now);
    }
    let kind = b.kind.as_deref().map(str::trim).unwrap_or("voice");
    match s.registry.file_report_kind(&who.name, b.name.trim(), kind, b.reason.trim(), &b.details, now / 1000) {
        Ok(r) => (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(json!({"report": r}))).into_response(),
        Err(RegistryError::NotFound) => error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again"),
        Err(e) => registry_error(e),
    }
}

/// Take back the caller's open report (allowed without privacy consent: it only removes data).
async fn report_withdraw(State(s): State<AppState>, h: HeaderMap) -> Response {
    let (_, who) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("rdel:{}", who.key), limits::REPORT_WITHDRAW_PER_NAME, s.now()) {
        return too_many(w);
    }
    match s.registry.withdraw_report(&who.name) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
struct ReportsQuery {
    status: Option<String>,
}

async fn admin_reports(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<ReportsQuery>,
    h: HeaderMap,
) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    match s.registry.reports(q.status.as_deref().unwrap_or("open")) {
        Ok(list) => no_store(json!({"reports": list})),
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
struct AdminReportBody {
    action: String, // close | delete
    id: i64,
    #[serde(default)]
    outcome: String,
}

async fn admin_report_action(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<AdminReportBody>,
) -> Response {
    if !admin_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "admin only");
    }
    let r = match b.action.as_str() {
        "close" => s.registry.close_report(b.id, &b.outcome, s.now() / 1000),
        "delete" => s.registry.delete_report(b.id),
        _ => return error(StatusCode::BAD_REQUEST, "BAD_ACTION", "action: close | delete"),
    };
    match r {
        Ok(()) => no_store(json!({"id": b.id, "done": b.action})),
        Err(e) => registry_error(e),
    }
}

/// Reject a request, cancel yours, or remove a friend (allowed without privacy consent: it only
/// removes data).
async fn friend_remove(State(s): State<AppState>, Path(name): Path<String>, h: HeaderMap) -> Response {
    let (_, who) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(r) = friend_act(&s, &who) {
        return r;
    }
    match s.registry.remove_friend(&who.name, &name) {
        Ok(()) => {
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => registry_error(e),
    }
}
