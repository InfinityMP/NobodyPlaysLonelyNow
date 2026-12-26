# NOTICE

NobodyPlaysLonelyNow is free software under the **GNU Affero General Public License, version 3 or later** (`LICENSE`),
with the additional terms in `ADDITIONAL-TERMS.md` (SPDX: `AGPL-3.0-or-later`). Copyright (C) 2026 anarqz and
contributors. The protocols it held until December 2026 are libraries of their own: github.com/anarqz/npln-protocol and
github.com/anarqz/nex-protocol, under the same license.

## Your changes

Nothing built on this code has to credit it. A server whose code you changed must offer its source to the players who use
it (the AGPL, section 13).

## The mod core

The mod core (`mod-core/`) is under the same license, with an additional permission (`ADDITIONAL-TERMS.md`, section 3):
a game's own program that can't be under the AGPL, for example a recompilation that ships code translated from the
game, may link it, if the mod core and the mod's code based on it stay AGPL with their source offered.

Until commit 144f092 this repository was under the GNU GPL, version 3 or later, and the mod core also under the MIT
License: those versions keep those licenses. Every contributor agreed to the change. The third-party file the mod
core vendors, `qrcodegen` (Project Nayuki), stays under its own MIT license.

## Code from MKWMP

The server crates (`rust/`), the example configs (`config/`) and the mod core (`mod-core/`) are adapted from MKWMP
(now github.com/anarqz/MKWRecompMP), Copyright (C) 2026 Alexandre (anarqz) and contributors, GNU General Public License,
version 3 or later, at its commit 7d3682a (release 1.9.1). Each file of the mod core names the file it comes from in
the first line after its license header. The changes: nothing here is one game's or one product's (a product's names come from `Product` and
`mod-core/src/product.h`), a game's rules are a trait the game implements (`lobby::GameRules`), and the lobby
carries the services other games ask for (messaging, two sessions at once, external ids, game invitations, short user
ids).

## Third-party components

| Component | Where | License |
| --- | --- | --- |
| NintendoClients (github.com/kinnay/NintendoClients), Copyright (c) 2017 Yannik Marchand: the NEX wire formats | nex-protocol, written from its documentation and code | MIT |
| Rust crates (tokio, axum, reqwest, rustls, ed25519-dalek, serde and others) | the server crates | MIT and/or Apache-2.0 (each crate's own license; `rust/Cargo.lock` lists them) |
