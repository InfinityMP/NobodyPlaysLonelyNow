// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! A NEX 4 game server.
//!
//! Some games sign in, find each other and punch through NAT over NEX (PRUDP + RMC) rather than NPLN. This crate
//! speaks the part of it such a game needs until its players talk to each other:
//!
//! - [`ws`], [`prudp`], [`rmc`]: the transport, PRUDP Lite in a TLS WebSocket carrying remote calls;
//! - [`kerberos`]: the ticket that takes a player from the sign-in stream to the secure one;
//! - [`rooms`]: matchmaking rooms, their owner and host, and who is told what;
//! - [`service`]: the calls themselves;
//! - [`natcheck`]: the UDP servers a game asks what its NAT does;
//! - [`relay`]: the way between players whose NATs do not let them meet;
//! - [`seats`]: players with a seat at the game's seat server;
//! - [`server`]: all of it listening ([`Server`]), or serving the connections a host program accepted ([`Hosted`]).
//!
//! Who may sign in is the caller's decision ([`Accounts`]); the crate has no default that lets everyone in. A game
//! answers the calls this crate does not with an [`Extension`].
//!
//! The wire formats follow the ones documented by NintendoClients (MIT, see `NOTICE.md`).

pub mod flood;
pub mod kerberos;
pub mod natcheck;
pub mod prudp;
pub mod relay;
pub mod rmc;
pub mod rooms;
pub mod server;
pub mod service;
pub mod stream;
pub mod types;
pub mod seats;
pub mod ws;

pub use server::{Config, Framing, Handed, Hosted, Listen, Server};
pub use service::{Accounts, Admitted, ConsoleStations, Context, Extension, Outcome};
pub use types::MatchmakeSession;
