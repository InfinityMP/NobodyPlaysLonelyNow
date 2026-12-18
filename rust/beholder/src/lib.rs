// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Beholder: the public directory of a product's seat servers.
//!
//! Seat servers announce themselves every 30 s with an Ed25519-signed body ([`wire`]); launchers
//! read `GET /beholder/v1/servers` ([`http`]). Listings live in memory ([`directory`]) and expire
//! 90 s after their last announce. The beholder never contacts an announced endpoint and never
//! measures latency: a listing is a hint, the launcher checks the server it picks.

pub mod directory;
pub mod http;
pub mod wire;

/// The product's release, sent as `version`.
pub fn version() -> &'static str {
    product::get().version
}
