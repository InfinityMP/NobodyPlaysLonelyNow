// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The [`Core`]: routes each RPC to its handler, keeps the per-stream state, and resolves the
//! caller's lobby (token -> user -> seat). One mutex guards all state; handlers never block
//! or do I/O, they only queue [`Out`]s on the transport's channels.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

use crate::docs::{ChangeKind, Store, Write, WriteRequest};
use crate::lobbies::{Assignment, ListedLobby, ListedMember, Listing, Lobby, LobbyId, Matchmaker, ModeCounts, Policy, Room, State as LobbyState, StreamKey, Watcher};
use crate::msgs::{self, Member, SessionView, OP_CURRENT, OP_SUCCEEDED};
use crate::social::{self, KeepAlive, Social};
use crate::rules::{GameRules, GroupWrite, NoRules};
use crate::limits::{self, caps, FloodWatch, Flooding, Limiter, Rule};
use crate::users::{self, Audience, Directory, Tokens, Verified, TOKEN_TTL_SECS};
use crate::value::{Document, Fields, Value};
use crate::{ban_message, code, flood_message, kick_message, BanReport, Call, ConnId, CoreConfig, Flood, Known, Out, Players, RosterEntry, StreamId, IP_BAN_SECS};

pub const AUTH_SIGN_IN: &str = "/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken";
/// A signed-in game asks for a new token with its account ticket; an empty answer makes it abort.
pub const AUTH_ISSUE: &str = "/nn.npln.auth.v1.Auth/IssueToken";
/// The game refreshes its NPLN token shortly before it expires, on a new connection.
pub const AUTH_REFRESH: &str = "/nn.npln.auth.v1.Auth/RefreshToken";
/// Unary calls the game makes whose answer it ignores: an empty OK, as always (seen in production).
/// None of the token-returning Auth RPCs may be here: the game aborts on an empty Token.
/// Ugcstore/IssueUploadUri isn't either: an empty upload URI
/// only makes uploads fail quietly, so it gets UNIMPLEMENTED like anything unknown.
/// A follower asks for a token to follow its leader (groups.rs).
pub const DELEGATION: &str = "/nn.npln.matchmaking.v1.GameSessionService/IssueUserDelegationToken";
pub const EMPTY_OK: [&str; 5] = [
    "/nn.npln.auth.v1.Auth/ValidateToken",
    "/nn.npln.friends.v1.Friends/ActivateUser",
    "/nn.npln.leaderboard.v1.LeaderboardService/UpdateHolder",
    "/nn.npln.leaderboard.v1.LeaderboardService/BrowseLeaderboard",
    "/nn.npln.leaderboard.v1.LeaderboardService/GetScore",
];
pub const GS_ISSUE_TOKEN: &str = "/nn.npln.gamesync.v1.Gamesync/IssueToken";
pub const GS_REFRESH_TOKEN: &str = "/nn.npln.gamesync.v1.Gamesync/RefreshToken";
pub const GS_GET_DOCUMENT: &str = "/nn.npln.gamesync.v1.Gamesync/GetDocument";
pub const GS_WRITE_DOCUMENTS: &str = "/nn.npln.gamesync.v1.Gamesync/WriteDocuments";
/// An official round of a session ([`crate::SessionRules::create_round`]).
pub const GS_CREATE_ROUND: &str = "/nn.npln.gamesync.v1.Gamesync/CreateRound";
/// The documents of a collection (a game's block list, for one).
pub const GS_LIST_DOCUMENTS: &str = "/nn.npln.gamesync.v1.Gamesync/ListDocuments";
pub const GS_KEEP_USER_SESSION: &str = "/nn.npln.gamesync.v1.Gamesync/KeepUserSession";
pub const MM_CREATE: &str = "/nn.npln.matchmaking.v1.Matchmaker/CreateMatchmakingTicket";
pub const MM_TRACK: &str = "/nn.npln.matchmaking.v1.Matchmaker/TrackMatchmakingTicket";
pub const MM_CANCEL: &str = "/nn.npln.matchmaking.v1.Matchmaker/CancelMatchmakingTicket";
pub const ICE_SERVER_SET: &str = "/nn.npln.matchmaking.v1.GameSessionService/AllocateIceServerSet";
/// A peer's network service account id, asked by a game's host once NAT traversal to it completed.
pub const USER_EXTERNAL_IDS: &str = "/nn.npln.auth.v1.UserService/QueryUserExternalIds";
pub const LATENCY_SERVERS: &str = "/nn.npln.matchmaking.v1.GameSessionService/ListLatencyMeasurementServers";
/// One stored document, by its name: the game's rules answer it ([`GameRules::call`]).
pub const GET_STORED: &str = "/nn.npln.ugcstore.v1.Ugcstore/GetDocument";
/// Writes of stored documents, likewise.
pub const COMMIT_STORED: &str = "/nn.npln.ugcstore.v1.Ugcstore/CommitDocuments";
pub const BULK_GET: &str = "/nn.npln.ugcstore.v1.Ugcstore/BulkGetDocuments";
/// Where to upload a document's attachment (a time-trial ghost, for one): the game's rules answer it, or nothing
/// does (UNIMPLEMENTED, see [`EMPTY_OK`]).
pub const ISSUE_UPLOAD: &str = "/nn.npln.ugcstore.v1.Ugcstore/IssueUploadUri";
/// Where to download an attachment, one or several at once: likewise.
pub const ISSUE_ATTACHMENT: &str = "/nn.npln.ugcstore.v1.Ugcstore/IssueAttachmentUri";
pub const BULK_ISSUE_ATTACHMENT: &str = "/nn.npln.ugcstore.v1.Ugcstore/BulkIssueAttachmentUri";
pub const PRESENCE_KEEPALIVE: &str = "/nn.npln.friends.v1.PresenceService/KeepAlive";
pub const SUBSCRIBE_PRESENCES: &str = "/nn.npln.friends.v1.PresenceService/SubscribePresences";
pub const SUBSCRIBE_FRIEND_USERS: &str = "/nn.npln.friends.v1.Friends/SubscribeFriendUsers";
/// A user's message inbox (opened at sign-in): kept open; [`SEND_MESSAGE`] delivers into it.
pub const RECV_MESSAGE: &str = "/nn.npln.messaging.v1.Messaging/RecvMessage";
pub const SEND_MESSAGE: &str = "/nn.npln.messaging.v1.Messaging/SendMessage";
/// A client's receipt for a message of its inbox; the message's sender gets it in its own.
pub const SEND_ACK: &str = "/nn.npln.messaging.v1.Messaging/SendAck";
pub const ROOM_CREATE: &str = "/nn.npln.matchmaking.v1.GameSessionService/CreateGameSessionCreationTicket";
pub const ROOM_TRACK: &str = "/nn.npln.matchmaking.v1.GameSessionService/TrackGameSessionCreationTicket";
pub const ROOM_CANCEL: &str = "/nn.npln.matchmaking.v1.GameSessionService/CancelGameSessionCreationTicket";
pub const ALIAS_CREATE: &str = "/nn.npln.matchmaking.v1.GameSessionService/CreateGameSessionShortAlias";
pub const ALIAS_GET: &str = "/nn.npln.matchmaking.v1.GameSessionService/GetGameSessionShortAlias";
pub const SESSION_GET: &str = "/nn.npln.matchmaking.v1.GameSessionService/GetGameSession";
pub const SESSION_BATCH_GET: &str = "/nn.npln.matchmaking.v1.GameSessionService/BatchGetGameSessions";
pub const SESSION_QUERY: &str = "/nn.npln.matchmaking.v1.GameSessionService/QueryGameSessions";
pub const SESSION_JOIN: &str = "/nn.npln.matchmaking.v1.GameSessionService/JoinGameSession";
/// Services newer games have and older ones do not: answered empty/OK and logged, since whether a game's online
/// flow waits on them is not known.
pub const STUBS: [&str; 6] = [
    "/nn.npln.appconfig.v1.Appconfig/FindApplicationConfig",
    "/nn.npln.appconfig.v1.Appconfig/PullModifiedApplicationConfig",
    "/nn.npln.appconfig.v1.Appconfig/IssueAttachmentUris",
    "/nn.npln.leaderboard.v1.LeaderboardService/BrowseIndexesLeaderboard",
    "/nn.npln.leaderboard.v1.LeaderboardService/EstimateScoreRank",
    "/nn.npln.ugcstore.v1.Ugcstore/BulkGetDocumentShortAliases",
];
/// Server-streaming subscriptions answered with an empty snapshot and kept open.
pub const SUBSCRIPTIONS: [&str; 1] = ["/nn.npln.maintenance.v1.MaintenanceScheduleService/SubscribeMaintenanceSchedules"];
/// Seconds between refreshes of the friends/presence streams (client watchdog: 60 s).
const SOCIAL_REFRESH_SECS: f64 = 20.0;
/// Seconds between messages to a search that goes on, where the game fills its lobbies (the client gives a search
/// up after 150 s of silence).
const SEARCH_REFRESH_SECS: f64 = 45.0;
/// Longest a first SubscribeFriendUsers answer waits for the caller's seat-roster entry.
const FRIEND_WAIT_SECS: f64 = 20.0;

const GS_FIXED: &str = "docs/__gs/f";
const US_PREFIX: &str = "docs/__us/";

/// Wall clock in seconds (injectable for tests).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

fn system_clock() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Reply once the client half-closes.
    Unary,
    /// Empty snapshot at half-close, then stays open.
    Subscription,
    Track,
    KeepUserSession,
    /// Own presence: every client message gets an ack.
    PresenceKeepAlive,
    Presences,
    FriendUsers,
    RoomTrack,
    /// The messaging inbox: the opening at half-close, then relayed messages, refreshed like the social streams.
    Inbox,
}

/// `<PRODUCT>_TRACE_BODIES=1`: every message of every call in hex, for learning a game's traffic on a server of
/// one's own. Never on a server with other players: the messages are theirs. Tokens are left out (the Auth service
/// and every `IssueToken`, `RefreshToken` and delegation call).
fn trace_body(way: &str, key: StreamKey, path: &str, body: &[u8]) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var(product::get().env("TRACE_BODIES")).is_ok_and(|v| v == "1")) {
        return;
    }
    if path.contains(".auth.") || path.contains("Token") {
        info!(target: "bodies", conn = key.0, stream = key.1, path, bytes = body.len(), "{way} (left out: tokens)");
        return;
    }
    let hex: String = body.iter().map(|b| format!("{b:02x}")).collect();
    info!(target: "bodies", conn = key.0, stream = key.1, path, bytes = body.len(), hex, "{way}");
}

fn kind_of(path: &str) -> Kind {
    match path {
        MM_TRACK => Kind::Track,
        GS_KEEP_USER_SESSION => Kind::KeepUserSession,
        PRESENCE_KEEPALIVE => Kind::PresenceKeepAlive,
        SUBSCRIBE_PRESENCES => Kind::Presences,
        SUBSCRIBE_FRIEND_USERS => Kind::FriendUsers,
        ROOM_TRACK => Kind::RoomTrack,
        RECV_MESSAGE => Kind::Inbox,
        p if SUBSCRIPTIONS.contains(&p) => Kind::Subscription,
        _ => Kind::Unary,
    }
}

struct Stream {
    path: String,
    kind: Kind,
    out: UnboundedSender<Out>,
    /// User resource from the bearer token, if it was one of ours.
    user: Option<String>,
    /// The bearer's audience: only an NPLN token proves its user for a new token.
    aud: Option<Audience>,
    messages: Vec<Vec<u8>>,
    peer: std::net::IpAddr,
}

/// gRPC RESOURCE_EXHAUSTED: what every rate limit and size cap answers.
fn exhausted(what: &str) -> Out {
    Out::status(8, format!("rate limit: {what}"))
}

/// The limit of a unary RPC by path.
fn unary_rule(path: &str) -> Rule {
    match path {
        AUTH_SIGN_IN | AUTH_ISSUE | AUTH_REFRESH => Rule::SignIn,
        GS_ISSUE_TOKEN | GS_REFRESH_TOKEN => Rule::GamesyncToken,
        MM_CREATE => Rule::Ticket,
        ROOM_CREATE | ALIAS_CREATE => Rule::RoomCreate,
        ALIAS_GET => Rule::RoomLookup,
        // A friend list polls its friends' sessions every few seconds: names it learned from presence,
        // not a Room ID scan.
        SESSION_GET | SESSION_BATCH_GET | SESSION_QUERY => Rule::Read,
        SESSION_JOIN => Rule::Join,
        GS_WRITE_DOCUMENTS => Rule::Write,
        GS_GET_DOCUMENT | GS_LIST_DOCUMENTS | BULK_GET => Rule::Read,
        ISSUE_UPLOAD => Rule::Upload,
        ISSUE_ATTACHMENT | BULK_ISSUE_ATTACHMENT => Rule::Download,
        _ => Rule::Other,
    }
}

type Sends = Vec<(StreamKey, Out)>;

/// Where a caller's documents live.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    Lobby(LobbyId),
    /// Not seated: a private single-player space (the reference server's "solo" session).
    Solo(String),
}

struct State {
    cfg: CoreConfig,
    /// What the game adds (its server program's).
    rules: Arc<dyn GameRules>,
    tokens: Tokens,
    verifier: ticket::TicketVerifier,
    /// The game's own program says who plays, in place of seat tickets.
    players: Option<Arc<dyn Players>>,
    users: Directory,
    mm: Matchmaker,
    solos: HashMap<String, Lobby>,
    /// The game's build each user last showed in a Player (ticket, room, join): keeps Room ID
    /// lookups, friends' sessions and stored documents to that build.
    games: HashMap<String, &'static str>,
    streams: HashMap<StreamKey, Stream>,
    conn_user: HashMap<ConnId, String>,
    /// KeepUserSession stream -> user id (from its own `docs/__us/<uid>` listen or bearer).
    session_user: HashMap<StreamKey, String>,
    /// Gamesync connection -> the lobby it is for. The game opens one Gamesync connection per session (IssueToken
    /// first), and nothing on it names the session: it is the seat of the user that waits for one. Only a player of
    /// a game with two sessions at once has two seats; with one seat this is that seat's lobby.
    gs_conns: HashMap<ConnId, LobbyId>,
    social: Social,
    social_refreshed: f64,
    /// The set of online players changed: refresh every friend-users stream at the next flush.
    pending_social: bool,
    /// SubscribeFriendUsers streams whose first answer waits for the caller's roster entry, with
    /// their deadline. The game matches that first message to its system friend list once per
    /// sign-in and never reads a later one.
    friend_wait: HashMap<StreamKey, f64>,
    /// Pushes produced where no send list is at hand (stream ends); sent at the next flush.
    deferred_sends: Sends,
    /// Seat session id (ticket `sid`) per user id, for the seat roster.
    seat_sessions: HashMap<String, String>,
    /// Leaders and their followers (matchmaking as a group).
    groups: crate::groups::Groups,
    /// Mutual friends (user ids) per user id, from the seat roster. `None` until a roster
    /// arrives (development: everyone online is a friend).
    friends: Option<HashMap<String, HashSet<String>>>,
    limiter: Limiter,
    swept: f64,
    /// Presence frames per stream in the current second (burst diagnostics).
    presence_rate: HashMap<StreamKey, (u64, [u32; 4])>,
    /// Banned profiles, as user ids (a ticket name gives its id): the seat server's list plus
    /// the bans of `ban_outbox`. Refused at sign-in, on every call and by the voice relay.
    banned: HashSet<String>,
    /// Banned addresses and when each ban ends (seconds): no sign-in from them until then.
    banned_ips: HashMap<std::net::IpAddr, f64>,
    /// Connections of a player banned or kicked while connected: nothing more is answered on them, only what they are
    /// told (the ban's or the kick's message).
    banned_conns: HashMap<ConnId, String>,
    /// Flooding: every call's bucket per subject, strikes and timeouts ([`CoreConfig::flood`]).
    flood: FloodWatch,
    /// Bans made here that the seat server has not confirmed yet.
    ban_outbox: Vec<BanReport>,
    /// Wakes whoever delivers `ban_outbox`.
    ban_signal: Arc<tokio::sync::Notify>,
    /// Wakes the roster sync: a sign-in's first friend-users answer waits for the roster.
    roster_signal: Arc<tokio::sync::Notify>,
    /// Where each user proved itself (a seat ticket, or an NPLN token of ours) and when last: a Gamesync
    /// connection that names a user without a bearer is that user only from one of these addresses.
    proven: HashMap<String, HashMap<std::net::IpAddr, f64>>,
    /// Each user's connection quality (user id tail -> numbers): round trips, message gaps ([`crate::quality`]).
    quality: HashMap<String, crate::quality::Quality>,
    /// Each connection's client address (relays are told by address).
    conn_ip: HashMap<ConnId, std::net::IpAddr>,
    /// Live TURN allocations per client address.
    relays: HashMap<std::net::IpAddr, u32>,
    /// Verdicts already logged with the members' host quality, per lobby.
    verdicts_seen: HashMap<LobbyId, f64>,
}

/// How long an address a user proved itself from still vouches for a bearer-less Gamesync connection.
const PROVEN_SECS: f64 = 2.0 * TOKEN_TTL_SECS as f64;

struct Inner {
    state: Mutex<State>,
    clock: Clock,
}

/// The lobby core. Cheap to clone; all clones share one state.
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

impl Core {
    /// Build the core for a game with no rules of its own. Inside a tokio runtime it also starts its own timer
    /// task (gathering, the game's timers, leave detection) that stops when the last clone is dropped.
    pub fn new(cfg: CoreConfig) -> Self {
        Self::with_policy(cfg, Policy::default())
    }

    pub fn with_policy(cfg: CoreConfig, policy: Policy) -> Self {
        Self::with_rules(cfg, policy, Arc::new(NoRules))
    }

    /// Build the core for a game: `rules` is what that game adds to the protocol.
    pub fn with_rules(cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>) -> Self {
        Self::build(cfg, policy, rules, None, Arc::new(system_clock)).timed()
    }

    /// [`Core::with_rules`] for a server program that knows its players without a seat server: see [`crate::players`].
    /// Nobody plays without signing in, whatever [`CoreConfig::require_ticket`] says.
    pub fn with_players(cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>, players: Arc<dyn Players>) -> Self {
        Self::build(cfg, policy, rules, Some(players), Arc::new(system_clock)).timed()
    }

    /// With its own timer task, inside a tokio runtime.
    fn timed(self) -> Self {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let weak: Weak<Inner> = Arc::downgrade(&self.inner);
            rt.spawn(async move {
                let mut every = tokio::time::interval(Duration::from_millis(500));
                loop {
                    every.tick().await;
                    let Some(inner) = weak.upgrade() else { break };
                    Core { inner }.tick();
                }
            });
        }
        self
    }

    /// Without the timer task; call [`Core::tick`] yourself (tests).
    pub fn with_clock(cfg: CoreConfig, policy: Policy, clock: Clock) -> Self {
        Self::with_rules_and_clock(cfg, policy, Arc::new(NoRules), clock)
    }

    /// [`Core::with_rules`] without the timer task.
    pub fn with_rules_and_clock(cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>, clock: Clock) -> Self {
        Self::build(cfg, policy, rules, None, clock)
    }

    /// [`Core::with_players`] without the timer task.
    pub fn with_players_and_clock(cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>, players: Arc<dyn Players>, clock: Clock) -> Self {
        Self::build(cfg, policy, rules, Some(players), clock)
    }

    fn build(mut cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>, players: Option<Arc<dyn Players>>, clock: Clock) -> Self {
        cfg.require_ticket |= players.is_some();
        let verifier = ticket::TicketVerifier::from_entries(&cfg.ticket_keys).unwrap_or_else(|e| {
            warn!("ignoring invalid ticket public keys: {e}");
            ticket::TicketVerifier::default()
        });
        let secret = cfg.token_secret.clone().unwrap_or_else(|| rand::random::<[u8; 32]>().to_vec());
        let state = State {
            tokens: Tokens::new(secret, cfg.token_ttl_secs),
            verifier,
            // Nobody is a friend until the program says so.
            friends: players.as_ref().map(|_| HashMap::new()),
            players,
            users: Directory::default(),
            mm: Matchmaker::with_rules(policy, rules.clone()),
            rules,
            solos: HashMap::new(),
            games: HashMap::new(),
            streams: HashMap::new(),
            conn_user: HashMap::new(),
            session_user: HashMap::new(),
            gs_conns: HashMap::new(),
            social: Social::default(),
            social_refreshed: 0.0,
            pending_social: false,
            friend_wait: HashMap::new(),
            deferred_sends: Sends::new(),
            seat_sessions: HashMap::new(),
            groups: crate::groups::Groups::default(),
            limiter: Limiter::default(),
            swept: 0.0,
            quality: HashMap::new(),
            conn_ip: HashMap::new(),
            relays: HashMap::new(),
            verdicts_seen: HashMap::new(),
            presence_rate: HashMap::new(),
            banned: HashSet::new(),
            banned_ips: HashMap::new(),
            banned_conns: HashMap::new(),
            flood: FloodWatch::default(),
            ban_outbox: Vec::new(),
            ban_signal: Arc::new(tokio::sync::Notify::new()),
            roster_signal: Arc::new(tokio::sync::Notify::new()),
            proven: HashMap::new(),
            cfg,
        };
        Self { inner: Arc::new(Inner { state: Mutex::new(state), clock }) }
    }

    fn run<R>(&self, f: impl FnOnce(&mut State, f64) -> R) -> R {
        let now = (self.inner.clock)();
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut state, now)
    }

    /// Request headers arrived.
    pub fn open(&self, call: &Call<'_>, out: UnboundedSender<Out>) {
        self.run(|s, now| {
            // A token without a ticket's name (never proven by a seat ticket) names nobody where tickets are required.
            let verified = call.bearer.and_then(|t| s.tokens.verify(t, now as u64)).filter(|v| s.accepted(v));
            let user = verified.as_ref().map(|v| v.sub.clone());
            let aud = verified.as_ref().map(|v| v.aud);
            debug!(conn = call.conn, stream = call.stream, path = call.path, peer = %call.peer, user = ?user, "open");
            // A banned profile's tokens stay valid for hours: refused here, on every call.
            let ip_banned = s.banned_ips.get(&call.peer.ip().to_canonical()).is_some_and(|until| now < *until);
            if let Some(told) = s.banned_conns.get(&call.conn) {
                debug!(peer = %call.peer, path = call.path, "refused (banned or kicked connection)");
                let _ = out.send(Out::status(code::PERMISSION_DENIED, told.clone()));
                return;
            }
            if ip_banned || user.as_deref().is_some_and(|u| s.is_banned(users::tail(u))) {
                debug!(peer = %call.peer, path = call.path, "refused (banned)");
                let _ = out.send(Out::status(code::PERMISSION_DENIED, ban_message()));
                return;
            }
            let subject = user.as_deref().map_or_else(|| format!("ip:{}", call.peer.ip()), |u| users::tail(u).to_owned());
            if s.cfg.flood != Flood::Off && s.flooding(call, &subject, &out, now) {
                return;
            }
            s.conn_ip.insert(call.conn, call.peer.ip().to_canonical());
            let kind = kind_of(call.path);
            let open_here =s.streams.keys().filter(|k| k.0 == call.conn).count();
            let refused = if open_here >= limits::caps::STREAMS_PER_CONNECTION {
                Some("too many open streams on this connection")
            } else if matches!(kind, Kind::Subscription | Kind::Presences | Kind::FriendUsers)
                && !s.limiter.allow(Rule::Subscribe, &subject, now)
            {
                Some("subscriptions")
            } else {
                None
            };
            if let Some(why) = refused {
                warn!(peer = %call.peer, path = call.path, why, "refused");
                let _ = out.send(exhausted(why));
                return;
            }
            // Presence KeepAlive: one KeepAliveResponse now (the heartbeat it triggers marks the player
            // online), then one per social refresh from the timer; never one per client frame (audit 1).
            if kind == Kind::PresenceKeepAlive {
                let _ = out.send(Out::Message(social::keepalive_ack()));
            }
            s.streams.insert(
                (call.conn, call.stream),
                Stream { path: call.path.to_owned(), kind, out, user, aud, messages: Vec::new(), peer: call.peer.ip() },
            );
            // An NPLN token of ours proves its user from this address (a running game after a restart), and gives
            // back the ticket's name it carries.
            if let Some(v) = verified.filter(|v| v.aud == Audience::Npln) {
                let uid = users::tail(&v.sub).to_owned();
                s.recall(&uid, &v);
                s.prove(&uid, call.peer.ip(), now);
            }
            // The first friend-users answer is the only one the game uses: hold it until the seat
            // roster has named the caller's mutual friends.
            let key = (call.conn, call.stream);
            if kind == Kind::FriendUsers && s.awaits_roster(key) {
                debug!(?key, "friend users: first answer waits for the roster");
                s.friend_wait.insert(key, now + FRIEND_WAIT_SECS);
                s.roster_signal.notify_one();   // ask now, not at the next round: the game's sign-in waits on it
            }
        })
    }

    /// One complete client message (unframed).
    pub fn message(&self, conn: ConnId, stream: StreamId, body: &[u8]) {
        self.run(|s, now| {
            let key = (conn, stream);
            let Some(kind) = s.streams.get(&key).map(|st| st.kind) else { return };
            trace_body("in", key, &s.streams[&key].path, body);
            if let Some(uid) = s.conn_uid(conn) {
                s.quality.entry(uid).or_default().message(now);
            }
            let mut sends = Sends::new();
            let stream_rule = match kind {
                Kind::KeepUserSession => Some(Rule::SessionFrame),
                Kind::PresenceKeepAlive => Some(Rule::Presence),
                _ => None,
            };
            if let Some(rule) = stream_rule {
                let allowed = s.limiter.allow(rule, &s.subject(key), now);
                // Presence: the game sends bursts of hundreds of KeepAlive frames (race start, match
                // assignment) and treats an ended stream as a lost connection ("connection error" on
                // both players). Over the limit a frame is only acknowledged, never
                // processed, and the stream stays open.
                if !allowed && kind == Kind::PresenceKeepAlive {
                    debug!(?key, "presence frame over the rate limit: dropped");
                    return;
                }
                if !allowed {
                    let user = s.subject(key);
                    let lobby = s.mm.lobby_of(&user).map_or_else(|| "-".to_owned(), |l| l.to_string());
                    warn!(?key, ?rule, %user, %lobby, "stream over its rate limit: ended");
                    sends.push((key, exhausted("stream messages")));
                    s.stream_ended(key, "rate limit", now);
                    s.flush(sends);
                    return;
                }
            }
            match kind {
                Kind::KeepUserSession => {
                    if tracing::enabled!(target: "session_out", tracing::Level::DEBUG) {
                        let user = s.caller(key).map(|u| short_user(&u)).unwrap_or_else(|| "-".into());
                        tracing::debug!(target: "session_out", conn = key.0, stream = key.1, %user, bytes = body.len(),
                                        paths = %paths_in(body), "session in");
                    }
                    s.session_frame(key, body, now, &mut sends)
                }
                Kind::PresenceKeepAlive => s.keepalive(key, body, now, &mut sends),
                // Unary and server-streaming requests carry one message; extras are ignored.
                _ => {
                    let st = s.streams.get_mut(&key).expect("checked");
                    if st.messages.is_empty() {
                        st.messages.push(body.to_vec());
                    }
                }
            }
            s.flush(sends);
        })
    }

    /// The client finished sending (END_STREAM).
    pub fn half_closed(&self, conn: ConnId, stream: StreamId) {
        self.run(|s, now| {
            let key = (conn, stream);
            let Some(st) = s.streams.get(&key) else { return };
            let (kind, path) = (st.kind, st.path.clone());
            let body = st.messages.first().cloned().unwrap_or_default();
            let mut sends = Sends::new();
            match kind {
                Kind::Unary => s.unary(key, &path, &body, now, &mut sends),
                Kind::Subscription => sends.push((key, Out::Message(Vec::new()))),
                // The game waits for the opening before it makes any other online call.
                Kind::Inbox => sends.push((key, Out::Message(msgs::inbox_opening()))),
                Kind::Track => s.track(key, &body, now, &mut sends),
                Kind::Presences => sends.push((key, Out::Message(s.presence_snapshot(key)))),
                Kind::FriendUsers if s.friend_wait.contains_key(&key) => {}
                Kind::FriendUsers => sends.push((key, Out::Message(s.friend_snapshot(key)))),
                Kind::RoomTrack => s.room_track(key, &body, now, &mut sends),
                Kind::KeepUserSession | Kind::PresenceKeepAlive => {
                    sends.push((key, Out::ok()));
                    s.stream_ended(key, "half-close", now);
                }
            }
            s.flush(sends);
        })
    }

    /// RST_STREAM from the client.
    pub fn reset(&self, conn: ConnId, stream: StreamId) {
        self.run(|s, now| {
            s.stream_ended((conn, stream), "reset", now);
            s.streams.remove(&(conn, stream));
            s.flush(Sends::new());
        })
    }

    pub fn connection_closed(&self, conn: ConnId) {
        self.run(|s, now| {
            let keys: Vec<StreamKey> = s.streams.keys().filter(|k| k.0 == conn).copied().collect();
            for key in keys {
                s.stream_ended(key, "connection closed", now);
                s.streams.remove(&key);
            }
            if let Some(user) = s.conn_user.remove(&conn) {
                let last = !s.conn_user.values().any(|u| *u == user);
                s.pending_social |= last;
                let uid = users::tail(&user).to_owned();
                if last && !s.session_user.values().any(|u| *u == uid) {
                    s.forget_game(&uid, "last connection closed");
                }
            }
            s.banned_conns.remove(&conn);
            s.gs_conns.remove(&conn);
            s.conn_ip.remove(&conn);
            s.flush(Sends::new());
        })
    }

    /// A round trip measured on a connection (the gateway's PING): the connection's user's quality.
    pub fn rtt(&self, conn: ConnId, rtt: Duration) {
        self.run(|s, now| {
            if let Some(uid) = s.conn_uid(conn) {
                s.quality.entry(uid).or_default().rtt(rtt.as_secs_f64() * 1000.0, now);
            }
        })
    }

    /// A TURN allocation for client began (`live`) or ended: the players at that address relay.
    pub fn relay(&self, client: std::net::SocketAddr, live: bool) {
        self.run(|s, _| {
            let ip = client.ip().to_canonical();
            let n = s.relays.entry(ip).or_insert(0);
            *n = if live { n.saturating_add(1) } else { n.saturating_sub(1) };
            if *n == 0 {
                s.relays.remove(&ip);
            }
        })
    }

    /// Timers: gathering lobbies, the game's own, seats that left without a clean close.
    pub fn tick(&self) {
        self.run(|s, now| s.tick(now))
    }

    /// Seat session ids (ticket `sid`) of the players online now, to ask the seat roster about.
    pub fn live_sessions(&self) -> Vec<String> {
        self.run(|s, _| {
            let online = s.online();
            s.seat_sessions.iter().filter(|(uid, _)| online.contains(uid.as_str())).map(|(_, sid)| sid.clone()).collect()
        })
    }

    /// Gamertags (or [`crate::Known::key`]s) of the players online now whose seat session is not known, to ask the seat roster for it: their game
    /// outlived a restart of the lobby (it goes on with its token and shows no ticket again), or of the seat server
    /// ([`Core::forget_sessions`]).
    pub fn unknown_sessions(&self) -> Vec<String> {
        self.run(|s, _| {
            let names: std::collections::BTreeSet<&str> =
                s.online().into_iter().filter(|uid| !s.seat_sessions.contains_key(*uid)).filter_map(|uid| s.users.key(uid)).collect();
            names.into_iter().map(str::to_owned).collect()
        })
    }

    /// The seat server knows nothing of these sessions (it restarted): their players are asked about by gamertag.
    pub fn forget_sessions(&self, sids: &[String]) {
        self.run(|s, _| s.seat_sessions.retain(|_, sid| !sids.contains(sid)))
    }

    /// For the roster call: each live seat session in a lobby -> (lobby id, its ussid, every
    /// member's ussid ascending). The seat server hands it to that seat's own launcher, so the
    /// game's crash records can name their room.
    pub fn rooms(&self) -> HashMap<String, (String, u32, Vec<u32>)> {
        self.run(|s, _| {
            let online = s.online();
            let mut out = HashMap::new();
            for (uid, sid) in s.seat_sessions.iter().filter(|(uid, _)| online.contains(uid.as_str())) {
                let Some(lobby) = s.mm.lobby_of(uid).and_then(|id| s.mm.lobbies.get(&id)) else { continue };
                let Some(me) = lobby.seat(uid) else { continue };
                let mut ussids: Vec<u32> = lobby.seats.iter().map(|x| x.ussid).collect();
                ussids.sort_unstable();
                out.insert(sid.clone(), (lobby.id.to_string(), me.ussid, ussids));
            }
            out
        })
    }

    /// The seat roster's answer for [`Core::live_sessions`] and [`Core::unknown_sessions`]: friend lists become the
    /// mutual friends (others' presence and rooms are no longer shown to a player), a player without a seat session
    /// gets the one named here, and a seat that is no longer alive leaves its lobby.
    pub fn roster(&self, entries: Vec<RosterEntry>) {
        self.run(|s, now| {
            let mut sends = Sends::new();
            let mut friends = s.friends.take().unwrap_or_default();
            for e in entries {
                let uid = users::ticket_user_id(&e.name);
                if !e.alive {
                    info!(user = %uid, name = %e.name, "seat no longer alive");
                    // the player sits under the id it signed in with: the seat-ticket id, or its short form
                    for seated in s.seated_as(&uid) {
                        let held: Vec<uuid::Uuid> = s.mm.tickets_of(&seated).iter().map(|t| t.id).collect();
                        for t in held {
                            s.drop_search(t, "seat ended", now, &mut sends);
                        }
                    }
                    friends.remove(&uid);
                    continue;
                }
                // Under the id it plays with: the seat-ticket id, or its short form.
                let unknown: Vec<String> =
                    s.online().into_iter().filter(|u| users::same_user(u, &uid) && !s.seat_sessions.contains_key(*u)).map(str::to_owned).collect();
                for me in unknown.into_iter().filter(|_| !e.session_id.is_empty()) {
                    info!(user = %me, name = %e.name, "seat session found by name");
                    s.seat_sessions.insert(me, e.session_id.clone());
                }
                let set: HashSet<String> = e.friends.iter().map(|n| users::ticket_user_id(n)).collect();
                if friends.get(&uid) != Some(&set) {
                    s.pending_social = true;
                }
                friends.insert(uid, set);
            }
            s.friends = Some(friends);
            let ready: Vec<StreamKey> = s.friend_wait.keys().copied().filter(|k| !s.awaits_roster(*k)).collect();
            for k in ready {
                s.friend_wait.remove(&k);
                sends.push((k, Out::Message(s.friend_snapshot(k))));
            }
            if s.pending_social {
                // Presence views changed too: resend every presence subscriber its snapshot.
                let subs: Vec<StreamKey> = s.streams.iter().filter(|(_, st)| st.kind == Kind::Presences).map(|(k, _)| *k).collect();
                for k in subs {
                    sends.push((k, Out::Message(s.presence_snapshot(k))));
                }
            }
            s.flush(sends);
        })
    }

    /// Lobby counts per matchmaking config (for the seat roster and status).
    pub fn counts(&self) -> BTreeMap<String, ModeCounts> {
        self.run(|s, _| s.mm.counts())
    }

    /// Every live lobby, and how many search outside them, for the seat server's list. Members without a seat session
    /// or a name (a development sign-in) are left out.
    pub fn listing(&self) -> Listing {
        self.run(|s, _| {
            let ms = |t: f64| (t * 1000.0) as u64;
            let member = |uid: &str, players: usize| ListedMember {
                session: s.seat_sessions.get(uid).cloned(),
                name: s.users.name(uid).map(str::to_owned),
                players,
            };
            let mut live: Vec<&Lobby> = s.mm.lobbies.values().collect();
            live.sort_by(|a, b| a.created.total_cmp(&b.created).then(a.id.cmp(&b.id)));
            let lobbies = live
                .iter()
                .map(|l| ListedLobby {
                    kind: match &l.room {
                        Some(room) => s.rules.room_kind(&l.mode, &Fields::decode(&room.attributes).unwrap_or_default()),
                        None => s.rules.lobby_kind(&l.mode),
                    },
                    // A room whose matches only its game's word tells of ([`Room::shut_since`]) is open to the server.
                    state: match &l.room {
                        Some(room) if l.state == LobbyState::Open && room.shut_since.is_some() => LobbyState::InEvent,
                        Some(room) if l.state == LobbyState::Open && room.reopened_at.is_some() => LobbyState::Intermission,
                        _ => l.state,
                    },
                    capacity: l.capacity,
                    members: l
                        .seats
                        .iter()
                        .map(|x| member(x.uid(), x.players))
                        .filter(|m| m.session.is_some() || m.name.is_some())
                        .collect(),
                    started_at: l.event_started_at.filter(|_| l.state == LobbyState::InEvent).or(l.room.as_ref().and_then(|r| r.shut_since)).map(ms),
                    ended_at: l.event_ended_at.or(l.room.as_ref().and_then(|r| r.reopened_at)).map(ms),
                    course: if l.state == LobbyState::InEvent { l.rules.course() } else { None },
                })
                .collect();
            let seated: HashSet<&str> = live.iter().flat_map(|l| l.seats.iter().map(|x| x.uid())).collect();
            let searching: BTreeMap<&str, usize> =
                s.mm.tickets.values().filter(|t| t.lobby.is_none() && !seated.contains(t.uid())).map(|t| (t.uid(), t.players)).collect();
            Listing { lobbies, searching: searching.into_iter().map(|(uid, n)| member(uid, n)).collect() }
        })
    }

    /// Voice relay: the user id a voice subscribe's seat
    /// ticket names, checked exactly like a sign-in's ticket. `None`: refuse the subscribe.
    pub fn voice_user(&self, ticket: &str) -> Option<String> {
        self.run(|s, now| {
            let key = match &s.players {
                Some(players) => players.sign_in(ticket, None).ok()?.key,
                None if ticket.starts_with(&format!("{}.", ticket::prefix())) => s.ticket_name(ticket, now).ok()?.0,
                None => return None,
            };
            Some(users::ticket_user_id(&key)).filter(|uid| !s.banned.contains(uid))
        })
    }

    /// Bans made here (name spoofing) that the seat server has not confirmed: deliver them
    /// (`POST /seat/v1/lobby/bans`), then call [`Core::bans_delivered`].
    pub fn pending_bans(&self) -> Vec<BanReport> {
        self.run(|s, _| s.ban_outbox.clone())
    }

    /// The seat server has these bans now.
    pub fn bans_delivered(&self, delivered: &[BanReport]) {
        self.run(|s, _| s.ban_outbox.retain(|b| !delivered.contains(b)))
    }

    /// Bans to deliver that an earlier process made and could not (its queue file): enforced
    /// from now, delivered with the rest.
    pub fn requeue_bans(&self, bans: Vec<BanReport>) {
        self.run(|s, _| {
            for b in bans {
                s.note_ban(&b);
                if !s.ban_outbox.contains(&b) {
                    s.ban_outbox.push(b);
                }
            }
            s.ban_signal.notify_one();
        })
    }

    /// Notified when a sign-in waits for the roster (its first friend-users answer): sync the roster now.
    pub fn roster_signal(&self) -> Arc<tokio::sync::Notify> {
        self.run(|s, _| s.roster_signal.clone())
    }

    /// Notified whenever a ban is made: deliver [`Core::pending_bans`] now.
    pub fn ban_signal(&self) -> Arc<tokio::sync::Notify> {
        self.run(|s, _| s.ban_signal.clone())
    }

    /// The seat server's bans in force: profile names, and addresses with the time (seconds
    /// since 1970) each ban ends. Replaces what the Core enforced before (a ban the admin lifted
    /// is lifted here too), except the bans still waiting in [`Core::pending_bans`]. A profile
    /// banned by this list while it is connected is dropped like one the Core banned itself.
    pub fn set_bans(&self, names: &[String], ips: &[(String, u64)]) {
        self.run(|s, now| {
            let before = std::mem::take(&mut s.banned);
            s.banned = names.iter().map(|n| users::ticket_user_id(n)).collect();
            s.banned_ips = ips
                .iter()
                .filter_map(|(ip, until)| Some((ip.parse::<std::net::IpAddr>().ok()?.to_canonical(), *until as f64)))
                .filter(|(_, until)| now < *until)
                .collect();
            for b in s.ban_outbox.clone() {
                s.note_ban(&b);
            }
            let mut sends = Sends::new();
            let new: Vec<String> = s.banned.difference(&before).cloned().collect();
            for uid in new {
                s.expel(&uid, now, &mut sends);
            }
            s.flush(sends);
        })
    }

    /// Voice relay: may `a` see `b`'s camera? Mutual friends, as the seat
    /// roster last named them (everyone in a dev lobby without a roster).
    pub fn voice_friends(&self, a: &str, b: &str) -> bool {
        self.run(|s, _| s.are_friends(a, b))
    }

    /// Voice relay: the room `uid` is seated in and every member's
    /// user id (seat order). `None`: not in a lobby, in a matchmade lobby (no voice there), or
    /// the lobby is still gathering (nobody has been sent into it yet).
    pub fn voice_room(&self, uid: &str) -> Option<VoiceRoom> {
        self.run(|s, _| {
            // a player may sit under the short form of the id its seat ticket names
            let lobby = s.mm.lobby_of(uid).or_else(|| s.seated_as(uid).iter().find_map(|u| s.mm.lobby_of(u))).and_then(|id| s.mm.lobbies.get(&id))?;
            if lobby.state == LobbyState::Gathering || lobby.room.is_none() {
                return None;
            }
            Some(VoiceRoom { lobby: lobby.id, members: lobby.seats.iter().map(|x| x.uid().to_owned()).collect() })
        })
    }
}

/// One lobby as the voice relay sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceRoom {
    pub lobby: LobbyId,
    /// User ids (uuid strings); the account id is [`crate::social::account_id`].
    pub members: Vec<String>,
}

impl State {
    fn flush(&mut self, mut sends: Sends) {
        sends.extend(std::mem::take(&mut self.deferred_sends));
        if std::mem::take(&mut self.pending_social) {
            let subs: Vec<StreamKey> = self.streams.iter()
                .filter(|(k, s)| s.kind == Kind::FriendUsers && !self.friend_wait.contains_key(k)).map(|(k, _)| *k).collect();
            for k in subs {
                sends.push((k, Out::Message(self.friend_snapshot(k))));
            }
        }
        for (key, out) in sends {
            let end = matches!(out, Out::End { .. });
            if let Some(st) = self.streams.get(&key) {
                // Diagnostics, off unless RUST_LOG names it (e.g. info,session_out=debug): what a KeepUserSession
                // stream is sent, to see which listen an intermission's players wait on.
                if st.kind == Kind::KeepUserSession && tracing::enabled!(target: "session_out", tracing::Level::DEBUG) {
                    let user = self.caller(key).map(|u| short_user(&u)).unwrap_or_else(|| "-".into());
                    match &out {
                        Out::Message(b) => tracing::debug!(target: "session_out", conn = key.0, stream = key.1, %user,
                                                           bytes = b.len(), paths = %paths_in(b), "session out"),
                        _ => tracing::debug!(target: "session_out", conn = key.0, stream = key.1, %user, "session out: end"),
                    }
                }
                if let Out::Message(b) = &out {
                    trace_body("out", key, &st.path, b);
                }
                let _ = st.out.send(out);
            }
            if end {
                self.streams.remove(&key);
            }
        }
    }

    /// The user ids online now: signed in on a connection, or named by the token of an open stream or by a ticket or
    /// seat held (a game that outlived a restart of the lobby never signs in again).
    fn online(&self) -> HashSet<&str> {
        let streams = self.streams.values().filter_map(|s| s.user.as_deref());
        let held = self.mm.tickets.values().map(|t| t.uid()).chain(self.session_user.values().map(String::as_str));
        self.conn_user.values().map(String::as_str).chain(streams).map(users::tail).chain(held).collect()
    }

    /// The user id (tail) a connection is: signed in on it, else one of its KeepUserSession streams' user.
    fn conn_uid(&self, conn: ConnId) -> Option<String> {
        self.conn_user
            .get(&conn)
            .map(|u| users::tail(u).to_owned())
            .or_else(|| self.session_user.iter().find(|(k, _)| k.0 == conn).map(|(_, u)| u.clone()))
            .or_else(|| self.streams.iter().find(|(k, _)| k.0 == conn).and_then(|(_, st)| st.user.as_deref()).map(|u| users::tail(u).to_owned()))
    }

    /// Whether a user relays through TURN: one of its connections' addresses has a live allocation.
    fn relayed(&self, uid: &str) -> bool {
        self.conn_ip.iter().any(|(c, ip)| self.relays.contains_key(ip) && self.conn_uid(*c).as_deref() == Some(uid))
    }

    /// One "host quality" line per member of a lobby, at `event`.
    fn log_host_quality(&self, lobby_id: LobbyId, event: &str, now: f64) {
        let Some(lobby) = self.mm.lobbies.get(&lobby_id) else { return };
        let host = lobby.mesh_host().map(|h| h.join_seq);
        for seat in &lobby.seats {
            let uid = users::tail(seat.uid());
            let q = self.quality.get(uid).and_then(|q| q.summary(now));
            info!(lobby = %lobby_id, mode = %lobby.mode, event, user = %&uid[..uid.len().min(8)], join_seq = seat.join_seq,
                  mesh_host = host == Some(seat.join_seq), relay = self.relayed(uid), numbers = %crate::quality::shown(q.as_ref()),
                  "host quality");
        }
    }

    /// `[lobby.policy] host_by_connection`: at a matchmade lobby's first assignment (nothing written in it yet), the
    /// join places in the order of [`crate::quality::host_order`], so the game's mesh host (the lowest `upcsid` =
    /// `join_seq`) is the steadiest connection. Late joins and rooms keep their order.
    fn choose_host(&mut self, lobby_id: LobbyId, now: f64) {
        if !self.mm.policy.host_by_connection {
            return;
        }
        let members: Vec<(String, Option<crate::quality::Summary>, bool)> = {
            let Some(lobby) = self.mm.lobbies.get(&lobby_id) else { return };
            if lobby.room.is_some() || !lobby.fills || !lobby.docs.is_empty() {
                return;
            }
            let mut seats: Vec<&crate::lobbies::Seat> = lobby.seats.iter().collect();
            seats.sort_by_key(|s| s.join_seq);
            seats
                .iter()
                .map(|s| {
                    let uid = users::tail(s.uid()).to_owned();
                    let q = self.quality.get(&uid).and_then(|q| q.summary(now));
                    let relayed = self.relayed(&uid);
                    (s.uid().to_owned(), q, relayed)
                })
                .collect()
        };
        let order = crate::quality::host_order(&members);
        if order.iter().zip(&members).all(|(a, (b, _, _))| a == b) {
            return;
        }
        let lobby = self.mm.lobbies.get_mut(&lobby_id).expect("exists");
        let mut seqs: Vec<u64> = lobby.seats.iter().map(|s| s.join_seq).collect();
        seqs.sort_unstable();
        for (uid, seq) in order.iter().zip(seqs) {
            if let Some(seat) = lobby.seats.iter_mut().find(|s| s.uid() == uid) {
                seat.join_seq = seq;
            }
        }
        let first = order.first().map(|u| users::tail(u).chars().take(8).collect::<String>()).unwrap_or_default();
        info!(lobby = %lobby_id, mode = %lobby.mode, host = %first, "mesh host chosen by connection");
    }

    /// The caller's user resource: signed in on this connection, else the bearer token.
    /// (See also [`short_user`] and [`paths_in`], for the `session_out` diagnostics.)
    fn caller(&self, key: StreamKey) -> Option<String> {
        self.conn_user
            .get(&key.0)
            .cloned()
            .or_else(|| self.streams.get(&key).and_then(|s| s.user.clone()))
            // A Gamesync connection whose bearer no longer resolves (expired or refreshed token) still
            // carries this user's KeepUserSession stream: its writes must not be dropped (audit 4).
            .or_else(|| self.session_user.iter().find(|(k, _)| k.0 == key.0).map(|(_, uid)| format!("tenants/current/users/{uid}")))
    }

    /// Does a valid token of ours name a player here? Where seat tickets are required, only a token minted for a
    /// ticket sign-in (it carries the ticket's name) does; any other was never proven by a ticket.
    fn accepted(&self, v: &Verified) -> bool {
        !self.cfg.require_ticket || v.name.as_deref().is_some_and(|n| !n.trim().is_empty())
    }

    /// What a token of ours would say of this signed-in player.
    fn verified(&self, sub: String) -> Verified {
        let (name, key) = (self.users.name(&sub).map(str::to_owned), self.users.own_key(&sub).map(str::to_owned));
        Verified { sub, aud: Audience::Npln, name, key }
    }

    /// What a token of ours says of its player, for a lobby that started since.
    fn recall(&mut self, uid: &str, v: &Verified) {
        if let Some(name) = v.name.as_deref().filter(|_| self.users.name(uid).is_none()) {
            self.users.set_name(uid, name);
        }
        if let Some(key) = v.key.as_deref().filter(|_| self.users.own_key(uid).is_none()) {
            self.users.set_key(uid, key);
        }
    }

    /// `uid` proved itself from `ip` now.
    fn prove(&mut self, uid: &str, ip: std::net::IpAddr, now: f64) {
        let ips = self.proven.entry(uid.to_owned()).or_default();
        ips.insert(ip.to_canonical(), now);
        if ips.len() > 8 {
            if let Some(oldest) = ips.iter().min_by(|a, b| a.1.total_cmp(b.1)).map(|(ip, _)| *ip) {
                ips.remove(&oldest);
            }
        }
    }

    /// Has `uid` (or the user it is the short form of) proved itself from `ip` lately?
    fn proven_from(&self, uid: &str, ip: std::net::IpAddr, now: f64) -> bool {
        let ip = ip.to_canonical();
        self.proven.iter().any(|(u, ips)| users::same_user(u, uid) && ips.get(&ip).is_some_and(|at| now - at < PROVEN_SECS))
    }

    /// The users that proved themselves from `ip` lately.
    fn proven_at(&self, ip: std::net::IpAddr, now: f64) -> Vec<String> {
        let ip = ip.to_canonical();
        self.proven.iter().filter(|(_, ips)| ips.get(&ip).is_some_and(|at| now - at < PROVEN_SECS)).map(|(u, _)| u.clone()).collect()
    }

    fn scope_of(&self, uid: &str) -> Scope {
        self.mm.lobby_of(uid).map_or_else(|| Scope::Solo(uid.to_owned()), Scope::Lobby)
    }

    /// The ids a player with the seat-ticket id `uid` holds tickets or seats under: `uid` itself or its short form.
    fn seated_as(&self, uid: &str) -> Vec<String> {
        let mut ids: Vec<String> = self.mm.tickets.values().map(|t| t.uid()).filter(|u| users::same_user(u, uid)).map(str::to_owned).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The lobby a Gamesync connection of `uid` is for: the one it was bound to while the user sits there, else
    /// bound now. Among several seats (a main and a side session), the one without an open KeepUserSession
    /// stream is the one this connection was opened for (the newest such, else the newest seat).
    fn bind_gamesync(&mut self, conn: ConnId, uid: &str) -> Option<LobbyId> {
        if let Some(l) = self.gs_conns.get(&conn).copied() {
            if self.mm.lobbies.get(&l).is_some_and(|l| l.seat(uid).is_some()) {
                return Some(l);
            }
        }
        let seats = self.mm.seats_of(uid);
        let newest = |it: &mut dyn Iterator<Item = &(LobbyId, bool, f64)>| it.max_by(|a, b| a.2.total_cmp(&b.2)).map(|s| s.0);
        let lobby = match seats.len() {
            0 => None,
            1 => Some(seats[0].0),
            _ => newest(&mut seats.iter().filter(|s| !s.1)).or_else(|| newest(&mut seats.iter())),
        };
        match lobby {
            Some(l) => {
                if seats.len() > 1 {
                    info!(conn, user = %uid, lobby = %l, seats = seats.len(), "gamesync connection bound to a session");
                }
                self.gs_conns.insert(conn, l);
            }
            None => {
                self.gs_conns.remove(&conn);
            }
        }
        lobby
    }

    fn lobby_mut(&mut self, scope: &Scope) -> Option<&mut Lobby> {
        match scope {
            Scope::Lobby(id) => self.mm.lobbies.get_mut(id),
            Scope::Solo(uid) => self.solos.get_mut(uid),
        }
    }

    /// The solo space of an unseated user, created on first use.
    fn ensure_solo(&mut self, uid: &str, now: f64) {
        if !self.solos.contains_key(uid) {
            let user = format!("tenants/current/users/{uid}");
            let ussid = self.users.number(uid);
            self.solos.insert(uid.to_owned(), Lobby::solo(&user, ussid, now));
        }
    }

    /// Rate-limit subject: the caller's user id, else its IP.
    fn subject(&self, key: StreamKey) -> String {
        self.session_user
            .get(&key)
            .cloned()
            .or_else(|| self.caller(key).map(|u| users::tail(&u).to_owned()))
            .unwrap_or_else(|| self.streams.get(&key).map_or_else(String::new, |s| format!("ip:{}", s.peer)))
    }

    fn unary(&mut self, key: StreamKey, path: &str, body: &[u8], now: f64, sends: &mut Sends) {
        // Sign-in is limited per IP (no user yet); everything else per user.
        let subject = if matches!(path, AUTH_SIGN_IN | AUTH_ISSUE) {
            self.streams.get(&key).map_or_else(String::new, |s| format!("ip:{}", s.peer))
        } else {
            self.subject(key)
        };
        let rule = unary_rule(path);
        if !self.limiter.allow(rule, &subject, now) {
            warn!(%subject, path, ?rule, "rate limited");
            sends.push((key, exhausted(path.rsplit('/').next().unwrap_or(path))));
            return;
        }
        // Where tickets are required, nothing but signing in (and the answers the game ignores) is answered for a
        // connection without a signed-in player: no state read or changed for nobody (2026-12-14).
        let open_to_all = matches!(path, AUTH_SIGN_IN | AUTH_ISSUE | AUTH_REFRESH | GS_ISSUE_TOKEN | GS_REFRESH_TOKEN | LATENCY_SERVERS)
            || STUBS.contains(&path)
            || EMPTY_OK.contains(&path);
        if self.cfg.require_ticket && !open_to_all && self.caller(key).is_none() {
            warn!(peer = ?self.streams.get(&key).map(|s| s.peer), path, "call without a signed-in player: refused");
            sends.push((key, Out::status(code::UNAUTHENTICATED, "sign in first")));
            return;
        }
        let mut after = Sends::new(); // what follows the answer
        let mut game_answer = match self.caller(key) {
            Some(user)
                if path.contains(".leaderboard.")
                    || path.contains(".appconfig.")
                    || matches!(path, GET_STORED | COMMIT_STORED | ISSUE_UPLOAD | ISSUE_ATTACHMENT | BULK_ISSUE_ATTACHMENT) =>
            {
                self.rules.call(path, users::tail(&user), self.users.name(&user), body, now)
            }
            _ => None,
        };
        let reply = match path {
            AUTH_SIGN_IN => self.sign_in(key, body, now),
            AUTH_ISSUE => self.issue_token(key, body, now),
            AUTH_REFRESH => self.refresh_token(key, body, now),
            DELEGATION => self.delegation(key, body, now),
            GS_ISSUE_TOKEN | GS_REFRESH_TOKEN => self.gamesync_token(key, body, now, sends),
            USER_EXTERNAL_IDS => Ok(self.user_external_ids(key, body, now)),
            GS_GET_DOCUMENT => Ok(self.get_document(key, body, now)),
            GS_CREATE_ROUND => self.create_round(key, body, now, sends),
            GS_LIST_DOCUMENTS => Ok(self.list_documents(key, body, now)),
            SEND_MESSAGE => Ok(self.relay_message(key, body, now, sends)),
            SEND_ACK => Ok(self.relay_ack(key, body, now, sends)),
            GS_WRITE_DOCUMENTS => self.write_documents(key, body, now, sends),
            MM_CREATE => self.create_ticket(key, body, now, sends),
            MM_CANCEL => {
                let first = self.rules.cancelled_search_status().is_some();
                self.cancel_ticket(key, body, now, if first { &mut *sends } else { &mut after });
                Ok(Vec::new())
            }
            LATENCY_SERVERS => Ok(match (std::env::var(msgs::latency_server_env()), self.rules.latency_region()) {
                (Err(_), Some(region)) => msgs::latency_server(region, &self.cfg.public_host, self.cfg.turn_port),
                (spec, _) => msgs::latency_servers(spec.ok().as_deref()),
            }),
            ICE_SERVER_SET => Ok(msgs::ice_server_set(&self.cfg.public_host, self.cfg.turn_port, now as u64)),
            ROOM_CREATE => self.room_create(key, body, now),
            ROOM_CANCEL => {
                self.room_cancel(key, body, now, sends);
                Ok(Vec::new())
            }
            ALIAS_CREATE => self.alias_create(key, body, now),
            ALIAS_GET => self.alias_get(key, body, now),
            SESSION_GET => self.session_get(body, now),
            SESSION_BATCH_GET => Ok(self.session_batch_get(key, body, now)),
            SESSION_QUERY => Ok(self.session_query(key, body, now)),
            SESSION_JOIN => self.session_join(key, body, now, sends),
            p if game_answer.is_some() => {
                debug!(path = p, user = %subject, "the game's rules answer");
                game_answer.take().unwrap().map_err(|(status, why)| Out::status(status, why))
            }
            p if STUBS.contains(&p) => {
                info!(path = p, user = %subject, bytes = body.len(), body = %body.iter().take(64).map(|b| format!("{b:02x}")).collect::<String>(), "stub call");
                Ok(Vec::new())
            }
            BULK_GET => {
                let game = self.caller(key).and_then(|u| self.games.get(users::tail(&u)).copied());
                let mut names = msgs::bulk_get_names(body).unwrap_or_default();
                names.truncate(caps::BATCH_NAMES);
                if names.is_empty() {
                    Err(Out::status(code::INVALID_ARGUMENT, "no documents requested"))
                } else {
                    for name in &names[..names.len() - 1] {
                        sends.push((key, Out::Message(msgs::bulk_get_result(name, &self.rules.stored_document(name, game)))));
                    }
                    let last = &names[names.len() - 1];
                    Ok(msgs::bulk_get_result(last, &self.rules.stored_document(last, game)))
                }
            }
            p if EMPTY_OK.contains(&p) => {
                if p.contains(".messaging.") {
                    info!(path = p, user = %subject, body = %body.iter().map(|b| format!("{b:02x}")).collect::<String>(), "message");
                }
                Ok(Vec::new())
            }
            // An empty OK is fatal for any answer the game validates with an abort:
            // anything new is refused, and logged so it can be implemented.
            _ => {
                warn!(path, user = %subject, bytes = body.len(), body = %body.iter().take(64).map(|b| format!("{b:02x}")).collect::<String>(), "unimplemented unary call");
                Err(Out::status(code::UNIMPLEMENTED, "not implemented by this server"))
            }
        };
        match reply {
            Ok(message) => {
                sends.push((key, Out::Message(message)));
                sends.push((key, Out::ok()));
            }
            Err(end) => sends.push((key, end)),
        }
        sends.extend(after);
    }

    // ---- auth -------------------------------------------------------------------------------

    /// Messaging `SendMessage {1 sender, 2 repeated recipient, 3 Message, 4 request id}` (invites, kicks,
    /// duplicate sign-ins): delivered to each recipient's open `RecvMessage` stream(s). A game may shorten user
    /// ids, so a recipient matches a user whose id starts with it; "current" is
    /// the sender. Delivered on the sender's own connection only where the game's rules say so
    /// ([`crate::GameRules::own_messages_return`]); nothing is kept for a recipient without an open inbox.
    fn relay_message(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Vec<u8> {
        let sender = self.caller(key).unwrap_or_default();
        let sender_id = msgs::user_resource_uid(&sender).unwrap_or("").to_owned();
        if sender_id.is_empty() {
            warn!(peer = ?self.streams.get(&key).map(|s| s.peer), "message without a signed-in sender: dropped");
            return Vec::new();
        }
        let message = crate::wire::bytes_field(body, 3).ok().flatten().unwrap_or(&[]).to_vec();
        let request_id = crate::wire::str_field(body, 4).ok().flatten().unwrap_or_default();
        let received = msgs::received_message(&message, &sender, &request_id, now as u64);
        let kind = msgs::texts(&message).into_iter().last().unwrap_or_default();
        let mut delivered = 0;
        for recipient in crate::wire::repeated_bytes(body, 2).unwrap_or_default() {
            let Ok(recipient) = std::str::from_utf8(recipient) else { continue };
            delivered += self.deliver(key, &sender_id, recipient, &received, sends);
        }
        info!(from = %sender_id, kind = %kind, delivered, "message relayed");
        Vec::new()
    }

    /// Messaging `SendAck {1 user, 2 Ack{1 message id, 2 the message's sender}, 3 request id}`: a client's receipt for
    /// a message of its inbox, delivered to the inboxes of the one who sent that message, which may be waiting for it.
    fn relay_ack(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Vec<u8> {
        let from = self.caller(key).unwrap_or_default();
        let from_id = msgs::user_resource_uid(&from).unwrap_or("").to_owned();
        let ack = crate::wire::bytes_field(body, 2).ok().flatten().unwrap_or(&[]);
        let to = crate::wire::str_field(ack, 2).ok().flatten().unwrap_or_default();
        if from_id.is_empty() || to.is_empty() {
            warn!(peer = ?self.streams.get(&key).map(|s| s.peer), "receipt without a signed-in user or a sender: dropped");
            return Vec::new();
        }
        let request_id = crate::wire::str_field(body, 3).ok().flatten().unwrap_or_default();
        let received = msgs::received_ack(ack, &from, &request_id, now as u64);
        let delivered = self.deliver(key, &from_id, &to, &received, sends);
        debug!(from = %from_id, delivered, "receipt relayed");
        Vec::new()
    }

    /// Send `received` to the open inboxes of the user resource `recipient`, as far as the player `sender_id` (whose
    /// call is `key`) may reach it. Returns how many.
    fn deliver(&self, key: StreamKey, sender_id: &str, recipient: &str, received: &[u8], sends: &mut Sends) -> usize {
        let own = self.rules.own_messages_return();
        // Who may get it: the sender's own other sessions, players it sits with, and its mutual friends.
        let sits_with = |other: &str| self.mm.lobbies.values().any(|l| l.seat(sender_id).is_some() && l.seat(other).is_some());
        let may_reach = |other: &str| users::same_user(other, sender_id) || sits_with(other) || self.are_friends(sender_id, other);
        let want = match recipient.rsplit('/').next().unwrap_or("") {
            "current" => sender_id,
            id => id,
        };
        // A whole id or a game's short form of one: never a few characters that start many players' ids.
        if !(want.len() >= users::SHORT_ID_MIN && users::is_user_id(want)) {
            warn!(from = %sender_id, recipient = %want.chars().take(40).collect::<String>(), "message to no one player's id: dropped");
            return 0;
        }
        let mut to: Vec<StreamKey> = Vec::new();
        for (k, s) in &self.streams {
            let id = s.user.as_deref().and_then(msgs::user_resource_uid).unwrap_or("");
            // not back to the sending client by default (its "signin" message looks for its other sessions)
            if s.kind == Kind::Inbox && (own || k.0 != key.0) && !id.is_empty() && id.starts_with(want) && may_reach(id) {
                to.push(*k);
            }
        }
        let delivered = to.len();
        sends.extend(to.into_iter().map(|k| (k, Out::Message(received.to_vec()))));
        delivered
    }

    fn sign_in(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let req = msgs::parse_sign_in(body, self.rules.default_tenant()).map_err(|e| Out::status(code::INVALID_ARGUMENT, e.to_string()))?;
        let (user, access, refresh) = self.authenticate(key, &req.tenant, &req.token.unwrap_or_default(), None, now)?;
        Ok(msgs::sign_in_response(&user, &access, &refresh, self.tokens.ttl()))
    }

    /// Auth `IssueToken`: a signed-in game asks for a new token with its account's ticket (Star Fox, before its next
    /// match). The same checks as a sign-in, and the user it names must be the ticket's: the game takes the user of
    /// the answer as its own.
    fn issue_token(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let req = msgs::parse_issue_token(body).ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "a user and its account token are needed"))?;
        let (user, access, refresh) = self.authenticate(key, users::tenant(&req.user), &req.token, Some(users::tail(&req.user)), now)?;
        Ok(msgs::issue_token_response(&user, &access, &refresh, self.tokens.ttl()))
    }

    /// Whose token this is, and its seat session: a seat ticket's, or what the game's own program says. `None`: a local
    /// test's, where nobody has to prove who it is.
    fn proven_by(&self, key: StreamKey, token: &str, now: f64) -> Result<Option<(Known, Option<String>)>, Out> {
        if let Some(players) = &self.players {
            let peer = self.streams.get(&key).map(|s| s.peer);
            let known = players.sign_in(token, peer).map_err(|why| {
                info!(?peer, "sign-in refused: {why}");
                Out::status(code::UNAUTHENTICATED, why)
            })?;
            // The program asks and answers by key: there is no other session.
            let session = known.key.clone();
            return Ok(Some((known, Some(session).filter(|k| !k.is_empty()))));
        }
        if token.starts_with(&format!("{}.", ticket::prefix())) {
            let (name, sid) = self.ticket_name(token, now)?;
            return Ok(Some((Known { key: name.clone(), name }, sid)));
        }
        if self.cfg.require_ticket {
            return Err(Out::status(code::UNAUTHENTICATED, format!("sign in through the {} mod", product::get().name)));
        }
        Ok(None)
    }

    /// Sign the connection in as the player of `token` ([`Self::proven_by`]), who must be `expected` when given. Answers
    /// (user resource, access token, refresh token).
    fn authenticate(&mut self, key: StreamKey, tenant: &str, token: &str, expected: Option<&str>, now: f64) -> Result<(String, String, String), Out> {
        let (uid, known, sid) = if let Some((known, sid)) = self.proven_by(key, token, now)? {
            let name = &known.name;
            if !visible_name(name) || known.key.is_empty() {
                warn!(name_len = name.len(), peer = ?self.streams.get(&key).map(|s| s.peer), "sign-in refused: a ticket without a visible name");
                return Err(Out::status(code::UNAUTHENTICATED, "a profile name is needed"));
            }
            // The game's rules may sign its players in under the short form of the seat-ticket id (a game that
            // keeps fewer characters of a user id): the same player as the seat-ticket id everywhere here.
            let uid = self.rules.user_id(tenant, &users::ticket_user_id(&known.key));
            if self.is_banned(&uid) || self.ip_banned(key, now) {
                warn!(user = %uid, name = %name, peer = ?self.streams.get(&key).map(|s| s.peer), "sign-in refused (banned)");
                return Err(Out::status(code::PERMISSION_DENIED, ban_message()));
            }
            (uid, Some(known), sid)
        } else {
            (users::legacy_user(if token == users::second_local_token() { 2 } else { 1 }), None, None)
        };
        let name = known.as_ref().map(|k| &k.name);
        if let Some(expected) = expected.filter(|e| *e != uid) {
            warn!(user = %uid, %expected, "token refused: the ticket is another player's");
            // One player's ticket offered as another player's: a client claiming to be someone else.
            if let Some(known) = known.as_ref().filter(|_| !users::same_user(expected, &uid)) {
                let mut sends = Sends::new();
                self.ban_impersonator(key, Some(&known.key), &uid, expected, "Auth IssueToken", now, &mut sends);
                self.deferred_sends.extend(sends);
                return Err(Out::status(code::PERMISSION_DENIED, ban_message()));
            }
            return Err(Out::status(code::PERMISSION_DENIED, "the account token is another user's"));
        }
        // A player kicked for flooding signs in again only when its timeout ends (its address was the sign-in's subject).
        if let Some(left) = self.flood.timed_out(&uid, now) {
            warn!(user = %uid, name = ?name, mins_left = (left / 60.0).ceil() as u64, "sign-in refused (timed out for flooding)");
            return Err(Out::status(8, flood_message(left)));
        }
        if let Some(sid) = sid {
            self.seat_sessions.insert(uid.clone(), sid);
        }
        let user = format!("{tenant}/users/{uid}");
        let number = self.users.number(&uid);
        let own_key = known.as_ref().and_then(Known::own_key);
        if let Some(known) = &known {
            self.users.set_name(&uid, &known.name);
        }
        if let Some(own_key) = own_key {
            self.users.set_key(&uid, own_key);
        }
        let token = || self.tokens.mint_named(&user, name.map(String::as_str), own_key, Audience::Npln, now as u64);
        let (access, refresh) = (token(), token());
        let new_online = !self.conn_user.values().any(|u| *u == user);
        self.conn_user.insert(key.0, user.clone());
        if let Some(ip) = self.streams.get(&key).map(|s| s.peer) {
            self.prove(&uid, ip, now);
        }
        info!(user = %uid, name = ?name, number, "signed in");
        if new_online {
            self.pending_social = true;
        }
        Ok((user, access, refresh))
    }

    /// GameSessionService `IssueUserDelegationToken`: a follower's token to follow its leader. The
    /// request names two user resources (fields 2 and 3: which is which isn't traced); the one that
    /// isn't the caller is taken as the leader. Nothing is bound here: the leader binds the follower by presenting
    /// the token ([`Self::group_strings`]), and only the leader named may.
    fn delegation(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let user = self.caller(key).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "sign in again"))?;
        let me = users::tail(&user).to_owned();
        let named: Vec<Option<String>> = [2u32, 3].iter().map(|n| crate::wire::str_field(body, *n).ok().flatten()).collect();
        let leader = named
            .iter()
            .flatten()
            .filter_map(|r| msgs::user_resource_uid(r))
            .map(|u| if u == "current" { me.as_str() } else { u })
            .find(|u| *u != me)
            .map(str::to_owned);
        let actions = crate::wire::bytes_field(body, 5).ok().flatten().filter(|a| !a.is_empty()).map(<[u8]>::to_vec).unwrap_or_else(|| vec![1]);
        let token = self.groups.issue(&me, leader.as_deref(), now);
        info!(follower = %me, leader = ?leader, named = ?named, "delegation issued");
        Ok(msgs::delegation_response(&named, &actions, &token))
    }

    /// A game-supplied string list (ticket, join, room creation): logged (the group flow is still
    /// being learned), and our delegation tokens in it bind their followers to the caller (the leader's consent),
    /// unless a token's request named another leader.
    fn group_strings(&mut self, uid: &str, body: &[u8], field: u32, what: &'static str, now: f64) {
        let strings: Vec<String> = crate::wire::repeated_bytes(body, field)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|b| std::str::from_utf8(b).ok().map(str::to_owned))
            .collect();
        if strings.is_empty() {
            return;
        }
        let shown: Vec<String> = strings.iter().take(8).map(|s| s.chars().take(64).collect()).collect();
        info!(user = %uid, what, strings = ?shown, "game-supplied strings");
        for follower in self.groups.from_strings(uid, &strings, now) {
            info!(%follower, leader = %uid, via = "ticket", what, "group bound");
        }
    }

    /// What the game's own documents say about the writer's group ([`GameRules::group_write`]).
    fn group_writes(&mut self, writer: &str, writes: &[Write], now: f64) {
        for w in writes {
            let Write::Update { name, fields, .. } = w else { continue };
            match self.rules.group_write(name, fields) {
                Some(GroupWrite::Follow(leader)) => {
                    // The follower's own document: binds only to a leader that presented the follower's token.
                    let leader = users::tail(&leader).to_owned();
                    if leader.is_empty() {
                        continue;
                    }
                    match self.groups.follow(writer, &leader, now) {
                        Some(true) => info!(follower = %writer, %leader, via = "document", "group bound"),
                        Some(false) => {}
                        None => warn!(follower = %writer, %leader, "group document names a leader that never presented the follower's token: not bound"),
                    }
                }
                Some(GroupWrite::Leave) => {
                    if let Some(b) = self.groups.unbind(writer) {
                        info!(user = %writer, old_leader = %b.leader, "group left (document)");
                    }
                }
                None => {}
            }
        }
    }

    /// What names the party `uid` is in as far as a session of `mode` goes: the same for everyone in it. Where `mode`
    /// is a side session ([`GameRules::side_session`]), a party is the players who share a main session right now:
    /// they keep it while they search, and a bond may outlive it. Elsewhere it is the group ([`Groups`]).
    fn party_key(&self, uid: &str, mode: &str, now: f64) -> String {
        if !self.rules.side_session(mode) {
            return self.groups.key(uid, now);
        }
        self.main_session(uid).map_or_else(|| uid.to_owned(), |l| l.id.to_string())
    }

    /// The main session `uid` sits in, in a game with side sessions.
    fn main_session(&self, uid: &str) -> Option<&Lobby> {
        self.mm.lobbies.values().find(|l| !self.rules.side_session(&l.mode) && l.seat(uid).is_some())
    }

    /// The lobby where someone of `uid`'s party sits, if any (placement keeps a party together), for a search in
    /// `mode`.
    fn group_lobby(&self, uid: &str, mode: &str, now: f64) -> Option<(LobbyId, String)> {
        if !self.rules.side_session(mode) {
            return self.groups.others(uid, now).into_iter().find_map(|o| self.mm.lobby_of(&o).map(|l| (l, o)));
        }
        let party = self.main_session(uid)?.seats.iter().map(|s| s.uid()).filter(|o| *o != uid);
        // one `uid` still sits in is the session it leaves, not the one it looks for
        let seated = |o: &str| self.mm.lobbies.values().find(|l| self.rules.queue(&l.mode) == self.rules.queue(mode) && l.seat(o).is_some() && l.seat(uid).is_none());
        party.into_iter().find_map(|o| seated(o).map(|l| (l.id, o.to_owned())))
    }

    /// Auth `RefreshToken`: a new token for the same user. The user is proven by a token of ours in
    /// the request (the refresh token we issued) or by the call's bearer. No proof: UNAUTHENTICATED, and
    /// the game signs in again with its seat ticket.
    fn refresh_token(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        // Proof: an NPLN token of ours (never a Gamesync one: a Gamesync connection proves nothing about its
        // user — 2026-12-14, forged Gamesync tokens refreshed into NPLN tokens for made-up users), in the body or as
        // the call's bearer, or this connection's own ticket sign-in. Where tickets are required, the token must
        // carry its ticket's name.
        let npln = |v: &Verified| v.aud == Audience::Npln;
        let from_body = msgs::texts(body).into_iter().filter_map(|t| self.tokens.verify(&t, now as u64)).find(|v| npln(v) && self.accepted(v));
        let from_bearer = self
            .streams
            .get(&key)
            .filter(|s| s.aud == Some(Audience::Npln))
            .and_then(|s| s.user.clone())
            .map(|sub| self.verified(sub));
        let from_sign_in = self.conn_user.get(&key.0).cloned().map(|sub| self.verified(sub));
        let proof = if from_body.is_some() { "refresh token" } else if from_bearer.is_some() { "bearer" } else { "sign-in" };
        let Some(v) = from_body.or(from_bearer).or(from_sign_in).filter(|v| self.accepted(v)) else {
            warn!(peer = ?self.streams.get(&key).map(|s| s.peer), bytes = body.len(), "token refresh without a valid token: refused");
            return Err(Out::status(code::UNAUTHENTICATED, "sign in again"));
        };
        let user = v.sub.clone();
        let uid = users::tail(&user).to_owned();
        if self.is_banned(&uid) || self.ip_banned(key, now) {
            return Err(Out::status(code::PERMISSION_DENIED, ban_message()));
        }
        self.recall(&uid, &v);
        let token = || self.tokens.mint_named(&user, v.name.as_deref(), v.key.as_deref(), Audience::Npln, now as u64);
        let (access, refresh) = (token(), token());
        self.conn_user.insert(key.0, user.clone());
        if let Some(ip) = self.streams.get(&key).map(|s| s.peer) {
            self.prove(&uid, ip, now);
        }
        info!(user = %uid, proof, "token refreshed");
        Ok(msgs::refresh_token_response(&user, &access, &refresh, self.tokens.ttl()))
    }

    /// Display name from a seat ticket. Verified when keys are configured (always in
    /// production); a development lobby without keys reads the name unverified.
    fn ticket_name(&self, token: &str, now: f64) -> Result<(String, Option<String>), Out> {
        if self.cfg.ticket_keys.is_empty() && !self.cfg.require_ticket {
            return unverified_ticket_name(token).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "malformed seat ticket"));
        }
        self.verifier
            .verify(token, now as u64)
            .map(|c| (c.name, Some(c.sid).filter(|s| !s.is_empty())))
            .map_err(|e| Out::status(code::UNAUTHENTICATED, format!("seat ticket: {e}")))
    }

    /// Gamesync `IssueToken` / `RefreshToken`. The game opens its Gamesync connection without a bearer and names
    /// its user in the request (field 2): taken only from an address that user proved itself from (its ticket
    /// sign-in or NPLN token). A caller that names another user than its own is a client claiming to be
    /// someone else: banned. Anyone else gets an anonymous token that names nobody.
    fn gamesync_token(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Result<Vec<u8>, Out> {
        let caller = self.caller(key);
        let named = crate::wire::str_field(body, 2).ok().flatten().filter(|id| users::is_user_id(id));
        let peer = self.streams.get(&key).map(|s| s.peer);
        let user = match (&caller, &named) {
            (Some(c), Some(id)) if !users::same_user(users::tail(c), id) => {
                let me = users::tail(c).to_owned();
                let known_by = self.users.key(&me).map(str::to_owned);
                self.ban_impersonator(key, known_by.as_deref(), &me, id, "Gamesync IssueToken", now, sends);
                return Err(Out::status(code::PERMISSION_DENIED, ban_message()));
            }
            (Some(c), _) => Some(c.clone()),
            (None, Some(id)) => {
                let ip = peer.unwrap_or(std::net::IpAddr::from([0, 0, 0, 0]));
                if self.proven_from(id, ip, now) {
                    Some(format!("tenants/current/users/{id}"))
                } else {
                    // Refused, never banned: a bearer-less call says nothing of who sends it, and an address is shared
                    // (a house, a carrier NAT whose address moves between connections) by players who did nothing.
                    let here = self.proven_at(ip, now).len();
                    warn!(peer = ?peer, claimed = %id, signed_in_here = here, "gamesync token refused: the user never proved itself from this address");
                    return Err(Out::status(code::UNAUTHENTICATED, "sign in first"));
                }
            }
            (None, None) => None,
        };
        let subject = crate::wire::str_field(body, 1).ok().flatten().or_else(|| user.clone()).unwrap_or_default();
        let access = match &user {
            Some(u) => self.tokens.mint_named(u, self.users.name(u), self.users.own_key(u), Audience::Gamesync, now as u64),
            None => format!("{}-gamesync-anonymous-{}", product::get().id, now as u64),
        };
        if let Some(u) = &user {
            let uid = users::tail(u).to_owned();
            self.bind_gamesync(key.0, &uid);
        }
        Ok(msgs::gamesync_token_response(&subject, &access, self.tokens.ttl()))
    }

    /// UserService `QueryUserExternalIds` (asked by a game's host after NAT traversal to a peer):
    /// each asked user's network service account id, the one the mod gives the player from its gamertag
    /// ([`social::ticket_account_id`]). A game may cut user ids short, so an id also names the one
    /// signed-in user it is the start of; the user is echoed as asked (the game's lookup key). A user that isn't
    /// known is left out: the game then fails that peer alone.
    fn user_external_ids(&mut self, key: StreamKey, body: &[u8], now: f64) -> Vec<u8> {
        let caller = self.caller(key).map(|u| users::tail(&u).to_owned()).unwrap_or_default();
        let asked = msgs::external_id_users(body);
        info!(user = %caller, asked = asked.len(), body = %body.iter().take(512).map(|b| format!("{b:02x}")).collect::<String>(), "QueryUserExternalIds");
        let mut entries = Vec::new();
        for user in asked.into_iter().take(caps::BATCH_NAMES) {
            let id = match msgs::user_resource_uid(&user) {
                Some("current") => caller.clone(),
                Some(id) => id.to_owned(),
                None => continue,
            };
            let mut known: Vec<&str> =
                self.conn_user.values().map(|u| users::tail(u)).filter(|u| *u == id || (id.len() >= 8 && u.starts_with(&id))).collect();
            known.sort_unstable();
            known.dedup();
            let [uid] = known[..] else {
                warn!(asked = %id, matches = known.len(), "QueryUserExternalIds: not one signed-in user");
                continue;
            };
            // A player without a gamertag (a development token) has no name here: its id stands in, and matches
            // nothing the mod computes (the mod then derives its id from the display name).
            let (name, registered) = match self.users.name(uid) {
                Some(n) => (n.to_owned(), true),
                None => (uid.to_owned(), false),
            };
            let nsa = social::ticket_account_id(self.users.key(uid).unwrap_or(&name));
            info!(asked = %id, user = %uid, name = %name, registered, nsa = %format!("{nsa:016x}"), "external id");
            entries.push((user, nsa));
        }
        msgs::external_ids(&entries, now as u64)
    }

    // ---- Gamesync documents -----------------------------------------------------------------

    fn caller_scope(&mut self, key: StreamKey, now: f64) -> Option<Scope> {
        let uid = self
            .session_user
            .get(&key)
            .cloned()
            .or_else(|| self.caller(key).map(|u| users::tail(&u).to_owned()))?;
        // The connection's own session when it has one (a player with two seats), else wherever the user sits.
        let bound = self.gs_conns.get(&key.0).copied().filter(|l| self.mm.lobbies.get(l).is_some_and(|l| l.seat(&uid).is_some()));
        let scope = bound.map_or_else(|| self.scope_of(&uid), Scope::Lobby);
        if let Scope::Solo(uid) = &scope {
            self.ensure_solo(uid, now);
        }
        Some(scope)
    }

    fn get_document(&mut self, key: StreamKey, body: &[u8], now: f64) -> Vec<u8> {
        let name = crate::wire::str_field(body, 1).ok().flatten().unwrap_or_default();
        let Some(scope) = self.caller_scope(key, now) else { return Vec::new() };
        let (cfg, policy, rules) = (self.cfg.clone(), self.mm.policy.clone(), self.rules.clone());
        let Some(lobby) = self.lobby_mut(&scope) else { return Vec::new() };
        let doc = if name == GS_FIXED {
            Some(fixed_document(lobby, &cfg, &policy, now as u64))
        } else if let Some(id) = name.strip_prefix(US_PREFIX).filter(|_| rules.members_by_user(&lobby.mode)) {
            lobby.seat(id).map(|s| member_document(&*rules, &lobby.mode, s, &lobby.id.to_string(), now as u64))
        } else {
            lobby.docs.get(&name).cloned()
        };
        if rules.traces_documents(&lobby.mode) && name != GS_FIXED {
            info!(lobby = %lobby.id, mode = %lobby.mode, %name, found = doc.is_some(), "GetDocument (traced)");
        }
        debug!(%name, found = doc.is_some(), "GetDocument");
        doc.map(|d| d.encode().into_bytes()).unwrap_or_default()
    }

    /// `ListDocuments{1 collection, 2 page size}`: the documents directly in a collection of the caller's lobby, as
    /// `{1 repeated Document}` (no next page). A game may ask for its block list this way and give up the whole
    /// online session when the call fails; an empty answer is "nobody blocks anybody".
    fn list_documents(&mut self, key: StreamKey, body: &[u8], now: f64) -> Vec<u8> {
        let collection = crate::wire::str_field(body, 1).ok().flatten().unwrap_or_default();
        let Some(scope) = self.caller_scope(key, now) else { return Vec::new() };
        let Some(lobby) = self.lobby_mut(&scope) else { return Vec::new() };
        let docs = lobby.docs.matching(&format!("{}/", collection.trim_end_matches('/')));
        info!(lobby = %lobby.id, mode = %lobby.mode, %collection, found = docs.len(), "ListDocuments");
        docs.into_iter().fold(crate::wire::Msg::new(), |m, d| m.msg(1, &d.encode())).into_bytes()
    }

    /// `CreateRound{1 Round}`: the answer is the Round with its name.
    fn create_round(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Result<Vec<u8>, Out> {
        let round = msgs::parse_round(body).ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "invalid round"))?;
        let Some(Scope::Lobby(id)) = self.caller_scope(key, now) else {
            return Err(Out::status(code::FAILED_PRECONDITION, "not in a session"));
        };
        let lobby = self.mm.lobbies.get_mut(&id).expect("scope exists");
        let members: Vec<(u32, String)> = lobby.seats.iter().map(|s| (s.ussid, s.uid().to_owned())).collect();
        if round.users.is_empty() || !round.users.iter().all(|u| members.iter().any(|(_, m)| users::same_user(m, u))) {
            warn!(lobby = %id, "CreateRound for someone who is not in the session: refused");
            return Err(Out::status(code::INVALID_ARGUMENT, "a player of the round is not in the session"));
        }
        let Some((name, made)) = lobby.rules.create_round(&round, &members, now) else {
            warn!(lobby = %id, config = %round.config, "CreateRound: the game has no rounds");
            return Err(Out::status(code::UNIMPLEMENTED, "not implemented"));
        };
        info!(lobby = %id, config = %round.config, scope = %round.scope, players = round.users.len(), %name, "round created");
        publish_made(lobby, made, now, sends);
        lobby.refresh_state(now);
        Ok(msgs::round_created(body, &name))
    }

    fn write_documents(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Result<Vec<u8>, Out> {
        // Before anything is read: a caller with no signed-in user writes nothing (2026-12-11, an unauthenticated
        // attack), and a request larger than any the lobby would keep is refused.
        if self.caller(key).is_none() {
            warn!(conn = key.0, bytes = body.len(), "WriteDocuments without a signed-in user: refused");
            return Err(Out::status(code::UNAUTHENTICATED, "sign in first"));
        }
        if body.len() > caps::WRITE_REQUEST_BYTES {
            warn!(user = %self.subject(key), bytes = body.len(), "WriteDocuments too large: refused");
            return Err(exhausted("write request size"));
        }
        let req = WriteRequest::decode(body).map_err(|e| Out::status(code::INVALID_ARGUMENT, e.to_string()))?;
        if req.writes.len() > caps::WRITES_PER_REQUEST {
            return Err(exhausted("writes per request"));
        }
        let writer = self.caller(key).map(|u| users::tail(&u).to_owned());
        let scope = if writer.is_some() { self.caller_scope(key, now) } else { None };
        // Its number where it writes: a session may number its members itself.
        let seated = scope.as_ref().and_then(|s| self.lobby_mut(s)).and_then(|l| writer.as_deref().and_then(|w| l.seat(w)).map(|s| s.ussid));
        let writer_number = seated.unwrap_or_else(|| writer.as_deref().map_or(1, |w| self.users.number(w)));
        let writer_name = writer.as_deref().and_then(|w| self.users.name(w)).map(str::to_owned);
        if self.cfg.require_ticket && writer_name.is_none() {
            warn!(user = ?writer, "WriteDocuments from a player without a ticket name: refused");
            return Err(Out::status(code::UNAUTHENTICATED, "sign in first"));
        }
        // The name a game writes for itself ([`GameRules::name_field`]) is its seat ticket's (the profile the player
        // signed in with; both local players of a split-screen game write that one name into the seat's one
        // document). Any other is a modified client claiming a name that is not its account's: banned, now and for
        // good. Only for a ticket's name: a local test user has none. Another member's document is not a claim for
        // oneself: `may_write` refuses it below, nothing more.
        let rules = self.rules.clone();
        if let (Some(uid), Some(registered)) = (&writer, &writer_name) {
            let all = req.writes.iter().chain(req.deferments.iter().flat_map(|d| &d.writes));
            let claims: Vec<String> = all.filter_map(|w| claimed_name(&*rules, w, uid, writer_number)).collect();
            if let Some(claimed) = claims.iter().find(|c| !name_matches(registered, c)) {
                if self.cfg.ban_enforce {
                    self.ban_spoofer(key, uid, registered, claimed, now, sends);
                    return Err(Out::status(code::PERMISSION_DENIED, ban_message()));
                }
                // Every caller here is signed in: `registered` is the gamertag of its ticket (the account), `claimed`
                // what the game sent. Both go in the log, so the account behind a claimed name is known (Alex
                // 2026-12-19). With spoof_kick the player is kicked at once, not banned; otherwise the write goes
                // on below with the ticket's name in place of the claimed one. A split-screen seat (2+ players) is
                // only logged: what its second local player writes is not proven yet (would-ban lines with
                // players=2 claimed names longer than any gamertag), so a kick there could hit honest players.
                let players = self.mm.lobby_of(uid).and_then(|l| self.mm.lobbies.get(&l)).and_then(|l| l.seat(uid)).map_or(0, |s| s.players);
                let shown: String = claimed.chars().take(64).collect();
                if self.cfg.spoof_kick && players < 2 {
                    warn!(user = %uid, ussid = writer_number, gamertag = %registered, claimed = ?shown, players, "name spoofing: kicked");
                    self.expel_as(uid, "kicked", &kick_message(), now, sends);
                    return Err(Out::status(code::PERMISSION_DENIED, kick_message()));
                }
                warn!(user = %uid, ussid = writer_number, gamertag = %registered, claimed = ?shown, players, "name spoofing (logged only)");
            } else if !claims.is_empty() {
                info!(user = %uid, ussid = writer_number, name = %registered, writes = claims.len(), "name written (the ticket's)");
            }
        }
        let number_of = |users: &mut Directory, name: &str| -> i64 {
            let id = users::tail(name);
            i64::from(if users::is_user_id(id) { users.number(id) } else { writer_number })
        };
        let summary: Vec<(String, usize)> = req
            .writes
            .iter()
            .map(|w| match w {
                Write::Transform { name, count } => (name.clone(), *count),
                w => (w.name().to_owned(), 0),
            })
            .collect();
        // Transform results are stored in the document they belong to (`upcsid`).
        let mut transformed: HashMap<String, i64> = HashMap::new();
        for (name, count) in &summary {
            if *count > 0 {
                // upcsid = join order inside the lobby (the real server's `__upcsidn` counter): the
                // game makes the lowest one the mesh host.
                let id = users::tail(name);
                let here = match &scope {
                    Some(Scope::Lobby(l)) => Some(*l),
                    _ => self.mm.lobby_of(id),
                };
                let seq = here.and_then(|l| self.mm.lobbies.get(&l)).and_then(|l| l.seat(id)).map(|s| s.join_seq as i64);
                let n = match seq {
                    Some(n) => n,
                    None => number_of(&mut self.users, name),
                };
                transformed.insert(name.clone(), n);
            }
        }
        let response =
            msgs::write_response(&summary, |n| transformed.get(n).copied().unwrap_or(i64::from(writer_number)), now as u64);

        let Some(scope) = scope else {
            debug!(writes = req.writes.len(), "WriteDocuments from an unknown caller: acknowledged, not stored");
            return Ok(response);
        };
        let writer = writer.expect("scope implies writer");
        self.group_writes(&writer, &req.writes, now);
        let lobby = self.lobby_mut(&scope).expect("scope exists");
        let members = lobby.ussids();
        for write in &req.writes {
            if rules.members_by_user(&lobby.mode) && write.name().strip_prefix(US_PREFIX) == Some(writer.as_str()) {
                // Its own member document: its attributes are its own, the rest is the server's.
                if let Write::Update { fields, .. } = write {
                    let att = fields.get("att").filter(|_| !size_cap(&lobby.docs, write.name(), fields).0).cloned();
                    if let (Some(att), Some(seat)) = (att, lobby.seat_mut(&writer)) {
                        seat.attributes = Some(att);
                        let doc = member_document(&*rules, &lobby.mode, lobby.seat(&writer).expect("seated"), &lobby.id.to_string(), now as u64);
                        publish(lobby, &doc, ChangeKind::Modified, sends);
                    }
                }
                continue;
            }
            let shared = write.name() == crate::lobbies::GS_SHARED && rules.room_properties(&lobby.mode);
            if shared || !may_write(&*rules, write.name(), &writer, writer_number) {
                warn!(lobby = %lobby.id, user = %writer, name = %write.name(), "document refused (not the writer's own)");
                continue;
            }
            match write {
                Write::Update { name, fields, mask, exists } => {
                    let mut fields = fields.clone();
                    show_registered_name(&*rules, name, &mut fields, &writer, writer_number, writer_name.as_deref());
                    rewrite_fields(&*rules, &lobby.mode, name, &mut fields, &writer, writer_number);
                    if let Some(n) = transformed.get(name) {
                        fields.set("upcsid", Value::Int(*n));
                    }
                    if rules.traces_documents(&lobby.mode) {
                        // A game whose flow is still being learned: its documents shown whole.
                        let shown: Vec<String> = fields.0.iter().map(|(k, v)| format!("{k}={:.96}", format!("{v:?}"))).collect();
                        info!(lobby = %lobby.id, mode = %lobby.mode, user = %writer, %name, fields = %shown.join(" "), "document (traced)");
                    }
                    let (too_big, lobby_full) = size_cap(&lobby.docs, name, &fields);
                    if too_big || lobby_full {
                        warn!(lobby = %lobby.id, user = %writer, %name, too_big, lobby_full, "document refused (size cap)");
                        continue;
                    }
                    if let Some((doc, kind)) = lobby.docs.update(name, fields.clone(), mask.as_deref(), *exists, Some(&writer), now as u64) {
                        publish(lobby, &doc, kind, sends);
                        // Only of a write that was made: one on a condition may not be.
                        let properties = fields.get("prp").and_then(Value::entries);
                        if let Some(prp) = properties.filter(|_| name == crate::lobbies::GS_META && rules.room_properties(&lobby.mode)) {
                            if let Some(room) = &mut lobby.room {
                                room.attributes = prp.encode().into_bytes();
                            }
                            let copy = Fields::new().with("prp", Value::Map(prp.clone()));
                            if let Some((doc, kind)) = lobby.docs.update(crate::lobbies::GS_SHARED, copy, None, None, None, now as u64) {
                                publish(lobby, &doc, kind, sends);
                            }
                        }
                    }
                    if name == crate::lobbies::GS_META {
                        let open = lobby.docs.get(name).is_none_or(|d| rules.room_open(&lobby.mode, &d.fields));
                        if let Some(room) = &mut lobby.room {
                            room.set_open(open, now);
                        }
                        info!(lobby = %lobby.id, user = %writer, state = lobby.state.as_str(), participation_closed = lobby.participation_closed(),
                              fields = ?fields, "participation flag written");
                    }
                    let made = lobby.rules.on_write(name, &fields, &members, now);
                    if !made.is_empty() {
                        info!(lobby = %lobby.id, documents = made.len(), after = %name, "the game's rules answered a write");
                        publish_made(lobby, made, now, sends);
                    }
                }
                Write::Delete { name } => {
                    if let Some(doc) = lobby.docs.delete(name) {
                        publish(lobby, &doc, ChangeKind::Removed, sends);
                    }
                }
                Write::Transform { .. } | Write::Other => {}
            }
        }
        if lobby.seat(&writer).is_some() && !req.deferments.is_empty() {
            // What runs when the seat leaves: the same rules as a write now (its own documents, never __us, the ticket's
            // name in its name field, and no document over DOC_BYTES). DOCS_PER_LOBBY is the lobby's when they run
            // (`leave`). No `upcsid`: the transforms of a request are its direct writes', and the leaver's number means
            // nothing once it is gone.
            let deferments: Vec<(&str, Vec<Write>)> = req
                .deferments
                .iter()
                .map(|d| {
                    let writes = d
                        .writes
                        .iter()
                        .filter(|w| may_write(&*rules, w.name(), &writer, writer_number))
                        .cloned()
                        .map(|mut w| {
                            if let Write::Update { name, fields, .. } = &mut w {
                                show_registered_name(&*rules, name, fields, &writer, writer_number, writer_name.as_deref());
                                rewrite_fields(&*rules, &lobby.mode, name, fields, &writer, writer_number);
                            }
                            w
                        })
                        .filter(|w| match w {
                            Write::Update { name, fields, .. } if size_cap(&lobby.docs, name, fields).0 => {
                                warn!(lobby = %lobby.id, user = %writer, %name, deferment = %d.name, "deferred document refused (size cap)");
                                false
                            }
                            _ => true,
                        })
                        .collect();
                    (d.name.as_str(), writes)
                })
                .collect();
            let seat = lobby.seat_mut(&writer).expect("seated");
            for (name, writes) in deferments {
                if seat.deferments.len() < caps::DEFERMENTS_PER_SEAT || seat.deferments.contains_key(name) {
                    seat.deferments.insert(name.to_owned(), writes);
                }
            }
        }
        lobby.refresh_state(now);
        release_pending(lobby, sends);
        debug!(lobby = %lobby.id, writes = req.writes.len(), stored = lobby.docs.len(), "WriteDocuments");
        Ok(response)
    }

    // ---- KeepUserSession --------------------------------------------------------------------

    fn session_frame(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        let frame = match msgs::parse_session_frame(body) {
            Ok(f) => f,
            Err(e) => {
                warn!(?key, "unparseable KeepUserSession frame: {e}");
                return;
            }
        };
        // The stream's user is its bearer's (or its connection's sign-in), never what it listens to: its own
        // `docs/__us/<uid>` listen must name that user (or its short form). A listen on another user's id is a
        // client claiming to be someone else: banned. Without a signed-in user the stream gets nothing.
        if !self.session_user.contains_key(&key) {
            let me = self.conn_user.get(&key.0).cloned().or_else(|| self.streams.get(&key).and_then(|s| s.user.clone()));
            let Some(me) = me.map(|u| users::tail(&u).to_owned()) else {
                warn!(?key, peer = ?self.streams.get(&key).map(|s| s.peer), "KeepUserSession without a signed-in user: refused");
                sends.push((key, Out::status(code::UNAUTHENTICATED, "sign in first")));
                return;
            };
            self.session_user.insert(key, me);
        }
        let me = self.session_user.get(&key).cloned().unwrap_or_default();
        let claimed = frame
            .listens
            .iter()
            .filter_map(|l| l.target.strip_prefix(US_PREFIX).filter(|u| !u.contains('/') && users::is_user_id(u)))
            .find(|u| !users::same_user(u, &me))
            .map(str::to_owned);
        if let Some(other) = claimed {
            let known_by = self.users.key(&me).map(str::to_owned);
            self.ban_impersonator(key, known_by.as_deref(), &me, &other, "KeepUserSession", now, sends);
            return;
        }
        let Some(uid) = self.session_user.get(&key).cloned() else {
            warn!(?key, "KeepUserSession from an unknown user");
            return;
        };
        let Some(scope) = self.caller_scope(key, now) else { return };
        let (cfg, policy, rules) = (self.cfg.clone(), self.mm.policy.clone(), self.rules.clone());
        let lobby = self.lobby_mut(&scope).expect("scope exists");
        if let Some(seat) = lobby.seat_mut(&uid) {
            seat.streams.insert(key);
            seat.connected_at.get_or_insert(now);
            seat.streamless_since = None;
            seat.stream_end = None;
        }
        for tid in &frame.removed {
            lobby.watchers.retain(|w| !(w.stream == key && w.target_id == *tid));
            lobby.pending.retain(|w| !(w.stream == key && w.target_id == *tid));
        }
        for l in frame.listens {
            let listening = lobby.watchers.iter().chain(&lobby.pending).filter(|w| w.stream == key).count();
            if listening >= caps::LISTENS_PER_STREAM {
                warn!(lobby = %lobby.id, user = %uid, "listen refused (cap)");
                break;
            }
            let w = Watcher { stream: key, session: frame.session.clone(), target_id: l.target_id, target: l.target.clone() };
            if l.target.ends_with("/__pus/") && !earlier_members_present(lobby, &uid, &l.target) {
                debug!(lobby = %lobby.id, target = %l.target, "__pus listen deferred until earlier members joined");
                lobby.pending.push(w);
                continue;
            }
            answer(lobby, &cfg, &policy, &*rules, w, &uid, now as u64, sends);
        }
    }

    // ---- matchmaking ------------------------------------------------------------------------

    fn create_ticket(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Result<Vec<u8>, Out> {
        let user = self.caller(key).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "not signed in"))?;
        let req = msgs::parse_ticket_request(body).ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "invalid ticket"))?;
        if !self.rules.supports_mode(&req.mode) {
            warn!(user = %users::tail(&user), mode = %req.mode, "ticket refused: mode not supported yet");
            return Err(Out::status(code::FAILED_PRECONDITION, "this mode is not available on this server yet"));
        }
        let uid = users::tail(&user).to_owned();
        let tenant = users::tenant(&user).to_owned();
        self.group_strings(&uid, body, 3, "matchmaking ticket", now);
        // One search per player: a repeated request while still gathering is the same ticket;
        // anything else ends the previous search / session.
        // A search for a side session leaves every session alone, the side one too, until its match is joined
        // ([`Matchmaker::superseded`]).
        let (own, companions) = self.split_players(&uid, &req, body, now);
        let players = own.len().max(1) + companions.iter().map(|(_, p)| p.len()).sum::<usize>();
        if !companions.is_empty() && players > self.mm.policy.capacity(&req.mode, &*self.rules) {
            warn!(user = %uid, mode = %req.mode, players, "ticket refused: the party is larger than the mode");
            return Err(Out::status(code::FAILED_PRECONDITION, "this party is too large for the mode"));
        }
        if let Some(old) = self.previous_search(&uid, &req.mode) {
            let t = &self.mm.tickets[&old];
            let with: HashSet<&str> = t.companions.iter().filter_map(|c| self.mm.tickets.get(c)).map(|c| c.uid()).collect();
            let same = t.leader.is_none() && t.mode == req.mode && t.group == self.mm.group_of(&req.mode, own.first().map_or(&[][..], |p| p)) && with == companions.iter().map(|(u, _)| u.as_str()).collect();
            if same && !self.mm.assigned(old) {
                return Ok(ticket_name(&tenant, &old.to_string()));
            }
        }
        for who in std::iter::once(&uid).chain(companions.iter().map(|(u, _)| u)) {
            if let Some(old) = self.previous_search(who, &req.mode) {
                self.drop_search(old, "new search", now, sends);
            }
        }
        let player = own.first().cloned().unwrap_or_default();
        let game = self.rules.build_of(&player);
        self.note_game(&uid, game);
        let player_log = player.clone();
        let id = self.mm.create(&user, &req.mode, player, own.len());
        for (who, players) in companions {
            info!(user = %who, leader = %uid, ticket = %id, "companion in the ticket");
            self.mm.add_companion(id, &format!("{tenant}/users/{who}"), players[0].clone(), players.len());
        }
        info!(user = %uid, mode = %req.mode, ticket = %id, game = game.unwrap_or("unknown"), attrs = %msgs::player_attrs(&player_log), "ticket created");
        Ok(ticket_name(&tenant, &id.to_string()))
    }

    /// What a new search of `uid` in `mode` ends: its older search or, unless `mode` is a side session, its seat.
    fn previous_search(&self, uid: &str, mode: &str) -> Option<uuid::Uuid> {
        let side = self.rules.side_session(mode);
        self.mm.tickets_of(uid).into_iter().map(|t| (t.id, self.rules.side_session(&t.mode))).find(|(id, s)| !side || (*s && !self.mm.assigned(*id))).map(|(id, _)| id)
    }

    /// A ticket's Players: the caller's own (local players of one seat), and per companion (its user id) those that
    /// name it. A companion gets a seat of its own, so it must have agreed: the ticket carries the delegation token it
    /// gave the caller, it is online and, where a party is a main session, it is in the caller's. A Player that names
    /// someone else without that counts as a local player, and nobody else is seated.
    #[allow(clippy::type_complexity)]
    fn split_players(&self, uid: &str, req: &msgs::TicketRequest, body: &[u8], now: f64) -> (Vec<Vec<u8>>, Vec<(String, Vec<Vec<u8>>)>) {
        let strings = crate::wire::repeated_bytes(body, 3).unwrap_or_default();
        let agreed: Vec<&str> = strings.iter().filter_map(|b| std::str::from_utf8(b).ok()).filter_map(|t| self.groups.delegated(t, uid, now)).collect();
        let party = |who: &str| self.main_session(who).map(|l| l.id);
        let (mut own, mut companions) = (Vec::new(), Vec::<(String, Vec<Vec<u8>>)>::new());
        for p in &req.players {
            let named = crate::wire::str_field(p, 1).ok().flatten().unwrap_or_default();
            let named = msgs::user_resource_uid(&named).filter(|n| *n != "current" && !users::same_user(n, uid));
            let Some(named) = named else {
                own.push(p.clone());
                continue;
            };
            let token = agreed.iter().copied().find(|f| users::same_user(f, named));
            let online = token.is_some_and(|f| self.conn_user.values().any(|u| users::tail(u) == f));
            let together = !self.rules.side_session(&req.mode) || token.is_some_and(|f| party(f).is_some() && party(f) == party(uid));
            match token.filter(|f| online && together && !self.is_banned(f)) {
                Some(f) => match companions.iter_mut().find(|(u, _)| u == f) {
                    Some((_, players)) => players.push(p.clone()),
                    None => companions.push((f.to_owned(), vec![p.clone()])),
                },
                None => {
                    warn!(user = %uid, companion = %named, token = token.is_some(), online, together, "a Player names another user who did not agree or is not here: a local player");
                    own.push(p.clone());
                }
            }
        }
        (own, companions)
    }

    /// End a search or seat, and with a search the companions it brings: the trackers get CANCELLED.
    fn drop_search(&mut self, id: uuid::Uuid, reason: &str, now: f64, sends: &mut Sends) {
        for t in self.mm.search_of(id) {
            self.cancel_trackers(t, sends);
            if let Some((lobby, uid)) = self.mm.cancel(t) {
                self.leave(lobby, &uid, reason, now, sends);
            }
        }
    }

    /// `uid` is going: the companions its searches brought stop searching.
    fn release_companions(&mut self, uid: &str, now: f64, sends: &mut Sends) {
        let led: Vec<uuid::Uuid> = self.mm.tickets_of(uid).iter().flat_map(|t| self.mm.search_of(t.id).into_iter().skip(1)).collect();
        for t in led {
            self.drop_search(t, "leader gone", now, sends);
        }
    }

    fn track(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        let Some(name) = msgs::parse_ticket_name(body) else {
            sends.push((key, Out::status(code::INVALID_ARGUMENT, "invalid ticket name")));
            return;
        };
        let caller = self.caller(key);
        // The caller's own ticket: the one it made, or the one its leader's brought it.
        let Some(ticket) = caller.as_deref().and_then(|u| self.mm.ticket_named(name, u)) else {
            sends.push((key, Out::status(code::NOT_FOUND, "no such ticket")));
            return;
        };
        let id = ticket.id;
        let uid = ticket.uid().to_owned();
        let prefer = if ticket.lobby.is_none() { self.group_lobby(&uid, &ticket.mode, now) } else { None };
        if let Some((lobby, with)) = &prefer {
            info!(user = %uid, %lobby, with = %with, "group placement: joining the group's lobby");
        }
        let prefer = prefer.map(|(l, _)| l);
        for t in self.mm.search_of(name).into_iter().chain([id]) {
            let Some(party) = self.mm.tickets.get(&t).map(|t| self.party_key(t.uid(), &t.mode, now)) else { continue };
            self.mm.tickets.get_mut(&t).expect("exists").party = party;
        }
        let numbers = &mut self.users;
        let a = self.mm.track(id, key, |u| numbers.number(u), now, prefer);
        if let (Some(want), Some(got)) = (prefer, self.mm.tickets.get(&id).and_then(|t| t.lobby)) {
            if want != got {
                warn!(user = %uid, want = %want, got = %got, "group placement: the group's lobby can't take this ticket; placed elsewhere");
            }
        }
        if let Some(a) = a {
            self.assign(a, now, sends);
        }
    }

    /// Anyone in a search ends it for everyone in it; once matched, only the caller's own seat.
    fn cancel_ticket(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        let Some(name) = msgs::parse_ticket_name(body) else { return };
        let Some(mine) = self.caller(key).and_then(|u| self.mm.ticket_named(name, &u)).map(|t| t.id) else {
            info!(ticket = %name, "cancel of a ticket the caller is not in");
            return;
        };
        let all = !self.mm.assigned(mine) && self.mm.tickets.contains_key(&name);
        // The game waits for the tracking stream to end before leaving the menu.
        self.drop_search(if all { name } else { mine }, "ticket cancelled", now, sends);
        info!(ticket = %name, "ticket cancelled");
    }

    /// A search ends without a match: its trackers get the ticket's last state, CANCELLED, and OK. Ended with a gRPC
    /// status instead, the game reports an error and signs out (Star Fox, live 2026-12-09), so only a game that asks
    /// for one gets it ([`GameRules::cancelled_search_status`]).
    fn cancel_trackers(&mut self, id: uuid::Uuid, sends: &mut Sends) {
        if let Some(status) = self.rules.cancelled_search_status() {
            return self.refuse_trackers(id, status, sends);
        }
        if let Some(t) = self.mm.tickets.get_mut(&id) {
            let last = msgs::ticket_cancelled(users::tenant(&t.user), &t.name_id().to_string(), &t.mode);
            for k in t.trackers.drain() {
                sends.push((k, Out::Message(last.clone())));
                sends.push((k, Out::ok()));
            }
        }
    }

    /// The trackers of a search end with the gRPC status alone: it is refused, or the game wants no last state.
    fn refuse_trackers(&mut self, id: uuid::Uuid, status: u32, sends: &mut Sends) {
        if let Some(t) = self.mm.tickets.get_mut(&id) {
            for k in t.trackers.drain() {
                sends.push((k, Out::End { grpc_status: status, message: None }));
            }
        }
    }

    /// The members of `lobby` without a team get theirs, before any document says it.
    fn settle_teams(&mut self, lobby: LobbyId, now: f64) {
        self.note_parties(lobby, now);
        if let Some(l) = self.mm.lobbies.get_mut(&lobby) {
            l.settle_teams(&*self.rules);
        }
    }

    /// Who is in a party with whom in `lobby`, as it is now.
    fn note_parties(&mut self, lobby: LobbyId, now: f64) {
        let Some(l) = self.mm.lobbies.get(&lobby) else { return };
        let parties: Vec<String> = l.seats.iter().map(|s| self.party_key(s.uid(), &l.mode, now)).collect();
        if let Some(l) = self.mm.lobbies.get_mut(&lobby) {
            for (s, party) in l.seats.iter_mut().zip(parties) {
                s.party = party;
            }
        }
    }

    /// Send match assignments; for a late joiner, also announce it to the lobby.
    fn assign(&mut self, a: Assignment, now: f64, sends: &mut Sends) {
        self.settle_teams(a.lobby, now);
        if !a.late {
            self.choose_host(a.lobby, now);
        }
        let Some(lobby) = self.mm.lobbies.get(&a.lobby) else { return };
        let members: Vec<(String, Vec<u8>)> = lobby
            .seats
            .iter()
            .filter_map(|s| self.mm.tickets.get(&s.ticket).map(|t| (s.user.clone(), t.player.clone())))
            .collect();
        let member_refs: Vec<Member<'_>> = members.iter().map(|(u, p)| Member { user: u, player: p }).collect();
        let gamesync = (self.cfg.gamesync_host.as_str(), self.cfg.gamesync_port);
        let size = self.rules.sized_assignment(lobby.game).then(|| (lobby.maxu(&self.mm.policy), members.len()));
        let mut done = Vec::new();
        for tid in &a.recipients {
            let Some(t) = self.mm.tickets.get(tid) else { continue };
            let msg = msgs::assignment(
                users::tenant(&t.user),
                &a.lobby.to_string(),
                &t.name_id().to_string(),
                &t.mode,
                &Member { user: &t.user, player: &t.player },
                &member_refs,
                gamesync,
                size,
                now as u64,
            );
            for k in &t.trackers {
                sends.push((*k, Out::Message(msg.clone())));
                sends.push((*k, Out::ok()));
            }
            done.push(*tid);
        }
        for tid in done {
            if let Some(t) = self.mm.tickets.get_mut(&tid) {
                t.trackers.clear();
                self.solos.remove(users::tail(&t.user));
            }
        }
        info!(lobby = %a.lobby, recipients = a.recipients.len(), members = members.len(), late = a.late, "assignment sent");
        if let Some(l) = self.mm.lobbies.get(&a.lobby).filter(|_| a.late) {
            let users: Vec<&str> = a.recipients.iter().filter_map(|t| self.mm.tickets.get(t)).map(|t| t.uid()).collect();
            let (since_verdict, since_event_start) = l.event_timing(now);
            info!(lobby = %a.lobby, mode = %l.mode, users = %users.join(","), state = l.state.as_str(), players = l.players(),
                  since_verdict = %since_verdict, since_event_start = %since_event_start, "late join");
        }
        if let Some(l) = self.mm.lobbies.get(&a.lobby) {
            room_order(l, if a.late { "late join" } else { "assignment" });
        }
        self.log_host_quality(a.lobby, if a.late { "late join" } else { "assignment" }, now);
        if a.late {
            let lobby = self.mm.lobbies.get_mut(&a.lobby).expect("exists");
            for tid in &a.recipients {
                if let Some(seat) = lobby.seats.iter().find(|s| s.ticket == *tid) {
                    let doc = member_document(&*self.rules, &lobby.mode, seat, &lobby.id.to_string(), now as u64);
                    publish(lobby, &doc, ChangeKind::Added, sends);
                }
            }
        }
    }

    // ---- friends and presence ---------------------------------------------------------------

    /// Remember the build a user's Player showed.
    fn note_game(&mut self, uid: &str, game: Option<&'static str>) {
        if let Some(g) = game {
            self.games.insert(uid.to_owned(), g);
        }
    }

    /// Forget the build a user's Players showed once its game is gone (its last session stream or connection
    /// ended): the next game it starts may be another build, and an old value would hide that build's sessions from
    /// it. The next ticket, room or join notes it again.
    fn forget_game(&mut self, uid: &str, why: &str) {
        if let Some(g) = self.games.remove(uid) {
            debug!(user = %uid, game = g, why, "build forgotten");
        }
    }

    /// The caller's last known build (forgotten when its game went away: [`Self::forget_game`]).
    fn caller_game(&self, key: StreamKey) -> Option<&'static str> {
        self.caller(key).and_then(|u| self.games.get(users::tail(&u)).copied())
    }

    fn caller_uid(&self, key: StreamKey) -> Option<(String, String)> {
        self.caller(key).map(|u| (users::tail(&u).to_owned(), u))
    }

    /// Everyone online except the caller. The game keeps only those that are also in its
    /// system friend list (the probe fills that with the player's mutual launcher friends).
    /// Whether `other` may see `me`'s presence and rooms (mutual friends; everyone in dev).
    fn are_friends(&self, me: &str, other: &str) -> bool {
        !users::same_user(me, other)
            && self.friends.as_ref().map_or(true, |f| f.get(&self.full_id(me)).is_some_and(|s| s.contains(&self.full_id(other))))
    }

    /// The seat-ticket id of a player known by its short form ([`users::is_short_id`]): the key of the
    /// seat roster's friend lists and of the bans. Any other id is returned as it is.
    fn full_id(&self, uid: &str) -> String {
        match self.users.key(uid) {
            Some(key) if users::is_short_id(uid) => users::ticket_user_id(key),
            _ => uid.to_owned(),
        }
    }

    /// Whether the profile behind `uid` (either form) is banned.
    fn is_banned(&self, uid: &str) -> bool {
        self.banned.contains(uid) || (users::is_short_id(uid) && self.banned.iter().any(|b| b.starts_with(uid)))
    }

    /// The caller is in the seat roster's hands (it has a seat session, or a name to ask for one by; roster running)
    /// but its mutual friends have not arrived yet.
    fn awaits_roster(&self, key: StreamKey) -> bool {
        let Some((me, _)) = self.caller_uid(key) else { return false };
        (self.seat_sessions.contains_key(&me) || self.users.name(&me).is_some()) && self.friends.as_ref().is_some_and(|f| !f.contains_key(&self.full_id(&me)))
    }

    /// `SubscribeFriendUsersResponse` for the caller: every friend the lobby can name, signed in or
    /// not. The game maps this list onto its system friend list once, from the first message, so
    /// a friend who signs in later must already be in it; presence says who is online.
    fn friend_snapshot(&self, key: StreamKey) -> Vec<u8> {
        let Some((me, user)) = self.caller_uid(key) else { return social::friend_users([]) };
        let mut ids: std::collections::BTreeSet<&str> = self.conn_user.values()
            .chain(self.streams.values().filter_map(|s| s.user.as_ref()))
            .map(|u| users::tail(u))
            .chain(self.social.presences.keys().map(String::as_str))
            .filter(|uid| self.are_friends(&me, uid))
            .collect();
        // Mutual friends that hold a seat but have not signed in to the lobby yet.
        // A caller known by a short id plays a game that keeps that many characters: its friends are named in the
        // same form.
        let short = users::is_short_id(&me);
        let full = self.full_id(&me);
        ids.extend(self.friends.iter().filter_map(|f| f.get(&full)).flatten().map(|id| if short { id.get(..me.len()).unwrap_or(id) } else { id.as_str() }));
        ids.remove(me.as_str());
        let tenant = users::tenant(&user);
        let list: Vec<String> = ids.into_iter().map(|uid| format!("{tenant}/users/{uid}")).collect();
        debug!(user = %me, friends = list.len(), "friend users");
        social::friend_users(list.iter().map(String::as_str))
    }

    fn presence_snapshot(&self, key: StreamKey) -> Vec<u8> {
        let me = self.caller_uid(key).map(|(uid, _)| uid).unwrap_or_default();
        social::presence_batch(self.social.presences.iter().filter(|(uid, p)| p.online && self.are_friends(&me, uid)).map(|(_, p)| p))
    }

    /// Push one player's presence to every other presence subscriber.
    fn push_presence(&self, uid: &str, sends: &mut Sends) {
        let Some(p) = self.social.presences.get(uid) else { return };
        let msg = social::presence_batch([p]);
        for (k, s) in &self.streams {
            if s.kind == Kind::Presences && self.caller_uid(*k).is_some_and(|(u, _)| self.are_friends(&u, uid)) {
                sends.push((*k, Out::Message(msg.clone())));
            }
        }
    }

    fn keepalive(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        // No answer per frame: a KeepAliveResponse makes the client send another heartbeat at once,
        // which looped at round-trip speed (~220 frames/s, audit 1). The timer paces the stream.
        let Some((uid, user)) = self.caller_uid(key) else { return };
        let parsed = social::parse_keepalive(body);
        // Diagnostics for the presence burst (hundreds of frames/s after a match assignment): one
        // line per stream and second when it runs hot, with the frame kinds and the last body.
        {
            let kind = match &parsed {
                Ok(KeepAlive::Open) => 0,
                Ok(KeepAlive::Heartbeat) => 1,
                Ok(KeepAlive::Update { .. }) => 2,
                _ => 3,
            };
            let sec = (now as u64, key);
            let e = self.presence_rate.entry(key).or_insert((sec.0, [0u32; 4]));
            if e.0 != sec.0 {
                let total: u32 = e.1.iter().sum();
                if total >= 20 {
                    info!(?key, user = %uid, per_sec = total, open = e.1[0], heartbeat = e.1[1], update = e.1[2], other = e.1[3],
                          last = %body.iter().take(96).map(|b| format!("{b:02x}")).collect::<String>(), "presence burst");
                }
                *e = (sec.0, [0; 4]);
            }
            e.1[kind] += 1;
        }
        let changed = match parsed {
            Ok(KeepAlive::Open) | Ok(KeepAlive::Heartbeat) => self.social.set_online(&uid, &user, true),
            Ok(KeepAlive::Update { attributes, mask }) => {
                let online = self.social.set_online(&uid, &user, true);
                self.social.update(&uid, &user, attributes, &mask) || online
            }
            Ok(KeepAlive::Other) => false,
            Err(e) => {
                warn!(user = %uid, "unparseable presence frame: {e}");
                false
            }
        };
        if changed {
            debug!(user = %uid, session = ?self.social.presences.get(&uid).and_then(|p| p.session_id()), "presence");
            self.push_presence(&uid, sends);
        }
    }

    // ---- rooms ------------------------------------------------------------------------------

    /// Whether `players` more may enter this session now, by its state ([`Lobby::accepts_join`]) and by the game's own
    /// word on a room ([`crate::GameRules::room_open`]).
    fn takes_players(&self, lobby: &Lobby, players: usize, now: f64) -> bool {
        let open = lobby.room.is_none() || lobby.docs.get(crate::lobbies::GS_META).is_none_or(|d| self.rules.room_open(&lobby.mode, &d.fields));
        open && lobby.accepts_join(&self.mm.policy, players, now)
    }

    fn session_view_msg(&self, lobby: &Lobby, tenant: &str, now: f64) -> crate::wire::Msg {
        let members: Vec<(String, Vec<u8>)> = lobby
            .seats
            .iter()
            .map(|s| (s.user.clone(), self.mm.tickets.get(&s.ticket).map(|t| t.player.clone()).unwrap_or_default()))
            .collect();
        let refs: Vec<Member<'_>> = members.iter().map(|(u, p)| Member { user: u, player: p }).collect();
        let room = lobby.room.as_ref();
        msgs::game_session(&SessionView {
            tenant,
            lobby: &lobby.id.to_string(),
            players: lobby.players(),
            capacity: lobby.capacity,
            joinable: self.takes_players(lobby, 1, now),
            password: room.is_some_and(|r| !r.password.is_empty()),
            attributes: room.map_or(&[][..], |r| &r.attributes),
            members: &refs,
            gamesync: (&self.cfg.gamesync_host, self.cfg.gamesync_port),
            now: now as u64,
        })
    }

    /// Leave whatever the user is in before they create or join another session of `mode`. A game may keep two
    /// sessions at once, a main one and a side one ([`GameRules::dual_sessions`]): a new session there replaces only
    /// the one of its own kind, so creating or joining the side session leaves the main seat alone, and moving to
    /// another main session leaves the side seat to the game.
    fn leave_current(&mut self, uid: &str, mode: &str, now: f64, sends: &mut Sends) {
        let rules = self.rules.clone();
        let (dual, side) = (rules.dual_sessions(mode), rules.side_session(mode));
        let old: Vec<uuid::Uuid> = self
            .mm
            .tickets_of(uid)
            .into_iter()
            .filter(|t| !dual || rules.side_session(&t.mode) == side)
            .map(|t| t.id)
            .collect();
        for old in old {
            self.drop_search(old, "joined another session", now, sends);
        }
    }

    fn room_create(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let user = self.caller(key).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "not signed in"))?;
        let req = msgs::parse_room_request(body, self.rules.default_room_mode()).ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "invalid room request"))?;
        self.group_strings(users::tail(&user), body, 3, "room creation", now);
        if !self.rules.supports_mode(&req.mode) {
            warn!(user = %users::tail(&user), mode = %req.mode, "room refused: mode not supported yet");
            return Err(Out::status(code::FAILED_PRECONDITION, "this mode is not available on this server yet"));
        }
        let uid = users::tail(&user).to_owned();
        let mut sends = Sends::new();
        self.leave_current(&uid, &req.mode, now, &mut sends);
        self.deferred_sends.extend(sends);
        let ussid = self.users.number(&uid);
        let creation = uuid::Uuid::new_v4();
        let room = Room { password: req.password, attributes: self.rules.room_attributes(&req.mode, req.attributes), creation_ticket: creation, ..Default::default() };
        let player = req.players.first().cloned().unwrap_or_default();
        let game = self.rules.build_of(&player);
        self.note_game(&uid, game);
        let (lobby, _) = self.mm.create_room(&user, &req.mode, player, req.players.len(), room, ussid, now);
        self.settle_teams(lobby, now);
        info!(lobby = %lobby, user = %uid, game = game.unwrap_or("unknown"), "room created by");
        if let Some(l) = self.mm.lobbies.get_mut(&lobby) {
            if let Some(room) = l.room.as_ref().filter(|_| self.rules.room_properties(&l.mode)) {
                let prp = Value::Map(Fields::decode(&room.attributes).unwrap_or_default());
                for name in [crate::lobbies::GS_META, crate::lobbies::GS_SHARED] {
                    l.docs.put(Document::new(name, Fields::new().with("prp", prp.clone()), now as u64));
                }
            }
            room_order(l, "room created");
        }
        let name = format!("{}/gameSessionCreationTickets/{creation}", users::tenant(&user));
        Ok(crate::wire::Msg::new().bytes(1, name).into_bytes())
    }

    fn room_track(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        let ticket = msgs::resource_id(body, 1).and_then(|id| uuid::Uuid::parse_str(&id).ok());
        let Some(lobby) = ticket.and_then(|t| self.mm.room_by_ticket(t)) else {
            sends.push((key, Out::status(code::NOT_FOUND, "no such room ticket")));
            return;
        };
        let Some(creator) = lobby.seats.first() else { return };
        let tenant = users::tenant(&creator.user).to_owned();
        let player = self.mm.tickets.get(&creator.ticket).map(|t| t.player.clone()).unwrap_or_default();
        let session = self.session_view_msg(lobby, &tenant, now);
        let name = msgs::session_name(&tenant, &lobby.id.to_string());
        let matched = msgs::matched_player(&name, &Member { user: &creator.user, player: &player });
        let msg = msgs::room_created(&tenant, &ticket.expect("found").to_string(), &lobby.mode, &[matched], &session);
        sends.push((key, Out::Message(msg)));
        sends.push((key, Out::ok()));
    }

    /// Only a member of the room cancels it, by its own creation ticket: never a lobby that only got a Room ID (its
    /// ticket is nil) and never from outside (2026-12-14: two unauthenticated calls emptied a public lobby).
    fn room_cancel(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) {
        let ticket = msgs::resource_id(body, 1).and_then(|id| uuid::Uuid::parse_str(&id).ok()).filter(|t| !t.is_nil());
        let Some(me) = self.caller(key).map(|u| users::tail(&u).to_owned()) else { return };
        let Some(lobby) = ticket.and_then(|t| self.mm.room_by_ticket(t)) else { return };
        if lobby.seat(&me).is_none() {
            warn!(user = %me, lobby = %lobby.id, "room cancel by a non-member: refused");
            return;
        }
        let (id, seats): (LobbyId, Vec<String>) = (lobby.id, lobby.seats.iter().map(|s| s.uid().to_owned()).collect());
        for uid in seats {
            self.leave(id, &uid, "room cancelled", now, sends);
        }
    }

    /// The Room ID: six digits, unique among live rooms, stable per room.
    fn alias_create(&mut self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let session = crate::wire::bytes_field(body, 2).ok().flatten().unwrap_or_default();
        let lobby_id = msgs::resource_id(session, 2).and_then(|id| uuid::Uuid::parse_str(&id).ok())
            .ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "no game session"))?;
        let me = self.caller(key).map(|u| users::tail(&u).to_owned()).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "sign in first"))?;
        let taken: Vec<String> = self.mm.lobbies.values().filter_map(|l| l.room.as_ref()?.alias.clone()).collect();
        let lobby = self.mm.lobbies.get_mut(&lobby_id).ok_or_else(|| Out::status(code::NOT_FOUND, "no such game session"))?;
        // Only a member asks for its own session's Room ID.
        if lobby.seat(&me).is_none() {
            warn!(user = %me, lobby = %lobby_id, "room id asked by a non-member: refused");
            return Err(Out::status(code::PERMISSION_DENIED, "not a member of this game session"));
        }
        let tenant = lobby.seats.first().map_or("tenants/current".to_owned(), |s| users::tenant(&s.user).to_owned());
        let room = lobby.room.get_or_insert_with(Room::default);
        let alias = room.alias.get_or_insert_with(|| loop {
            let candidate = format!("{:06}", rand::random::<u32>() % 1_000_000);
            if !taken.contains(&candidate) {
                break candidate;
            }
        });
        info!(lobby = %lobby_id, room_id = %alias, "room id");
        Ok(msgs::short_alias(&tenant, alias, &lobby_id.to_string(), now as u64))
    }

    /// The room with a Room ID, whatever the caller's build: the build the lobby remembers for a user is the last one
    /// any of its Players showed, which may be another game's; the join (with the joiner's own Player) refuses another
    /// build ("join refused: other build").
    fn alias_get(&self, key: StreamKey, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let alias = msgs::resource_id(body, 1).unwrap_or_default();
        let Some(lobby) = self.mm.room_by_alias(&alias) else {
            let known: Vec<&str> = self.mm.lobbies.values().filter_map(|l| l.room.as_ref()?.alias.as_deref()).collect();
            let name = crate::wire::str_field(body, 1).ok().flatten().unwrap_or_default();
            warn!(asked = %alias, name = %name, ?known, body = %body.iter().map(|b| format!("{b:02x}")).collect::<String>(), "room id lookup: no such room");
            return Err(Out::status(code::NOT_FOUND, "no room with this id"));
        };
        let game = self.caller_game(key);
        if !lobby.same_game(game) {
            let uid = self.caller_uid(key).map(|(u, _)| u).unwrap_or_default();
            info!(lobby = %lobby.id, room_id = %alias, user = %uid, game = game.unwrap_or("unknown"), lobby_game = lobby.game.unwrap_or("unknown"),
                  "room id lookup: other build");
        }
        let tenant = lobby.seats.first().map_or("tenants/current".to_owned(), |s| users::tenant(&s.user).to_owned());
        Ok(msgs::short_alias(&tenant, &alias, &lobby.id.to_string(), now as u64))
    }

    fn lobby_by_name(&self, body: &[u8], field: u32) -> Option<&Lobby> {
        let id = msgs::resource_id(body, field).and_then(|id| uuid::Uuid::parse_str(&id).ok())?;
        self.mm.lobbies.get(&id)
    }

    fn session_get(&self, body: &[u8], now: f64) -> Result<Vec<u8>, Out> {
        let lobby = self.lobby_by_name(body, 1).ok_or_else(|| Out::status(code::NOT_FOUND, "no such game session"))?;
        let tenant = lobby.seats.first().map_or("tenants/current".to_owned(), |s| users::tenant(&s.user).to_owned());
        Ok(self.session_view_msg(lobby, &tenant, now).into_bytes())
    }

    /// Friends' sessions by the ids they publish as `SessionId`; unknown ids are omitted.
    fn session_batch_get(&self, key: StreamKey, body: &[u8], now: f64) -> Vec<u8> {
        let game = self.caller_game(key);
        let mut names = crate::wire::repeated_bytes(body, 2).unwrap_or_default();
        names.truncate(caps::BATCH_NAMES);
        let mut out = crate::wire::Msg::new();
        for n in names {
            let id = users::tail(&String::from_utf8_lossy(n)).to_owned();
            // Another build's session is no use to the caller: omitted like an unknown id.
            let Some(lobby) = uuid::Uuid::parse_str(&id).ok().and_then(|id| self.mm.lobbies.get(&id)).filter(|l| l.same_game(game)) else { continue };
            let tenant = lobby.seats.first().map_or("tenants/current".to_owned(), |s| users::tenant(&s.user).to_owned());
            out = out.msg(1, &self.session_view_msg(lobby, &tenant, now));
        }
        out.into_bytes()
    }

    /// `QueryGameSessions {3 search config, 6 attributes searched for, 8 page size}`: the rooms that take players now
    /// and that the game's rules let this search find ([`crate::GameRules::search_finds`]), in one page.
    fn session_query(&self, key: StreamKey, body: &[u8], now: f64) -> Vec<u8> {
        let game = self.caller_game(key);
        let config = msgs::resource_id(body, 3).unwrap_or_default();
        let wanted = crate::wire::bytes_field(body, 6).ok().flatten().and_then(|b| Fields::decode(b).ok()).unwrap_or_default();
        let page = crate::wire::varint_field(body, 8).ok().flatten().filter(|n| *n > 0).unwrap_or(u64::MAX).min(caps::BATCH_NAMES as u64) as usize;
        let mut out = crate::wire::Msg::new();
        let found = self.mm.lobbies.values().filter(|l| l.same_game(game) && self.takes_players(l, 1, now)).filter(|l| {
            let Some(room) = &l.room else { return false };
            self.rules.search_finds(&config, &wanted, &Fields::decode(&room.attributes).unwrap_or_default(), l.players())
        });
        for lobby in found.take(page) {
            let tenant = lobby.seats.first().map_or("tenants/current".to_owned(), |s| users::tenant(&s.user).to_owned());
            out = out.msg(1, &self.session_view_msg(lobby, &tenant, now));
        }
        out.into_bytes()
    }

    fn session_join(&mut self, key: StreamKey, body: &[u8], now: f64, sends: &mut Sends) -> Result<Vec<u8>, Out> {
        let user = self.caller(key).ok_or_else(|| Out::status(code::UNAUTHENTICATED, "not signed in"))?;
        let req = msgs::parse_join(body).ok_or_else(|| Out::status(code::INVALID_ARGUMENT, "invalid join request"))?;
        let lobby_id = uuid::Uuid::parse_str(&req.lobby).map_err(|_| Out::status(code::NOT_FOUND, "no such game session"))?;
        let uid = users::tail(&user).to_owned();
        self.group_strings(&uid, body, 4, "join", now);
        let players = req.players.len().max(1);
        let game = req.players.first().and_then(|p| self.rules.build_of(p));
        self.note_game(&uid, game);
        let game = game.or_else(|| self.games.get(&uid).copied());
        {
            let lobby = self.mm.lobbies.get(&lobby_id).ok_or_else(|| Out::status(code::NOT_FOUND, "no such game session"))?;
            if lobby.seat(&uid).is_none() {
                if !lobby.same_game(game) {
                    info!(lobby = %lobby_id, user = %uid, game = game.unwrap_or("unknown"), lobby_game = lobby.game.unwrap_or("unknown"), "join refused: other build");
                    return Err(Out::status(code::NOT_FOUND, "no such game session"));
                }
                if let Some(room) = &lobby.room {
                    if !room.password.is_empty() && room.password != req.password {
                        if !self.limiter.allow(Rule::WrongPassword, &uid, now) {
                            return Err(exhausted("password attempts"));
                        }
                        return Err(Out::status(code::PERMISSION_DENIED, "wrong password"));
                    }
                }
                if !self.takes_players(lobby, players, now) {
                    let (since_verdict, since_event_start) = lobby.event_timing(now);
                    info!(lobby = %lobby_id, user = %uid, state = lobby.state.as_str(), since_verdict = %since_verdict, since_event_start = %since_event_start,
                          participation_closed = lobby.participation_closed(), "join refused: not taking players now");
                    return Err(Out::status(code::FAILED_PRECONDITION, "this session is not taking players now"));
                }
            }
        }
        let (seated, mode, state) = self.mm.lobbies.get(&lobby_id).map_or((false, String::new(), LobbyState::Open), |l| (l.seat(&uid).is_some(), l.mode.clone(), l.state));
        if !seated {
            self.leave_current(&uid, &mode, now, sends);
            let ussid = self.users.number(&uid);
            let player = req.players.first().cloned().unwrap_or_default();
            self.mm.join(lobby_id, &user, player, players, ussid, now);
            self.settle_teams(lobby_id, now);
            self.solos.remove(&uid);
            let lobby = self.mm.lobbies.get(&lobby_id).expect("exists");
            if let Some(seat) = lobby.seat(&uid) {
                let doc = member_document(&*self.rules, &lobby.mode, seat, &lobby_id.to_string(), now as u64);
                publish(lobby, &doc, ChangeKind::Added, sends);
            }
            let (since_verdict, since_event_start) = lobby.event_timing(now);
            info!(lobby = %lobby_id, user = %uid, players = lobby.players(), state = state.as_str(), since_verdict = %since_verdict,
                  since_event_start = %since_event_start, "joined by id");
            room_order(lobby, "join");
        }
        let lobby = self.mm.lobbies.get(&lobby_id).expect("exists");
        let tenant = users::tenant(&user).to_owned();
        let name = msgs::session_name(&tenant, &lobby_id.to_string());
        let player = lobby.seat(&uid).and_then(|s| self.mm.tickets.get(&s.ticket)).map(|t| t.player.clone()).unwrap_or_default();
        let matched = msgs::matched_player(&name, &Member { user: &user, player: &player });
        let session = self.session_view_msg(lobby, &tenant, now);
        Ok(crate::wire::Msg::new().msg(1, &matched).msg(2, &session).into_bytes())
    }

    // ---- leaving ----------------------------------------------------------------------------

    /// `how`: how it ended ("half-close", "reset", "connection closed", ...), kept on a seat for the leave's log line.
    fn stream_ended(&mut self, key: StreamKey, how: &'static str, now: f64) {
        self.presence_rate.remove(&key);
        self.friend_wait.remove(&key);
        let Some(kind) = self.streams.get(&key).map(|s| s.kind) else { return };
        match kind {
            Kind::Track => {
                let mut sends = Sends::new();
                for id in self.mm.untrack(key) {
                    info!(ticket = %id, "search ended (tracker closed)");
                    self.drop_search(id, "search ended", now, &mut sends);
                }
                self.deferred_sends.extend(sends);
            }
            Kind::KeepUserSession => {
                let Some(uid) = self.session_user.remove(&key) else { return };
                for lobby in self.mm.lobbies.values_mut().chain(self.solos.values_mut()) {
                    lobby.watchers.retain(|w| w.stream != key);
                    lobby.pending.retain(|w| w.stream != key);
                    if let Some(seat) = lobby.seat_mut(&uid) {
                        if seat.streams.remove(&key) && seat.streams.is_empty() {
                            seat.streamless_since = Some(now);
                            seat.stream_end = Some(how);
                        }
                    }
                }
                if !self.session_user.values().any(|u| *u == uid) {
                    self.solos.remove(&uid);
                    self.forget_game(&uid, "last session stream ended");
                }
            }
            Kind::PresenceKeepAlive => {
                let Some((uid, user)) = self.caller_uid(key) else { return };
                let others = self.streams.iter().any(|(k, s)| *k != key && s.kind == Kind::PresenceKeepAlive
                    && self.caller_uid(*k).is_some_and(|(u, _)| u == uid));
                if !others && self.social.set_online(&uid, &user, false) {
                    let mut sends = Sends::new();
                    self.push_presence(&uid, &mut sends);
                    self.deferred_sends.extend(sends);
                }
            }
            _ => {}
        }
    }

    /// A seat ends: run its deferments and clean up its documents, announce
    /// REMOVED, retire it from open matches, hand over the host, drop the lobby when empty.
    fn leave(&mut self, lobby_id: LobbyId, uid: &str, reason: &str, now: f64, sends: &mut Sends) {
        let rules = self.rules.clone();
        let Some(lobby) = self.mm.lobbies.get_mut(&lobby_id) else { return };
        let Some(seat) = lobby.seat(uid) else { return };
        let (ussid, streams) = (seat.ussid, seat.streams.clone());
        // For the log: whether the game's mesh host goes (the lowest join_seq), and how its session ended.
        let (join_seq, mesh_host) = (seat.join_seq, lobby.mesh_host().is_some_and(|h| h.join_seq == seat.join_seq));
        let how = if !seat.streams.is_empty() { "streams open" } else { seat.stream_end.unwrap_or("no stream") };
        let streamless = seat.streamless_since.map_or_else(|| "-".to_owned(), |t| format!("{:.1}", now - t));
        let state = lobby.state;
        let (since_verdict, since_event_start) = lobby.event_timing(now);
        if mesh_host {
            // A host lost between races (mid-vote) freezes the lobby: its state, how and when say which case.
            let q = self.quality.get(users::tail(uid)).and_then(|q| q.summary(now));
            info!(lobby = %lobby_id, user = %users::tail(uid).chars().take(8).collect::<String>(), join_seq, state = state.as_str(), how,
                  since_verdict = %since_verdict, numbers = %crate::quality::shown(q.as_ref()), "host quality: the mesh host leaves");
        }
        let deferred: Vec<Write> = seat.deferments.values().flatten().cloned().collect();
        let t = now as u64;
        for w in deferred {
            match w {
                Write::Delete { name } => {
                    if let Some(doc) = lobby.docs.delete(&name) {
                        publish(lobby, &doc, ChangeKind::Removed, sends);
                    }
                }
                Write::Update { name, fields, mask, exists } => {
                    // the size caps of a direct write, against the lobby as it is now
                    let (too_big, lobby_full) = size_cap(&lobby.docs, &name, &fields);
                    if too_big || lobby_full {
                        warn!(lobby = %lobby_id, user = %uid, %name, too_big, lobby_full, "deferred document skipped (size cap)");
                        continue;
                    }
                    if let Some((doc, kind)) = lobby.docs.update(&name, fields, mask.as_deref(), exists, None, t) {
                        publish(lobby, &doc, kind, sends);
                    }
                }
                _ => {}
            }
        }
        // Only the leaver's own documents (named by its uid or ussid): it also last wrote each peer's
        // signalling inbox `__pgn/All/__stu/<peer uid>` and `__mt/nat_traversal`, which must stay
        // (the game's deferments cover what has to go).
        let own = [format!("/{uid}"), format!("/{ussid}")];
        for name in lobby.docs.written_by(uid) {
            if lobby.rules.keeps(&name) || !own.iter().any(|s| name.ends_with(s.as_str())) {
                continue;
            }
            if let Some(doc) = lobby.docs.delete(&name) {
                publish(lobby, &doc, ChangeKind::Removed, sends);
            }
        }
        let gone = Document::new(us_name(&*rules, &lobby.mode, uid, ussid), Fields::new(), t);
        publish(lobby, &gone, ChangeKind::Removed, sends);
        let made = lobby.rules.on_leave(ussid, now);
        publish_made(lobby, made, now, sends);
        lobby.watchers.retain(|w| !streams.contains(&w.stream));
        lobby.pending.retain(|w| !streams.contains(&w.stream));
        let was_host = lobby.host.as_deref() == Some(uid);
        let lobby_mode = lobby.mode.clone();
        self.mm.remove_seat(lobby_id, uid);
        info!(lobby = %lobby_id, mode = %lobby_mode, user = %uid, reason, join_seq, how, streamless_secs = %streamless, mesh_host,
              state = state.as_str(), since_verdict = %since_verdict, since_event_start = %since_event_start, "seat left");
        if let Some(l) = self.mm.lobbies.get(&lobby_id) {
            room_order(l, "leave");
        }
        if let Some(lobby) = self.mm.lobbies.get_mut(&lobby_id) {
            lobby.note_left(uid, now);
            if was_host {
                lobby.lost_host();
                // `__gs/f` is not republished: `mcn` does not choose the mesh host, and a game's
                // reaction to a changed fixed document mid-session is unknown.
            }
            lobby.refresh_state(now);
            release_pending(lobby, sends);
        }
    }

    /// Searches that wait for a match to end: seat those whose turn came, and tell the rest that the search goes on.
    fn serve_waiting(&mut self, now: f64, sends: &mut Sends) {
        self.mm.fold(now);
        for id in self.mm.over(now) {
            for t in self.mm.search_of(id) {
                if let Some(t) = self.mm.tickets.get_mut(&t) {
                    info!(user = %t.uid(), ticket = %t.id, "search timed out");
                    let last = msgs::ticket_timed_out(users::tenant(&t.user), &t.name_id().to_string(), &t.mode);
                    for k in t.trackers.drain() {
                        sends.push((k, Out::Message(last.clone())));
                        sends.push((k, Out::ok()));
                    }
                }
                self.mm.cancel(t);
            }
        }
        for id in self.mm.waiting() {
            let Some((uid, mode)) = self.mm.tickets.get(&id).map(|t| (t.uid().to_owned(), t.mode.clone())) else { continue };
            let prefer = self.group_lobby(&uid, &mode, now).map(|(l, _)| l);
            let numbers = &mut self.users;
            if let Some(a) = self.mm.seat(id, |u| numbers.number(u), now, prefer) {
                self.assign(a, now, sends);
            }
        }
        for id in self.mm.silent(SEARCH_REFRESH_SECS, now) {
            let Some(t) = self.mm.tickets.get(&id) else { continue };
            let msg = msgs::ticket_searching(users::tenant(&t.user), &t.name_id().to_string(), &t.mode);
            sends.extend(t.trackers.iter().map(|k| (*k, Out::Message(msg.clone()))));
        }
    }

    // ---- bans ------------------------------------------------------------------------------

    /// Enforce a ban from now: the profile for good, its address until 14 days after the ban.
    fn note_ban(&mut self, b: &BanReport) {
        if !b.name.trim().is_empty() {
            self.banned.insert(users::ticket_user_id(&b.name));
        }
        if let Some(ip) = b.ip.as_deref().and_then(|ip| ip.parse::<std::net::IpAddr>().ok()) {
            let until = b.at as f64 + IP_BAN_SECS;
            let e = self.banned_ips.entry(ip.to_canonical()).or_insert(until);
            *e = e.max(until);
        }
    }

    /// Is the address of this stream's connection banned now?
    fn ip_banned(&self, key: StreamKey, now: f64) -> bool {
        self.streams.get(&key).is_some_and(|s| self.banned_ips.get(&s.peer.to_canonical()).is_some_and(|until| now < *until))
    }

    /// A game wrote `claimed` as its own name while its seat ticket says `registered`: ban the
    /// profile and the address, tell the seat server, drop the player.
    fn ban_spoofer(&mut self, key: StreamKey, uid: &str, registered: &str, claimed: &str, now: f64, sends: &mut Sends) {
        let peer = self.streams.get(&key).map(|s| s.peer.to_canonical());
        let lobby = self.mm.lobby_of(uid).map_or_else(|| "-".to_owned(), |l| l.to_string());
        let ussid = self.users.number(uid);
        let shown: String = claimed.chars().take(64).collect();
        warn!(lobby = %lobby, user = %uid, ussid, registered = %registered, claimed = ?shown,
              peer = %peer.map_or_else(|| "-".to_owned(), |p| p.to_string()), "name spoofing: profile and address banned");
        let ban = BanReport {
            name: self.users.key(uid).unwrap_or(registered).to_owned(),
            // Loopback is this machine (a local test, a proxy): never an address to ban.
            ip: peer.filter(|ip| !ip.is_loopback() && !ip.is_unspecified()).map(|ip| ip.to_string()),
            reason: "name spoofing".into(),
            detail: format!("claimed {shown:?} in lobby {lobby} (ussid {ussid})"),
            at: now as u64,
        };
        self.note_ban(&ban);
        self.ban_outbox.push(ban);
        self.ban_signal.notify_one();
        self.expel(uid, now, sends);
    }

    /// A client signed in as `me` (known by `name`, if it proved who it is) claimed to be `claimed` in `how`: the
    /// profile and the address are banned, the seat server told, the player dropped. Without a profile name only
    /// the address is banned.
    #[allow(clippy::too_many_arguments)]
    fn ban_impersonator(&mut self, key: StreamKey, name: Option<&str>, me: &str, claimed: &str, how: &str, now: f64, sends: &mut Sends) {
        let peer = self.streams.get(&key).map(|s| s.peer.to_canonical());
        let shown: String = claimed.chars().take(40).collect();
        warn!(user = %me, name = ?name, claimed = %shown, how, peer = %peer.map_or_else(|| "-".to_owned(), |p| p.to_string()),
              "impersonation: profile and address banned");
        let ban = BanReport {
            name: name.unwrap_or_default().to_owned(),
            ip: peer.filter(|ip| !ip.is_loopback() && !ip.is_unspecified()).map(|ip| ip.to_string()),
            reason: "impersonation".into(),
            detail: format!("signed in as {me}, claimed {shown} ({how})"),
            at: now as u64,
        };
        self.note_ban(&ban);
        if !ban.name.is_empty() || ban.ip.is_some() {
            self.ban_outbox.push(ban);
            self.ban_signal.notify_one();
        }
        self.banned_conns.insert(key.0, ban_message());
        self.expel(me, now, sends);
        sends.push((key, Out::status(code::PERMISSION_DENIED, ban_message())));
    }

    /// [`CoreConfig::flood`]: one call counted in its subject's flood bucket (every method, all its connections). True:
    /// the call is refused and already answered. Watch only logs; Enforce refuses calls over the budget, kicks a player
    /// who keeps it up (seats leave, connections end) and refuses it until its timeout ends.
    fn flooding(&mut self, call: &Call<'_>, subject: &str, out: &UnboundedSender<Out>, now: f64) -> bool {
        let enforce = self.cfg.flood == Flood::Enforce;
        if let Some(left) = self.flood.timed_out(subject, now) {
            let _ = out.send(Out::status(8, flood_message(left)));
            return true;
        }
        let verdict = self.flood.call(subject, call.path, now);
        if verdict == Flooding::No {
            return false;
        }
        let user = (!subject.starts_with("ip:")).then_some(subject);
        let name = user.and_then(|u| self.users.name(u)).map_or_else(|| "-".to_owned(), |n| n.to_string());
        let lobby = user.and_then(|u| self.mm.lobby_of(u)).map_or_else(|| "-".to_owned(), |l| l.to_string());
        match verdict {
            Flooding::No => false,
            Flooding::Over => {
                if enforce {
                    let _ = out.send(exhausted("too many calls"));
                }
                enforce
            }
            Flooding::Sustained(e) if !enforce => {
                warn!(subject, name = %name, peer = %call.peer, lobby = %lobby, secs = %format!("{:.0}", e.secs), calls = e.calls,
                      per_sec = %format!("{:.1}", e.per_sec()), top = %e.shown_top(), "flooding (watch only): would kick");
                false
            }
            Flooding::Sustained(e) => {
                let (strike, secs) = self.flood.kick(subject, now);
                let told = flood_message(secs);
                warn!(subject, name = %name, peer = %call.peer, lobby = %lobby, strike, timeout_mins = (secs / 60.0) as u64,
                      secs = %format!("{:.0}", e.secs), calls = e.calls, per_sec = %format!("{:.1}", e.per_sec()), top = %e.shown_top(),
                      "flooding: kicked");
                if let Some(uid) = user.map(str::to_owned) {
                    let mut sends = Sends::new();
                    self.expel_as(&uid, "flooding", &told, now, &mut sends);
                    self.flush(sends);
                }
                let _ = out.send(Out::status(code::PERMISSION_DENIED, told));
                true
            }
            Flooding::Ended(e) => {
                info!(subject, name = %name, secs = %format!("{:.0}", e.secs), calls = e.calls, per_sec = %format!("{:.1}", e.per_sec()),
                      top = %e.shown_top(), "flooding ended");
                false
            }
        }
    }

    /// Drop a banned player now: its seats leave the normal way (every other member gets its
    /// documents and its `__us` entry REMOVED, the host is handed over) without the reconnect
    /// grace, its search and group end, friends see it offline, every stream of its connections
    /// ends and those connections get no further answer.
    fn expel(&mut self, uid: &str, now: f64, sends: &mut Sends) {
        self.expel_as(uid, "banned", &ban_message(), now, sends);
    }

    /// [`Self::expel`] with its own reason (the lobby log's) and the message every stream ends with: a kick.
    fn expel_as(&mut self, uid: &str, reason: &'static str, message: &str, now: f64, sends: &mut Sends) {
        self.release_companions(uid, now, sends);
        let seated: Vec<LobbyId> = self.mm.lobbies.values().filter(|l| l.seat(uid).is_some()).map(|l| l.id).collect();
        for lobby in seated {
            self.leave(lobby, uid, reason, now, sends);
        }
        while let Some(t) = self.mm.ticket_of(uid).map(|t| t.id) {
            self.refuse_trackers(t, code::PERMISSION_DENIED, sends);
            self.mm.cancel(t);
        }
        self.groups.unbind(uid);
        self.solos.remove(uid);
        self.seat_sessions.remove(uid);
        if let Some(f) = self.friends.as_mut() {
            f.remove(uid);
        }
        let mine = |u: &String| users::tail(u) == uid;
        let conns: HashSet<ConnId> = self.conn_user.iter().filter(|(_, u)| mine(u)).map(|(c, _)| *c)
            .chain(self.session_user.iter().filter(|(_, u)| *u == uid).map(|(k, _)| k.0))
            .chain(self.streams.iter().filter(|(_, s)| s.user.as_ref().is_some_and(mine)).map(|(k, _)| k.0))
            .collect();
        let mut keys: Vec<StreamKey> = self.streams.keys().filter(|k| conns.contains(&k.0)).copied().collect();
        keys.sort_unstable();
        for k in keys {
            self.stream_ended(k, reason, now);
            sends.push((k, Out::status(code::PERMISSION_DENIED, message.to_owned())));
        }
        if self.social.presences.get(uid).is_some_and(|p| p.online) {
            let user = self.social.presences[uid].user.clone();
            self.social.set_online(uid, &user, false);
            self.push_presence(uid, sends);
        }
        self.conn_user.retain(|_, u| users::tail(u) != uid);
        self.session_user.retain(|_, u| u != uid);
        self.banned_conns.extend(conns.into_iter().map(|c| (c, message.to_owned())));
        self.pending_social = true;
    }

    fn tick(&mut self, now: f64) {
        self.banned_ips.retain(|_, until| now < *until);
        // Each new verdict: the members' host quality, once.
        let verdicts: Vec<(LobbyId, f64)> = self.mm.lobbies.values().filter_map(|l| l.event_ended_at.map(|t| (l.id, t))).filter(|(id, t)| self.verdicts_seen.get(id) != Some(t)).collect();
        for (id, t) in verdicts {
            self.verdicts_seen.insert(id, t);
            self.log_host_quality(id, "verdict", now);
        }
        self.verdicts_seen.retain(|id, _| self.mm.lobbies.contains_key(id));
        if self.quality.len() > 4096 {
            let online: HashSet<String> = self.conn_user.values().map(|u| users::tail(u).to_owned()).chain(self.session_user.values().cloned()).collect();
            self.quality.retain(|u, _| online.contains(u));
        }
        self.groups.sweep(now);
        let mut sends = Sends::new();
        let gathering: Vec<LobbyId> = self.mm.lobbies.values().filter(|l| l.state == LobbyState::Gathering).map(|l| l.id).collect();
        for l in gathering {
            self.note_parties(l, now);
        }
        for a in self.mm.tick(now) {
            self.assign(a, now, &mut sends);
        }
        let policy = self.mm.policy.clone();
        let mut leaving = Vec::new();
        for lobby in self.mm.lobbies.values_mut() {
            let made = lobby.rules.tick(now);
            publish_made(lobby, made, now, &mut sends);
            lobby.refresh_state(now);
            for seat in &lobby.seats {
                let streamless = seat.streamless_since.is_some_and(|t| now - t >= policy.leave_grace_secs);
                let never = seat.connected_at.is_none() && seat.assigned_at.is_some_and(|t| now - t >= policy.connect_timeout_secs);
                if streamless || never {
                    leaving.push((lobby.id, seat.uid().to_owned(), if never { "never connected" } else { "session closed" }));
                }
            }
        }
        leaving.extend(self.mm.superseded(now).into_iter().map(|(lobby, uid)| (lobby, uid, "moved to its new session")));
        for (lobby, uid, reason) in leaving {
            self.leave(lobby, &uid, reason, now, &mut sends);
        }
        self.serve_waiting(now, &mut sends);
        if now - self.swept >= 60.0 {
            self.swept = now;
            self.limiter.sweep(now);
            // Floods that stopped with no call since, such as a player who quit while flooding.
            for (subject, e) in self.flood.sweep(now) {
                let name = self.users.name(&subject).map_or_else(|| "-".to_owned(), |n| n.to_string());
                info!(subject, name = %name, secs = %format!("{:.0}", e.secs), calls = e.calls, per_sec = %format!("{:.1}", e.per_sec()),
                      top = %e.shown_top(), "flooding ended");
            }
        }
        // A roster that never names the caller (seat of an earlier boot): answer with what is known.
        let late: Vec<StreamKey> = self.friend_wait.iter().filter(|(_, at)| now >= **at).map(|(k, _)| *k).collect();
        for k in late {
            self.friend_wait.remove(&k);
            sends.push((k, Out::Message(self.friend_snapshot(k))));
        }
        // Friends/presence/messaging streams: refresh before the client's 60 s watchdog fires.
        if now - self.social_refreshed >= SOCIAL_REFRESH_SECS {
            self.social_refreshed = now;
            let timing = social::presence_timing();
            let ping = social::keepalive_ack();
            for (k, s) in &self.streams {
                match s.kind {
                    Kind::Presences => sends.push((*k, Out::Message(timing.clone()))),
                    // Presence KeepAlive is paced by the server: each KeepAliveResponse{1} makes the
                    // client send one heartbeat and re-arms its read deadline (audit 1).
                    Kind::PresenceKeepAlive => sends.push((*k, Out::Message(ping.clone()))),
                    Kind::FriendUsers if !self.friend_wait.contains_key(k) => sends.push((*k, Out::Message(self.friend_snapshot(*k)))),
                    // Any message re-arms the inbox's watchdog; an empty one carries nothing to act on. Not before
                    // the opening, which answers the client's half-close.
                    Kind::Inbox if !s.messages.is_empty() => sends.push((*k, Out::Message(Vec::new()))),
                    _ => {}
                }
            }
        }
        self.flush(sends);
    }
}

// ---- lobby-level helpers (no access to other lobbies) ----------------------------------------

/// One line per membership change: who is in the lobby by ussid (the game's mesh host, the earliest
/// join still here = the lowest `upcsid`, marked `*`) and the join order. A game crash record (UTC
/// time, lobby id, ussid) is matched to its room with it.
fn room_order(lobby: &Lobby, after: &str) {
    let (by_ussid, join_order) = lobby.order();
    info!(lobby = %lobby.id, mode = %lobby.mode, after, seats = lobby.seats.len(), players = lobby.players(), by_ussid = %by_ussid, join_order = %join_order, "room order");
}

/// Queue a change to every listener of `lobby` whose target covers the document.
fn publish(lobby: &Lobby, doc: &Document, kind: ChangeKind, sends: &mut Sends) {
    for w in lobby.watchers.iter().filter(|w| crate::docs::covers(&w.target, &doc.name)) {
        sends.push((w.stream, Out::Message(msgs::change(&w.session, w.target_id, kind, doc))));
    }
}

/// Store the documents the game's session rules made, as the server's, and tell the listeners.
fn publish_made(lobby: &mut Lobby, made: Vec<Document>, now: f64, sends: &mut Sends) {
    for doc in made {
        let kind = lobby.docs.put(doc.clone());
        publish(lobby, &doc, kind, sends);
    }
    lobby.refresh_state(now);
}

/// Every member who joined the lobby before `uid` (lower `join_seq`, which is the `upcsid` the game
/// sees) and is still here has its document in `collection`, so the newcomer's snapshot contains them.
/// The game makes the lowest `upcsid` among the `__pus` documents it holds the mesh host; answering
/// before the earlier members' documents are there let two players both see themselves as the lowest
/// and both host (deadlock: "waiting for other players"). `upcsid` is per lobby, so a late joiner
/// always has the highest one and never elects itself.
fn earlier_members_present(lobby: &Lobby, uid: &str, collection: &str) -> bool {
    let Some(me) = lobby.seat(uid) else { return true };
    let have = lobby.docs.ids_in(collection);
    lobby.seats.iter().filter(|s| s.join_seq < me.join_seq).all(|s| have.contains(&s.uid()))
}

fn release_pending(lobby: &mut Lobby, sends: &mut Sends) {
    let pending = std::mem::take(&mut lobby.pending);
    let mut still = Vec::new();
    for w in pending {
        let uid = lobby
            .seats
            .iter()
            .find(|s| s.streams.contains(&w.stream))
            .map(|s| s.uid().to_owned());
        match uid {
            Some(uid) if !earlier_members_present(lobby, &uid, &w.target) => still.push(w),
            Some(_) | None => {
                debug!(lobby = %lobby.id, target = %w.target, "deferred __pus listen released");
                let target = w.target.clone();
                lobby.watchers.push(w.clone());
                for doc in lobby.docs.matching(&target) {
                    sends.push((w.stream, Out::Message(msgs::change(&w.session, w.target_id, ChangeKind::Added, doc))));
                }
                sends.push((w.stream, Out::Message(msgs::op(&w.session, w.target_id, OP_CURRENT))));
                sends.push((w.stream, Out::Message(msgs::op(&w.session, w.target_id, OP_SUCCEEDED))));
            }
        }
    }
    lobby.pending.extend(still);
}

/// Answer one listen: its documents as ADDED, then "in sync" and "op done".
#[allow(clippy::too_many_arguments)]
fn answer(lobby: &mut Lobby, cfg: &CoreConfig, policy: &Policy, rules: &dyn GameRules, w: Watcher, uid: &str, now: u64, sends: &mut Sends) {
    let (key, session, tid) = (w.stream, w.session.clone(), w.target_id);
    let mut docs: Vec<Document> = Vec::new();
    let pgn = lobby.id.to_string();
    if w.target == US_PREFIX {
        // Every member, named as the game keys its members ([`GameRules::member_document_id`]: the ussid, unless
        // the game says otherwise).
        for s in &lobby.seats {
            docs.push(member_document(rules, &lobby.mode, s, &pgn, now));
        }
    } else if w.target == "docs/__gs/" {
        docs.push(fixed_document(lobby, cfg, policy, now));
        docs.extend(lobby.docs.matching(&w.target).into_iter().filter(|d| d.name != GS_FIXED).cloned());
    } else if let Some(id) = w.target.strip_prefix(US_PREFIX).filter(|id| !id.is_empty()) {
        let (ussid, seq, team) =
            lobby.seat(id).or_else(|| lobby.seat(uid)).map_or((1, 1, None), |s| (s.ussid, s.join_seq, s.team.as_deref()));
        match lobby.seat(id).filter(|_| rules.members_by_user(&lobby.mode)) {
            Some(s) => docs.push(member_document(rules, &lobby.mode, s, &pgn, now)),
            None => docs.push(user_session_document(&w.target, id, ussid, seq, team, &pgn, now)),
        }
        docs.push(fixed_document(lobby, cfg, policy, now));
    } else {
        docs.extend(lobby.docs.matching(&w.target).into_iter().cloned());
    }
    for doc in &docs {
        sends.push((key, Out::Message(msgs::change(&session, tid, ChangeKind::Added, doc))));
    }
    sends.push((key, Out::Message(msgs::op(&session, tid, OP_CURRENT))));
    sends.push((key, Out::Message(msgs::op(&session, tid, OP_SUCCEEDED))));
    let single_us = w.target.starts_with(US_PREFIX) && w.target != US_PREFIX;
    if !w.target.is_empty() && !single_us {
        lobby.watchers.push(w);
    }
}

/// The size caps on storing the document `name` with `fields` in a lobby's `docs`: `(too_big, lobby_full)`. `too_big`:
/// its encoded fields are over [`caps::DOC_BYTES`]; `lobby_full`: it is a new document and the lobby holds
/// [`caps::DOCS_PER_LOBBY`] already. Direct writes and deferments (when registered, and again when they run) answer to
/// the same caps.
fn size_cap(docs: &Store, name: &str, fields: &Fields) -> (bool, bool) {
    let too_big = fields.encode().0.len() > caps::DOC_BYTES;
    let lobby_full = docs.get(name).is_none() && docs.len() >= caps::DOCS_PER_LOBBY;
    (too_big, lobby_full)
}

/// What others see in the writer's own name field ([`GameRules::name_field`]) of the document `name`: the name of its
/// seat ticket (`registered`), whatever the game wrote there. Direct writes and deferments alike; nothing without a
/// ticket name, or where the write sets no such field.
fn show_registered_name(rules: &dyn GameRules, name: &str, fields: &mut Fields, writer: &str, writer_ussid: u32, registered: Option<&str>) {
    if let (Some(display), Some(field)) = (registered, rules.name_field(name, writer, writer_ussid)) {
        if fields.contains(field) {
            fields.set(field, Value::str(display));
        }
    }
}

/// The game's rules change the values of a member's write ([`GameRules::rewrite_fields`]): only of the fields the write
/// carries (one the rules add is dropped; the order of the rest is kept).
fn rewrite_fields(rules: &dyn GameRules, mode: &str, name: &str, fields: &mut Fields, writer: &str, writer_ussid: u32) {
    let carried: Vec<String> = fields.0.iter().map(|(k, _)| k.clone()).collect();
    rules.rewrite_fields(mode, name, writer, writer_ussid, fields);
    fields.0.retain(|(k, _)| carried.contains(k));
}

/// May a member's game write (or delete) this document? `__us/*` is the server's: each member's identity, written
/// only from its session. The rest is the game's to say ([`GameRules::may_write`]).
fn may_write(rules: &dyn GameRules, name: &str, writer: &str, writer_ussid: u32) -> bool {
    !name.starts_with(US_PREFIX) && rules.may_write(name, writer, writer_ussid)
}

/// The name a write claims for its writer: what it sets in the name field of the writer's own document
/// ([`GameRules::name_field`]). `None`: not such a write, or no name in it (an empty one claims nothing).
fn claimed_name(rules: &dyn GameRules, write: &Write, writer: &str, writer_ussid: u32) -> Option<String> {
    let Write::Update { name, fields, .. } = write else { return None };
    let claimed = match fields.get(rules.name_field(name, writer, writer_ussid)?)? {
        Value::Str(s) => s.clone(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        _ => return None,
    };
    let claimed = claimed.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!claimed.is_empty()).then(|| claimed.to_owned())
}

/// Is `claimed` the registered name? Compared trimmed and without case. The start of the registered name counts as
/// the name: a game may cut a nickname short, and a cut name is nobody else's. Anything else is a mismatch.
fn name_matches(registered: &str, claimed: &str) -> bool {
    let (registered, claimed) = (registered.trim().to_lowercase(), claimed.trim().to_lowercase());
    !claimed.is_empty() && registered.starts_with(&claimed)
}

/// A member's `__us/<id>` document name in the member collection. `st` 2 = present; a game's member listener erases
/// members with any other state. `tn` = the member's team name, when the game takes teams from the server.
fn us_name(rules: &dyn GameRules, mode: &str, uid: &str, ussid: u32) -> String {
    if rules.members_by_user(mode) {
        return format!("{US_PREFIX}{uid}");
    }
    format!("{US_PREFIX}{}", rules.member_document_id(mode, ussid))
}

/// The member document of `seat`, with the attributes the member gave itself.
fn member_document(rules: &dyn GameRules, mode: &str, seat: &crate::lobbies::Seat, pgn: &str, now: u64) -> Document {
    let name = us_name(rules, mode, seat.uid(), seat.ussid);
    let mut doc = user_session_document(&name, seat.uid(), seat.ussid, seat.join_seq, seat.team.as_deref(), pgn, now);
    if let Some(att) = &seat.attributes {
        doc.fields.set("att", att.clone());
    }
    doc
}

fn user_session_document(name: &str, uid: &str, ussid: u32, upcsid: u64, team: Option<&str>, pgn: &str, now: u64) -> Document {
    let mut fields = Fields::new()
        .with("uid", Value::str(uid))
        .with("ussid", Value::Int(ussid.into()))
        .with("ucsid", Value::Int(ussid.into()))
        .with("upcsid", Value::Int(upcsid as i64))
        .with("pgn", Value::str(pgn))
        .with("st", Value::Int(2));
    if let Some(team) = team {
        fields = fields.with("tn", Value::str(team));
    }
    Document::new(name, fields, now)
}

/// `__gs/f`: gsid, addr, p (NAT probe port), mcn (mesh creator),
/// maxu, rs (shared random bytes).
fn fixed_document(lobby: &Lobby, cfg: &CoreConfig, policy: &Policy, now: u64) -> Document {
    let fields = Fields::new()
        .with("gsid", Value::str(format!("gs-{}", lobby.id)))
        .with("addr", Value::str(&cfg.public_host))
        .with("p", Value::Int(cfg.nat_port.into()))
        .with("mcn", Value::str(lobby.host.clone().unwrap_or_default()))
        .with("maxu", Value::Int(lobby.maxu(policy).into()))
        .with("rs", Value::Bytes(lobby.secret.to_vec()));
    Document::new(GS_FIXED, fields, now)
}

fn ticket_name(tenant: &str, id: &str) -> Vec<u8> {
    crate::wire::Msg::new().bytes(1, format!("{tenant}/matchmakingTickets/{id}")).into_bytes()
}

/// A name other players can see: some letter, digit or symbol, never only spaces, controls or invisible marks.
fn visible_name(name: &str) -> bool {
    name.chars().any(|c| {
        !c.is_whitespace()
            && !c.is_control()
            && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{00AD}' | '\u{034F}' | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}' | '\u{180E}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0000}'..='\u{E007F}')
    })
}

/// Name claim of a seat ticket without checking its signature (development lobbies only).
fn unverified_ticket_name(token: &str) -> Option<(String, Option<String>)> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let name = v.get("name")?.as_str().filter(|n| !n.is_empty())?.to_owned();
    let sid = v.get("sid").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
    Some((name, sid))
}

/// The first 8 characters of a user resource's id (logs).
fn short_user(user: &str) -> String {
    user.rsplit('/').next().unwrap_or(user).chars().take(8).collect()
}

/// The document paths (printable runs with a '/') an encoded message holds, user ids shortened: the `session_out`
/// diagnostics.
fn paths_in(bytes: &[u8]) -> String {
    let mut out: Vec<String> = Vec::new();
    for run in bytes.split(|b| !(0x21..0x7f).contains(b)) {
        if run.len() >= 4 && run.contains(&b'/') && out.len() < 16 {
            let s = String::from_utf8_lossy(run);
            let s: Vec<String> = s.split('/').map(|p| if p.len() == 36 && p.matches('-').count() == 4 { p[..8].to_owned() } else { p.to_owned() }).collect();
            out.push(s.join("/"));
        }
    }
    out.join(",")
}

#[cfg(test)]
#[test]
fn paths_in_finds_document_paths() {
    let mut b = vec![0x0a, 0x20];
    b.extend_from_slice(b"docs/__us/0572e0f4-1111-2222-3333-444455556666");
    b.extend_from_slice(&[0x12, 0x03, 0x01, 0x02]);
    b.extend_from_slice(b"docs/__gs/m");
    assert_eq!(paths_in(&b), "docs/__us/0572e0f4,docs/__gs/m");
    assert_eq!(short_user("tenants/current/users/0572e0f4-1111"), "0572e0f4");
}

#[cfg(test)]
fn _assert_send_sync() {
    fn is<T: Send + Sync>() {}
    is::<Core>();
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn a_claimed_name_is_the_registered_one_without_case_or_its_start() {
        assert!(name_matches("Alex", "alex") && name_matches("Alex", " ALEX ") && name_matches("Zoë", "ZOË"));
        assert!(!name_matches("Alex", "Alexa") && !name_matches("Alex", "Bia") && !name_matches("Alex", "Local"));
        // a nickname the game cut (10 characters, or the field's 64 bytes) is still the player's own
        assert!(name_matches("Turbo_Racer_99", "Turbo_Race") && name_matches("Alexa", "Alex"));
        let long = "é".repeat(40);
        assert!(name_matches(&long, &"é".repeat(32)) && name_matches(&long, &long) && !name_matches(&long, &"é".repeat(41)));
        assert!(!name_matches("Alex", "") && !name_matches("Alex", "lex"));
    }

    /// A game whose members write their name into `docs/Profile/<ussid>`.
    struct Profiles;
    impl GameRules for Profiles {
        fn name_field(&self, name: &str, writer: &str, ussid: u32) -> Option<&'static str> {
            let id = name.strip_prefix("docs/Profile/")?;
            (id == writer || id.parse::<u32>().is_ok_and(|n| n == ussid)).then_some("name")
        }
    }

    #[test]
    fn only_a_name_in_the_writers_own_document_is_a_claim() {
        let w = |doc: &str, f: Fields| Write::Update { name: doc.into(), fields: f, mask: None, exists: None };
        let name = |n: &str| Fields::new().with("name", Value::str(n));
        let claimed = |w: &Write| claimed_name(&Profiles, w, "uid", 7);
        assert_eq!(claimed(&w("docs/Profile/7", name("Bia"))).as_deref(), Some("Bia"));
        assert_eq!(claimed(&w("docs/Profile/uid", name(" Bia\0"))).as_deref(), Some("Bia"));
        assert_eq!(claimed(&w("docs/Profile/7", Fields::new().with("name", Value::Bytes(b"Bia".to_vec())))).as_deref(), Some("Bia"));
        assert_eq!(claimed(&w("docs/Profile/8", name("Bia"))), None, "another member's: not a claim");
        assert_eq!(claimed(&w("docs/Other/7", name("Bia"))), None);
        assert_eq!(claimed(&w("docs/Profile/7", Fields::new().with("level", Value::Int(1)))), None);
        assert_eq!(claimed(&w("docs/Profile/7", name("  "))), None, "an empty name claims nothing");
        assert_eq!(claimed(&Write::Delete { name: "docs/Profile/7".into() }), None);
        assert_eq!(claimed_name(&NoRules, &w("docs/Profile/7", name("Bia")), "uid", 7), None, "a game without such a document");
        assert!(!may_write(&NoRules, "docs/__us/7", "uid", 7) && may_write(&NoRules, "docs/Profile/8", "uid", 7));
    }
}

#[cfg(test)]
mod size_cap_tests {
    use super::*;

    #[test]
    fn size_cap_is_the_document_and_the_lobby_caps() {
        let mut docs = Store::default();
        let small = Fields::new().with("n", Value::Int(1));
        let big = Fields::new().with("blob", Value::Bytes(vec![0; caps::DOC_BYTES]));
        assert_eq!(size_cap(&docs, "docs/A/1", &small), (false, false));
        assert_eq!(size_cap(&docs, "docs/A/1", &big), (true, false));
        for i in 0..caps::DOCS_PER_LOBBY {
            docs.put(Document::new(format!("docs/Fill/{i}"), small.clone(), 0));
        }
        assert_eq!(size_cap(&docs, "docs/A/1", &small), (false, true), "a new document in a full lobby");
        assert_eq!(size_cap(&docs, "docs/Fill/0", &small), (false, false), "an existing one may still change");
    }
}
