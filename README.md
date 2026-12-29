# NobodyPlaysLonelyNow

A game server's program with its seats, for games that speak NPLN or NEX, and the client that a mod asks it for a seat with. A mod takes it as a
git submodule. It knows no game.

**The protocols are libraries of their own now**, for any mod and any network of players: [npln-protocol](https://github.com/anarqz/npln-protocol)
and [nex-protocol](https://github.com/anarqz/nex-protocol). A new game with its own way to know its players starts there, and doesn't need this repository.

| Layer | Where | In each game's mod |
| --- | --- | --- |
| Protocol | npln-protocol: NPLN's contracts, the lobby and its transport (TLS, HTTP/2, TURN, NAT probes, the voice relay); nex-protocol: a NEX 4 server | - |
| Server | here, `rust/`: the seat server, and the server program that puts it beside the protocol | its server binary: the product's identity and the game's rules |
| Seat server's client | here, `mod-core/`: the seat API in C, for the mod | hooks into the game, its UI, the product's names |

No game's rules or names are in what this does. Where only a game could show what a client of the protocol does, a comment says which one.

The accounts, the friends and the list of servers that players have beyond one game are not protocol, and kept elsewhere: by
[Infinity](https://github.com/InfinityMP), or whoever's network a server trusts. What a server says to such a network is in `seat`.

## The server crates (`rust/`)

| Crate | What it is |
| --- | --- |
| `config` | the server's config file (`config/server.toml` is an example) |
| `seat` | the seat server: seats and the queue, seat tickets, and Identity's accounts over HTTP, or an Identity Provider's (`[identity]`, `seat::remote`); the live lobbies, and who is online in none, for a status page on the same machine (`GET /seat/v1/lobbies`, `[seats] stats_token_file`); what a player's game says it is played on and the rooms they may know of, for that game's menu (`PUT /seat/v1/sessions/:id/game`; a game whose released clients know other words for it names them in `seat::Options`); what a player's game says went wrong for them, written to the seat's log as one line with their lobby room and kept nowhere else (`POST /seat/v1/sessions/:id/diag`, one a minute per player; `seat::diag`, and `seatapi_diag_*` in mod-core) |
| `server` | the server program as a library (`npln_server::run(product, rules)`), and a reference binary with no game's rules |

From npln-protocol, at the commit `rust/Cargo.toml` names: `product` (the product identity), `ticket` (seat tickets), `lobby`, `gateway` and `npln`.
From nex-protocol: `nex`.

The players' accounts are not here either: `seat` and `server` take the crates of https://github.com/InfinityMP/identity, at the commit that
`rust/Cargo.toml` names. `docs/remote-identity.md` says how a server uses an Identity Provider.
Nor is the public list of servers: a seat server announces itself to a https://github.com/InfinityMP/beholder (`[announce]`). Where the network has apps, a game's
own servers sign that with the app's secret, the same on each of them, and are listed as official (`key_file` in `config/server.toml`).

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
- **Most of the mod core is gone:** the account store, sign-in, friends, server list, account page with its texts, updater, bug report, sockets, TLS and
  files. The Infinity SDK has what took their place, but for the sockets and TLS, which a mod that needs them copies. `modcore.product_defines` takes `id`, `game`, `app_key`,
  `default_server` and `retired_server`. The skill for new mods, `skills/recomp-online-mod`, is gone too. The last commit with all of it is `b46fc63`: a mod that stays on it or
  on an earlier one builds as before.
- The seat server checks passes and announces itself with the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk), at the commit in `rust/Cargo.toml`. Settings, keys
  and calls stay as they were, and going back to the version before works; beside the announce key are new files (`.sdk`, `.sdk.network`). An app's
  secret goes into `[announce] key_file`, whole (`secret_<app>_...`). A pass that names no account (`uid`) takes no seat any more: Identity's all do.
  Building needs Rust 1.89 or newer.
- Identity's crates and documents are in https://github.com/InfinityMP/identity. `server identity` and `server admin` work as before,
  but for a provider with `[apps]`: an app has one secret for all of its servers instead of a list of addresses, so the site it works with has to be of the same time. A game that takes
  `identity-token` itself takes it from there, at the commit in `rust/Cargo.toml`: two copies of it don't fit together.

## The seat server's client (`mod-core/`)

`src/seatapi.h`, in C11, for the game's mod: a seat, its heartbeat and its ticket, the server's status, and the accounts, friends and consent of a server
that keeps its own. Under it, HTTP by the system's own means (`plat_http.h`) and a small layer over Windows and Linux that a mod can use too (`plat.h`).
Built with `zig cc`; `mod-core/modcore.py` lists the sources a mod links and what they need, and `src/product.h` says which names a mod gives the compiler.

    python mod-core/modcore.py --test

The test reaches no real server: `tests/fake_seat.py` on 127.0.0.1, which a mod's own tests can use as well.

Accounts, friends, servers and invitations beyond one server are in the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk)'s `infinity.h`, and an
account page, an updater and a bug report in its [`parts/`](https://github.com/InfinityMP/infinity-sdk/tree/main/parts).

What a mod does itself, because nothing here does it: **trust the lobby's certificate.** A server's lobby usually has a self-signed certificate, and its
`/seat/v1/status` carries it (`lobbyCa`; `seatapi_status` gives it as `lobby_ca`). Read it from the chosen server and add it to what the game trusts
before the game connects to the lobby; until that has worked, the seat isn't usable. Test it on a fresh install: a certificate file copied there by a
script hides a missing step.

## Rules

- No game data, decompiler output, symbol tables or reverse-engineering notes in this repository: code only.
- Nothing here contacts the official servers of a platform or a game studio.
- Not affiliated with, endorsed by or connected to Nintendo or any game's publisher or developer. The names of games
  and services are used only to say what this software works with.

License: GNU AGPL, version 3 or later (`LICENSE`), with the additional terms in `ADDITIONAL-TERMS.md`. Nothing built on
this code has to credit it; a server whose code you changed must offer its source to its players. The seat server's client
(`mod-core/`) may be linked into a game's own program (a recompilation) without that program becoming AGPL
(`ADDITIONAL-TERMS.md`, section 3). Versions up to 144f092 stay under their earlier licenses (GPL-3.0-or-later; `mod-core/` also MIT). `NOTICE.md` says where the
code comes from.
