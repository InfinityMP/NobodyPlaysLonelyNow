# Phase 6: put the game on the network

There is no registry in code. A new game is two config entries in two repos, plus tests and docs.

## The Identity Provider's `[games]`

`config/identity.toml` of https://github.com/InfinityMP/identity, or your own network's:

    [games]
    examplemp = "ExampleMP"        # <game id> = "<name friends read>"

- Ids are 1-24 of `a-z 0-9 -` (but keep to Beholder's rule: no hyphen). Names are 1-48 bytes. Validated in
  `rust/identity-config/src/lib.rs` there.
- The friends list carries `gameName`, so the other games' mods need no update to show "Playing ExampleMP".
- A renamed game keeps its friends with `[game_aliases] <old id> = "<id>"`.
- If the IdP sets `[token] audiences`, the new official server's seat endpoint must be added there.
- A live Identity Provider is run by its operator. The PR changes the example and documents the game. The operator
  adds the same line to the live config.

Nothing else in NPLN names a game. If the mod needed a new generic feature (a `GameRules` method, a mod-core entry),
send that as its own PR with a test. NPLN's rule is "Nothing here names a game or a product", and examples use
`ExampleMP`, `examplemp`, `exmp1` and `example.net`.

## Beholder: `crates/server/games.toml`

    [[game]]
    id = "examplemp"
    title = "ExampleMP"
    kind = "server"            # dedicated servers listed with their endpoint
    max_capacity = 100000      # a seat server's players across its lobbies
    [game.meta]
    queued = "int"             # players waiting for a seat (the NPLN seat server sends it)

| Field | Rule |
| --- | --- |
| `id` | 1-24 of `[a-z0-9]`, no hyphen; the URL id `/v2/<id>/...`; equals `Product.game` and `NPLN_PRODUCT_GAME` |
| `kind` | `server`: announces `endpoint` (and optional `identity`), `http(s)://host[:port]`, a DNS name or public IPv4, no path. `room`: player-hosted, announces 1-4 `candidates` and `nat`, NAT punch with relay fallback |
| `version` | `exact` (joiners must match the host, default) or `any` |
| `[game.meta]` | allowed meta keys and their types; omit to allow any |
| `aliases` | other URL ids after a rename |

The file is compiled into the binary (`include_str!`), so a live directory needs a redeploy. Locally,
`BEHOLDER_GAMES=<path>` replaces it without a rebuild.

Also in the same PR:

- `crates/server/tests/api.rs`: `games_config()` asserts the exact id list, and another test asserts the
  `/v2/games` count. Bump both.
- `README.md` game table and `docs/API.md` section 1 table.

Fetch and rebase on `origin/main` first. Beholder moves often.

## The order that avoids broken windows

1. Local only: run Beholder with `BEHOLDER_GAMES=` pointing at a copy that has the new entry, and the IdP with the
   new `[games]` line (Phase 7).
2. After the two-instance test passes: open the Beholder and NPLN PRs.
3. After they're deployed: change the mod's default provider directory to the public Beholder, and release.
