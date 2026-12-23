// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! A game-like client for tests of the [`Core`] and of a game's rules (feature `testkit`): it signs in, searches,
//! creates and joins sessions, opens its Gamesync session and writes documents through the Core's transport API,
//! with a clock the test moves. Nothing here opens a socket.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use crate::value::{Fields, Value};
use crate::wire::{self, Msg};
use crate::{Call, Core, CoreConfig, GameRules, NoRules, Out, Players, Policy};

pub const SIGN_IN: &str = "/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken";
pub const ISSUE_TOKEN: &str = "/nn.npln.auth.v1.Auth/IssueToken";
pub const REFRESH: &str = "/nn.npln.auth.v1.Auth/RefreshToken";
pub const CREATE: &str = "/nn.npln.matchmaking.v1.Matchmaker/CreateMatchmakingTicket";
pub const TRACK: &str = "/nn.npln.matchmaking.v1.Matchmaker/TrackMatchmakingTicket";
pub const CANCEL: &str = "/nn.npln.matchmaking.v1.Matchmaker/CancelMatchmakingTicket";
pub const KUS: &str = "/nn.npln.gamesync.v1.Gamesync/KeepUserSession";
pub const WRITE: &str = "/nn.npln.gamesync.v1.Gamesync/WriteDocuments";
pub const GET: &str = "/nn.npln.gamesync.v1.Gamesync/GetDocument";
pub const LIST: &str = "/nn.npln.gamesync.v1.Gamesync/ListDocuments";
pub const ISSUE: &str = "/nn.npln.gamesync.v1.Gamesync/IssueToken";
/// Prefix of the GameSessionService paths.
pub const GSS: &str = "/nn.npln.matchmaking.v1.GameSessionService/";

/// A Core with a clock the test moves, and the connections of its clients.
pub struct World {
    pub core: Core,
    /// Milliseconds since 1970.
    pub clock: Arc<AtomicU64>,
    next: AtomicU64,
    /// The address a connection comes from (default: loopback).
    pub peers: std::sync::Mutex<std::collections::HashMap<u64, SocketAddr>>,
}

impl World {
    /// A game with no rules of its own.
    pub fn new(policy: Policy) -> Self {
        Self::with_rules(CoreConfig::default(), policy, Arc::new(NoRules))
    }

    pub fn with_config(cfg: CoreConfig) -> Self {
        Self::with_rules(cfg, Policy::default(), Arc::new(NoRules))
    }

    pub fn with_rules(cfg: CoreConfig, policy: Policy, rules: Arc<dyn GameRules>) -> Self {
        let clock = Arc::new(AtomicU64::new(1_800_000_000_000));
        let c = clock.clone();
        let core = Core::with_rules_and_clock(cfg, policy, rules, Arc::new(move || c.load(Ordering::SeqCst) as f64 / 1000.0));
        Self::of(core, clock)
    }

    /// A game whose own program says who plays ([`Core::with_players`]).
    pub fn with_players(cfg: CoreConfig, rules: Arc<dyn GameRules>, players: Arc<dyn Players>) -> Self {
        let clock = Arc::new(AtomicU64::new(1_800_000_000_000));
        let c = clock.clone();
        let now = Arc::new(move || c.load(Ordering::SeqCst) as f64 / 1000.0);
        Self::of(Core::with_players_and_clock(cfg, Policy::default(), rules, players, now), clock)
    }

    /// Around a Core the test built itself (its own clock).
    pub fn of(core: Core, clock: Arc<AtomicU64>) -> Self {
        Self { core, clock, next: AtomicU64::new(1), peers: Default::default() }
    }

    pub fn advance(&self, secs: f64) {
        self.clock.fetch_add((secs * 1000.0) as u64, Ordering::SeqCst);
        self.core.tick();
    }

    /// A new connection or stream id.
    pub fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst)
    }

    /// Open a stream, send `body` (if any), optionally half-close.
    pub fn call(&self, conn: u64, path: &str, bearer: Option<&str>, body: Option<&[u8]>, close: bool) -> (u64, UnboundedReceiver<Out>) {
        let (tx, rx) = unbounded_channel();
        let stream = self.id();
        let peer: SocketAddr = self.peers.lock().unwrap().get(&conn).copied().unwrap_or("127.0.0.1:5000".parse().unwrap());
        self.core.open(&Call { conn, stream, path, authority: "x", bearer, peer }, tx);
        if let Some(b) = body {
            self.core.message(conn, stream, b);
        }
        if close {
            self.core.half_closed(conn, stream);
        }
        (stream, rx)
    }

    /// A unary call: its answer, or the gRPC status it was refused with.
    pub fn unary(&self, conn: u64, path: &str, bearer: Option<&str>, body: &[u8]) -> Result<Vec<u8>, u32> {
        let (_, mut rx) = self.call(conn, path, bearer, Some(body), true);
        let mut msg = Vec::new();
        while let Ok(out) = rx.try_recv() {
            match out {
                Out::Message(m) => msg = m,
                Out::End { grpc_status: 0, .. } => return Ok(msg),
                Out::End { grpc_status, .. } => return Err(grpc_status),
            }
        }
        panic!("{path}: no reply");
    }
}

pub fn drain(rx: &mut UnboundedReceiver<Out>) -> Vec<Out> {
    let mut v = Vec::new();
    while let Ok(o) = rx.try_recv() {
        v.push(o);
    }
    v
}

pub fn messages(rx: &mut UnboundedReceiver<Out>) -> Vec<Vec<u8>> {
    drain(rx).into_iter().filter_map(|o| if let Out::Message(m) = o { Some(m) } else { None }).collect()
}

/// (target id, kind, document name, fields) of the Change in each session message that carries one.
pub fn changes(msgs: &[Vec<u8>]) -> Vec<(String, u64, String, Fields)> {
    msgs.iter()
        .filter_map(|m| {
            let c = wire::bytes_field(m, 2).unwrap()?;
            let tid = wire::str_field(c, 1).unwrap().unwrap();
            let kind = wire::varint_field(c, 2).unwrap().unwrap();
            let doc = wire::bytes_field(c, 3).unwrap().unwrap();
            let name = wire::str_field(doc, 1).unwrap().unwrap();
            let fields = wire::bytes_field(doc, 2).unwrap().map(|f| Fields::decode(f).unwrap()).unwrap_or_default();
            Some((tid, kind, name, fields))
        })
        .collect()
}

/// One signed-in game: its NPLN connection, the connection of its Gamesync session, and what it holds.
pub struct Player {
    pub conn: u64,
    pub gs_conn: u64,
    /// User resource, `tenants/<t>/users/<id>`.
    pub user: String,
    pub uid: String,
    pub token: String,
    pub ticket: String,
    pub track: Option<UnboundedReceiver<Out>>,
    pub kus: Option<(u64, UnboundedReceiver<Out>)>,
}

pub fn sign_in(w: &World, seat_token: &str) -> Player {
    sign_in_from(w, seat_token, None).unwrap()
}

/// Sign in from `ip` (None: loopback); the gRPC status when refused.
pub fn sign_in_from(w: &World, seat_token: &str, ip: Option<&str>) -> Result<Player, u32> {
    sign_in_tenant(w, "tenants/t-test", seat_token, ip)
}

/// Sign in to `tenant`, as the game names it in its request.
pub fn sign_in_tenant(w: &World, tenant: &str, seat_token: &str, ip: Option<&str>) -> Result<Player, u32> {
    let (conn, gs_conn) = (w.id(), w.id());
    if let Some(ip) = ip {
        let peer: SocketAddr = format!("{ip}:5000").parse().unwrap();
        w.peers.lock().unwrap().extend([(conn, peer), (gs_conn, peer)]);
    }
    let body = Msg::new().bytes(1, tenant).msg(3, &Msg::new().bytes(1, seat_token)).into_bytes();
    let reply = w.unary(conn, SIGN_IN, None, &body)?;
    let token = wire::bytes_field(&reply, 2).unwrap().unwrap();
    let user = wire::str_field(token, 1).unwrap().unwrap();
    let access = wire::str_field(token, 2).unwrap().unwrap();
    let uid = user.rsplit('/').next().unwrap().to_owned();
    Ok(Player { conn, gs_conn, user, uid, token: access, ticket: String::new(), track: None, kus: None })
}

/// An unsigned seat ticket with a seat session id.
pub fn seat_ticket(name: &str, sid: &str) -> String {
    use base64::Engine;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(r#"{{"name":"{name}","sid":"{sid}"}}"#));
    format!("{}.{payload}.sig", ticket::prefix())
}

/// An unsigned seat ticket (accepted only by development lobbies without keys).
pub fn dev_ticket(name: &str) -> String {
    use base64::Engine;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(r#"{{"name":"{name}"}}"#));
    format!("{}.{payload}.sig", ticket::prefix())
}

/// Search in `mode` with a Player of opaque attributes, and track the ticket.
pub fn search(w: &World, p: &mut Player, mode: &str) {
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    search_with(w, p, mode, &player).unwrap()
}

/// Search in `mode` as `player` (a Player message), and track the ticket; the gRPC status when refused.
pub fn search_with(w: &World, p: &mut Player, mode: &str, player: &Msg) -> Result<(), u32> {
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, format!("tenants/current/matchmakingConfigs/{mode}")).msg(4, player))
        .into_bytes();
    let reply = w.unary(p.conn, CREATE, Some(&p.token), &body)?;
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    p.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    let body = Msg::new().bytes(1, &p.ticket).into_bytes();
    let (_, rx) = w.call(p.conn, TRACK, Some(&p.token), Some(&body), true);
    p.track = Some(rx);
    Ok(())
}

/// The assignment the tracker got: (GameSession name, member user resources).
pub fn assignment(p: &mut Player) -> Option<(String, Vec<String>)> {
    let out = drain(p.track.as_mut().unwrap());
    let msg = out.iter().find_map(|o| if let Out::Message(m) = o { Some(m.clone()) } else { None })?;
    assert!(out.contains(&Out::ok()));
    assert_eq!(wire::varint_field(&msg, 5).unwrap(), Some(3));
    let session = wire::bytes_field(&msg, 7).unwrap().unwrap();
    let name = wire::str_field(session, 1).unwrap().unwrap();
    let members = wire::repeated_bytes(session, 12).unwrap().iter().map(|m| wire::str_field(m, 2).unwrap().unwrap()).collect();
    // our own Player carries our real user resource
    let own = wire::bytes_field(&msg, 4).unwrap().unwrap();
    assert_eq!(wire::str_field(own, 1).unwrap().as_deref(), Some(p.user.as_str()));
    Some((name, members))
}

/// Create a room of `mode` and return its GameSession (name, message).
pub fn create_room(w: &World, p: &Player, mode: &str) -> (String, Vec<u8>) {
    create_room_with(w, p, mode, &Fields::new())
}

/// [`create_room`] with the room's attributes.
pub fn create_room_with(w: &World, p: &Player, mode: &str, attributes: &Fields) -> (String, Vec<u8>) {
    let session = if attributes.0.is_empty() { Msg::new() } else { Msg::new().msg(11, &attributes.encode()) };
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    let ticket = Msg::new().bytes(2, format!("tenants/current/matchmakingConfigs/{mode}")).msg(3, &player).msg(6, &session);
    let reply = w.unary(p.conn, &format!("{GSS}CreateGameSessionCreationTicket"), Some(&p.token),
        &Msg::new().bytes(1, "tenants/current").msg(2, &ticket).0).unwrap();
    let ct = wire::str_field(&reply, 1).unwrap().unwrap();
    let (_, mut rx) = w.call(p.conn, &format!("{GSS}TrackGameSessionCreationTicket"), Some(&p.token), Some(&Msg::new().bytes(1, &ct).0), true);
    let out = drain(&mut rx);
    let Out::Message(created) = &out[0] else { panic!() };
    let gs = wire::bytes_field(created, 6).unwrap().unwrap().to_vec();
    (wire::str_field(&gs, 1).unwrap().unwrap(), gs)
}

/// Search for rooms by attributes: the names of those found.
pub fn find_rooms(w: &World, p: &Player, config: &str, wanted: &Fields) -> Vec<String> {
    let body = Msg::new().bytes(1, "tenants/current").bytes(3, format!("tenants/current/gameSessionSearchConfigs/{config}"))
        .msg(6, &wanted.encode()).varint(8, 50);
    let reply = w.unary(p.conn, &format!("{GSS}QueryGameSessions"), Some(&p.token), &body.0).unwrap();
    wire::repeated_bytes(&reply, 1).unwrap().into_iter().map(|s| wire::str_field(s, 1).unwrap().unwrap()).collect()
}

/// Join the session `name`; the GameSession, or the gRPC status of a refusal.
pub fn join_room(w: &World, p: &Player, name: &str) -> Result<Vec<u8>, u32> {
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    let reply = w.unary(p.conn, &format!("{GSS}JoinGameSession"), Some(&p.token), &Msg::new().bytes(1, name).bytes(2, "").msg(3, &player).0)?;
    Ok(wire::bytes_field(&reply, 2).unwrap().unwrap().to_vec())
}

/// Open the player's message inbox.
pub fn open_inbox(w: &World, p: &Player) -> UnboundedReceiver<Out> {
    let (_, mut rx) = w.call(p.conn, "/nn.npln.messaging.v1.Messaging/RecvMessage", Some(&p.token), Some(&Msg::new().bytes(1, &p.user).0), false);
    drain(&mut rx);
    rx
}

/// A session's own Gamesync connection, as a game opens one per session: IssueToken without a bearer (the
/// user-session id names the user), then KeepUserSession with the token. Returns (connection, token, stream, pushes).
pub fn open_gamesync(w: &World, p: &Player) -> (u64, String, u64, UnboundedReceiver<Out>) {
    let conn = w.id();
    let reply = w.unary(conn, ISSUE, None, &Msg::new().bytes(1, format!("userSessions/{}", p.uid)).bytes(2, &p.uid).0).unwrap();
    let token = wire::str_field(wire::bytes_field(&reply, 1).unwrap().unwrap(), 2).unwrap().unwrap();
    let frame = Msg::new().bytes(1, "userSessions/current").msg(3, &listen(1, false, &format!("docs/__us/{}", p.uid)));
    let (sid, rx) = w.call(conn, KUS, Some(&token), Some(&frame.0), false);
    (conn, token, sid, rx)
}

/// The `gsid` of the session a Gamesync connection is for (its `docs/__gs/f`).
pub fn gsid(w: &World, conn: u64, token: &str) -> String {
    let reply = w.unary(conn, GET, Some(token), &Msg::new().bytes(1, "docs/__gs/f").0).unwrap();
    let f = Fields::decode(wire::bytes_field(&reply, 2).unwrap().unwrap()).unwrap();
    f.get("gsid").and_then(Value::as_str).unwrap().to_owned()
}

/// One listen of a KeepUserSession frame: a document, or a collection.
pub fn listen(id: u32, collection: bool, name: &str) -> Msg {
    let target = Msg::new().bytes(1, format!("userSessions/current/targets/{id}"))
        .msg(if collection { 3 } else { 2 }, &Msg::new().bytes(1, name));
    Msg::new().msg(1, &target)
}

/// Open the player's Gamesync session (its own connection, the NPLN token as bearer); what the first listen got.
pub fn join_session(w: &World, p: &mut Player) -> Vec<Vec<u8>> {
    w.unary(p.gs_conn, ISSUE, Some(&p.token), &Msg::new().bytes(1, format!("userSessions/{}", p.uid)).bytes(2, &p.uid).0).unwrap();
    let frame = Msg::new().bytes(1, "userSessions/current").msg(3, &listen(1, false, &format!("docs/__us/{}", p.uid)));
    let (sid, mut rx) = w.call(p.gs_conn, KUS, Some(&p.token), Some(&frame.0), false);
    let got = messages(&mut rx);
    p.kus = Some((sid, rx));
    got
}

pub fn send_frame(w: &World, p: &mut Player, frame: Msg) -> Vec<Vec<u8>> {
    let (sid, rx) = p.kus.as_mut().unwrap();
    w.core.message(p.gs_conn, *sid, &frame.0);
    messages(rx)
}

pub fn pushes(p: &mut Player) -> Vec<Vec<u8>> {
    messages(&mut p.kus.as_mut().unwrap().1)
}

pub fn write(w: &World, p: &Player, name: &str, fields: Fields, mask: Option<&[&str]>) {
    let doc = Msg::new().bytes(1, name).msg(2, &fields.encode());
    let mut update = Msg::new().msg(1, &doc);
    if let Some(mask) = mask {
        update = update.msg(2, &mask.iter().fold(Msg::new(), |m, p| m.bytes(1, format!("`{p}`"))));
    }
    let body = Msg::new().msg(1, &Msg::new().msg(1, &update)).into_bytes();
    w.unary(p.gs_conn, WRITE, Some(&p.token), &body).unwrap();
}

/// A write that may be refused: the gRPC status then.
pub fn try_write(w: &World, p: &Player, name: &str, fields: Fields) -> Result<Vec<u8>, u32> {
    let body = Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().bytes(1, name).msg(2, &fields.encode())))).into_bytes();
    w.unary(p.gs_conn, WRITE, Some(&p.token), &body)
}

pub fn get(w: &World, p: &Player, name: &str) -> Option<Fields> {
    let reply = w.unary(p.gs_conn, GET, Some(&p.token), &Msg::new().bytes(1, name).0).unwrap();
    wire::bytes_field(&reply, 2).unwrap().map(|f| Fields::decode(f).unwrap())
}

/// The member number in a session's first answer ([`join_session`]).
pub fn ussid_of(session_reply: &[Vec<u8>]) -> i64 {
    changes(session_reply)[0].3.get("ussid").and_then(Value::as_int).unwrap()
}
