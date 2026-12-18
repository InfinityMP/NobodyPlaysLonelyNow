# NobodyPlaysLonelyNow

**N**obody **P**lays **L**onely **N**ow: open, game-agnostic contracts, servers and mod core for multiplayer mods of
games built on the NPLN online protocol.

Several games ship the same platform client for their online play: sign-in, matchmaking, game sessions, Gamesync
documents, friends, messaging and app config, over gRPC and TLS. This repository holds what those games share, so each
game's mod only adds what is its own. A game's mod takes it as a git submodule.

| Layer | Here | In each game's mod |
| --- | --- | --- |
| Protocol | `contracts/`: the wire contracts | - |
| Server | `rust/`: the crates of the seat server, the lobby, its transport (TLS, HTTP/2, TURN, NAT probes, the voice relay), the server directory and the server program | its server binary: the product's identity and the game's rules |
| Mod core | `mod-core/`: the platform layer, the seat API client, the server list, updates and the updater program, the bug report | hooks into the game, its UI, the product's names |

Nothing here names a game or a product.

## The server crates (`rust/`)

| Crate | What it is |
| --- | --- |
| `product` | the product identity (`Product`: name, id, the directory's game id, ticket prefix, environment prefix, version), installed once per process |
| `config` | the server's config files (`config/server.toml`, `config/beholder.toml` are examples) |
| `contracts` | the protocol's messages, generated from `contracts/` |
| `ticket` | seat tickets (Ed25519) |
| `identity-token` | identity tokens (Ed25519), signed and checked; no I/O, so a game server of another kind can depend on it alone |
| `identity` | the player's identity: gamertags and PINs, consent, friends, reports, bans, the launcher's sign-ins and their rate limits; identity tokens; the Identity Provider (`server identity`, `config/identity.toml`, `docs/identity-provider.md`) |
| `seat` | the seat server: seats and the queue, seat tickets, and the accounts of `identity` over HTTP, or an Identity Provider's (`[identity]`, `seat::remote`); the live lobbies, and who is online in none, for a status page on the same machine (`GET /seat/v1/lobbies`, `[seats] stats_token_file`); the course a player races on and the rooms they may know of, for their own game's menu (`PUT /seat/v1/sessions/:id/game`) |
| `lobby` | the game-facing lobby as a transport-free state machine (`Core`), and `GameRules`, what a game adds to it |
| `gateway` | the lobby's transport: TLS, HTTP/2 and gRPC framing, TURN, the NAT probe responder, the voice and video relay |
| `beholder` | the public directory of a product's servers |
| `server` | the server program as a library (`npln_server::run(product, rules)`), and a reference binary with no game's rules |

A game's server is a small binary:

```rust
#[tokio::main]
async fn main() {
    let product = product::Product { name: "ExampleMP", id: "examplemp", game: "examplemp", ticket_prefix: "exmp1", env_prefix: "EXAMPLEMP", version: env!("CARGO_PKG_VERSION") };
    npln_server::run(product, std::sync::Arc::new(MyRules)).await
}
```

`MyRules` implements `lobby::GameRules`: the game's tenant and user ids, its builds, lobby sizes, the sessions it holds
at once, the documents its members may write, the name it shows, its groups, and what the server keeps for a session
(`SessionRules`). Every method has a default, which is "the game adds nothing". `lobby::testkit` (feature `testkit`)
is a game-like client for tests of a game's rules.

    cd rust
    cargo test
    cargo run -p npln-server -- host --help     # the reference server
    cargo run -p npln-server -- identity ../config/identity.toml   # an Identity Provider (key: `server keygen`)

## The mod core (`mod-core/`)

C11, built with `zig cc` for Windows and Linux. `mod-core/modcore.py` lists the sources a mod links and builds the
updater program; `src/product.h` says which names a mod gives the compiler (`modcore.product_defines`).

    python mod-core/modcore.py --test

The tests reach no real server: fakes on 127.0.0.1 and files in a temporary folder.

What a mod does itself, because nothing in the mod core does it:

- **Trust the lobby's certificate.** A server's lobby usually has a self-signed certificate, and its
  `/seat/v1/status` carries it (`lobbyCa`; `seatapi_status` gives it as `lobby_ca`). Read it from the chosen server and
  add it to what the game trusts before the game connects to the lobby; until that has worked, the seat isn't usable.
  Test it on a fresh install: a certificate file copied there by a script hides a missing step.
- **Follow the server's Identity Provider.** Call `servers_follow()` once after `online_core_start()`
  (`docs/identity-provider.md`).

## Adding a game (`skills/`)

`skills/recomp-online-mod/` is an agent skill (`SKILL.md` and its references) for bringing a new game onto these
services: surveying a recompilation, giving it a native mod API when it has none, scaffolding the game's repo (the
C mod on `mod-core/`, the Rust server on `rust/`, CI that drafts a release for a tag), listing the game with an
Identity Provider and Beholder, and testing two instances on one PC against a local stack. Its
`scripts/scaffold.py` writes a new mod repo from `assets/template/`. People can follow the same pages by hand.

## Rules

- No game data, decompiler output, symbol tables or reverse-engineering notes in this repository: code only.
- Nothing here contacts the official servers of a platform or a game studio.
- Not affiliated with, endorsed by or connected to Nintendo or any game's publisher or developer. The names of games
  and services are used only to say what this software works with.

License: GNU AGPL, version 3 or later (`LICENSE`), with the additional terms in `ADDITIONAL-TERMS.md`. Anything built on
this code, a client or a server, must show the line "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow"
in its legal or about notices, and a server whose code you changed must offer its source to its players. The mod core
(`mod-core/`) may be linked into a game's own program (a recompilation) without that program becoming AGPL, if the
player can reach the credit line from the mod's or the game's menus (`ADDITIONAL-TERMS.md`, section 3). Versions up
to 144f092 stay under their earlier licenses (GPL-3.0-or-later; the mod core also MIT). `NOTICE.md` says where the
code comes from.
