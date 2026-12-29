// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Seat server: N seats, a FIFO queue, signed tickets and the session-only
//! friend graph, served over HTTP. The binary
//! (`main.rs`) loads config and serves [`http::router`].

pub mod announce;
pub mod diag;
pub mod http;
pub mod listing;
pub mod modver;
pub mod recheck;
pub mod remote;
pub mod roster;
pub mod serve;

// The accounts are the identity crate's; a seat server with its own accounts embeds them.
pub use identity::{limits, names, presence, privacy, registry};

pub use serve::{keygen, serve, serve_with, Options};

/// What Identity's code tells players, it tells them under this game's name.
pub fn name_identity() {
    let p = product::get();
    identity::program::install(identity::program::Program { name: p.name.into(), env_prefix: p.env_prefix.into(), version: p.version.into() });
}
