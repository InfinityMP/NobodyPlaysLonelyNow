# NOTICE

NobodyPlaysLonelyNow is free software under the **GNU General Public License, version 3 or later** (`LICENSE`).
Copyright (C) 2026 Alexandre and contributors.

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
| Rust crates (tokio, axum, reqwest, rustls, ed25519-dalek, serde and others) | the server crates | MIT and/or Apache-2.0 (each crate's own license; `rust/Cargo.lock` lists them) |
