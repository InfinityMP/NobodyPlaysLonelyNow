# NOTICE

NobodyPlaysLonelyNow is free software under the **GNU General Public License, version 3 or later** (`LICENSE`).
Copyright (C) 2026 Alexandre and contributors.

## The mod core: GPL-3.0-or-later or MIT

The mod core (`mod-core/`) is also offered under the **MIT License** (`mod-core/LICENSE-MIT`): use it under either
license, at your choice (SPDX: `GPL-3.0-or-later OR MIT`). This lets a game's own program carry the mod core when that
program can't be under the GPL, for example a recompilation that ships code translated from the game. The rest of this
repository (the server crates, the contracts, the configs, the skills) stays under the GPL only.

Every line of the mod core was written by its copyright holder: the MKWMP files it was adapted from (below) had no
other author at the commits named in their first lines, and the third-party file it vendors, `qrcodegen` (Project
Nayuki), is MIT itself.

## Code from MKWMP

The server crates (`rust/`), the example configs (`config/`) and the mod core (`mod-core/`) are adapted from MKWMP
(github.com/InfinityMP/mkwmp), Copyright (C) 2026 Alexandre and contributors, GNU General Public License,
version 3 or later, at its commit 7d3682a (release 1.9.1). Each file of the mod core names the file it comes from in
its first line. The changes: nothing here names a game or a product (a product's names come from `rust/product` and
`mod-core/src/product.h`), a game's rules are a trait the game implements (`rust/lobby/src/rules.rs`), and the lobby
carries the services other games ask for (messaging, two sessions at once, external ids, game invitations, short user
ids).

## Third-party components

| Component | Where | License |
| --- | --- | --- |
| NintendoClients (github.com/kinnay/NintendoClients), Copyright (c) 2017 Yannik Marchand: the NEX wire formats | `rust/nex`, written from its documentation and code | MIT |
| Rust crates (tokio, axum, reqwest, rustls, ed25519-dalek, serde and others) | the server crates | MIT and/or Apache-2.0 (each crate's own license; `rust/Cargo.lock` lists them) |
