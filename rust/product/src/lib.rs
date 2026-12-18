// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The product identity: the names a game's mod and its servers are released under.
//!
//! The crates of this workspace are shared by the mods of several games. Whatever tells one of them from another on
//! the wire or on disk (the seat-ticket prefix, the user-id namespace, the token issuer, the TURN realm, the directory
//! slug, the names of environment variables and folders, what players are told) comes from one [`Product`], which the
//! game's server program installs first thing ([`install`]). Without one, the workspace's own neutral identity
//! ([`Product::DEFAULT`]) is used: that is what its tests and its reference server run as.

use std::sync::OnceLock;

/// One product's names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Product {
    /// The name players read, e.g. in "This profile is banned from <name> servers.".
    pub name: &'static str,
    /// Lowercase id, `[a-z0-9-]`: the user-id namespace (`<id>-user/<name>`), the token issuer, the TURN realm and
    /// credentials, the default server name, the data folder (`<id>-data`) and the prefix of log lines.
    pub id: &'static str,
    /// The game's id at the directory (`/v2/<game>/announce`): `id`, unless the product is known there under another.
    pub game: &'static str,
    /// What a seat ticket starts with, before its first dot.
    pub ticket_prefix: &'static str,
    /// Prefix of the environment variables the server reads (`<PREFIX>_PUBLIC_IP`, ...), without the underscore.
    pub env_prefix: &'static str,
    /// The release, sent as `version` when a seat server announces itself.
    pub version: &'static str,
}

impl Product {
    /// The identity of this workspace itself: its tests and its reference server.
    pub const DEFAULT: Product =
        Product { name: "NPLN", id: "npln", game: "npln", ticket_prefix: "npln1", env_prefix: "NPLN", version: env!("CARGO_PKG_VERSION") };

    /// The name of an environment variable of this product: `env("DATA")` is `<PREFIX>_DATA`.
    pub fn env(&self, name: &str) -> String {
        format!("{}_{name}", self.env_prefix)
    }
}

static CURRENT: OnceLock<Product> = OnceLock::new();

/// Make `product` the identity of this process. Call it before anything else of the workspace runs.
///
/// Panics when another identity is already in use: tickets, user ids and tokens made under one identity mean nothing
/// under another.
pub fn install(product: Product) {
    let current = CURRENT.get_or_init(|| product);
    assert!(*current == product, "the product identity is already {current:?}");
}

/// The identity of this process: the installed one, else [`Product::DEFAULT`] from now on.
pub fn get() -> &'static Product {
    CURRENT.get_or_init(|| Product::DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_identity_names_no_game() {
        let p = get();
        assert_eq!(*p, Product::DEFAULT);
        assert_eq!(p.env("DATA"), "NPLN_DATA");
        install(Product::DEFAULT); // the same identity again is fine
    }
}
