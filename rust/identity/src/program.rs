// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The program this runs in: a game server under its game's name, or the Identity Provider's own. Whoever starts it says so
//! ([`install`]) before anything is served. One that doesn't say is "this network's", with `IDENTITY_` before its variables.

use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Program {
    /// The name players read, e.g. in "This profile is banned from <name> servers.".
    pub name: String,
    /// Prefix of the environment variables it reads, without the underscore.
    pub env_prefix: String,
    /// Its release, as an Identity Provider's status tells it.
    pub version: String,
}

static CURRENT: OnceLock<Program> = OnceLock::new();

/// The first one stays.
pub fn install(program: Program) {
    let _ = CURRENT.set(program);
}

pub fn get() -> &'static Program {
    CURRENT.get_or_init(|| Program { name: "this network's".into(), env_prefix: "IDENTITY".into(), version: env!("CARGO_PKG_VERSION").into() })
}
