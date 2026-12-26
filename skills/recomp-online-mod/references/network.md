# Phase 6: put the game on the network

No code has a list of games. A network's Identity Provider (https://github.com/InfinityMP/identity) keeps **apps**: a developer
registers one for their game, the network's operators approve it, and its Beholder (https://github.com/InfinityMP/beholder) asks
for the approved ones. Neither repository needs a change, and there is nothing to deploy.

## The live network: an app

`docs/identity-provider.md` of the Identity repository, "Apps", has all of it. On the network's site, signed in:

- **The game id**: 3-24 of `[a-z0-9]`, no hyphen, and it is never changed. It equals `Product.game` and `NPLN_PRODUCT_GAME`, and is the
  URL id `/v2/<id>/...`.
- **The app key** (`app_<id>_...`): public, and in every copy of the mod. Put it in `APP_KEY` in `native/build_plugin.py`. A network can
  refuse sign-ins that name no app (`403 APP_REQUIRED`).
- **The name**, which friends read ("Playing ExampleMP"). The friends list carries it, so the other games' mods need no update.
- **Servers**: whether anyone's servers are listed, or only the ones the developer enters by their key.
- **Official servers**: the site makes a key for one (`secret_<id>_...`, told once), which goes into the file that `[announce] key_file` names, as it is.
  For a server that has a key already, enter the public one from its log ("this server's public key is ..."). With `servers` set to the
  registered ones, a server that isn't entered gets no players (`403 SERVER_NOT_REGISTERED`).

The user registers the app, because it is theirs. It is in `test` at once: the user and the testers they invite can play it on the live
network, before anybody approves it. Then an operator approves it, once. Prepare the text and the values.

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

If the mod needs a new generic feature (a `GameRules` method, a mod-core entry), send that as a PR with a test: `GameRules` to
npln-protocol, the mod core to NobodyPlaysLonelyNow. No
game's rules or names go in there: examples use `ExampleMP`, `examplemp`, `exmp1` and `example.net`.

## The order that avoids broken windows

1. Local only: the two settings above (Phase 7).
2. After the two-instance test passes: the app is registered, its key is in the mod, and testers play it from two homes.
3. The user asks for approval on the site, and an operator gives it.
4. Then point the mod's default provider directory at the network's Beholder, and release.