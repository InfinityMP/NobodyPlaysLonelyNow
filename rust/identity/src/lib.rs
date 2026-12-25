// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The player's identity: gamertags and their PINs, consent to the privacy policy, friends, reports and bans
//! (`registry`), the launcher's sign-ins (`presence`), the policy itself (`privacy`), what a name may be (`names`) and
//! the rate limits that guard all of it (`limits`), the network's game servers' stats snapshots (`snapshots`), and the
//! games registered with the network (`apps`), which its site shows and changes (`site`), with their patches for a console
//! (`crossplay`) and the seal on what was approved (`seal`).
//!
//! A seat server with its own accounts embeds this crate; an Identity Provider serves it to the game servers that
//! trust it (docs/identity-provider.md).

pub mod admin;
pub mod apps;
pub mod crossplay;
pub mod db;
pub mod discord;
pub mod first_apps;
pub mod guessing;
pub mod http;
pub mod limits;
pub mod names;
pub mod oauth;
pub mod pictures;
pub mod presence;
pub mod players;
pub mod privacy;
pub mod program;
pub mod provider;
pub mod registry;
pub mod seal;
pub mod serve;
pub mod site;
pub mod snapshots;
pub mod usage;

/// Identity tokens, in a crate of their own: a game server that only checks them needs nothing else of this one.
pub use identity_token as token;
pub mod web;
