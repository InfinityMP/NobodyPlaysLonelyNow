// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The seat roster: every live session, N seats, a FIFO queue, and the
//! session-only friend graph. All in memory; nothing survives a restart.
//!
//! Time is passed in (unix milliseconds) so the rules are testable without
//! sleeping. Liveness: a session not heard from within its timeout is dropped
//! by [`Roster::sweep`] and the queue is promoted.

use std::collections::{BTreeMap, HashMap, VecDeque};

use rand::RngCore;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize};
use ticket::{Claims, Issuer};

use crate::names::{self, NameError};

#[derive(Debug, Clone)]
pub struct Rules {
    pub capacity: usize,
    pub max_queue: usize,
    pub seat_timeout_ms: u64,
    pub queue_timeout_ms: u64,
    pub heartbeat_ms: u64,
    pub queue_poll_ms: u64,
    pub ticket_ttl_secs: u64,
    pub server_name: String,
    /// NPLN endpoint (`host:port`) of the lobby the seated game connects to.
    pub lobby_endpoint: String,
    /// The lobby's TLS certificate(s), PEM, for the game patch to trust
    /// (a self-hosted lobby has its own; see [`lobby_ca_from_pem`]).
    pub lobby_ca: Option<String>,
    /// UDP port of the lobby's voice relay (0 = voice off).
    pub voice_port: u16,
    /// UDP port of the lobby's NAT check responder (0 = off).
    pub nat_port: u16,
    /// What the answers call a match that is being played.
    pub words: Words,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            capacity: 50,
            max_queue: 500,
            seat_timeout_ms: 60_000,
            queue_timeout_ms: 30_000,
            heartbeat_ms: 20_000,
            queue_poll_ms: 5_000,
            ticket_ttl_secs: 12 * 3600,
            server_name: product::get().id.into(),
            lobby_endpoint: "127.0.0.1:8905".into(),
            lobby_ca: None,
            voice_port: 8907,
            nat_port: 10025,
            words: Words::default(),
        }
    }
}

/// Largest `lobbyCa` the status carries (the patch reads at most 16 KiB).
pub const MAX_LOBBY_CA: usize = 16 * 1024;

/// Only the `CERTIFICATE` blocks of a PEM file: whatever else the file
/// holds (a private key by mistake, comments) never leaves the server.
pub fn lobby_ca_from_pem(pem: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = pem;
    while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
        let block = &rest[start..];
        let end = block.find("-----END CERTIFICATE-----")? + "-----END CERTIFICATE-----".len();
        out.push_str(&block[..end]);
        out.push('\n');
        rest = &block[end..];
    }
    (!out.is_empty() && out.len() <= MAX_LOBBY_CA).then_some(out)
}

#[derive(Debug, PartialEq, Eq)]
pub enum RosterError {
    Name(NameError),
    NameTaken,
    QueueFull,
    NotFound,
    /// The game's tickets name the player's account, and the sign-in gave none.
    NoAccount,
}

impl std::fmt::Display for RosterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RosterError::Name(e) => e.fmt(f),
            RosterError::NameTaken => f.write_str("that gamertag is in use on this server"),
            RosterError::QueueFull => f.write_str("the queue is full, try again later"),
            RosterError::NotFound => f.write_str("session not found or expired"),
            RosterError::NoAccount => f.write_str("this server needs your account from the Identity Provider: sign in again"),
        }
    }
}

/// What a game's own ticket is made from ([`TicketFormat`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seated<'a> {
    pub session: &'a str,
    /// The player's account id at the Identity Provider (`uid`): the same for the account's whole life, never
    /// another's, whatever its name.
    pub account: &'a str,
    pub name: &'a str,
    /// When it is signed, and until when it holds (unix seconds).
    pub iat: u64,
    pub exp: u64,
}

/// Makes a seat's ticket in the game's own format, in place of this server's signed one: for a game whose lobby
/// reads another. It is made again, like this server's, once past half its life (`[ticket] ttl_secs`).
pub type TicketFormat = std::sync::Arc<dyn Fn(&Seated<'_>) -> String + Send + Sync>;

impl From<NameError> for RosterError {
    fn from(e: NameError) -> Self {
        RosterError::Name(e)
    }
}

/// What a player plays on: the network's numbers.
pub const PC: u8 = 1;
pub const SWITCH: u8 = 2;
pub const PS5: u8 = 3;

/// What a player plays on, as a game says it ([`PC`], [`SWITCH`], [`PS5`]). Anything else says nothing: not known.
pub fn platform(said: &serde_json::Value) -> Option<u8> {
    [PC, SWITCH, PS5].into_iter().find(|p| said.as_u64() == Some(u64::from(*p)))
}

struct Session {
    key: String,
    name: String,
    seat: Option<Seat>,
    last_seen: u64,
    /// The lobby room this seat is in, as the lobby last reported it.
    room: Option<RoomView>,
    /// The address the join came from (a ban of the name bans it too).
    ip: Option<String>,
    /// The player's friends as the Identity Provider last said, and when (remote identity only).
    friends: Option<(Vec<String>, u64)>,
    /// What the game says of where its player is, for their friends' games ([`Roster::show`]).
    shown: String,
    /// What its player plays on, as the game says ([`Roster::play`]).
    map: Option<u32>,
    /// The identity token the player took the seat with, or a heartbeat's fresher one (remote identity only): what
    /// the server shows the Identity Provider to ask whether they still play ([`crate::recheck`]).
    identity: Option<String>,
    /// The player's account id, when its sign-in gave one ([`Seated::account`]).
    account: Option<String>,
    /// What the player plays on, as their game says of itself ([`platform`]).
    platform: Option<u8>,
    /// What its game plays with that others must share to meet it, as it said when it joined ([`Roster::join_with`]).
    /// Empty: none.
    content: String,
}

impl Session {
    fn new(key: String, name: &str, account: Option<&str>, now: u64) -> Self {
        Session {
            key,
            name: name.to_string(),
            seat: None,
            last_seen: now,
            room: None,
            ip: None,
            friends: None,
            shown: String::new(),
            map: None,
            identity: None,
            account: account.map(str::to_string),
            platform: None,
            content: String::new(),
        }
    }
}

/// The live lobbies, as the lobby sends them with its roster call.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LobbyList {
    /// Oldest first.
    pub lobbies: Vec<LobbyReport>,
    pub searching: Searching,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LobbyReport {
    /// What lets others join it; told only to who is in it ([`Roster::rooms_for`]).
    pub code: Option<String>,
    pub kind: String,
    /// `gathering`, `open`, `in_event` or `intermission`.
    pub state: String,
    pub capacity: usize,
    /// Seat session id (empty: the lobby does not know it) and local players of each member.
    pub members: Vec<(String, usize)>,
    /// The members' gamertags, in the same order: who a member is when its session is not one of this server's (the
    /// game outlived a restart, or its launcher took the seat again).
    pub names: Vec<Option<String>>,
    /// When the match being played started, and when the last one was over (ms since 1970).
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    /// The game's number of what the match is played on. (Lobbies from before December 2026 call it `course`.)
    #[serde(alias = "course")]
    pub map: Option<u32>,
}

/// Who searches and is in no lobby yet.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Searching {
    pub consoles: usize,
    pub players: usize,
    /// Who they are, as in [`LobbyReport`] (lobbies before this field send only the counts).
    pub members: Vec<(String, usize)>,
    pub names: Vec<Option<String>>,
}

/// `GET /seat/v1/lobbies`: the live lobbies for a status page. No lobby id, room code or address is in it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LobbiesView {
    /// When the lobby last reported (ms since 1970); null when it has not, or stopped: nothing is known then.
    pub at: Option<u64>,
    pub players: PlayersView,
    /// Oldest first, at most [`MAX_LISTED`].
    pub lobbies: Vec<LobbyView>,
    /// Who has a seat and is in no lobby: in the menus, or searching. Those who search first, then by gamertag; at
    /// most [`MAX_IDLE`]. Empty while `at` is null: who is in a lobby is not known then.
    pub idle: Vec<IdlePlayer>,
}

/// Players, not consoles: two on a split screen are two.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlayersView {
    /// Everyone with a seat.
    pub online: usize,
    pub in_lobbies: usize,
    pub searching: usize,
}

/// What the answers call a match that is being played. The defaults suit any game; one whose released clients or status
/// pages read other words names them here, and its answers have those in place of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Words {
    /// The state of a lobby or room whose match is being played.
    pub playing: &'static str,
    /// When that match started, and when the last one was over (ms since 1970).
    pub started_at: &'static str,
    pub ended_at: &'static str,
    /// The game's own number of what it is played on (a map, a stage); also the word a player's game says it with.
    pub map: &'static str,
}

impl Default for Words {
    fn default() -> Self {
        Words { playing: "playing", started_at: "startedAt", ended_at: "endedAt", map: "map" }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LobbyView {
    code: Option<String>,
    words: Words,
    pub kind: String,
    /// `waiting` (no match yet), [`Words::playing`], or `choosing` (the last match is over, the next not begun).
    pub state: &'static str,
    pub capacity: usize,
    pub players: Vec<LobbyPlayer>,
    /// While a match is played.
    pub started_at: Option<u64>,
    /// When the last match was over; null before the first.
    pub ended_at: Option<u64>,
    /// While a match is played: the game's number of what it is played on, when its rules or its players' games say it.
    pub map: Option<u32>,
}

/// Everything but the code.
impl Serialize for LobbyView {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut m = to.serialize_map(None)?;
        m.serialize_entry("kind", &self.kind)?;
        m.serialize_entry("state", self.state)?;
        m.serialize_entry("capacity", &self.capacity)?;
        m.serialize_entry("players", &self.players)?;
        m.serialize_entry(self.words.started_at, &self.started_at)?;
        m.serialize_entry(self.words.ended_at, &self.ended_at)?;
        m.serialize_entry(self.words.map, &self.map)?;
        m.end()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LobbyPlayer {
    pub name: String,
    /// Local players on that console.
    pub players: usize,
    /// [`PC`], [`SWITCH`] or [`PS5`], as the player's game says of itself: to be shown, never to be relied on. Left out when not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<u8>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IdlePlayer {
    pub name: String,
    /// Local players on that console; known only while it searches, else 1.
    pub players: usize,
    pub searching: bool,
    /// As in [`LobbyPlayer`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<u8>,
}

/// What a seated player's launcher reads of the rooms ([`Roster::rooms_for`]).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RoomsView {
    /// False when the lobby has not reported: there may be rooms all the same.
    pub known: bool,
    /// Everyone with a seat.
    pub online: usize,
    pub rooms: Vec<OpenRoom>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRoom {
    words: Words,
    pub code: Option<String>,
    pub yours: bool,
    pub kind: String,
    /// As in [`LobbyView`].
    pub state: &'static str,
    pub players: usize,
    pub capacity: usize,
    pub map: Option<u32>,
}

impl Serialize for OpenRoom {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut m = to.serialize_map(None)?;
        if let Some(code) = &self.code {
            m.serialize_entry("code", code)?;
        }
        m.serialize_entry("yours", &self.yours)?;
        m.serialize_entry("kind", &self.kind)?;
        m.serialize_entry("state", self.state)?;
        m.serialize_entry("players", &self.players)?;
        m.serialize_entry("capacity", &self.capacity)?;
        m.serialize_entry(self.words.map, &self.map)?;
        m.end()
    }
}

/// Players outside the lobbies the list shows.
pub const MAX_IDLE: usize = 256;
/// Lobbies the list shows, and members one may have.
pub const MAX_LISTED: usize = 100;
const MAX_LISTED_MEMBERS: usize = 64;
/// Local players one console can have, whatever a report says.
const MAX_LOCAL_PLAYERS: usize = 8;

/// A seat's room as the lobby knows it (sent with the roster call). Shown to that seat's own launcher and mod only
/// (`room` in [`View`]): which lobby, its ussid and everyone's for the launcher's crash records; what kind of lobby, its
/// state, its capacity and the player's role in it for the mod, which tells friends what the player does.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoomView {
    pub lobby: String,
    pub ussid: u32,
    /// Every member's ussid in join order (the lobby's `ussids_by_join`): the first is the game's mesh host.
    pub ussids: Vec<u32>,
    /// When the seat server got it (ms since 1970).
    #[serde(default)]
    pub at: u64,
    /// As in `GET /seat/v1/lobbies`: the lobby's kind, and its state in this server's words (`waiting`,
    /// [`Words::playing`], `choosing`), which the lobby reports as its own (`in_event`, ...). Optional (older lobbies
    /// send none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<usize>,
    /// What this player is in it by the game's rules (Splatoon Raiders: `caller`, who called for help). Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// A room older than this (the lobby stopped reporting) is no longer shown.
pub const ROOM_STALE_MS: u64 = 60_000;
/// Members a reported room may list.
const MAX_ROOM_USSIDS: usize = 64;

struct Seat {
    ticket: String,
    expires_at: u64,
}

/// What the launcher sees on create, poll and heartbeat.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct View {
    /// Random per process start: a change means the seat server restarted and
    /// this session is gone; rejoin for a fresh ticket.
    pub boot_id: String,
    pub session_id: String,
    pub name: String,
    pub state: &'static str, // "queued" | "seated"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    pub seats_total: usize,
    pub seats_free: usize,
    pub queued: usize,
    /// Poll/heartbeat again within this many ms.
    pub next_poll_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<TicketView>,
    /// The seat's lobby room (`null` when in none, or the lobby hasn't said).
    pub room: Option<RoomView>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TicketView {
    pub token: String,
    pub expires_at: u64,
    pub lobby: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RosterEntry {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The player's account id, when its sign-in gave one ([`Seated::account`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub alive: bool,
    pub friends: Vec<RosterFriend>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RosterFriend {
    /// The friend's seated session; absent when not seated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub name: String,
    pub seated: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub boot_id: String,
    pub name: String,
    /// NPLN `host:port` of this server's lobby.
    pub lobby_endpoint: String,
    /// The lobby's certificate(s), PEM: the launcher hands them to the game
    /// patch, which trusts them for this server's lobby.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lobby_ca: Option<String>,
    /// UDP port of the lobby's voice relay, on the lobby host (0 = voice off).
    pub voice_port: u16,
    /// UDP port of the lobby's NAT check responder, on the lobby host (0 = off). Games name the stock port, 10025;
    /// a host with several games gives each its own.
    pub nat_port: u16,
    pub seats_total: usize,
    pub seated: usize,
    pub queued: usize,
    /// Live lobbies per matchmaking mode, as the lobby last reported them
    /// (empty when it hasn't, or stopped reporting). Lobbies have no cap:
    /// they open and close with the players.
    pub lobbies: BTreeMap<String, usize>,
    /// What a report can be about. Absent on servers older than chat rooms.
    pub report_kinds: &'static [&'static str],
}

/// A lobby report older than this no longer shows in the status.
const LOBBIES_STALE_MS: u64 = 60_000;
/// At most this many modes per report; longer names are dropped.
const MAX_LOBBY_MODES: usize = 16;
const MAX_MODE_LEN: usize = 32;

/// A mode or a kind that can be shown as it came.
fn is_word(m: &str) -> bool {
    !m.is_empty() && m.len() <= MAX_MODE_LEN && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub struct Roster {
    boot_id: String,
    rules: Rules,
    issuer: Issuer,
    /// The game's own tickets, if it has them.
    format: Option<TicketFormat>,
    sessions: HashMap<String, Session>,
    by_name: HashMap<String, String>, // name key -> sid
    queue: VecDeque<String>,
    seated: usize,
    changes: u64,
    lobbies: BTreeMap<String, usize>,
    lobbies_at: u64,
    /// The live lobbies one by one, and when they were reported.
    list: Option<(LobbyList, u64)>,
    /// The latest `now` seen (rooms go stale against it).
    now: u64,
    /// Players whose session ended because the Identity Provider said they no longer play, by name key: the lobby
    /// refuses them like banned names until they sit down again ([`Roster::ended_names`]).
    ended: HashMap<String, Ended>,
    /// Moves whenever `ended` changes (the lobby's ban list revision carries it).
    ended_rev: u64,
}

/// A player the Identity Provider said no longer plays.
struct Ended {
    name: String,
    /// The identity token that was asked about: asked again, it tells when they play again.
    token: String,
    /// When their last seat ticket has expired for sure (ms): nothing left to refuse after it.
    until: u64,
}

pub struct Created {
    pub session_key: String,
    pub view: View,
}

/// How far past its poll interval a session must be silent before a
/// correct-PIN join of the same name takes it over.
pub const STALE_GRACE_MS: u64 = 5_000;

/// The log line of a seat that ends: why, how long its launcher had been silent, and whether the lobby had the player
/// in a room. None for a place in line.
fn end_line(s: &Session, now: u64, why: &str) -> Option<String> {
    s.seat.as_ref()?;
    let silent = now.saturating_sub(s.last_seen) as f64 / 1000.0;
    let in_lobby = s.room.as_ref().is_some_and(|r| now.saturating_sub(r.at) < ROOM_STALE_MS);
    Some(format!("seat: {} ended: {why} (last heard {silent:.1} s ago, in a lobby: {})", s.name, if in_lobby { "yes" } else { "no" }))
}

fn log_end(s: &Session, now: u64, why: &str) {
    if let Some(line) = end_line(s, now, why) {
        println!("{line}");
    }
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Roster {
    pub fn new(rules: Rules, issuer: Issuer) -> Self {
        // A ticket that says content is longer: a long server name or key id could take it past what lobbies read.
        let longest = Claims {
            v: 1,
            iss: rules.server_name.clone(),
            kid: String::new(),
            sid: random_hex(16),
            name: "x".repeat(32),
            iat: u64::MAX,
            exp: u64::MAX,
        };
        let len = issuer.sign_content(longest, &"f".repeat(64)).len();
        if len > ticket::MAX_LEN {
            eprintln!(
                "seat: a ticket that says content can be {len} characters, past the {} lobbies read: shorten the server name \
                 or the ticket key id, or players who join with content cannot sign in",
                ticket::MAX_LEN
            );
        }
        Self {
            boot_id: random_hex(8),
            rules,
            issuer,
            format: None,
            sessions: HashMap::new(),
            by_name: HashMap::new(),
            queue: VecDeque::new(),
            seated: 0,
            changes: 0,
            lobbies: BTreeMap::new(),
            lobbies_at: 0,
            list: None,
            now: 0,
            ended: HashMap::new(),
            ended_rev: 0,
        }
    }

    /// Seats get tickets of the game's own `format`, and only players whose sign-in gives their account get one.
    pub fn with_ticket_format(mut self, format: TicketFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// Whether a seat takes the player's account ([`Roster::with_ticket_format`]).
    pub fn needs_account(&self) -> bool {
        self.format.is_some()
    }

    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    pub fn issuer(&self) -> &Issuer {
        &self.issuer
    }

    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    /// A player asks for a seat (their PIN already checked). Seated at once if
    /// one is free, else queued. The name's own session, silent past its poll
    /// interval (+ [`STALE_GRACE_MS`]: a launcher that crashed or was killed),
    /// is taken over: the new session keeps its seat or place in line. A live
    /// one (another launcher heartbeating) is `NameTaken`.
    pub fn join(&mut self, name: &str, now: u64) -> Result<Created, RosterError> {
        self.join_as(name, None, now)
    }

    /// [`Roster::join`] for the player of `account` ([`Seated::account`]), when the sign-in says it.
    pub fn join_as(&mut self, name: &str, account: Option<&str>, now: u64) -> Result<Created, RosterError> {
        self.join_with(name, account, "", now)
    }

    /// [`Roster::join_as`] for a player whose game plays with `content` that others must share to meet it (a pack of
    /// tracks, say): its tickets say it ([`ticket::Issuer::sign_content`]), and the game's server keeps it with those
    /// whose tickets say the same. Empty: none, as for [`Roster::join_as`].
    pub fn join_with(&mut self, name: &str, account: Option<&str>, content: &str, now: u64) -> Result<Created, RosterError> {
        if self.needs_account() && account.is_none_or(str::is_empty) {
            return Err(RosterError::NoAccount);
        }
        self.sweep(now);
        names::validate(name)?;
        // A seat again (the Identity Provider gave a token for it): no longer refused at the lobby.
        if self.ended.remove(&names::key(name)).is_some() {
            self.ended_rev += 1;
        }
        if let Some(old) = self.by_name.get(&names::key(name)).cloned() {
            let s = &self.sessions[&old];
            let poll = if s.seat.is_some() { self.rules.heartbeat_ms } else { self.rules.queue_poll_ms };
            if now.saturating_sub(s.last_seen) <= poll + STALE_GRACE_MS {
                return Err(RosterError::NameTaken);
            }
            return Ok(self.take_over(&old, name, account, content, now));
        }
        if self.queue.len() >= self.rules.max_queue && self.seated >= self.rules.capacity {
            return Err(RosterError::QueueFull);
        }
        let sid = random_hex(16);
        let key = random_hex(32);
        let session = Session { content: content.to_string(), ..Session::new(key.clone(), name, account, now) };
        self.sessions.insert(sid.clone(), session);
        self.by_name.insert(names::key(name), sid.clone());
        self.queue.push_back(sid.clone());
        self.changes += 1;
        self.promote(now);
        Ok(Created { session_key: key, view: self.view(&sid) })
    }

    /// Replace the stale session `old` with a new one (new id and key) in the
    /// same seat or place in line.
    fn take_over(&mut self, old: &str, name: &str, account: Option<&str>, content: &str, now: u64) -> Created {
        let prev = self.sessions.remove(old).expect("by_name points at a session");
        log_end(&prev, now, "taken over by a new session of the same player");
        let sid = random_hex(16);
        let key = random_hex(32);
        let seated = prev.seat.is_some();
        let session = Session { content: content.to_string(), ..Session::new(key.clone(), name, account, now) };
        self.sessions.insert(sid.clone(), session);
        self.by_name.insert(names::key(name), sid.clone());
        if seated {
            let seat = self.sign(&sid, now); // the ticket names the new session
            self.sessions.get_mut(&sid).expect("just inserted").seat = Some(seat);
        } else if let Some(q) = self.queue.iter_mut().find(|q| *q == old) {
            *q = sid.clone();
        }
        self.changes += 1;
        Created { session_key: key, view: self.view(&sid) }
    }

    fn session_mut(&mut self, sid: &str, key: &str) -> Result<&mut Session, RosterError> {
        match self.sessions.get_mut(sid) {
            Some(s) if s.key == key => Ok(s),
            _ => Err(RosterError::NotFound),
        }
    }

    /// Poll (queued) or heartbeat (seated): keeps the session alive.
    pub fn touch(&mut self, sid: &str, key: &str, now: u64) -> Result<View, RosterError> {
        self.sweep(now);
        self.session_mut(sid, key)?.last_seen = now;
        self.renew_ticket(sid, now);
        Ok(self.view(sid))
    }

    /// Past half its lifetime, a seated session's ticket is re-signed so a
    /// long session never presents an expired one.
    fn renew_ticket(&mut self, sid: &str, now: u64) {
        let half = self.rules.ticket_ttl_secs / 2;
        let due = self.sessions[sid]
            .seat
            .as_ref()
            .is_some_and(|seat| seat.expires_at.saturating_sub(now / 1000) < half);
        if due {
            let seat = self.sign(sid, now);
            self.sessions.get_mut(sid).expect("touched session exists").seat = Some(seat);
        }
    }

    fn sign(&self, sid: &str, now: u64) -> Seat {
        let s = &self.sessions[sid];
        let iat = now / 1000;
        let exp = iat + self.rules.ticket_ttl_secs;
        // A seat of the game's own format always has an account (`join_as`).
        let ticket = match (&self.format, &s.account) {
            (Some(format), Some(account)) => format(&Seated { session: sid, account, name: &s.name, iat, exp }),
            _ => self.issuer.sign_content(
                Claims {
                    v: 1,
                    iss: self.rules.server_name.clone(),
                    kid: String::new(),
                    sid: sid.to_string(),
                    name: s.name.clone(),
                    iat,
                    exp,
                },
                &s.content,
            ),
        };
        Seat { ticket, expires_at: exp }
    }

    /// Leave: frees the seat or the place in line. Idempotent.
    pub fn leave(&mut self, sid: &str, key: &str, now: u64) {
        if self.session_mut(sid, key).is_ok() {
            self.remove(sid, now, "given back by the player's game or launcher");
            self.promote(now);
        }
    }

    /// End the live session using `name`, if any (its profile was deleted).
    pub fn drop_name(&mut self, name: &str, now: u64) {
        if let Some(sid) = self.by_name.get(&names::key(name)).cloned() {
            self.remove(&sid, now, "banned or profile deleted");
            self.promote(now);
        }
    }

    /// The name a session plays as.
    /// Keep the player's latest identity token (remote identity).
    pub fn set_identity(&mut self, sid: &str, token: &str) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.identity = Some(token.to_string());
        }
    }

    /// Every session's (id, identity token), seated or queued.
    pub fn identities(&self) -> Vec<(String, String)> {
        self.sessions.iter().filter_map(|(sid, s)| s.identity.clone().map(|t| (sid.clone(), t))).collect()
    }

    /// End the session `sid` (seated or queued) if it still holds `token`, as the Identity Provider was asked about:
    /// its player no longer plays. Its name, if it was ended. The lobby sees the seat dead at its next roster call.
    pub fn drop_if_identity(&mut self, sid: &str, token: &str, now: u64) -> Option<String> {
        let s = self.sessions.get(sid).filter(|s| s.identity.as_deref() == Some(token))?;
        let name = s.name.clone();
        self.remove(sid, now, "refused by the Identity Provider");
        self.promote(now);
        let until = now + self.rules.ticket_ttl_secs * 1000;
        self.ended.insert(names::key(&name), Ended { name: name.clone(), token: token.to_string(), until });
        self.ended_rev += 1;
        Some(name)
    }

    /// Players ended by [`Self::drop_if_identity`], refused at the lobby until they sit down again, the Identity
    /// Provider says they play again ([`Self::forgive`]), or their last seat ticket has expired.
    pub fn ended_names(&mut self, now: u64) -> Vec<String> {
        let before = self.ended.len();
        self.ended.retain(|_, e| now < e.until);
        if self.ended.len() != before {
            self.ended_rev += 1;
        }
        let mut names: Vec<String> = self.ended.values().map(|e| e.name.clone()).collect();
        names.sort();
        names
    }

    /// A number that moves whenever [`Self::ended_names`] does.
    pub fn ended_rev(&self) -> u64 {
        self.ended_rev
    }

    /// Every ended player's (name key, identity token), to ask the Identity Provider whether they play again.
    pub fn ended_identities(&self) -> Vec<(String, String)> {
        self.ended.iter().map(|(k, e)| (k.clone(), e.token.clone())).collect()
    }

    /// The Identity Provider says this ended player plays again (asked with `token`): no longer refused.
    pub fn forgive(&mut self, key: &str, token: &str) -> Option<String> {
        let name = self.ended.get(key).filter(|e| e.token == token)?.name.clone();
        self.ended.remove(key);
        self.ended_rev += 1;
        Some(name)
    }

    pub fn name_of(&self, sid: &str) -> Option<&str> {
        self.sessions.get(sid).map(|s| s.name.as_str())
    }

    /// The account of the player of session `sid`, if its sign-in gave one.
    pub fn account_of(&self, sid: &str) -> Option<String> {
        self.sessions.get(sid)?.account.clone()
    }

    /// The room of session `sid` as its lobby last reported it, unless that was a minute ago or more ([`ROOM_STALE_MS`]).
    pub fn room_of(&self, sid: &str, now: u64) -> Option<RoomView> {
        self.sessions.get(sid)?.room.clone().filter(|r| now.saturating_sub(r.at) < ROOM_STALE_MS)
    }

    /// What the player of session `sid` plays on, as their game said ([`platform`]).
    pub fn platform_of(&self, sid: &str) -> Option<u8> {
        self.sessions.get(sid)?.platform
    }

    /// Keep a session's friends, as its player's Identity Provider gave them.
    pub fn set_friends(&mut self, sid: &str, friends: Vec<String>, now: u64) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.friends = Some((friends, now));
        }
    }

    /// Whether a session's friends were never read, or were read at least `every_ms` ago.
    pub fn friends_due(&self, sid: &str, now: u64, every_ms: u64) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.friends.as_ref().is_none_or(|(_, at)| now.saturating_sub(*at) >= every_ms))
    }

    /// Accepted friendships of the named sessions' players, as (name key, friend's name) pairs, from the friends
    /// kept with [`Roster::set_friends`] (what the registry's `friends_among` gives under local identity).
    pub fn friend_pairs(&self, sids: &[String]) -> Vec<(String, String)> {
        sids.iter()
            .filter_map(|sid| self.sessions.get(sid))
            .flat_map(|s| {
                let key = names::key(&s.name);
                s.friends.iter().flat_map(|(l, _)| l.iter()).map(move |f| (key.clone(), f.clone()))
            })
            .collect()
    }

    /// What the game of a seated session shows its player's friends: only that game knows what it means. False when
    /// the session has no seat.
    pub fn show(&mut self, sid: &str, data: String) -> bool {
        match self.sessions.get_mut(sid) {
            Some(s) if s.seat.is_some() => {
                s.shown = data;
                true
            }
            _ => false,
        }
    }

    /// What a seated session shows.
    pub fn shown(&self, sid: &str) -> Option<&str> {
        self.sessions.get(sid).filter(|s| s.seat.is_some()).map(|s| s.shown.as_str())
    }

    /// What a seated session's player plays on, as that player's own game says: shown, never trusted. None: no match.
    /// False when the session has no seat.
    pub fn play(&mut self, sid: &str, map: Option<u32>) -> bool {
        match self.sessions.get_mut(sid) {
            Some(s) if s.seat.is_some() => {
                s.map = map;
                true
            }
            _ => false,
        }
    }

    /// The rooms a seated player may know of: those anyone may come into, and their own. Nobody is named, and only
    /// their own room has its code.
    pub fn rooms_for(&mut self, sid: &str, now: u64) -> RoomsView {
        let view = self.lobbies(now);
        let name = self.name_of(sid).unwrap_or("").to_owned();
        let rooms = view.lobbies.into_iter().filter_map(|l| {
            let yours = l.players.iter().any(|p| p.name == name);
            (yours || l.kind != "friend").then(|| OpenRoom {
                words: l.words,
                code: l.code.filter(|_| yours),
                yours,
                kind: l.kind,
                state: l.state,
                players: l.players.iter().map(|p| p.players).sum(),
                capacity: l.capacity,
                map: l.map,
            })
        });
        RoomsView { known: view.at.is_some(), online: view.players.online, rooms: rooms.collect() }
    }

    /// What this server's answers call a match that is being played.
    pub fn words(&self) -> Words {
        self.rules.words
    }

    /// Note the address a session was created from.
    pub fn set_ip(&mut self, sid: &str, ip: &str) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.ip = Some(ip.to_string());
        }
    }

    /// Note what the player of a session plays on ([`platform`]).
    pub fn set_platform(&mut self, sid: &str, platform: Option<u8>) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.platform = platform;
        }
    }

    /// The address the live session of `name` was created from.
    pub fn ip_of(&self, name: &str) -> Option<String> {
        self.sessions.get(self.by_name.get(&names::key(name))?)?.ip.clone()
    }

    /// Drop sessions not heard from in time, then fill free seats.
    pub fn sweep(&mut self, now: u64) {
        self.now = self.now.max(now);
        let (seat_to, queue_to) = (self.rules.seat_timeout_ms, self.rules.queue_timeout_ms);
        let dead: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                let to = if s.seat.is_some() { seat_to } else { queue_to };
                now.saturating_sub(s.last_seen) > to
            })
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in &dead {
            self.remove(sid, now, "no heartbeat");
        }
        self.promote(now);
    }

    fn remove(&mut self, sid: &str, now: u64, why: &str) {
        if let Some(s) = self.sessions.remove(sid) {
            log_end(&s, now, why);
            self.changes += 1;
            self.by_name.remove(&names::key(&s.name));
            if s.seat.is_some() {
                self.seated -= 1;
            } else {
                self.queue.retain(|q| q != sid);
            }
        }
    }

    fn promote(&mut self, now: u64) {
        while self.seated < self.rules.capacity {
            let Some(sid) = self.queue.pop_front() else { break };
            let seat = self.sign(&sid, now);
            let s = self.sessions.get_mut(&sid).expect("queued session exists");
            s.seat = Some(seat);
            // A newly seated player gets a full heartbeat window.
            s.last_seen = now;
            self.seated += 1;
            self.changes += 1;
        }
    }

    /// The seated session named `name` (case-insensitive), if any.
    fn seated_by_name(&self, name: &str) -> Option<(&String, &Session)> {
        let sid = self.by_name.get(&names::key(name))?;
        let s = self.sessions.get(sid)?;
        s.seat.as_ref().map(|_| (sid, s))
    }

    /// "seated" or "queued" for the live session named `name`.
    pub fn state_of(&self, name: &str) -> Option<&'static str> {
        let s = self.sessions.get(self.by_name.get(&names::key(name))?)?;
        Some(if s.seat.is_some() { "seated" } else { "queued" })
    }

    /// The seated session id and spelling for `name`, if seated.
    pub fn seated(&self, name: &str) -> Option<(String, String)> {
        self.seated_by_name(name).map(|(sid, s)| (sid.clone(), s.name.clone()))
    }

    /// Bumped whenever a session comes, goes or gets its seat (friends'
    /// launchers long-poll on it).
    pub fn changes(&self) -> u64 {
        self.changes
    }

    fn view(&self, sid: &str) -> View {
        let s = &self.sessions[sid];
        let position = if s.seat.is_none() {
            self.queue.iter().position(|q| q == sid).map(|p| p + 1)
        } else {
            None
        };
        View {
            boot_id: self.boot_id.clone(),
            session_id: sid.to_string(),
            name: s.name.clone(),
            state: if s.seat.is_some() { "seated" } else { "queued" },
            position,
            seats_total: self.rules.capacity,
            seats_free: self.rules.capacity - self.seated,
            queued: self.queue.len(),
            next_poll_ms: if s.seat.is_some() { self.rules.heartbeat_ms } else { self.rules.queue_poll_ms },
            ticket: s.seat.as_ref().map(|seat| TicketView {
                token: seat.ticket.clone(),
                expires_at: seat.expires_at,
                lobby: self.rules.lobby_endpoint.clone(),
            }),
            room: s.room.clone().filter(|r| self.now.saturating_sub(r.at) < ROOM_STALE_MS),
        }
    }

    /// The lobby's rooms for the seats of its roster call: each of `sids` gets its entry in
    /// `rooms`, or none (not in a room). Malformed entries count as none.
    pub fn report_rooms(&mut self, sids: &[String], rooms: &HashMap<String, RoomView>, now: u64) {
        let words = self.rules.words;
        // A word the lobby says, kept only when it is one (a kind or a role it made up badly is left out).
        let word = |w: &Option<String>| w.clone().filter(|w| is_word(w) && w.len() <= 24);
        for sid in sids {
            if let Some(s) = self.sessions.get_mut(sid) {
                s.room = rooms
                    .get(sid)
                    .filter(|r| !r.lobby.is_empty() && r.lobby.len() <= 64 && r.ussids.len() <= MAX_ROOM_USSIDS)
                    .map(|r| {
                        // the lobby's join order, the mesh host first (2026-12-31: a sort here undid it, so the
                        // isHost flag went to the lowest ussid); a repeat is dropped where it comes again
                        let mut seen = std::collections::HashSet::new();
                        let mut ussids = r.ussids.clone();
                        ussids.retain(|u| seen.insert(*u));
                        let state = r.state.as_deref().map(|s| match s {
                            "in_event" => words.playing,
                            "intermission" => "choosing",
                            _ => "waiting",
                        });
                        RoomView {
                            lobby: r.lobby.clone(),
                            ussid: r.ussid,
                            ussids,
                            at: now,
                            kind: word(&r.kind),
                            state: state.map(str::to_owned),
                            capacity: r.capacity.filter(|&c| c <= MAX_ROOM_USSIDS),
                            role: word(&r.role),
                        }
                    });
            }
        }
    }

    /// The lobby's view of its players: alive = still seated. `friends` is
    /// filled by the caller (from the registry).
    pub fn roster(&mut self, sids: &[String], now: u64) -> Vec<RosterEntry> {
        self.sweep(now);
        sids.iter()
            .map(|sid| match self.sessions.get(sid).filter(|s| s.seat.is_some()) {
                Some(s) => RosterEntry {
                    session_id: sid.clone(),
                    name: Some(s.name.clone()),
                    account: s.account.clone(),
                    alive: true,
                    friends: vec![],
                },
                None => RosterEntry { session_id: sid.clone(), name: None, account: None, alive: false, friends: vec![] },
            })
            .collect()
    }

    /// The seated session of the player of `account` ([`Seated::account`]), if seated.
    pub fn seated_by_account(&self, account: &str) -> Option<String> {
        let mine = |s: &Session| s.seat.is_some() && s.account.as_deref() == Some(account);
        self.sessions.iter().find(|(_, s)| mine(s)).map(|(sid, _)| sid.clone())
    }

    /// The account of the session `sid`, when its first sign-in gave none and a fresher one does.
    pub fn set_account(&mut self, sid: &str, account: Option<&str>) {
        let (Some(s), Some(account)) = (self.sessions.get_mut(sid), account.filter(|a| !a.is_empty())) else { return };
        s.account.get_or_insert_with(|| account.to_string());
    }

    pub fn status(&mut self, now: u64) -> Status {
        self.sweep(now);
        Status {
            boot_id: self.boot_id.clone(),
            name: self.rules.server_name.clone(),
            lobby_endpoint: self.rules.lobby_endpoint.clone(),
            lobby_ca: self.rules.lobby_ca.clone(),
            voice_port: self.rules.voice_port,
            nat_port: self.rules.nat_port,
            seats_total: self.rules.capacity,
            seated: self.seated,
            queued: self.queue.len(),
            lobbies: if now.saturating_sub(self.lobbies_at) < LOBBIES_STALE_MS { self.lobbies.clone() } else { BTreeMap::new() },
            report_kinds: &crate::registry::REPORT_KINDS,
        }
    }

    /// The lobby's live lobbies one by one (sent with its roster).
    pub fn report_list(&mut self, list: LobbyList, now: u64) {
        self.list = Some((list, now));
    }

    /// The live lobbies with their players' names. A member with no seat here (it just left, or its launcher has
    /// not come back since a restart) is left out, and so is a lobby with no one else.
    pub fn lobbies(&mut self, now: u64) -> LobbiesView {
        self.sweep(now);
        let Some((list, at)) = self.list.as_ref().filter(|(_, at)| now.saturating_sub(*at) < LOBBIES_STALE_MS) else {
            return LobbiesView { at: None, players: PlayersView { online: self.seated, ..Default::default() }, lobbies: vec![], idle: vec![] };
        };
        // A member's seat: its session's, else its gamertag's.
        let seat_of = |sid: &String, name: Option<&Option<String>>| {
            let named = || name?.as_deref().and_then(|n| self.by_name.get(&names::key(n)));
            let sid = if self.sessions.contains_key(sid) { sid } else { named()? };
            self.sessions.get_key_value(sid).filter(|(_, s)| s.seat.is_some())
        };
        let words = self.rules.words;
        // Once each: a game may hold a player in two sessions.
        let mut inside: HashMap<&str, usize> = HashMap::new();
        let mut lobbies = vec![];
        for l in &list.lobbies {
            let members: Vec<(&Session, usize)> = l
                .members
                .iter()
                .enumerate()
                .take(MAX_LISTED_MEMBERS)
                .filter_map(|(i, (sid, n))| {
                    let (sid, s) = seat_of(sid, l.names.get(i))?;
                    let n = (*n).clamp(1, MAX_LOCAL_PLAYERS);
                    let most = inside.entry(sid).or_insert(n);
                    *most = n.max(*most);
                    Some((s, n))
                })
                .collect();
            if members.is_empty() || lobbies.len() == MAX_LISTED {
                continue;
            }
            let state = match l.state.as_str() {
                "in_event" => words.playing,
                "intermission" => "choosing",
                _ => "waiting",
            };
            // What the members' games say: what most of them play on, so one that is wrong changes nothing.
            let mut maps: BTreeMap<u32, usize> = BTreeMap::new();
            for map in members.iter().filter_map(|(s, _)| s.map) {
                *maps.entry(map).or_default() += 1;
            }
            let said = maps.into_iter().max_by_key(|(_, n)| *n).map(|(map, _)| map);
            let playing = said.is_some() || l.state == "in_event";
            let state = if playing { words.playing } else { state };
            lobbies.push(LobbyView {
                code: l.code.clone(),
                words,
                kind: if is_word(&l.kind) { l.kind.clone() } else { "match".to_string() },
                state,
                capacity: l.capacity,
                players: members.iter().map(|(s, n)| LobbyPlayer { name: s.name.clone(), players: *n, platform: s.platform }).collect(),
                started_at: l.started_at.filter(|_| playing),
                ended_at: l.ended_at,
                map: l.map.or(said).filter(|_| playing),
            });
        }
        let in_lobbies: usize = inside.values().sum();
        let split = |players: usize, consoles: usize| players.saturating_sub(consoles);
        let searching = &list.searching;
        let seeking: HashMap<&str, usize> = searching
            .members
            .iter()
            .enumerate()
            .filter_map(|(i, (sid, n))| Some((seat_of(sid, searching.names.get(i))?.0.as_str(), (*n).clamp(1, MAX_LOCAL_PLAYERS))))
            .collect();
        let mut idle: Vec<IdlePlayer> = self
            .sessions
            .iter()
            .filter(|(sid, s)| s.seat.is_some() && !inside.contains_key(sid.as_str()))
            .map(|(sid, s)| {
                let n = seeking.get(sid.as_str());
                IdlePlayer { name: s.name.clone(), players: n.copied().unwrap_or(1), searching: n.is_some(), platform: s.platform }
            })
            .collect();
        idle.sort_by_cached_key(|p| (!p.searching, names::key(&p.name)));
        idle.truncate(MAX_IDLE);
        let players = PlayersView {
            online: self.seated + split(in_lobbies, inside.len()) + split(searching.players, searching.consoles),
            in_lobbies,
            searching: searching.players,
        };
        LobbiesView { at: Some(*at), players, lobbies, idle }
    }

    /// The lobby's count of live lobbies per mode (sent with its roster).
    pub fn report_lobbies(&mut self, lobbies: &BTreeMap<String, usize>, now: u64) {
        self.lobbies = lobbies
            .iter()
            .filter(|(m, _)| is_word(m))
            .take(MAX_LOBBY_MODES)
            .map(|(m, n)| (m.clone(), *n))
            .collect();
        self.lobbies_at = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ticket::TicketVerifier;

    fn roster(capacity: usize) -> Roster {
        let rules = Rules { capacity, max_queue: 3, ..Rules::default() };
        Roster::new(rules, Issuer::new("t", SigningKey::from_bytes(&[1; 32])))
    }

    #[test]
    fn seats_then_queues_then_promotes_on_leave() {
        let mut r = roster(1);
        let a = r.join("ana", 0).unwrap();
        assert_eq!(a.view.state, "seated");
        assert!(a.view.ticket.is_some());
        let b = r.join("bia", 0).unwrap();
        assert_eq!((b.view.state, b.view.position), ("queued", Some(1)));
        assert!(b.view.ticket.is_none());
        let c = r.join("cid", 0).unwrap();
        assert_eq!(c.view.position, Some(2));

        r.leave(&a.view.session_id, &a.session_key, 1);
        let b2 = r.touch(&b.view.session_id, &b.session_key, 2).unwrap();
        assert_eq!(b2.state, "seated");
        assert_eq!(r.touch(&c.view.session_id, &c.session_key, 2).unwrap().position, Some(1));
    }

    #[test]
    fn a_player_who_no_longer_plays_is_refused_until_their_ticket_is_over() {
        let mut r = roster(1);
        let a = r.join("Ana", 0).unwrap();
        let bia = r.join("Bia", 0).unwrap();
        let sid = a.view.session_id.clone();
        r.set_identity(&sid, "t1");
        // Asked with an older token than the session holds now: not this session's answer.
        r.set_identity(&sid, "t2");
        assert_eq!(r.drop_if_identity(&sid, "t1", 1), None);
        let rev = r.ended_rev();
        assert_eq!(r.drop_if_identity(&sid, "t2", 1).as_deref(), Some("Ana"));
        assert!(r.ended_rev() > rev);
        // The queue moves up; the name is refused at the lobby.
        assert_eq!(r.touch(&bia.view.session_id, &bia.session_key, 2).unwrap().state, "seated");
        assert_eq!(r.ended_names(2), vec!["Ana"]);
        assert_eq!(r.ended_identities(), vec![("ana".to_string(), "t2".to_string())]);
        assert_eq!(r.forgive("ana", "t1"), None);
        // Every ticket Ana held is over 12 h later.
        let ttl = r.rules.ticket_ttl_secs * 1000;
        assert_eq!(r.ended_names(ttl), vec!["Ana"]);
        assert_eq!(r.ended_names(ttl + 1), Vec::<String>::new());
    }

    #[test]
    fn ticket_verifies_and_names_the_session() {
        let mut r = roster(1);
        let a = r.join("Ana", 1_700_000_000_000).unwrap();
        let t = a.view.ticket.unwrap();
        let v = TicketVerifier::from_entries(&[format!("t:{}", r.issuer.public_key_b64())]).unwrap();
        let c = v.verify(&t.token, 1_700_000_001).unwrap();
        assert_eq!((c.sid.as_str(), c.name.as_str()), (a.view.session_id.as_str(), "Ana"));
        assert_eq!(c.exp, 1_700_000_000 + 12 * 3600);
    }

    #[test]
    fn a_ticket_says_the_content_its_player_joined_with_also_once_seated_from_the_line() {
        let mut r = roster(1);
        let v = TicketVerifier::from_entries(&[format!("t:{}", r.issuer.public_key_b64())]).unwrap();
        let content = |t: &str| v.verify_content(t, 1_700_000_001).unwrap().1;
        let a = r.join_with("Ana", None, "aa", 1_700_000_000_000).unwrap();
        assert_eq!(content(&a.view.ticket.unwrap().token), "aa");
        let b = r.join_with("Bia", None, "bb", 1_700_000_000_000).unwrap();
        assert!(b.view.ticket.is_none(), "in line");
        let c = r.join("Cid", 1_700_000_000_000).unwrap();
        r.leave(&a.view.session_id, &a.session_key, 1_700_000_000_000);
        let seated = r.touch(&b.view.session_id, &b.session_key, 1_700_000_000_000).unwrap();
        assert_eq!(content(&seated.ticket.unwrap().token), "bb");
        r.leave(&b.view.session_id, &b.session_key, 1_700_000_000_000);
        let seated = r.touch(&c.view.session_id, &c.session_key, 1_700_000_000_000).unwrap();
        assert_eq!(content(&seated.ticket.unwrap().token), "", "none");
    }

    #[test]
    fn a_game_s_own_ticket_takes_an_account() {
        let format: TicketFormat = std::sync::Arc::new(|s: &Seated<'_>| format!("{}|{}|{}|{}|{}", s.account, s.name, s.exp, s.iat, s.session));
        let mut r = roster(2).with_ticket_format(format);
        assert!(r.needs_account());
        assert_eq!(r.join("Ana", 0).err(), Some(RosterError::NoAccount));
        assert_eq!(r.join_as("Ana", Some(""), 0).err(), Some(RosterError::NoAccount));
        let a = r.join_as("Ana", Some("0123abcd"), 1_700_000_000_000).unwrap();
        let sid = &a.view.session_id;
        let expected = format!("0123abcd|Ana|{}|1700000000|{sid}", 1_700_000_000 + 12 * 3600);
        assert_eq!(a.view.ticket.unwrap().token, expected);
        assert_eq!(r.seated_by_account("0123abcd").as_ref(), Some(sid));
        assert_eq!((r.seated_by_account("other"), r.account_of(sid).as_deref()), (None, Some("0123abcd")));
        let entry = &r.roster(std::slice::from_ref(sid), 1_700_000_000_000)[0];
        assert_eq!((entry.alive, entry.account.as_deref()), (true, Some("0123abcd")));
        // A seat without the format keeps no account it was not given, and fills one in only once.
        let mut plain = roster(2);
        let b = plain.join("Bia", 0).unwrap();
        assert_eq!(plain.account_of(&b.view.session_id), None);
        plain.set_account(&b.view.session_id, Some("feed"));
        plain.set_account(&b.view.session_id, Some("beef"));
        assert_eq!(plain.account_of(&b.view.session_id).as_deref(), Some("feed"));
    }

    #[test]
    fn names_unique_case_insensitive_and_freed_on_leave() {
        let mut r = roster(5);
        let a = r.join("Ana", 0).unwrap();
        assert_eq!(r.join("ANA", 0).err(), Some(RosterError::NameTaken));
        r.leave(&a.view.session_id, &a.session_key, 0);
        assert!(r.join("ana", 0).is_ok());
    }

    #[test]
    fn a_stale_session_of_the_name_is_taken_over() {
        let mut r = roster(1);
        let a = r.join("Ana", 0).unwrap();
        let q = r.join("Bia", 0).unwrap();
        assert_eq!(q.view.state, "queued");
        // Ana's launcher heartbeats on time: a second launcher is refused.
        let hb = Rules::default().heartbeat_ms;
        assert_eq!(r.join("ana", hb + STALE_GRACE_MS).err(), Some(RosterError::NameTaken));
        // Silent past heartbeat + grace (killed): the new join keeps the seat, ahead of Bia.
        let b = r.join("ana", hb + STALE_GRACE_MS + 1).unwrap();
        assert_eq!(b.view.state, "seated");
        assert_ne!(b.view.session_id, a.view.session_id);
        assert!(r.touch(&a.view.session_id, &a.session_key, hb + STALE_GRACE_MS + 2).is_err(), "the old session is gone");
        assert_eq!(r.state_of("Bia"), Some("queued"));
        let (sid, _) = r.seated("Ana").unwrap();
        assert_eq!(sid, b.view.session_id);
        // Bia (queued) is replaced in her place in line.
        r.touch(&b.view.session_id, &b.session_key, 30_000).unwrap();
        let qp = Rules::default().queue_poll_ms;
        let q2 = r.join("Bia", 30_000.max(qp + STALE_GRACE_MS + 1)).unwrap();
        assert_eq!((q2.view.state, q2.view.position), ("queued", Some(1)));
    }

    #[test]
    fn invalid_names_rejected() {
        let mut r = roster(5);
        assert!(matches!(r.join("a b", 0), Err(RosterError::Name(_))));
        assert!(matches!(r.join("x", 0), Err(RosterError::Name(_))));
    }

    #[test]
    fn silent_seat_expires_and_queue_promotes() {
        let mut r = roster(1);
        let a = r.join("ana", 0).unwrap();
        let b = r.join("bia", 0).unwrap();
        // bia keeps polling, ana stops heartbeating.
        for t in (5_000..=60_000).step_by(5_000) {
            r.touch(&b.view.session_id, &b.session_key, t).unwrap();
        }
        assert_eq!(r.touch(&b.view.session_id, &b.session_key, 60_001).unwrap().state, "seated");
        assert_eq!(r.touch(&a.view.session_id, &a.session_key, 60_001), Err(RosterError::NotFound));
    }

    #[test]
    fn a_seat_that_ends_says_why() {
        let mut r = roster(1);
        let a = r.join("Ana", 0).unwrap().view.session_id;
        let b = r.join("Bia", 0).unwrap().view.session_id;
        let line = |r: &Roster, sid: &str| end_line(&r.sessions[sid], 60_100, "no heartbeat");
        assert_eq!(line(&r, &a).unwrap(), "seat: Ana ended: no heartbeat (last heard 60.1 s ago, in a lobby: no)");
        let room = RoomView { lobby: "l".into(), ussid: 1, ussids: vec![1], ..RoomView::default() };
        r.report_rooms(&[a.clone()], &HashMap::from([(a.clone(), room)]), 50_000);
        assert!(line(&r, &a).unwrap().ends_with("in a lobby: yes)"));
        assert_eq!(line(&r, &b), None, "a place in line is no seat");
    }

    /// A seat's own room says what kind of lobby it is, its state in this server's words, its capacity and the player's
    /// role, as the lobby reports them; a word that is not one is left out, and an older lobby's room shows none.
    #[test]
    fn a_seat_s_room_says_its_kind_state_and_role() {
        let mut r = roster(2);
        let a = r.join("Ana", 0).unwrap().view.session_id;
        let room = |state: &str, role: &str| RoomView {
            lobby: "l".into(),
            ussid: 1,
            ussids: vec![2, 1],
            kind: Some("rescue".into()),
            state: Some(state.into()),
            capacity: Some(4),
            role: Some(role.into()),
            ..RoomView::default()
        };
        let mut report = |state: &str, role: &str, now: u64| {
            r.report_rooms(&[a.clone()], &HashMap::from([(a.clone(), room(state, role))]), now);
            r.sessions[&a].room.clone().unwrap()
        };
        let seen = report("in_event", "caller", 1_000);
        assert_eq!((seen.kind.as_deref(), seen.state.as_deref(), seen.capacity, seen.role.as_deref()), (Some("rescue"), Some("playing"), Some(4), Some("caller")));
        assert_eq!((seen.ussids, seen.at), (vec![2, 1], 1_000), "the lobby's join order, kept");
        let seen = report("gathering", "not a word!", 2_000);
        assert_eq!((seen.state.as_deref(), seen.role), (Some("waiting"), None));
        assert_eq!(report("intermission", "caller", 3_000).state.as_deref(), Some("choosing"));
        let older = serde_json::to_value(RoomView { lobby: "l".into(), ussid: 1, ussids: vec![1], ..RoomView::default() }).unwrap();
        assert!(["kind", "state", "capacity", "role"].iter().all(|k| older.get(k).is_none()), "{older}");
    }

    #[test]
    fn silent_queued_player_drops_out() {
        let mut r = roster(1);
        let a = r.join("ana", 0).unwrap();
        let b = r.join("bia", 0).unwrap();
        r.touch(&a.view.session_id, &a.session_key, 30_001).unwrap();
        assert_eq!(r.touch(&b.view.session_id, &b.session_key, 30_002), Err(RosterError::NotFound));
    }

    #[test]
    fn long_session_gets_a_fresh_ticket() {
        let rules = Rules { capacity: 1, seat_timeout_ms: u64::MAX / 2, ..Rules::default() };
        let mut r = Roster::new(rules, Issuer::new("t", SigningKey::from_bytes(&[1; 32])));
        let a = r.join("ana", 0).unwrap();
        let t0 = a.view.ticket.unwrap().token;
        let early = r.touch(&a.view.session_id, &a.session_key, 3_600_000).unwrap();
        assert_eq!(early.ticket.unwrap().token, t0);
        let late = r.touch(&a.view.session_id, &a.session_key, 6 * 3_600_000 + 1_000).unwrap();
        let t1 = late.ticket.unwrap();
        assert_ne!(t1.token, t0);
        assert_eq!(t1.expires_at, 6 * 3600 + 1 + 12 * 3600);
    }

    #[test]
    fn queue_cap() {
        let mut r = roster(1);
        r.join("aaa", 0).unwrap();
        for n in ["bbb", "ccc", "ddd"] {
            r.join(n, 0).unwrap();
        }
        assert_eq!(r.join("eee", 0).err(), Some(RosterError::QueueFull));
    }

    #[test]
    fn wrong_key_is_not_found() {
        let mut r = roster(1);
        let a = r.join("ana", 0).unwrap();
        assert_eq!(r.touch(&a.view.session_id, "nope", 0), Err(RosterError::NotFound));
        r.leave(&a.view.session_id, "nope", 0);
        assert!(r.touch(&a.view.session_id, &a.session_key, 0).is_ok());
    }

    #[test]
    fn roster_reports_gone_and_queued_as_not_alive() {
        let mut r = roster(1);
        let _a = r.join("ana", 0).unwrap();
        let b = r.join("bia", 0).unwrap();
        let out = r.roster(&[b.view.session_id.clone(), "unknown".into()], 0);
        assert!(out.iter().all(|e| !e.alive && e.name.is_none()));
    }

    #[test]
    fn lobby_counts_show_until_stale() {
        let mut r = roster(2);
        assert!(r.status(0).lobbies.is_empty());
        let mut l = BTreeMap::new();
        l.insert("race".to_string(), 3);
        l.insert("bad mode!".to_string(), 1);
        r.report_lobbies(&l, 1_000);
        assert_eq!(r.status(2_000).lobbies.into_iter().collect::<Vec<_>>(), vec![("race".to_string(), 3)]);
        assert!(r.status(1_000 + LOBBIES_STALE_MS).lobbies.is_empty());
    }

    #[test]
    fn lobby_ca_keeps_only_certificates() {
        let pem = "junk\n-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n";
        let ca = lobby_ca_from_pem(pem).unwrap();
        assert!(!ca.contains("SECRET") && !ca.contains("junk"));
        assert_eq!(ca.matches("BEGIN CERTIFICATE").count(), 2);
        assert!(lobby_ca_from_pem("-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----\n").is_none());
        assert!(lobby_ca_from_pem(&format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", "A".repeat(MAX_LOBBY_CA))).is_none());
    }
}
