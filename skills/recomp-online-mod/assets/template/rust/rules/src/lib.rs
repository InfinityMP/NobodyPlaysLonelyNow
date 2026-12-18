// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The game on the shared NPLN engine: __NAME__'s identity ([`PRODUCT`]) and the game's rules ([`Rules`]).
//!
//! Every `GameRules` method has the answer of a game with no rules of its own (npln/rust/lobby/src/rules.rs). Add a
//! method only when the game's traffic shows it needs one, with a `lobby::testkit` test in tests/.

use lobby::GameRules;

/// __NAME__'s names: seat tickets start with `__TICKET__.`, the server reads `__SERVER_ENV___*` and keeps its files
/// in `__MOD_ID__-data`. Beholder and the Identity Provider know the game as `__GAME_ID__`.
pub const PRODUCT: product::Product = product::Product {
    name: "__NAME__",
    id: "__MOD_ID__",
    game: "__GAME_ID__",
    ticket_prefix: "__TICKET__",
    env_prefix: "__SERVER_ENV__",
    version: env!("CARGO_PKG_VERSION"),
};

/// The game's rules.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rules;

impl GameRules for Rules {
    // Start with nothing. Typical first additions, once traces show them:
    //   fn default_tenant(&self) -> &str { "tenants/..." }
    //   fn capacity(&self, _mode: &str) -> Option<usize> { Some(8) }
    //   fn traces_documents(&self, _mode: &str) -> bool { true }   // while the game's flow is being learned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_consistent() {
        assert_eq!(PRODUCT.id, "__MOD_ID__");
        assert!(PRODUCT.game.len() <= 24 && PRODUCT.game.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    }
}
