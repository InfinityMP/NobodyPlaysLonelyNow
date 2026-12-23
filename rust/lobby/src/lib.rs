// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The game-facing lobby core: NPLN auth, matchmaking, game sessions, Gamesync documents, messaging, friends and
//! presence, for any number of lobbies at once. Pure protocol logic, no sockets: the transport (`gateway` crate) owns
//! the listeners, frames gRPC and calls the five [`Core`] methods.
//!
//! The boundary is bytes: each [`Out::Message`] is one protobuf message, unframed; each client message handed to
//! [`Core::message`] is one unframed protobuf message.
//!
//! What only one game does is not here: a game's server program gives the Core its [`GameRules`]
//! ([`Core::with_rules`]), and the names it runs under come from the `product` crate.

use std::net::SocketAddr;

mod core;
pub mod docs;
pub mod groups;
pub mod leaderboard;
pub mod limits;
pub mod lobbies;
pub mod msgs;
pub mod players;
pub mod quality;
pub mod rules;
pub mod social;
#[cfg(feature = "testkit")]
pub mod testkit;
pub mod users;
pub mod value;
pub mod wire;

pub use crate::core::{Core, VoiceRoom, STUBS};
pub use crate::players::{Known, Players};
pub use crate::rules::{GameRules, GroupWrite, HOST_NAMES, NoRules, NoSessionRules, Search, SessionRules, TeamMember};
pub use crate::social::{account_id, ticket_account_id};
pub use crate::lobbies::{ListedLobby, ListedMember, Listing, ModeCounts, Policy};
pub use crate::msgs::ice;

/// One per TCP connection, allocated by the transport.
pub type ConnId = u64;
/// One per HTTP/2 stream within a connection, allocated by the transport.
pub type StreamId = u64;

/// Lobby configuration (from `config/server.toml` `[lobby]`).
#[derive(Clone, Debug)]
pub struct CoreConfig {
    /// Address the game's peers and NAT probes reach this lobby at (LAN or public IPv4).
    pub public_host: String,
    /// TURN relay port (UDP), advertised by AllocateIceServerSet.
    pub turn_port: u16,
    /// Pia NAT probe responder port (UDP), advertised in `__gs/f`.
    pub nat_port: u16,
    /// Gamesync endpoint host advertised in the match assignment. A dotted name the probe
    /// redirects and the TLS certificate covers (a single label gets ".localdomain" for SNI).
    pub gamesync_host: String,
    /// Gamesync endpoint port (TCP), advertised in the match assignment.
    pub gamesync_port: u16,
    /// HMAC key of the lobby's access tokens. Keep it across restarts so running games stay
    /// recognised; `None` = random per process.
    pub token_secret: Option<Vec<u8>>,
    /// How long an access token lasts, in seconds. Short only to see a game refresh its token.
    pub token_ttl_secs: u64,
    /// Seat-ticket public keys, `"kid:base64url"` (see rust/ticket).
    pub ticket_keys: Vec<String>,
    /// Refuse sign-ins without a valid seat ticket (production). Off for local tests,
    /// where the probe sends its development tokens.
    pub require_ticket: bool,
    /// A game that claims another name than its ticket's: banned (true), or only logged as
    /// "name spoofing (would ban)" while the rule is watched on real matches (false). The server's
    /// config (`[lobby] ban_enforce`) defaults to false; the library to true.
    pub ban_enforce: bool,
    /// With `ban_enforce` off: a game that claims another name than its ticket's is kicked at once (true: its
    /// seats leave, its connections end, it may sign in again; a split-screen seat is only logged) or only logged (false). Both log the ticket's
    /// gamertag and the name claimed.
    pub spoof_kick: bool,
    /// A player whose calls stay over [`limits::FLOOD`] (every method, all its connections) for
    /// [`limits::FLOOD_SUSTAIN_SECS`]: only logged, or slowed, kicked and timed out. See [`Flood`].
    pub flood: Flood,
}

/// What the lobby does about flooding (Alex 2026-12-21: watch first, then enforce).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flood {
    /// Not tracked.
    Off,
    /// Logged only: "flooding (watch only): would kick", and "flooding ended" with its numbers.
    #[default]
    Watch,
    /// Calls over the budget are refused (RESOURCE_EXHAUSTED); a flooding player is kicked (seats leave, connections
    /// end) and timed out: 10 minutes, then 1 hour, then 24 hours for staff to review (strikes within a day).
    Enforce,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            public_host: "127.0.0.1".into(),
            turn_port: 3478,
            nat_port: 10025,
            gamesync_host: "gamesync.npln.nintendo.net".into(),
            gamesync_port: 8906,
            token_secret: None,
            ticket_keys: Vec::new(),
            require_ticket: false,
            ban_enforce: true,
            spoof_kick: true,
            flood: Flood::Watch,
            token_ttl_secs: users::TOKEN_TTL_SECS,
        }
    }
}

/// One seat of the seat server's roster (`POST /seat/v1/lobby/roster`), as handed to
/// [`Core::roster`].
#[derive(Clone, Debug, Default)]
pub struct RosterEntry {
    pub session_id: String,
    /// What the player is known by: its gamertag, or its [`Known::key`].
    pub name: String,
    pub alive: bool,
    /// The mutual friends that are seated now, by gamertag or by [`Known::key`].
    pub friends: Vec<String>,
}

/// What a banned player's game is told (the seat server tells its launcher the same).
pub fn ban_message() -> String {
    format!("This profile is banned from {} servers.", product::get().name)
}
/// What a kicked game hears: it sent a name that is not its account's.
pub fn kick_message() -> String {
    format!("Kicked from {} servers: the game sent a name that is not this account's gamertag. Restart the game and sign in again.", product::get().name)
}
/// What a game kicked for flooding hears, and hears again on every call until its timeout ends.
pub fn flood_message(secs_left: f64) -> String {
    let mins = (secs_left / 60.0).ceil().max(1.0) as u64;
    let wait = if mins >= 120 { format!("{} hours", mins.div_ceil(60)) } else if mins == 1 { "1 minute".into() } else { format!("{mins} minutes") };
    let review = if secs_left > limits::FLOOD_TIMEOUTS[1] { " Staff will review it." } else { "" };
    format!("Kicked from {} servers for flooding them with requests. You can play online again in {wait}.{review}", product::get().name)
}

/// An address ban ends this long after it was made; a name ban never ends.
pub const IP_BAN_SECS: f64 = 14.0 * 86_400.0;

/// A ban the Core made (a game claimed another name than its seat ticket's), for the seat server
/// to keep: [`Core::pending_bans`]. The Core enforces it from the moment it is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanReport {
    /// The profile name of the seat ticket, or the player's [`Known::key`].
    pub name: String,
    /// The address the game was connected from (`None`: loopback, never banned).
    pub ip: Option<String>,
    pub reason: String,
    /// For the admin: what was claimed, where.
    pub detail: String,
    /// When (seconds since 1970).
    pub at: u64,
}

/// An incoming RPC, as the transport saw its request headers.
#[derive(Clone, Debug)]
pub struct Call<'a> {
    pub conn: ConnId,
    pub stream: StreamId,
    /// gRPC path, e.g. `/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken`.
    pub path: &'a str,
    /// HTTP/2 `:authority`.
    pub authority: &'a str,
    /// `authorization` header without its `Bearer `/`bearer ` prefix.
    pub bearer: Option<&'a str>,
    /// The client's address as the transport saw it.
    pub peer: SocketAddr,
}

/// What the Core sends back on a stream.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// One protobuf message (unframed).
    Message(Vec<u8>),
    /// Trailers: `grpc-status` (and `grpc-message` when set); ends the stream.
    End { grpc_status: u32, message: Option<String> },
}

impl Out {
    pub fn ok() -> Self {
        Out::End { grpc_status: 0, message: None }
    }
    pub fn status(code: u32, message: impl Into<String>) -> Self {
        Out::End { grpc_status: code, message: Some(message.into()) }
    }
}

/// gRPC status codes used by the Core.
pub mod code {
    pub const OK: u32 = 0;
    pub const CANCELLED: u32 = 1;
    pub const INVALID_ARGUMENT: u32 = 3;
    pub const NOT_FOUND: u32 = 5;
    pub const PERMISSION_DENIED: u32 = 7;
    pub const FAILED_PRECONDITION: u32 = 9;
    pub const UNIMPLEMENTED: u32 = 12;
    pub const UNAUTHENTICATED: u32 = 16;
}
