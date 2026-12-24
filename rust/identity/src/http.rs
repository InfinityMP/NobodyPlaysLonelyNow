// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The accounts' HTTP API: the privacy policy and consent, profiles (gamertags and PINs), the launcher's sign-in
//! (presence), friends, game invitations, reports, bans and their admin calls. JSON in and out; a signed-in launcher
//! authenticates with `Authorization: Bearer <token>`, an admin call with the admin token, from this machine only.
//!
//! [`router`] serves it under a prefix: a seat server with its own accounts serves it as `/seat/v1/...`, beside its
//! seats. What the accounts need to know of the seats (is a friend playing, a ban ends a seat) comes through
//! [`Seats`].

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::discord::DiscordLinks;
use crate::limits::{self, Limiter};
use crate::presence::{valid_game, Activity, Presence, Who};
use crate::privacy::Policy;
use crate::registry::{Registry, RegistryError};

/// A game invitation waiting for its recipient.
struct Invite {
    from: String,
    /// The game it is for. `None`: from a client that doesn't say (only such a client takes it).
    game: Option<String>,
    /// The game's own invitation data, hex.
    data: String,
    at: u64,
}

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64)
}

/// What the accounts know of the seats of the server they serve. Every method answers as a server without seats
/// would ([`NoSeats`]).
pub trait Seats: Send + Sync + 'static {
    /// The state of the session `name` holds: `"seated"`, another state while queued, `None` when it holds none.
    fn state_of(&self, name: &str) -> Option<&'static str> {
        let _ = name;
        None
    }
    /// A number that moves whenever a state [`Self::state_of`] answers changes (the friends long-poll watches it).
    fn changes(&self) -> u64 {
        0
    }
    /// The address `name`'s seat was taken from.
    fn ip_of(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
    /// End `name`'s session now (its profile was deleted or banned).
    fn drop_name(&self, name: &str, now: u64) {
        let _ = (name, now);
    }
}

/// A server without seats.
pub struct NoSeats;

impl Seats for NoSeats {}

/// Concurrent PIN hashes (each ~8 MiB and a few ms of one core).
const HASH_SLOTS: usize = 4;

/// The accounts' state, shared by every request.
#[derive(Clone)]
pub struct Accounts {
    registry: Arc<Registry>,
    presence: Arc<Mutex<Presence>>,
    /// Bumped on every friendship change (the friends long-poll watches it).
    friend_changes: Arc<std::sync::atomic::AtomicU64>,
    /// Game invitations waiting, by the recipient's name key, kept a few minutes.
    invites: Arc<Mutex<std::collections::HashMap<String, Vec<Invite>>>>,
    /// Argon2 hashes in flight (8 MiB each): a burst of registrations queues
    /// here instead of exhausting memory or the async workers.
    hashing: Arc<tokio::sync::Semaphore>,
    limiter: Arc<Mutex<Limiter>>,
    /// Wrong PINs per Discord account (backoff, then a ban) and per address (many gamertags: a ban).
    guesses: Arc<Mutex<crate::guessing::Guesses>>,
    admin_token: Arc<Option<String>>,
    /// Reads `/admin/stats` and nothing else.
    stats_token: Arc<Option<String>>,
    privacy: Arc<Policy>,
    /// The names of the games, by id.
    games: Arc<std::collections::BTreeMap<String, String>>,
    /// Other ids of the games: to the id that is kept.
    game_aliases: Arc<std::collections::BTreeMap<String, String>>,
    seats: Arc<dyn Seats>,
    /// `[discord]`: gamertags play once the Discord bot has tied them to a Discord account in the server.
    discord: Option<Arc<DiscordLinks>>,
    /// `[discord] oauth_*`: players sign in with Discord (`crate::oauth`).
    oauth: Option<Arc<crate::oauth::OAuth>>,
    /// `[apps]`: games are registered, and passes that name one are for those alone (`crate::apps`).
    apps: Option<Arc<crate::apps::Apps>>,
    pictures: Arc<crate::pictures::Pictures>,
    clock: Clock,
}

impl Accounts {
    pub fn new(registry: Registry, admin_token: Option<String>, clock: Clock, seats: Arc<dyn Seats>) -> Self {
        Self {
            registry: Arc::new(registry),
            presence: Arc::new(Mutex::new(Presence::default())),
            friend_changes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            invites: Arc::new(Mutex::new(std::collections::HashMap::new())),
            hashing: Arc::new(tokio::sync::Semaphore::new(HASH_SLOTS)),
            limiter: Arc::new(Mutex::new(Limiter::default())),
            guesses: Arc::default(),
            admin_token: Arc::new(admin_token),
            stats_token: Arc::default(),
            privacy: Arc::new(Policy::default()),
            games: Arc::default(),
            game_aliases: Arc::default(),
            seats,
            discord: None,
            oauth: None,
            apps: None,
            pictures: Arc::default(),
            clock,
        }
    }

    /// Let only registered games play (needs [`Self::with_discord`] and [`Self::with_oauth`]).
    pub fn with_apps(mut self, apps: Option<Arc<crate::apps::Apps>>) -> Self {
        if let Some(key) = apps.as_ref().and_then(|a| a.seal_key.clone()) {
            let _ = self.registry.seal_key.set(key);
        }
        self.apps = apps;
        self
    }

    pub fn apps(&self) -> Option<&Arc<crate::apps::Apps>> {
        self.apps.as_ref()
    }

    pub(crate) fn pictures(&self) -> &Arc<crate::pictures::Pictures> {
        &self.pictures
    }

    /// Let players sign in with Discord (needs [`Self::with_discord`] for its rules).
    pub fn with_oauth(mut self, oauth: Option<Arc<crate::oauth::OAuth>>) -> Self {
        self.oauth = oauth;
        self
    }

    pub fn oauth(&self) -> Option<&Arc<crate::oauth::OAuth>> {
        self.oauth.as_ref()
    }

    /// Take Discord links from the bot, and let only tied gamertags play while `required` (default: no Discord).
    pub fn with_discord(mut self, discord: Option<Arc<DiscordLinks>>) -> Self {
        self.discord = discord;
        self
    }

    pub fn discord(&self) -> Option<&Arc<DiscordLinks>> {
        self.discord.as_ref()
    }

    /// With `[discord]`: `403 BANNED` for a gamertag whose Discord account is banned, and while `required`, `403
    /// DISCORD_REQUIRED` for one not tied to a Discord account (the bot unties those that leave the server). The message
    /// says where to go, within the mods' 200 characters.
    #[allow(clippy::result_large_err)]
    pub fn discord_gate(&self, name: &str) -> Result<(), Response> {
        match self.discord_refusal(name) {
            None => Ok(()),
            Some("BANNED") => Err(registry_error(RegistryError::Banned)),
            Some(code) => {
                let message = self.discord.as_ref().map(|d| d.required_message()).unwrap_or_default();
                let mut r = error(StatusCode::FORBIDDEN, code, message);
                r.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                Err(r)
            }
        }
    }

    /// The code [`Self::discord_gate`] refuses `name` with (`BANNED`, `DISCORD_REQUIRED`), if it does: what a game
    /// server's seat check hears too (`crate::provider`).
    pub fn discord_refusal(&self, name: &str) -> Option<&'static str> {
        let d = self.discord.as_ref()?;
        let id = self.registry.discord_of(name);
        if id.as_deref().is_some_and(|id| self.registry.banned_discord(id)) {
            return Some("BANNED");
        }
        (d.required && id.is_none()).then_some("DISCORD_REQUIRED")
    }

    /// With `[discord] changes_on_site_only`: `403 SITE_ONLY` for whatever takes an account away from its player
    /// (deleting it, renaming it, signing out another device), whoever asks. The site's and the bot's calls are how it is
    /// done. Asked before a PIN is looked at, so the refusal says nothing about it.
    #[allow(clippy::result_large_err)]
    pub(crate) fn changes_gate(&self) -> Result<(), Response> {
        match self.discord.as_ref().and_then(|d| d.changes_refusal()) {
            Some(message) => Err(error(StatusCode::FORBIDDEN, "SITE_ONLY", message)),
            None => Ok(()),
        }
    }

    /// Serve this privacy policy (default: the built-in one, not enforced).
    pub fn with_privacy(mut self, policy: Policy) -> Self {
        self.privacy = Arc::new(policy);
        self
    }

    /// Take these other ids (other id to id) for the same game (default: none).
    pub fn with_game_aliases(mut self, aliases: std::collections::BTreeMap<String, String>) -> Self {
        self.game_aliases = Arc::new(aliases);
        self
    }

    /// The other ids of its games, each with the id it keeps that game under (`[game_aliases]`).
    pub fn game_aliases(&self) -> &std::collections::BTreeMap<String, String> {
        &self.game_aliases
    }

    /// The one game a sign-in bound to `cred` plays, by the id it is kept under; `None`: every game.
    pub(crate) fn only_game(&self, cred: &str) -> Option<String> {
        Registry::game_of_cred(cred).map(|g| self.game_id(g.to_string()))
    }

    /// The id a game is kept under: the one sent, unless that is another id of a game.
    pub(crate) fn game_id(&self, sent: String) -> String {
        self.game_aliases.get(&sent).cloned().unwrap_or(sent)
    }

    /// Name these games (id to name) in friends lists (default: none, a game is told by its id alone).
    pub fn with_games(mut self, games: std::collections::BTreeMap<String, String>) -> Self {
        self.games = Arc::new(games);
        self
    }

    /// Let this token read `/admin/stats` (default: only the admin token does). An empty one lets nobody in.
    pub fn with_stats_token(mut self, token: Option<String>) -> Self {
        self.stats_token = Arc::new(token.filter(|t| !t.is_empty()));
        self
    }

    pub fn privacy(&self) -> &Policy {
        &self.privacy
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub fn presence(&self) -> &Arc<Mutex<Presence>> {
        &self.presence
    }

    pub fn limiter(&self) -> &Arc<Mutex<Limiter>> {
        &self.limiter
    }

    pub(crate) fn seats(&self) -> &Arc<dyn Seats> {
        &self.seats
    }

    /// The games the operator named, by id.
    pub(crate) fn games(&self) -> &std::collections::BTreeMap<String, String> {
        &self.games
    }

    /// The name of a game: the operator's (`[games]`), else its app's, once that is approved.
    pub(crate) fn game_name(&self, id: &str) -> Option<String> {
        self.games.get(id).cloned().or_else(|| self.apps.as_ref()?.name_of(&self.registry, id))
    }

    /// Run a registry call that hashes or verifies a PIN on a blocking
    /// thread, at most HASH_SLOTS at once.
    pub async fn hashing<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Registry) -> Result<T, RegistryError> + Send + 'static,
    ) -> Result<T, RegistryError> {
        let _permit = self.hashing.acquire().await.map_err(|e| RegistryError::Io(e.to_string()))?;
        let r = self.registry.clone();
        tokio::task::spawn_blocking(move || f(&r)).await.map_err(|e| RegistryError::Io(e.to_string()))?
    }

    /// Anything a friends list shows changed since this number moved.
    pub fn epoch(&self) -> u64 {
        let p = self.presence.lock().unwrap().changes();
        self.seats.changes() + p + self.friend_changes.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn friends_changed(&self) {
        self.friend_changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Whether `name` accepted the policy. Enforced: the current text. Not enforced: any text, ever (the operator
    /// changes the policy often and enforces it now and then to have everyone accept the latest at once), so a new text
    /// asks only those who never accepted one. A withdrawal clears it either way.
    pub fn privacy_accepted(&self, name: &str) -> bool {
        self.registry.privacy(name).is_some_and(|(v, _)| !self.privacy.enforce || v == self.privacy.version)
    }

    /// 403 PRIVACY_REQUIRED while consent is enforced and `name` hasn't accepted the current policy.
    #[allow(clippy::result_large_err)]
    pub fn privacy_gate(&self, name: &str) -> Result<(), Response> {
        if !self.privacy.enforce || self.privacy_accepted(name) {
            return Ok(());
        }
        let body = json!({"error": {
            "code": "PRIVACY_REQUIRED",
            "message": "accept this server's privacy policy first",
            "privacyVersion": self.privacy.version,
        }});
        Err((StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
    }

    /// `403 BANNED` for a banned profile name, or a caller whose address is banned (for 14 days
    /// from the ban). The message is all a client is told.
    #[allow(clippy::result_large_err)]
    pub fn ban_gate(&self, ip: &str, name: &str) -> Result<(), Response> {
        if self.registry.banned_ip(ip, self.now() / 1000) || self.registry.banned_name(name) {
            return Err(registry_error(RegistryError::Banned));
        }
        Ok(())
    }

    /// 429 while the caller (`ip`) or the name has too many wrong PINs behind it.
    #[allow(clippy::result_large_err)]
    pub fn pin_wait(&self, ip: &str, name: &str, now: u64) -> Result<(), Response> {
        let mut l = self.limiter.lock().unwrap();
        let w = l
            .wait_ms(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now)
            .max(l.wait_ms(&pin_fail_key(name), limits::PIN_FAIL_PER_NAME, now));
        if w > 0 {
            return Err(too_many(w));
        }
        Ok(())
    }

    /// A new PIN for `name`: its wrong tries (per name) no longer count.
    pub fn pin_failures_forget(&self, name: &str) {
        self.limiter.lock().unwrap().forget(&pin_fail_key(name));
    }

    /// Count a wrong PIN against the caller and the name. An address (not a Discord account: `discord:<id>`) that has
    /// now had wrong PINs for [`crate::guessing::IP_NAMES`] gamertags within a day is banned for the address-ban days.
    pub fn pin_failed(&self, ip: &str, name: &str, now: u64) {
        {
            let mut l = self.limiter.lock().unwrap();
            l.record(&format!("pinfail:{ip}"), limits::PIN_FAIL_PER_IP, now);
            l.record(&pin_fail_key(name), limits::PIN_FAIL_PER_NAME, now);
        }
        if ip.starts_with("discord:") || crate::registry::ip_key(ip).is_none() {
            return;
        }
        let guessing = self.guesses.lock().unwrap().ip_failed(ip, &crate::names::key(name), now);
        if guessing {
            let detail = format!("wrong PINs for {} gamertags within 24 h", crate::guessing::IP_NAMES);
            match self.registry.ban_ip(ip, "", "pin-guessing", &detail, now / 1000) {
                Ok(_) => {
                    self.guesses.lock().unwrap().forget_ip(ip);
                    eprintln!("identity: banned address {ip} ({detail})");
                }
                Err(e) => eprintln!("identity: could not ban address {ip}: {e}"),
            }
        }
    }

    pub fn guesses(&self) -> &Mutex<crate::guessing::Guesses> {
        &self.guesses
    }

    /// Ban a profile name for good, and for 14 days the address the lobby saw its game at and the
    /// address its seat was taken from. Its seat and launcher presences end now: the lobby's roster
    /// sees the seat dead, friends see it offline. Reporting the same ban again changes nothing but
    /// the addresses' 14 days.
    pub fn apply_ban(&self, name: &str, ip: Option<&str>, reason: &str, detail: &str) -> Result<(), RegistryError> {
        let now = self.now();
        let fresh = self.registry.ban_name(name, reason, detail, now / 1000)?;
        let seat_ip = self.seats.ip_of(name);
        for ip in ip.into_iter().chain(seat_ip.as_deref()) {
            self.registry.ban_ip(ip, name, reason, detail, now / 1000)?;
        }
        self.seats.drop_name(name, now);
        self.presence.lock().unwrap().end_name(name);
        self.friends_changed();
        if fresh {
            eprintln!("seat: banned {name} ({reason}; {detail})");
        }
        Ok(())
    }

    /// An address ban without a profile (a client that never signed in as anyone claimed to be someone).
    pub fn apply_ip_ban(&self, ip: &str, reason: &str, detail: &str) -> Result<(), RegistryError> {
        if self.registry.ban_ip(ip, "", reason, detail, self.now() / 1000)? {
            eprintln!("seat: banned address ({reason}; {detail})");
        }
        Ok(())
    }

    /// The bans in force, as a lobby enforces them, with a revision that moves with every change.
    pub fn ban_view(&self) -> Result<(String, Vec<String>, Vec<serde_json::Value>), RegistryError> {
        let list = self.registry.bans(self.now() / 1000)?;
        let rev = format!("{}.{}", list.len(), list.iter().map(|b| b.id).max().unwrap_or(0));
        let names = list.iter().filter(|b| b.kind == "name").map(|b| b.value.clone()).collect();
        let ips = list.iter().filter(|b| b.kind == "ip").map(|b| json!({"ip": b.value, "expires": b.expires})).collect();
        Ok((rev, names, ips))
    }
}

fn pin_fail_key(name: &str) -> String {
    format!("name:{}", crate::names::key(name))
}

/// The paths of [`public_router`] under its prefix (`/privacy` itself is served at the root). A game server that
/// trusts an Identity Provider forwards these to it.
pub const PUBLIC_PATHS: &[&str] = &[
    "/privacy",
    "/profiles",
    "/profiles/:name",
    "/presence",
    "/presence/activity",
    "/friends",
    "/invites",
    "/invites/waiting",
    "/friends/:name/accept",
    "/friends/:name",
    "/reports",
    "/devices",
    "/devices/:id",
    "/players/me",
    "/players/me/friends-visibility",
    "/players/me/name",
    "/players/:name",
];

/// The accounts' routes, under `prefix` (e.g. `/seat/v1`), and the policy's text at `/privacy`.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    public_router(accounts.clone(), prefix).merge(admin_router(accounts, prefix))
}

/// What players call: sign-up, sign-in, consent, friends, invitations, reports ([`PUBLIC_PATHS`]).
pub fn public_router(accounts: Accounts, prefix: &str) -> Router {
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route("/privacy", get(privacy_text))
        .route(&p("/privacy"), put(privacy_answer))
        .route(&p("/profiles"), post(register))
        .route(&p("/profiles/:name"), get(profile).delete(delete_profile))
        .route(&p("/presence"), post(presence_sign_in).delete(presence_end))
        .route(&p("/presence/activity"), put(activity_set).delete(activity_clear))
        .route(&p("/friends"), get(friends_list).post(friend_request))
        .route(&p("/invites"), get(invites_take).post(invite_send))
        .route(&p("/invites/waiting"), get(invites_waiting))
        .route(&p("/friends/:name/accept"), post(friend_accept))
        .route(&p("/friends/:name"), delete(friend_remove))
        .route(&p("/reports"), get(report_get).post(report_file).delete(report_withdraw))
        .route(&p("/devices"), get(devices_list))
        .route(&p("/devices/:id"), delete(device_remove))
        .with_state(accounts.clone())
        .merge(crate::players::router(accounts, prefix))
}

/// `server admin`'s calls (loopback and the admin token): profiles, bans, reports.
pub fn admin_router(accounts: Accounts, prefix: &str) -> Router {
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route(&p("/admin/profiles"), get(admin_list).post(admin_action))
        .route(&p("/admin/bans"), get(admin_bans).post(admin_ban_action))
        .route(&p("/admin/stats"), get(admin_stats))
        .route(&p("/admin/reports"), get(admin_reports).post(admin_report_action))
        .with_state(accounts)
}

/// `<PREFIX>_LOG_REQUESTS=1` ([`crate::program`]): one line per request, `<who>: GET /path -> 200 (3 ms)` (the path without its query;
/// `/ping` left out), for a server being set up. Off when unset: a public server's log keeps to its own events, and the
/// gamertags in paths stay out of it.
pub fn log_requests(router: Router, who: &'static str) -> Router {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var(format!("{}_LOG_REQUESTS", crate::program::get().env_prefix)).is_ok_and(|v| v == "1"));
    if on { with_request_log(router, who) } else { router }
}

/// The same, always on (the tests').
pub fn with_request_log(router: Router, who: &'static str) -> Router {
    router.layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| async move {
        let (method, path) = (req.method().clone(), req.uri().path().to_owned());
        let started = std::time::Instant::now();
        let res = next.run(req).await;
        if path != "/ping" {
            println!("{who}: {method} {path} -> {} ({} ms)", res.status().as_u16(), started.elapsed().as_millis());
        }
        res
    }))
}

pub fn error(status: StatusCode, code: &str, message: impl ToString) -> Response {
    (status, Json(json!({"error": {"code": code, "message": message.to_string()}}))).into_response()
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

pub fn no_store(body: impl serde::Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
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

pub fn too_many(wait_ms: u64) -> Response {
    let secs = wait_ms.div_ceil(1000).max(1);
    let mut r = error(
        StatusCode::TOO_MANY_REQUESTS,
        "RATE_LIMITED",
        format!("too many tries; wait {} min", secs.div_ceil(60)),
    );
    r.headers_mut().insert(header::RETRY_AFTER, secs.to_string().parse().unwrap());
    r
}

pub fn registry_error(e: RegistryError) -> Response {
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
        RegistryError::Discord(code, _) => (StatusCode::CONFLICT, *code),
        RegistryError::AccountDeleted => (StatusCode::FORBIDDEN, "ACCOUNT_DELETED"),
        RegistryError::PlayKey => (StatusCode::FORBIDDEN, "KEY_LIMITED"),
        RegistryError::HasApps => (StatusCode::CONFLICT, "HAS_APPS"),
        RegistryError::RenameTooSoon(next) => {
            let body = json!({"error": {"code": "RENAME_TOO_SOON", "message": e.to_string(), "nextRenameAt": next}});
            return (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
        }
        RegistryError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "REGISTRY_ERROR"),
    };
    error(status, code, e)
}

// ---- privacy policy and consent ------------------------------------------------

/// The policy as Markdown. `ETag` is the quoted version (the SHA-256 of the text);
/// `If-None-Match` with it answers 304.
async fn privacy_text(State(s): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyBody {
    accepted: bool,
    #[serde(default)]
    version: Option<String>,
}

/// Accept the policy version the launcher showed, or withdraw consent. Not for an app its player signed in to on the
/// network's site: there they accept it themselves ([`crate::site`]).
async fn privacy_answer(State(s): State<Accounts>, h: HeaderMap, Json(b): Json<PrivacyBody>) -> Response {
    let (token, who) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if s.registry.app_of_cred(&who.name, &who.pin_hash).is_some() {
        return error(StatusCode::FORBIDDEN, "KEY_LIMITED", "an app accepts nothing for its player: they do, on the network's site");
    }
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

// ---- profiles ---------------------------------------------------------------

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
    State(s): State<Accounts>,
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
    if let Err(r) = s.ban_gate(&ip, &b.name) {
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
    State(s): State<Accounts>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    h: HeaderMap,
    Json(b): Json<PinBody>,
) -> Response {
    if let Err(r) = s.changes_gate() {
        return r;
    }
    let now = s.now();
    let ip = client_ip(peer, &h);
    if let Err(r) = s.pin_wait(&ip, &name, now) {
        return r;
    }
    let (n, pin) = (name.clone(), b.pin.clone());
    let result = s.hashing(move |r| r.delete(&n, &pin, now / 1000)).await;
    match result {
        Ok(()) => {
            s.seats.drop_name(&name, now);
            s.presence.lock().unwrap().end_name(&name);
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(RegistryError::WrongPin) => {
            s.pin_failed(&ip, &name, now);
            registry_error(RegistryError::WrongPin)
        }
        Err(e) => registry_error(e),
    }
}

/// Is a name registered? (Names are public; PINs never leave a register answer.)
async fn profile(
    State(s): State<Accounts>,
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

// ---- admin --------------------------------------------------------------------

/// Admin calls: only from this machine (loopback, not through the tunnel)
/// and with the admin token.
fn admin_ok(s: &Accounts, peer: SocketAddr, h: &HeaderMap) -> bool {
    from_here(peer, h) && s.admin_token.as_ref().as_ref().is_some_and(|t| bearer(h) == Some(t.as_str()))
}

fn from_here(peer: SocketAddr, h: &HeaderMap) -> bool {
    peer.ip().is_loopback() && !h.contains_key("cf-connecting-ip")
}

/// A status page's calls: only from this machine, with the stats token ([`Accounts::with_stats_token`]) or the admin's.
pub fn stats_ok(s: &Accounts, peer: SocketAddr, h: &HeaderMap) -> bool {
    let reader = from_here(peer, h) && s.stats_token.as_ref().as_ref().is_some_and(|t| bearer(h) == Some(t.as_str()));
    reader || admin_ok(s, peer, h)
}

/// Initials `/admin/stats` gives for one game, at most; the count is always whole.
pub const MAX_INITIALS: usize = 60;

/// How many are registered, online and playing, for a public status page, with the initials of each gamertag playing
/// (its avatar there): never a name, an account id or a server. A game is told only if the operator named it
/// (`[games]`), since its id is what a player's launcher sent; the rest are `otherGames`.
async fn admin_stats(State(s): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if !stats_ok(&s, peer, &h) {
        return error(StatusCode::FORBIDDEN, "FORBIDDEN", "stats token only");
    }
    let (online, playing) = s.presence.lock().unwrap().totals(s.now());
    let total: usize = playing.values().map(Vec::len).sum();
    let games: std::collections::BTreeMap<&String, serde_json::Value> = s
        .games
        .keys()
        .map(|id| (id, playing.get(id).map_or(&[][..], Vec::as_slice)))
        .map(|(id, initials)| (id, json!({"playing": initials.len(), "initials": &initials[..initials.len().min(MAX_INITIALS)]})))
        .collect();
    let other: usize = playing.iter().filter(|(id, _)| !s.games.contains_key(*id)).map(|(_, initials)| initials.len()).sum();
    no_store(json!({
        "registered": s.registry.count(), "online": online, "playing": total, "games": games, "otherGames": other,
    }))
}

async fn admin_list(State(s): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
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
    State(s): State<Accounts>,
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
        "unlink-discord" => s.registry.unlink_discord(&b.name, s.now() / 1000).map(|_| None),
        _ => return error(StatusCode::BAD_REQUEST, "BAD_ACTION", "action: register | reset-pin | release | unlink-discord"),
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

async fn admin_bans(State(s): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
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
    State(s): State<Accounts>,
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
        "ban" if crate::names::is_valid(target) => s.apply_ban(target, None, reason, ""),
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

#[derive(Deserialize)]
struct ReportsQuery {
    status: Option<String>,
}

async fn admin_reports(
    State(s): State<Accounts>,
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
    State(s): State<Accounts>,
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

// ---- launcher presence and friends ------------------------------------------

#[derive(Deserialize)]
struct PresenceBody {
    name: String,
    pin: String,
}

/// The launcher signs in with name + PIN (never takes a seat). Same PIN
/// limits as joins; the token then authenticates the friends API. A device key
/// or a play key goes where the PIN does; `onlyGame` names a play key's game. The
/// name before a rename signs in too, and `name` is what it is now.
async fn presence_sign_in(
    State(s): State<Accounts>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(mut b): Json<PresenceBody>,
) -> Response {
    let now = s.now();
    // Before the limits: they count for the account, by whichever name it is tried.
    if let Some(name) = s.registry.renamed_to(&b.name, now / 1000) {
        b.name = name;
    }
    let ip = client_ip(peer, &h);
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("presence:{ip}"), limits::PRESENCE_PER_IP, now) {
        return too_many(w);
    }
    if let Err(r) = s.pin_wait(&ip, &b.name, now) {
        return r;
    }
    if let Err(r) = s.ban_gate(&ip, &b.name) {
        return r;
    }
    let (name, pin) = (b.name.clone(), b.pin.clone());
    let login = s.hashing(move |r| r.login_cred(&name, &pin, now / 1000).map(|(n, cred)| (Some(cred), n))).await;
    match login {
        Ok((Some(hash), display)) => {
            if let Err(r) = s.discord_gate(&display) {
                return r;
            }
            if let Err(r) = crate::apps::key_gate(&s, &display, &hash) {
                return r;
            }
            let token = s.presence.lock().unwrap().sign_in(&display, &hash, now);
            let mut answer = json!({
                "token": token,
                "name": display,
                "uid": s.registry.uid(&display),
                "ttlMs": crate::presence::TTL_MS,
                "privacyAccepted": s.privacy_accepted(&display),
                "privacyVersion": s.privacy.version,
                "privacyEnforced": s.privacy.enforce,
            });
            // `/tokens` takes the key of the app that asks.
            if s.apps.is_some() {
                answer["apps"] = json!(true);
            }
            if Registry::plays_only(&hash) {
                answer["onlyPlays"] = json!(true);
                answer["onlyGame"] = json!(s.only_game(&hash));
            }
            if !crate::apps::ends_friendships(&s, &display, &hash) {
                answer["keepsFriends"] = json!(true);
            }
            no_store(answer)
        }
        Ok((None, _)) => registry_error(RegistryError::NotFound),
        Err(RegistryError::WrongPin) => {
            s.pin_failed(&ip, &b.name, now);
            registry_error(RegistryError::WrongPin)
        }
        Err(e) => registry_error(e),
    }
}

/// The launcher quits: offline at once.
async fn presence_end(State(s): State<Accounts>, h: HeaderMap) -> StatusCode {
    if let Some(t) = bearer(&h) {
        s.presence.lock().unwrap().end(t);
    }
    StatusCode::NO_CONTENT
}

/// What the player is doing: the game, the server and whether friends may join. Friends see "playing".
async fn activity_set(State(s): State<Accounts>, h: HeaderMap, Json(mut a): Json<Activity>) -> Response {
    let (token, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("activity:{token}"), limits::ACTIVITY_PER_TOKEN, s.now()) {
        return too_many(w);
    }
    if !a.is_valid() {
        return error(StatusCode::BAD_REQUEST, "ACTIVITY_INVALID", "game: 1-24 of a-z 0-9 -; server: http(s)://host[:port]");
    }
    a.game = s.game_id(a.game);
    if let Err(r) = plays(&s, &who, Some(&a.game)) {
        return r;
    }
    s.presence.lock().unwrap().set_activity(&token, Some(a));
    StatusCode::NO_CONTENT.into_response()
}

/// Back at the menu: friends see "online".
async fn activity_clear(State(s): State<Accounts>, h: HeaderMap) -> Response {
    let (token, _) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    s.presence.lock().unwrap().set_activity(&token, None);
    StatusCode::NO_CONTENT.into_response()
}

/// The devices signed in with Discord (each its own key): `{"devices": [{"id", "label", "created", "lastSeen",
/// "current"}]}`, the latest used first; `current`: the one asking.
async fn devices_list(State(s): State<Accounts>, h: HeaderMap) -> Response {
    let (_, who) = match owner(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let here = Registry::device_of_cred(&who.pin_hash);
    let list: Vec<_> = s
        .registry
        .devices(&who.name)
        .into_iter()
        .map(|d| json!({"id": d.id, "label": d.label, "created": d.created, "lastSeen": d.last_seen, "current": Some(d.id.as_str()) == here}))
        .collect();
    no_store(json!({"devices": list}))
}

/// A device signs out for good: its key no longer signs in, and its sign-ins end now. 404 `NOT_FOUND`. While changes
/// are made on the site alone, a device signs out only itself ([`Accounts::changes_gate`]).
async fn device_remove(State(s): State<Accounts>, h: HeaderMap, Path(id): Path<String>) -> Response {
    let (_, who) = match owner(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if Registry::device_of_cred(&who.pin_hash) != Some(id.as_str()) {
        if let Err(r) = s.changes_gate() {
            return r;
        }
    }
    match s.registry.remove_device(&who.name, &id) {
        Ok(()) => {
            // its sign-ins fail `me` from now on; the friends long-poll learns at once
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => registry_error(e),
    }
}

/// [`me`], and the player themselves: `403 KEY_LIMITED` for a game signed in with a play key.
#[allow(clippy::result_large_err)]
pub(crate) fn owner(s: &Accounts, h: &HeaderMap) -> Result<(String, Who), Response> {
    let (token, who) = me(s, h)?;
    if Registry::plays_only(&who.pin_hash) {
        return Err(registry_error(RegistryError::PlayKey));
    }
    Ok((token, who))
}

/// A play key made for one game speaks for that one: `403 KEY_LIMITED` when `game` is another. A client that names none is an
/// older one, and may.
#[allow(clippy::result_large_err)]
pub(crate) fn plays(s: &Accounts, who: &Who, game: Option<&str>) -> Result<(), Response> {
    match (s.only_game(&who.pin_hash), game) {
        (Some(only), Some(game)) if only != game => {
            Err(error(StatusCode::FORBIDDEN, "KEY_LIMITED", format!("this key plays {only} alone, not {game}")))
        }
        _ => Ok(()),
    }
}
/// The presence behind the bearer token, still bound to the profile's
/// current PIN; else 401 (sign in again).
#[allow(clippy::result_large_err)]
pub(crate) fn me(s: &Accounts, h: &HeaderMap) -> Result<(String, Who), Response> {
    let unauthorized = || error(StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND", "sign in again");
    let token = bearer(h).ok_or_else(unauthorized)?.to_string();
    let who = s.presence.lock().unwrap().touch(&token, s.now()).ok_or_else(unauthorized)?;
    if s.registry.banned_name(&who.name) {
        s.presence.lock().unwrap().end_name(&who.name);
        return Err(registry_error(RegistryError::Banned));
    }
    if !s.registry.cred_live(&who.name, &who.pin_hash) {
        s.presence.lock().unwrap().end(&token);
        return Err(unauthorized());
    }
    if let Err(r) = crate::apps::key_gate(s, &who.name, &who.pin_hash) {
        s.presence.lock().unwrap().end(&token);
        return Err(r);
    }
    Ok((token, who))
}

/// [`me`], and consent to the current privacy policy when it is enforced (friends, reports).
#[allow(clippy::result_large_err)]
pub(crate) fn member(s: &Accounts, h: &HeaderMap) -> Result<(String, Who), Response> {
    let (token, who) = me(s, h)?;
    s.privacy_gate(&who.name)?;
    Ok((token, who))
}

#[derive(Deserialize)]
struct FriendsQuery {
    since: Option<u64>,
    /// 1: each friend's account id too, as `uid`.
    accounts: Option<u8>,
}

/// How long a friends long-poll waits for a change.
const LONG_POLL_MS: u64 = 25_000;

/// The cursor of a friends answer: a fingerprint of what it shows (53 bits: a JSON number any client reads exactly).
/// Two answers that show the same have the same cursor, so a long poll wakes only for a change to this player's own
/// list, never for one elsewhere on the server.
fn friends_cursor(answer: &serde_json::Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    answer.to_string().hash(&mut h);
    h.finish() & ((1u64 << 53) - 1)
}

/// Friends with their state, and requests both ways. With `?since=<cursor>`
/// from the last answer, waits (up to 25 s) until this player's list changes or an invitation comes (`invited`, when).
/// `?accounts=1` gives each friend's account id (`uid`) too: what a game knows
/// them by when they meet in it.
async fn friends_list(State(s): State<Accounts>, Query(q): Query<FriendsQuery>, h: HeaderMap) -> Response {
    let (token, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("fget:{token}"), limits::FRIENDS_GET_PER_TOKEN, s.now()) {
        return too_many(w);
    }
    let mut seen = s.epoch();
    let mut answer = match friends_of(&s, &who, q.accounts == Some(1)) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let mut cursor = friends_cursor(&answer);
    if let Some(since) = q.since {
        // The server-wide counter says something changed somewhere; only this player's answer says whether it was
        // theirs. Built again only when the counter moved.
        let until = s.now() + LONG_POLL_MS;
        while cursor == since && s.now() < until {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let epoch = s.epoch();
            if epoch != seen {
                seen = epoch;
                answer = match friends_of(&s, &who, q.accounts == Some(1)) {
                    Ok(a) => a,
                    Err(r) => return r,
                };
                cursor = friends_cursor(&answer);
            }
        }
        // Keep the presence fresh across the wait.
        s.presence.lock().unwrap().touch(&token, s.now());
    }
    answer["cursor"] = json!(cursor);
    no_store(answer)
}

/// [`friends_answer`], with the friends' account ids when asked for.
#[allow(clippy::result_large_err)]
fn friends_of(s: &Accounts, who: &Who, accounts: bool) -> Result<serde_json::Value, Response> {
    let mut answer = friends_answer(s, who, s.faces_for(who))?;
    if accounts {
        let uid = s.registry.uid_signed_in(&who.name, &who.pin_hash).unwrap_or_default();
        let ids: std::collections::HashMap<String, String> =
            s.registry.friends_of_uid(&uid).map_err(registry_error)?.unwrap_or_default().into_iter().collect();
        for f in answer["friends"].as_array_mut().into_iter().flatten() {
            if let Some(uid) = f["name"].as_str().and_then(|n| ids.get(n)) {
                f["uid"] = json!(uid);
            }
        }
    }
    Ok(answer)
}

/// What a friends answer shows, without its cursor.
#[allow(clippy::result_large_err)]
pub(crate) fn friends_answer(s: &Accounts, who: &Who, faces: crate::pictures::Faces) -> Result<serde_json::Value, Response> {
    let lists = s.registry.friend_lists(&who.name).map_err(registry_error)?;
    let now = s.now();
    // The seats' states first, then the presences: no two locks held at once.
    let seat_states: Vec<Option<&'static str>> = lists.friends.iter().map(|name| s.seats.state_of(name)).collect();
    let p = s.presence.lock().unwrap();
    let mut friends: Vec<(u8, String, serde_json::Value)> = lists
        .friends
        .into_iter()
        .zip(seat_states)
        .map(|(name, seat)| {
            let key = crate::names::key(&name);
            // A seat on this server first; else what the friend's launcher says it plays; else whether it runs.
            let activity = p.activity(&key, now);
            let state = match (seat, activity) {
                (Some("seated"), _) => "playing",
                (_, Some(_)) => "playing",
                (Some(_), None) => "online",
                (None, None) if p.online(&key, now) => "online",
                (None, None) => "offline",
            };
            let mut v = json!({"name": name, "state": state});
            // Their Discord avatar (we keep only its hash).
            if let Some(face) = lists.discord.get(&name) {
                s.show_face(&mut v, Some(face), faces);
            }
            if let (Some(a), true) = (activity, seat != Some("seated")) {
                v["game"] = json!(a.game);
                // The operator's name for it, never one the player sent.
                if let Some(name) = s.game_name(&a.game) {
                    v["gameName"] = json!(name);
                }
                v["server"] = json!(a.server);
                v["joinable"] = json!(a.joinable);
            }
            let rank = match state { "playing" => 0, "online" => 1, _ => 2 };
            (rank, name, v)
        })
        .collect();
    drop(p);
    friends.sort_by_key(|(rank, name, _)| (*rank, crate::names::key(name)));
    let list = |v: Vec<(String, u64)>| v.into_iter().map(|(name, since)| json!({"name": name, "since": since})).collect::<Vec<_>>();
    let mut answer = json!({
        "friends": friends.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>(),
        "incoming": list(lists.incoming),
        "outgoing": list(lists.outgoing),
    });
    // The player's own Discord avatar (their profile page). Its own key, never "avatarUrl": a mod that looks a key up
    // anywhere in the answer must not take a friend's for its own.
    if let Some(url) = s.registry.face_of(&who.name).and_then(|f| s.face_url(&f, faces)) {
        answer["myAvatarUrl"] = json!(url);
    }
    // When the latest invitation waiting for them came: a new one ends their wait for a change, like a friend's.
    let only = s.only_game(&who.pin_hash);
    let invited = s.invites.lock().unwrap().get(&who.key).into_iter().flatten()
        .filter(|i| now.saturating_sub(i.at) < INVITE_TTL_MS && only.as_ref().is_none_or(|o| i.game.as_ref() == Some(o)))
        .map(|i| i.at)
        .max();
    if let Some(at) = invited {
        answer["invited"] = json!(at);
    }
    Ok(answer)
}

#[derive(Deserialize)]
struct FriendBody {
    name: String,
}

/// A game invitation (the game's invitation data, hex) to some friends, or to every
/// friend when `to` is empty. Only friends receive it; it waits for them up to `INVITE_TTL_MS`.
/// `game` names the game it is for: only that game takes it ([`invites_take`]).
#[derive(Deserialize)]
struct InviteBody {
    #[serde(default)]
    to: Vec<String>,
    data: String,
    #[serde(default)]
    game: Option<String>,
}

fn game_invalid() -> Response {
    error(StatusCode::BAD_REQUEST, "GAME_INVALID", "game: 1-24 of a-z 0-9 -")
}
const INVITE_TTL_MS: u64 = 5 * 60 * 1000;
const INVITE_MAX_HEX: usize = 1024;

async fn invite_send(State(s): State<Accounts>, h: HeaderMap, Json(b): Json<InviteBody>) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("invite:{}", who.key), limits::INVITE_PER_NAME, now) {
        return too_many(w);
    }
    if b.data.is_empty() || b.data.len() > INVITE_MAX_HEX || !b.data.bytes().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "data: hex, at most 512 bytes").into_response();
    }
    if b.game.as_deref().is_some_and(|g| !valid_game(g)) {
        return game_invalid();
    }
    let game = b.game.map(|g| s.game_id(g));
    if let Err(r) = plays(&s, &who, game.as_deref()) {
        return r;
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
        // A new invitation replaces the sender's last one to the same game.
        q.retain(|i| !(i.from == who.name && i.game == game) && now.saturating_sub(i.at) < INVITE_TTL_MS);
        q.push(Invite { from: who.name.clone(), game: game.clone(), data: b.data.to_ascii_lowercase(), at: now });
        q.truncate(16);
    }
    s.friends_changed(); // ends the recipients' wait for a change of their friends list
    no_store(json!({"sent": wanted}))
}

#[derive(Deserialize)]
struct InvitesQuery {
    game: Option<String>,
}

/// The invitations waiting for the caller in one game (`?game=starfoxmp`), each given once. Another game's stay for
/// that game. Without `game`: those sent without one.
async fn invites_take(State(s): State<Accounts>, Query(q): Query<InvitesQuery>, h: HeaderMap) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if q.game.as_deref().is_some_and(|g| !valid_game(g)) {
        return game_invalid();
    }
    let game = q.game.map(|g| s.game_id(g));
    if let Err(r) = plays(&s, &who, game.as_deref()) {
        return r;
    }
    let mut inv = s.invites.lock().unwrap();
    let waiting: Vec<Invite> =
        inv.remove(&who.key).unwrap_or_default().into_iter().filter(|i| now.saturating_sub(i.at) < INVITE_TTL_MS).collect();
    let (mine, others): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|i| i.game == game);
    if !others.is_empty() {
        inv.insert(who.key.clone(), others);
    }
    drop(inv);
    let list: Vec<_> = mine.into_iter().map(|i| json!({"from": i.from, "data": i.data, "at": i.at})).collect();
    no_store(json!({"invites": list}))
}

/// Which invitations wait for the caller, in every game: `{"invites": [{"from", "game", "gameName", "at"}]}`, the
/// latest first. They stay for their games to take, and what they carry is not told: for a launcher that says "Ana
/// invites you to Star Fox" and starts that game. One sent by a client that names no game is left out.
async fn invites_waiting(State(s): State<Accounts>, h: HeaderMap) -> Response {
    let (token, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    if let Err(w) = s.limiter.lock().unwrap().take(&format!("fget:{token}"), limits::FRIENDS_GET_PER_TOKEN, now) {
        return too_many(w);
    }
    let only = s.only_game(&who.pin_hash);
    let inv = s.invites.lock().unwrap();
    let mut list: Vec<(u64, serde_json::Value)> = inv
        .get(&who.key)
        .into_iter()
        .flatten()
        .filter(|i| now.saturating_sub(i.at) < INVITE_TTL_MS)
        .filter_map(|i| Some((i, i.game.as_ref()?)))
        .filter(|(_, game)| only.as_ref().is_none_or(|o| o == *game))
        .map(|(i, game)| (i.at, json!({"from": i.from, "game": game, "gameName": s.game_name(game), "at": i.at})))
        .collect();
    drop(inv);
    list.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    no_store(json!({"invites": list.into_iter().map(|(_, v)| v).collect::<Vec<_>>()}))
}

/// Ask someone to be friends (or accept, if they asked first).
async fn friend_request(State(s): State<Accounts>, h: HeaderMap, Json(b): Json<FriendBody>) -> Response {
    let (_, who) = match member(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = s.now();
    let add_key = format!("fadd:{}", who.key);
    {
        let mut l = s.limiter.lock().unwrap();
        let wait = l.wait_ms(&add_key, limits::FRIEND_ADD_PER_NAME, now);
        if wait > 0 {
            return too_many(wait);
        }
        if let Err(w) = l.take(&format!("ftry:{}", who.key), limits::FRIEND_TRY_PER_NAME, now) {
            return too_many(w);
        }
    }
    match s.registry.request_friend(&who.name, b.name.trim(), now / 1000) {
        Ok((outcome, name)) => {
            s.limiter.lock().unwrap().record(&add_key, limits::FRIEND_ADD_PER_NAME, now);   // only one that went out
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

#[allow(clippy::result_large_err)]
fn friend_act(s: &Accounts, who: &Who) -> Result<(), Response> {
    s.limiter.lock().unwrap().take(&format!("fact:{}", who.key), limits::FRIEND_ACT_PER_NAME, s.now()).map_err(too_many)
}

async fn friend_accept(State(s): State<Accounts>, Path(name): Path<String>, h: HeaderMap) -> Response {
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

/// Reject a request, cancel yours, or remove a friend (allowed without privacy consent: it only
/// removes data). A game signed in with a play key removes no friend, and a paused launcher
/// none either: `403 KEY_LIMITED`.
async fn friend_remove(State(s): State<Accounts>, Path(name): Path<String>, h: HeaderMap) -> Response {
    let (_, who) = match me(&s, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(r) = friend_act(&s, &who) {
        return r;
    }
    let ends = crate::apps::ends_friendships(&s, &who.name, &who.pin_hash);
    match if ends { s.registry.remove_friend(&who.name, &name) } else { s.registry.drop_request(&who.name, &name) } {
        Ok(()) => {
            s.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        // Games show the player these words as they are.
        Err(RegistryError::PlayKey) => {
            error(StatusCode::FORBIDDEN, "KEY_LIMITED", "You can't remove friends from here. Do it in your launcher or on the network's site.")
        }
        Err(e) => registry_error(e),
    }
}

// ---- voice-chat abuse reports ------------------------------------------------

/// The caller's open report (`{"report": null}` when none).
async fn report_get(State(s): State<Accounts>, h: HeaderMap) -> Response {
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
    State(s): State<Accounts>,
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
async fn report_withdraw(State(s): State<Accounts>, h: HeaderMap) -> Response {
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
