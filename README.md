# NobodyPlaysLonelyNow

What the InfinityMP mods that came out by 2026 are built on: their game server's program with its seats, and the mod core that is linked
into the game. A mod takes it as a git submodule. It knows no game.

**The protocols are libraries of their own now**, for any mod and any network of players: [npln-protocol](https://github.com/anarqz/npln-protocol)
and [nex-protocol](https://github.com/anarqz/nex-protocol). A new game with its own way to know its players starts there, and doesn't need this repository.

| Layer | Where | In each game's mod |
| --- | --- | --- |
| Protocol | npln-protocol: NPLN's contracts, the lobby and its transport (TLS, HTTP/2, TURN, NAT probes, the voice relay); nex-protocol: a NEX 4 server | - |
| Server | here, `rust/`: the seat server, and the server program that puts it beside the protocol | its server binary: the product's identity and the game's rules |
| Mod core | here, `mod-core/`: the platform layer, the seat API client, the server list, updates and the updater program, the bug report. [For the mods that are built on it](#the-mod-core-mod-core) | hooks into the game, its UI, the product's names |

No game's rules or names are in what this does. Where only a game could show what a client of the protocol does, a comment says which one.

The accounts, the friends and the list of servers that players have beyond one game are not protocol, and kept elsewhere: by
[Infinity](https://github.com/InfinityMP), or whoever's network a server trusts. What a server says to such a network is in `seat`, and
what an older mod does is still in `mod-core`.

## The server crates (`rust/`)

| Crate | What it is |
| --- | --- |
| `config` | the server's config file (`config/server.toml` is an example) |
| `seat` | the seat server: seats and the queue, seat tickets, and Identity's accounts over HTTP, or an Identity Provider's (`[identity]`, `seat::remote`); the live lobbies, and who is online in none, for a status page on the same machine (`GET /seat/v1/lobbies`, `[seats] stats_token_file`); what a player's game says it is played on and the rooms they may know of, for that game's menu (`PUT /seat/v1/sessions/:id/game`; a game whose released clients know other words for it names them in `seat::Options`) |
| `server` | the server program as a library (`npln_server::run(product, rules)`), and a reference binary with no game's rules |

From npln-protocol, at the commit `rust/Cargo.toml` names: `product` (the product identity), `ticket` (seat tickets), `lobby`, `gateway` and `npln`.
From nex-protocol: `nex`.

The players' accounts are not here either: `seat` and `server` take the crates of https://github.com/InfinityMP/identity, at the commit that
`rust/Cargo.toml` names. `docs/remote-identity.md` says how a server uses an Identity Provider.
Nor is the public list of servers: a seat server announces itself to a https://github.com/InfinityMP/beholder (`[announce]`).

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

A server program that knows its players some other way than by the seat server's tickets (accounts of its own, a
network's) takes npln-protocol or nex-protocol by itself: their READMEs say how. A NEX game on the seat server answers
calls that the server does not speak itself with `nex::Extension` (`npln_server::run_nex_with`).

    cd rust
    cargo test
    cargo run -p npln-server -- host --help     # the reference server

### Moving from an older commit

- **The protocols' crates are no longer in this repository.** Where a mod's `Cargo.toml` says `path = "../npln/rust/lobby"` (or `product`, `ticket`, `gateway`,
  `contracts`), it takes the crate from npln-protocol, with the same `rev` as in `npln/rust/Cargo.toml`, all 40 characters, and `nex` from nex-protocol. With another `rev`
  there are two of it, which don't fit together. `path` stays for `server`, `seat` and `config`.

  ```toml
  product = { git = "https://github.com/anarqz/npln-protocol", rev = "<as in npln/rust/Cargo.toml>" }
  lobby = { git = "https://github.com/anarqz/npln-protocol", rev = "<the same>" }
  npln-server = { path = "../npln/rust/server" }
  ```

  A Dockerfile that copies `npln/contracts/` leaves that line out, and its build needs git's servers. `nex::seats` is `npln_server::seats`.
- **A game whose released clients or status page read other words** (`racing`, `raceStartedAt`, `course` were this server's own until
  December 2026) gives them, and answers as before. Without them it says `playing`, `startedAt` and `map`, and refuses a client that says another word than `map`:

  ```rust
  let words = seat::roster::Words { playing: "racing", started_at: "raceStartedAt", ended_at: "raceEndedAt", map: "course" };
  npln_server::run_game(product, npln_server::Game::Npln(rules), seat::Options { words, ..Default::default() }).await
  ```

  `Game::Nex(game, None)` for a game that speaks NEX. The server then takes `seat` as a dependency too.
- `SessionRules::course` is `SessionRules::map`.
- `server beholder`, `config/beholder.toml` and the crate `beholder` are gone, and a server announces to a directory with `/v2` alone: run
  https://github.com/InfinityMP/beholder, with a games file.
- Identity's crates and documents are in https://github.com/InfinityMP/identity. `server identity` and `server admin` work as before. A game that takes
  `identity-token` itself takes it from there, at the commit in `rust/Cargo.toml`: two copies of it don't fit together.

## The mod core (`mod-core/`)

**A new mod needs only a part of it.** Accounts, friends, servers and invitations are in the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk)'s
`infinity.h`, and the account page, the updater and the bug report in its [`parts/`](https://github.com/InfinityMP/infinity-sdk/tree/main/parts), under the MIT.
What stays here is the client of the seat server, `src/seatapi.h`, with the platform layer under it. The rest is for the mods that were released with it, and goes once they have moved.

C11, built with `zig cc` for Windows and Linux. `mod-core/modcore.py` lists the sources a mod links and builds the
updater program; `src/product.h` says which names a mod gives the compiler (`modcore.product_defines`).

    python mod-core/modcore.py --test

The tests reach no real server: fakes on 127.0.0.1 and files in a temporary folder.

What a mod does itself, because nothing in the mod core does it:

- **Trust the lobby's certificate.** A server's lobby usually has a self-signed certificate, and its
  `/seat/v1/status` carries it (`lobbyCa`; `seatapi_status` gives it as `lobby_ca`). Read it from the chosen server and
  add it to what the game trusts before the game connects to the lobby; until that has worked, the seat isn't usable.
  Test it on a fresh install: a certificate file copied there by a script hides a missing step.
- **Follow the server's Identity Provider.** Call `servers_follow()` once after `online_core_start()` (`docs/remote-identity.md`).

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

License: GNU AGPL, version 3 or later (`LICENSE`), with the additional terms in `ADDITIONAL-TERMS.md`. Nothing built on
this code has to credit it; a server whose code you changed must offer its source to its players. The mod core
(`mod-core/`) may be linked into a game's own program (a recompilation) without that program becoming AGPL
(`ADDITIONAL-TERMS.md`, section 3). Versions up to 144f092 stay under their earlier licenses (GPL-3.0-or-later; the mod core also MIT). `NOTICE.md` says where the
code comes from.
