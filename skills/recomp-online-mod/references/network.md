# Phase 6: put the game on the network

No code has a list of games. A network's Identity Provider (https://github.com/InfinityMP/identity) keeps **apps**: a developer
registers one for their game, the network's operators approve it, and its Beholder (https://github.com/InfinityMP/beholder) asks
for the approved ones. Neither repository needs a change, and there is nothing to deploy.

## The live network: an app

`docs/identity-provider.md` of the Identity repository, "Apps", has all of it. On the network's site, signed in:

- **The game id**: 1-24 of `[a-z0-9]`, no hyphen. It equals `Product.game` and `NPLN_PRODUCT_GAME`, and is the URL id
  `/v2/<id>/...`. Settle it first: a game that changes it later needs an alias from the operators.
- **The name**, which friends read ("Playing ExampleMP"). The friends list carries it, so the other games' mods need no update.
- **Servers**: whether anyone's servers are listed, or only the ones the developer enters by their key.
- **Official servers**, by the key each one announces with.

The user registers the app, because it is theirs, and an operator approves it. Prepare the text and the values.

## The local test: two settings

The Identity Provider's `identity.toml`:

    [games]
    examplemp = "ExampleMP"        # <game id> = "<name friends read>"

A games file for Beholder (`BEHOLDER_GAMES=<path>`; `crates/server/games.example.toml` there explains every field):

    [[game]]
    id = "examplemp"
    title = "ExampleMP"
    kind = "server"            # dedicated servers listed with their endpoint
    max_capacity = 100000      # a seat server's players across its lobbies
    [game.meta]
    queued = "int"             # players waiting for a seat

An operator can use the same two settings on a live network, for a game with rules that an app can't say.

If the mod needs a new generic feature (a `GameRules` method, a mod-core entry), send that as a PR to npln-protocol, with a test. No
game's rules or names go in there: examples use `ExampleMP`, `examplemp`, `exmp1` and `example.net`.

## The order that avoids broken windows

1. Local only: the two settings above (Phase 7).
2. After the two-instance test passes: the app is registered, and approved.
3. Then point the mod's default provider directory at the network's Beholder, and release.