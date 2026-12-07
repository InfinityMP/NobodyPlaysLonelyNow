# NobodyPlaysLonelyNow

**N**obody **P**lays **L**onely **N**ow: open, game-agnostic contracts, servers and mod core for multiplayer mods of
games built on the NPLN online protocol.

Several games ship the same platform client for their online play: sign-in, matchmaking, game sessions, Gamesync
documents, friends, messaging and app config, over gRPC and TLS. This repository holds what those games share, so each
game's mod only adds what is its own:

| Layer | Here | In each game's mod |
| --- | --- | --- |
| Protocol | `contracts/`: the wire contracts (field numbers verified on a game), `docs/INVENTORY.md` | — |
| Server | (to come) the lobby, seat, directory and TURN servers | the game's rules (session attributes, documents) |
| Mod core | (to come) redirect, seats and tickets, server browser, updater, bug report, debug trace | hooks into the game, product identity |

Games: Mario Kart World ([MKWMP](https://github.com/InfinityMP/mkwmp)), Star Fox (StarFoxMP). `games/<game>/` holds
each game's list of methods found in its binary; `python -I tools/inventory.py --markdown docs/INVENTORY.md` builds the
table of which game needs which method.

## Rules

- No game data, decompiler output or symbol tables in this repository: only contracts written from observed behavior,
  and tools.
- Nothing here contacts the official servers of a platform or a game studio.
- Not affiliated with, endorsed by or connected to Nintendo or any game's publisher or developer. The names of games
  and services are used only to say what this software works with.

License: GPL-3.0 (see LICENSE).
