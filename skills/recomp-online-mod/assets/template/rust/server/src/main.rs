// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The __NAME__ server, `server` (`server.exe` on Windows): the shared NPLN server program (`npln/rust/server`, which
//! says what its commands are) as __NAME__, with the game's rules.

#[tokio::main]
async fn main() {
    npln_server::run(__MOD_ID___rules::PRODUCT, std::sync::Arc::new(__MOD_ID___rules::Rules)).await
}
