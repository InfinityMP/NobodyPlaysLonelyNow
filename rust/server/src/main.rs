// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The reference server: the NPLN engine under its default identity and with no game's rules. A game's own server
//! program is this with its `Product` and its `GameRules`.

#[tokio::main]
async fn main() {
    npln_server::run(product::Product::DEFAULT, std::sync::Arc::new(lobby::NoRules)).await
}
