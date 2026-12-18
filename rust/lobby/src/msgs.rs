// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! NPLN request parsers and response encoders: the layouts games were seen to send and accept.

use crate::value::{Document, Fields, Value};
use crate::wire::{self, Msg, Result};

/// `Token{1 user, 2 access, 3 refresh, 4 Duration}`, good for `ttl` seconds. The game parses `user` as
/// "tenants/<t>/users/<u>" and aborts when it doesn't parse; without field 4 the token counts as expired.
fn token(user: &str, access: &str, refresh: &str, ttl: u64) -> Msg {
    Msg::new().bytes(1, user).bytes(2, access).bytes(3, refresh).msg(4, &wire::seconds(ttl))
}

/// Auth `IssuePrearrangedUserToken` request: `{1 tenant, ..., 3 {1 token}}`.
pub struct SignIn {
    pub tenant: String,
    pub token: Option<String>,
}

/// `default_tenant`: the tenant of a request that names none.
pub fn parse_sign_in(buf: &[u8], default_tenant: &str) -> Result<SignIn> {
    let tenant = wire::str_field(buf, 1)?.unwrap_or_else(|| default_tenant.into());
    let token = match wire::bytes_field(buf, 3)? {
        Some(c) => wire::str_field(c, 1)?,
        None => None,
    };
    Ok(SignIn { tenant, token })
}

/// Auth `IssueToken` request: `{1 user, 2 {1 account id token | 2 another credential, never seen}}`.
pub struct IssueToken {
    pub user: String,
    pub token: String,
}

/// `None` without a well-formed user or an account id token.
pub fn parse_issue_token(buf: &[u8]) -> Option<IssueToken> {
    let user = wire::str_field(buf, 1).ok()??;
    user_resource_uid(&user)?;
    let token = wire::str_field(wire::bytes_field(buf, 2).ok()??, 1).ok()??;
    Some(IssueToken { user, token })
}

/// Auth `IssuePrearrangedUserToken` response: `{1 User (left out), 2 Token}`.
pub fn sign_in_response(user: &str, access: &str, refresh: &str, ttl: u64) -> Vec<u8> {
    Msg::new().msg(2, &token(user, access, refresh, ttl)).into_bytes()
}

/// Auth `IssueToken` response: `{1 Token}`.
pub fn issue_token_response(user: &str, access: &str, refresh: &str, ttl: u64) -> Vec<u8> {
    Msg::new().msg(1, &token(user, access, refresh, ttl)).into_bytes()
}

/// Auth `RefreshToken` response. Star Fox's code points to `{1 Token}`, and no game was seen to take either layout,
/// so the Token goes out in both places until one is proven live: a reader skips the field it doesn't know.
pub fn refresh_token_response(user: &str, access: &str, refresh: &str, ttl: u64) -> Vec<u8> {
    let token = token(user, access, refresh, ttl);
    Msg::new().msg(1, &token).msg(2, &token).into_bytes()
}

/// Messaging `RecvMessage` response that opens the stream: `{3: {1 Duration, 2 text, 3 text}}`. Only this one
/// completes the client's wait for its inbox (Mario Tennis Fever makes no other call until it has come); the
/// Duration becomes its read deadline, re-armed by every message. The two texts are places to resume from, which
/// this server doesn't keep: the client skips them when they are empty.
pub fn inbox_opening() -> Vec<u8> {
    Msg::new().msg(3, &Msg::new().msg(1, &wire::seconds(crate::social::WATCHDOG_SECS))).into_bytes()
}

/// Messaging `RecvMessage` response for a relayed message:
/// `{1: Received{1 Message (as sent), 2 sender user, 3 request id, 4 Timestamp}}`. The types of the four fields are
/// those the client parses; what 2 and 3 mean is inferred.
pub fn received_message(message: &[u8], sender: &str, request_id: &str, now: u64) -> Vec<u8> {
    let received = Msg::new().bytes(1, message).bytes(2, sender).bytes(3, request_id).msg(4, &wire::seconds(now));
    Msg::new().msg(1, &received).into_bytes()
}

/// Messaging `RecvMessage` response for a receipt (`SendAck`): `{2: ReceivedAck{1 Ack{1 message id, 2 the message's
/// sender} (as sent), 2 user the receipt is from, 3 request id, 4 Timestamp}}`.
pub fn received_ack(ack: &[u8], sender: &str, request_id: &str, now: u64) -> Vec<u8> {
    let received = Msg::new().bytes(1, ack).bytes(2, sender).bytes(3, request_id).msg(4, &wire::seconds(now));
    Msg::new().msg(2, &received).into_bytes()
}

/// `<u>` of a well-formed user resource "tenants/<t>/users/<u>" (the game aborts on a malformed one).
pub fn user_resource_uid(s: &str) -> Option<&str> {
    let rest = s.strip_prefix("tenants/")?;
    let (tenant, user) = rest.split_once("/users/")?;
    (!tenant.is_empty() && !tenant.contains('/') && !user.is_empty() && !user.contains('/')).then_some(user)
}

/// GameSessionService `IssueUserDelegationToken` response:
/// `{1: UserDelegationToken{1 user, 2 user (echoes of request 2/3, only when well-formed),
/// 4 packed actions (echo of request 5), 5 token, 6 Duration}}`.
pub fn delegation_response(users: &[Option<String>], actions: &[u8], token: &str) -> Vec<u8> {
    let mut t = Msg::new();
    for (field, user) in [1u32, 2].into_iter().zip(users) {
        if let Some(u) = user.as_deref().filter(|u| user_resource_uid(u).is_some()) {
            t = t.bytes(field, u);
        }
    }
    let t = t.bytes(4, actions).bytes(5, token).msg(6, &wire::seconds(crate::groups::DELEGATION_TTL_SECS));
    Msg::new().msg(1, &t).into_bytes()
}

/// Every length-delimited field of `buf` that is UTF-8 text, one level deep and inside nested
/// messages (the layout of Auth `RefreshToken`'s request isn't known: the token is searched for).
pub fn texts(buf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    collect_texts(buf, 0, &mut out);
    out
}

fn collect_texts(buf: &[u8], depth: u8, out: &mut Vec<String>) {
    for field in wire::fields(buf) {
        let Ok((_, field)) = field else { return };
        let Some(value) = field.bytes() else { continue };
        if let Ok(s) = std::str::from_utf8(value) {
            if !s.is_empty() && s.chars().all(|c| !c.is_control()) {
                out.push(s.to_owned());
            }
        }
        if depth < 2 {
            collect_texts(value, depth + 1, out);
        }
    }
}

/// Gamesync `IssueToken` / `RefreshToken` (request `{1, 2}`; response
/// `{1: Token}`, Token of the same layout as Auth's).
pub fn gamesync_token_response(subject: &str, access: &str, ttl: u64) -> Vec<u8> {
    Msg::new().msg(1, &token(subject, access, &format!("{access}-refresh"), ttl)).into_bytes()
}

/// Fixed TURN credentials (the relay accepts exactly these): the product's id, for all three.
pub mod ice {
    pub fn turn_username() -> &'static str {
        product::get().id
    }
    pub fn turn_password() -> &'static str {
        product::get().id
    }
    pub fn turn_realm() -> &'static str {
        product::get().id
    }
}

/// `AllocateIceServerSet`:
/// `1 name, 2 {1 host, 2 port}, 3 repeated IceServer{1 host, 2 port, 3 type (1 TURN),
/// 4 username, 5 credential}, 4 Duration, 5 Timestamp (expiry), 6 Duration`.
pub fn ice_server_set(host: &str, port: u16, now: u64) -> Vec<u8> {
    let server = Msg::new()
        .bytes(1, host)
        .varint(2, port.into())
        .varint(3, 1)
        .bytes(4, ice::turn_username())
        .bytes(5, ice::turn_password());
    Msg::new()
        .bytes(1, "tenants/current/iceServerSets/local")
        .msg(2, &Msg::new().bytes(1, host).varint(2, port.into()))
        .msg(3, &server)
        .msg(4, &wire::seconds(3600))
        .msg(5, &wire::seconds(now + 3600))
        .msg(6, &wire::seconds(3600))
        .into_bytes()
}

/// `<PRODUCT>_LATENCY_SERVER="s1|s2|s3|n4|n5"`: answer ListLatencyMeasurementServers with one
/// server whose five fields (name, region, host, port, an enum; matchmaking.proto) are these, for live tests. Unset:
/// this server in the region of the game's rules ([`crate::GameRules::latency_region`]), else the empty list.
pub fn latency_server_env() -> String {
    product::get().env("LATENCY_SERVER")
}

/// `ListLatencyMeasurementServers` response with the one server there is: this one, by its STUN port. The client sends
/// it STUN binding requests and orders the regions by the answers' delay (seen with Mario Tennis Fever). 5 is 1 in
/// what it was seen to accept.
pub fn latency_server(region: &str, host: &str, port: u16) -> Vec<u8> {
    let name = format!("tenants/current/latencyMeasurementServers/{region}");
    let server = Msg::new().bytes(1, name).bytes(2, region).bytes(3, host).varint(4, port.into()).varint(5, 1);
    Msg::new().msg(1, &server).into_bytes()
}

pub fn latency_servers(spec: Option<&str>) -> Vec<u8> {
    let Some(spec) = spec else { return Vec::new() };
    let p: Vec<&str> = spec.split('|').collect();
    let (Ok(n4), Ok(n5)) = (p.get(3).unwrap_or(&"").parse::<i32>(), p.get(4).unwrap_or(&"").parse::<i32>()) else {
        return Vec::new();
    };
    if p.len() != 5 {
        return Vec::new();
    }
    let server = Msg::new().bytes(1, p[0]).bytes(2, p[1]).bytes(3, p[2]).varint(4, n4 as i64 as u64).varint(5, n5 as i64 as u64);
    Msg::new().msg(1, &server).into_bytes()
}

/// A build's name as a `'static` key (builds are few; lobbies and tickets hold them by reference). `None` for a
/// name that is not a short identifier; past [`MAX_BUILDS`] distinct names, the rest share one key.
pub fn build_key(name: &str) -> Option<&'static str> {
    const MAX_BUILDS: usize = 32;
    const OTHER: &str = "other-build";
    if name.is_empty() || name.len() > 16 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
        return None;
    }
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = seen.iter().find(|k| **k == name) {
        return Some(k);
    }
    if seen.len() >= MAX_BUILDS {
        return Some(OTHER);
    }
    let k: &'static str = Box::leak(name.to_owned().into_boxed_str());
    seen.push(k);
    Some(k)
}

/// A Player's attributes (field 2, `{1: entry{1 key, 2 Value}}`), for a game's rules to read its build from.
pub fn player_attributes(player: &[u8]) -> Option<Fields> {
    wire::bytes_field(player, 2).ok().flatten().and_then(|a| Fields::decode(a).ok())
}

/// A Player's attributes as `key=value` pairs, for the logs (what a new game version adds).
pub fn player_attrs(player: &[u8]) -> String {
    wire::bytes_field(player, 2)
        .ok()
        .flatten()
        .and_then(|a| Fields::decode(a).ok())
        .map(|f| f.0.iter().map(|(k, v)| format!("{k}={v:?}")).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// UserService `QueryUserExternalIds` request: `{1 parent "tenants/current", 3 {1 repeated user "tenants/current/users/<id>", 2 packed type [1]},
/// 4 page size, 5 page token}`. The users asked for, in order: every user resource in the request, wherever it sits
/// (the oneof's other case, field 2, is not traced).
pub fn external_id_users(buf: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in texts(buf) {
        if user_resource_uid(&t).is_some() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// `QueryUserExternalIds` response: `{1 repeated {1 name, 2 user, 3 {1 type (1 = network service account), 2 id as hex}, 4 Timestamp},
/// 2 next page token}`. The game reads field 2 (it must parse as "tenants/<t>/users/<id>"; `<id>` is the key it looks
/// its request up by, so the user is echoed as asked) and field 3.2 with `strtoull(.., 16)`; an id of 0 fails the
/// whole call ("unexpected NSA ID"). Fields 1 and 4 are not read there: filled as the layout suggests.
pub fn external_ids(entries: &[(String, u64)], now: u64) -> Vec<u8> {
    let mut m = Msg::new();
    for (user, id) in entries {
        let hex = format!("{id:016x}");
        let external = Msg::new().varint(1, 1).bytes(2, &hex);
        let entry = Msg::new().bytes(1, format!("{user}/externalIds/{hex}")).bytes(2, user).msg(3, &external).msg(4, &wire::seconds(now));
        m = m.msg(1, &entry);
    }
    m.into_bytes()
}

/// `CreateMatchmakingTicket` request: `{2: Ticket{2 config, 4 repeated Player}}`.
pub struct TicketRequest {
    pub mode: String,
    pub players: Vec<Vec<u8>>,
}

pub const CONFIG_PREFIX: &str = "tenants/current/matchmakingConfigs/";
pub const TICKET_PREFIX: &str = "tenants/current/matchmakingTickets/";

pub fn parse_ticket_request(buf: &[u8]) -> Option<TicketRequest> {
    let ticket = wire::bytes_field(buf, 2).ok()??;
    let config = wire::str_field(ticket, 2).ok()??;
    let mode = config.strip_prefix(CONFIG_PREFIX).filter(|m| !m.is_empty())?.to_owned();
    let players = wire::repeated_bytes(ticket, 4).ok()?.into_iter().map(<[u8]>::to_vec).collect();
    Some(TicketRequest { mode, players })
}

/// `CreateRound` request: `{1 Round}` ([`crate::rules::Round`]).
pub fn parse_round(buf: &[u8]) -> Option<crate::rules::Round> {
    let round = wire::bytes_field(buf, 1).ok()??;
    let last = |n| Some(wire::str_field(round, n).ok()??.rsplit('/').next()?.to_owned()).filter(|s| !s.is_empty());
    let users = wire::repeated_bytes(round, 4).ok()?;
    Some(crate::rules::Round {
        config: last(2)?,
        scope: last(3).unwrap_or_default(),
        users: users.into_iter().filter_map(|u| std::str::from_utf8(u).ok()).map(|u| crate::users::tail(u).to_owned()).collect(),
        fields: wire::bytes_field(round, 5).ok()?.and_then(|f| Fields::decode(f).ok()).unwrap_or_default(),
    })
}

/// The answer: the Round asked for, with its `name`.
pub fn round_created(buf: &[u8], name: &str) -> Vec<u8> {
    let round = wire::bytes_field(buf, 1).ok().flatten().unwrap_or_default();
    let rest = wire::raw_fields(round).unwrap_or_default();
    rest.into_iter().filter(|(n, _)| *n != 1).fold(Msg::new().bytes(1, name), |m, (_, raw)| m.raw(raw)).into_bytes()
}

/// Ticket id from `{1 "tenants/current/matchmakingTickets/<uuid>"}` (Track / Cancel).
pub fn parse_ticket_name(buf: &[u8]) -> Option<uuid::Uuid> {
    let name = wire::str_field(buf, 1).ok()??;
    let (prefix, id) = name.rsplit_once('/')?;
    (prefix == TICKET_PREFIX.trim_end_matches('/')).then_some(())?;
    uuid::Uuid::parse_str(id).ok()
}

/// The client's Player (1 user, 2 attributes, 3 map, 4 string) with its real
/// user resource; the client sends `tenants/current/users/current`.
pub fn player_for(user: &str, player: &[u8]) -> Vec<u8> {
    // Every field but 1 is copied verbatim; an unparseable Player is dropped to the user alone.
    let rest = wire::raw_fields(player).unwrap_or_default();
    rest.into_iter()
        .filter(|(n, _)| *n != 1)
        .fold(Msg::new().bytes(1, user), |m, (_, raw)| m.raw(raw))
        .into_bytes()
}

/// One member of a match assignment.
pub struct Member<'a> {
    pub user: &'a str,
    pub player: &'a [u8],
}

/// `TrackMatchmakingTicket` reply announcing the session:
///   reply: 1 ticket, 2 config, 4 Player, 5 state (3 = matched), 6 MatchedPlayer*, 7 GameSession
///   MatchedPlayer: 1 Player, 2 userSession, 3 user id
///   GameSession: 1 name, [2 max players, 3 members: only when `size` is given], 8 Gamesync host,
///                9 port, 10 Timestamp, 12 Member*
///   Member: 1 userSession, 2 user, 4 Timestamp
pub fn assignment(
    tenant: &str,
    lobby: &str,
    ticket: &str,
    mode: &str,
    recipient: &Member<'_>,
    members: &[Member<'_>],
    gamesync: (&str, u16),
    size: Option<(u32, usize)>,
    now: u64,
) -> Vec<u8> {
    let name = format!("{tenant}/gameSessions/{lobby}");
    let mut out = Msg::new()
        .bytes(1, format!("{tenant}/matchmakingTickets/{ticket}"))
        .bytes(2, format!("{tenant}/matchmakingConfigs/{mode}"))
        .bytes(4, player_for(recipient.user, recipient.player))
        .varint(5, 3);
    let mut session = Msg::new().bytes(1, &name);
    // `size` = (max players, members): GameSession fields 2 and 3 as on rooms. A game that reads them may
    // refuse a session whose field 2 is 0; one that never read them gets None (the bytes it always got).
    if let Some((max, players)) = size {
        session = session.varint(2, max.into()).varint(3, players as u64);
    }
    session = session.bytes(8, gamesync.0).varint(9, gamesync.1.into()).msg(10, &wire::seconds(now + 600));
    for m in members {
        let uid = crate::users::tail(m.user);
        let user_session = format!("{name}/userSessions/{uid}");
        out = out.msg(6, &Msg::new().bytes(1, player_for(m.user, m.player)).bytes(2, &user_session).bytes(3, uid));
        session = session.msg(12, &Msg::new().bytes(1, &user_session).bytes(2, m.user).msg(4, &wire::seconds(now)));
    }
    out.msg(7, &session).into_bytes()
}

/// The last `TrackMatchmakingTicket` message of a search that ends without a match: 1 ticket, 2 config, 5 state
/// (6 = cancelled).
pub fn ticket_cancelled(tenant: &str, ticket: &str, mode: &str) -> Vec<u8> {
    ticket_state(tenant, ticket, mode, 6)
}

/// The same of a search that found nobody in its time (state 4 = timed out).
pub fn ticket_timed_out(tenant: &str, ticket: &str, mode: &str) -> Vec<u8> {
    ticket_state(tenant, ticket, mode, 4)
}

/// A `TrackMatchmakingTicket` message of a search that goes on (state 1, not final): every message restarts the
/// time after which the client gives a silent search up.
pub fn ticket_searching(tenant: &str, ticket: &str, mode: &str) -> Vec<u8> {
    ticket_state(tenant, ticket, mode, 1)
}

fn ticket_state(tenant: &str, ticket: &str, mode: &str, state: u64) -> Vec<u8> {
    Msg::new()
        .bytes(1, format!("{tenant}/matchmakingTickets/{ticket}"))
        .bytes(2, format!("{tenant}/matchmakingConfigs/{mode}"))
        .varint(5, state)
        .into_bytes()
}

// ---- GameSessionService: rooms, short aliases, friend sessions ------

/// A GameSession as the room / friend-session RPCs show it:
/// 1 name, 2 players, 3 capacity, 4 joinable, 5 visible, 6 "*" when password-protected (never
/// the password), 8/9 Gamesync endpoint, 10 Timestamp, 11 creator attributes, 12 Member*.
pub struct SessionView<'a> {
    pub tenant: &'a str,
    pub lobby: &'a str,
    pub players: usize,
    pub capacity: usize,
    pub joinable: bool,
    pub password: bool,
    /// Encoded `Attributes` message (GameSession field 11 as the creator sent it).
    pub attributes: &'a [u8],
    pub members: &'a [Member<'a>],
    pub gamesync: (&'a str, u16),
    pub now: u64,
}

pub fn session_name(tenant: &str, lobby: &str) -> String {
    format!("{tenant}/gameSessions/{lobby}")
}

pub fn game_session(v: &SessionView<'_>) -> Msg {
    let name = session_name(v.tenant, v.lobby);
    let mut m = Msg::new()
        .bytes(1, &name)
        // A game's friend card shows "<field 2>/<field 3>" as max/current; with these swapped it refuses the
        // join as full.
        .varint(2, v.capacity as u64)
        .varint(3, v.players as u64)
        .varint(4, u64::from(v.joinable))
        .varint(5, 1);
    if v.password {
        m = m.bytes(6, "*");
    }
    m = m.bytes(8, v.gamesync.0).varint(9, v.gamesync.1.into()).msg(10, &wire::seconds(v.now + 600));
    if !v.attributes.is_empty() {
        m = m.bytes(11, v.attributes);
    }
    for mem in v.members {
        let uid = crate::users::tail(mem.user);
        m = m.msg(12, &Msg::new().bytes(1, format!("{name}/userSessions/{uid}")).bytes(2, mem.user).msg(4, &wire::seconds(v.now)));
    }
    m
}

/// MatchedPlayer: `{1 Player, 2 userSession, 3 user id}`.
pub fn matched_player(session: &str, m: &Member<'_>) -> Msg {
    let uid = crate::users::tail(m.user);
    Msg::new().bytes(1, player_for(m.user, m.player)).bytes(2, format!("{session}/userSessions/{uid}")).bytes(3, uid)
}

/// `CreateGameSessionCreationTicket` request:
/// `{1 parent, 2 GameSessionCreationTicket{2 config, 3 Player*, 6 GameSession{6 password, 11 attrs}}}`.
pub struct RoomRequest {
    pub mode: String,
    pub players: Vec<Vec<u8>>,
    pub password: String,
    pub attributes: Vec<u8>,
}

/// `default_mode`: the mode of a request without a config.
pub fn parse_room_request(buf: &[u8], default_mode: &str) -> Option<RoomRequest> {
    let ticket = wire::bytes_field(buf, 2).ok()??;
    let config = wire::str_field(ticket, 2).ok()?.unwrap_or_default();
    let mode = config.strip_prefix(CONFIG_PREFIX).filter(|m| !m.is_empty()).unwrap_or(default_mode).to_owned();
    let players = wire::repeated_bytes(ticket, 3).ok()?.into_iter().map(<[u8]>::to_vec).collect();
    let session = wire::bytes_field(ticket, 6).ok()?.unwrap_or_default();
    let password = wire::str_field(session, 6).ok()?.unwrap_or_default();
    let attributes = wire::bytes_field(session, 11).ok()?.unwrap_or_default().to_vec();
    Some(RoomRequest { mode, players, password, attributes })
}

pub const CREATION_TICKET_PREFIX: &str = "tenants/current/gameSessionCreationTickets/";
pub const ALIAS_PREFIX: &str = "tenants/current/GameSessionShortAliases/";

/// The last path component of field `number` (an id inside a resource name).
pub fn resource_id(buf: &[u8], number: u32) -> Option<String> {
    let name = wire::str_field(buf, number).ok()??;
    Some(crate::users::tail(&name).to_owned()).filter(|s| !s.is_empty())
}

/// Final `TrackGameSessionCreationTicket` message: state 2 (created) with the matched players
/// and the GameSession.
pub fn room_created(tenant: &str, ticket: &str, mode: &str, matched: &[Msg], session: &Msg) -> Vec<u8> {
    let mut m = Msg::new()
        .bytes(1, format!("{tenant}/gameSessionCreationTickets/{ticket}"))
        .bytes(2, format!("{tenant}/matchmakingConfigs/{mode}"))
        .varint(4, 2);
    for p in matched {
        m = m.msg(5, p);
    }
    m.msg(6, session).into_bytes()
}

/// GameSessionShortAlias: `{1 alias name, 2 game session, 3 Timestamp}`.
pub fn short_alias(tenant: &str, alias: &str, lobby: &str, now: u64) -> Vec<u8> {
    Msg::new()
        .bytes(1, format!("{tenant}/GameSessionShortAliases/{alias}"))
        .bytes(2, session_name(tenant, lobby))
        .msg(3, &wire::seconds(now + 24 * 3600))
        .into_bytes()
}

/// `JoinGameSession` request: `{1 session name, 2 password, 3 Player*}`.
pub struct JoinRequest {
    pub lobby: String,
    pub password: String,
    pub players: Vec<Vec<u8>>,
}

pub fn parse_join(buf: &[u8]) -> Option<JoinRequest> {
    Some(JoinRequest {
        lobby: resource_id(buf, 1)?,
        password: wire::str_field(buf, 2).ok()?.unwrap_or_default(),
        players: wire::repeated_bytes(buf, 3).ok()?.into_iter().map(<[u8]>::to_vec).collect(),
    })
}

/// `BulkGetDocuments` request names (field 2, repeated).
pub fn bulk_get_names(buf: &[u8]) -> Result<Vec<String>> {
    Ok(wire::repeated_bytes(buf, 2)?.into_iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect())
}

/// One BulkGetDocuments result: `{1: Document{1 name, 2 fields}}`.
pub fn bulk_get_result(name: &str, fields: &Fields) -> Vec<u8> {
    Msg::new().msg(1, &Msg::new().bytes(1, name).msg(2, &fields.encode())).into_bytes()
}

/// `WriteDocumentsResponse`: `{1 repeated WriteResult, 2 Timestamp}`.
/// WriteResult oneof: 1 = plain ack, 2 = transform results `{1 repeated Value}`. The game builds
/// one native write (set + transforms) that the SDK splits into an update and a
/// transform Write; results map back by native write index, so the transform values belong in
/// result 0. `writes` = (name, transform count) per request write.
pub fn write_response(writes: &[(String, usize)], value_of: impl Fn(&str) -> i64, now: u64) -> Vec<u8> {
    let mut out = Msg::new();
    if !writes.is_empty() {
        let total: usize = writes.iter().map(|(_, c)| c).sum();
        let name0 = writes.iter().find(|(_, c)| *c > 0).map_or(writes[0].0.as_str(), |(n, _)| n.as_str());
        let mut results = vec![(name0.to_owned(), total)];
        results.extend(writes[1..].iter().map(|(n, _)| (n.clone(), 0)));
        for (name, count) in results {
            let result = if count > 0 {
                let values = (0..count).fold(Msg::new(), |m, _| m.msg(1, &Value::Int(value_of(&name)).encode()));
                Msg::new().msg(2, &values)
            } else {
                Msg::new().bytes(1, b"")
            };
            out = out.msg(1, &result);
        }
    }
    out.msg(2, &wire::seconds(now)).into_bytes()
}

// ---- KeepUserSession (both directions) -----------------------------

pub const SESSION: &str = "userSessions/current";

/// Op kinds the server sends.
pub const OP_SUCCEEDED: u64 = 1;
pub const OP_CURRENT: u64 = 2;

/// A client listen: `Op{1: Target{1 "userSessions/current/targets/N", 2 {1 doc} | 3 {1 coll}}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listen {
    pub target_id: u64,
    /// Document name, or collection name + "/".
    pub target: String,
}

/// A parsed client frame: `{1 session, 3 repeated Op, 4 repeated RemoveTarget{1 name}}`.
#[derive(Debug, Default)]
pub struct SessionFrame {
    pub session: String,
    pub listens: Vec<Listen>,
    pub removed: Vec<u64>,
}

fn target_id(name: &str) -> u64 {
    name.rsplit('/').next().and_then(|n| n.parse().ok()).unwrap_or(1)
}

pub fn parse_session_frame(buf: &[u8]) -> Result<SessionFrame> {
    let mut out = SessionFrame { session: wire::str_field(buf, 1)?.unwrap_or_else(|| SESSION.into()), ..Default::default() };
    for op in wire::repeated_bytes(buf, 3)? {
        let Some(target) = wire::bytes_field(op, 1)? else { continue };
        let name = wire::str_field(target, 1)?.unwrap_or_default();
        let mut doc = String::new();
        if let Some(d) = wire::bytes_field(target, 2)? {
            doc = wire::str_field(d, 1)?.unwrap_or_default();
        } else if let Some(c) = wire::bytes_field(target, 3)? {
            doc = format!("{}/", wire::str_field(c, 1)?.unwrap_or_default());
        }
        out.listens.push(Listen { target_id: target_id(&name), target: doc });
    }
    for r in wire::repeated_bytes(buf, 4)? {
        out.removed.push(target_id(&wire::str_field(r, 1)?.unwrap_or_default()));
    }
    Ok(out)
}

/// `{1 session, 2 Change{1 target id, 2 kind, 3 Document}}`.
/// REMOVED (kind 3) carries `Document{1 name}` only (the game reads Change.3.Document.name).
pub fn change(session: &str, target_id: u64, kind: crate::docs::ChangeKind, doc: &Document) -> Vec<u8> {
    let document = match kind {
        crate::docs::ChangeKind::Removed => Msg::new().bytes(1, &doc.name),
        _ => doc.encode(),
    };
    let change = Msg::new().bytes(1, target_id.to_string()).varint(2, kind as u64).msg(3, &document);
    Msg::new().bytes(1, session).msg(2, &change).into_bytes()
}

/// `{1 session, 3 Op{1 decimal op id, 2 kind}}`: kind 2 = target in sync (runs the listener's
/// second callback), kind 1 completes the client's op future.
pub fn op(session: &str, target_id: u64, kind: u64) -> Vec<u8> {
    Msg::new().bytes(1, session).msg(3, &Msg::new().bytes(1, target_id.to_string()).varint(2, kind)).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's SDK resolves the STUN host of field 2 by name before NAT traversal: the lobby's address as configured
    /// (an IP literal on a development server) and the TURN relay's port, which answers STUN Binding too.
    #[test]
    fn the_ice_server_set_names_the_relay_as_stun_and_turn() {
        let set = ice_server_set("127.0.0.1", 3478, 100);
        let stun = wire::bytes_field(&set, 2).unwrap().unwrap();
        assert_eq!((wire::str_field(stun, 1).unwrap().as_deref(), wire::varint_field(stun, 2).unwrap()), (Some("127.0.0.1"), Some(3478)));
        let turn = wire::repeated_bytes(&set, 3).unwrap();
        assert_eq!(turn.len(), 1);
        assert_eq!(wire::str_field(turn[0], 1).unwrap().as_deref(), Some("127.0.0.1"));
        assert_eq!(wire::str_field(turn[0], 4).unwrap().as_deref(), Some(ice::turn_username()));
    }

    #[test]
    fn external_id_requests_name_their_users() {
        let users = external_id_users(&Msg::new().bytes(1, "tenants/current").msg(3, &Msg::new().bytes(1, "tenants/current/users/abc").bytes(2, [1u8])).varint(4, 10).into_bytes());
        assert_eq!(users, vec!["tenants/current/users/abc".to_owned()]);
    }

    #[test]
    fn player_for_replaces_only_the_user() {
        let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs").varint(5, 9).into_bytes();
        let out = player_for("tenants/t/users/u", &player);
        assert_eq!(out, Msg::new().bytes(1, "tenants/t/users/u").bytes(2, "attrs").varint(5, 9).into_bytes());
    }

    #[test]
    fn session_frames_parse_documents_collections_and_removals() {
        let listen = |id: u32, f: u32, n: &str| {
            Msg::new().msg(1, &Msg::new().bytes(1, format!("userSessions/current/targets/{id}")).msg(f, &Msg::new().bytes(1, n)))
        };
        let frame = Msg::new()
            .bytes(1, SESSION)
            .msg(3, &listen(1, 2, "docs/__us/abc"))
            .msg(3, &listen(2, 3, "docs/__us"))
            .msg(4, &Msg::new().bytes(1, "userSessions/current/targets/7"));
        let f = parse_session_frame(&frame.0).unwrap();
        assert_eq!(f.listens, vec![
            Listen { target_id: 1, target: "docs/__us/abc".into() },
            Listen { target_id: 2, target: "docs/__us/".into() },
        ]);
        assert_eq!(f.removed, vec![7]);
    }

    #[test]
    fn op_ack_matches_the_reference() {
        // session_message("userSessions/current", ops=op_ack(3, OP_CURRENT))
        let mut want = Msg::new().bytes(1, SESSION).into_bytes();
        want.extend(Msg::new().msg(3, &Msg::new().bytes(1, "3").varint(2, 2)).into_bytes());
        assert_eq!(op(SESSION, 3, OP_CURRENT), want);
    }

    #[test]
    fn write_response_puts_transforms_in_result_zero() {
        let w = vec![("docs/__pgn/All/__pus/u".to_string(), 0), ("docs/__pgn/All/__pus/u".to_string(), 1)];
        let out = write_response(&w, |_| 5, 9);
        let results = wire::repeated_bytes(&out, 1).unwrap();
        assert_eq!(results.len(), 2);
        assert!(wire::bytes_field(results[0], 2).unwrap().is_some());
        assert_eq!(results[1], Msg::new().bytes(1, b"").0.as_slice());
    }

    #[test]
    fn ticket_names_parse() {
        let id = uuid::Uuid::new_v4();
        let m = Msg::new().bytes(1, format!("{TICKET_PREFIX}{id}")).into_bytes();
        assert_eq!(parse_ticket_name(&m), Some(id));
        assert_eq!(parse_ticket_name(&Msg::new().bytes(1, format!("x/{id}")).0), None);
    }

    #[test]
    fn assignment_carries_the_session_size_only_when_given() {
        let player = Msg::new().bytes(1, "tenants/current/users/current").into_bytes();
        let m = [Member { user: "tenants/t/users/a", player: &player }, Member { user: "tenants/t/users/b", player: &player }];
        let session = |size| {
            let r = assignment("tenants/t", "L", "T", "race", &m[0], &m, ("gs", 8906), size, 100);
            wire::bytes_field(&r, 7).unwrap().unwrap().to_vec()
        };
        let sized = session(Some((24, 2)));
        assert_eq!((wire::varint_field(&sized, 2).unwrap(), wire::varint_field(&sized, 3).unwrap()), (Some(24), Some(2)));
        let plain = session(None);
        assert_eq!((wire::varint_field(&plain, 2).unwrap(), wire::varint_field(&plain, 3).unwrap()), (None, None), "no size: the bytes are unchanged");
        assert_eq!(wire::str_field(&plain, 8).unwrap().as_deref(), Some("gs"));
    }

    #[test]
    fn latency_server_env_builds_one_entry() {
        assert!(latency_servers(None).is_empty());
        assert!(latency_servers(Some("a|b|c|x|1")).is_empty(), "malformed: empty list");
        assert!(latency_servers(Some("a|b|c|1")).is_empty());
        let r = latency_servers(Some("lp1|192.168.68.53|jp|8905|-1"));
        let s = wire::bytes_field(&r, 1).unwrap().unwrap();
        assert_eq!(wire::str_field(s, 2).unwrap().as_deref(), Some("192.168.68.53"));
        assert_eq!(wire::varint_field(s, 4).unwrap(), Some(8905));
        assert_eq!(wire::varint_field(s, 5).unwrap(), Some(u64::MAX), "int32 -1 is a 10-byte varint");
    }

    #[test]
    fn build_keys_are_interned_identifiers() {
        let k = build_key("build7").unwrap();
        assert!(std::ptr::eq(k, build_key("build7").unwrap()));
        assert_eq!(build_key("bad id!"), None);
        assert_eq!(build_key(""), None);
        let p = Msg::new().bytes(1, "u").msg(2, &Fields::new().with("build", Value::str("b1")).encode()).into_bytes();
        assert_eq!(player_attributes(&p).unwrap().get("build"), Some(&Value::str("b1")));
        assert!(player_attributes(&Msg::new().bytes(1, "u").into_bytes()).is_none());
        assert_eq!(bulk_get_result("n", &Fields::new()), Msg::new().msg(1, &Msg::new().bytes(1, "n").msg(2, &Fields::new().encode())).into_bytes());
    }
}

