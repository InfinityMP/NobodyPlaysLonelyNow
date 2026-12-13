# Phase 7: two instances, one PC, local stack

The goal is the whole real path on one machine: the game's menu, the mod, the server list from Beholder, an account
from the Identity Provider, a seat, the lobby, then P2P between the two games. Fakes are for unit tests. This test
uses the real services.

## Topology

| Service | Bind | Reached by players as |
| --- | --- | --- |
| Identity Provider (`server identity`) | `127.0.0.1:7999` | `http://infinity.test:7999` |
| Beholder (`beholder`) | `127.0.0.1:7100` | `http://127.0.0.1:7100` (the mod's directory) |
| Game server seat API (`server host`) | `127.0.0.1:7000` | `http://infinity.test:7000` (its endpoint) |
| Game server lobby | `127.0.0.1:8905/8906`, UDP 3478/8907/10025 | the address the seat hands out (`--public-ip 127.0.0.1`) |

**Why `infinity.test`:** Beholder's `valid_endpoint` refuses loopback and private IPv4 literals, because a listing
nobody else can reach is noise. It accepts a DNS name. The mod core's `servers_is_local` treats `*.test`, `*.lan`,
`*.local` and `localhost` as local, so it allows plain `http://` there. Use `.test`: on Windows, `.local` names go
to mDNS first and resolve slowly or not at all.

The services don't need the name to resolve (Beholder checks its form, and the seat server reaches the IdP through
`internal_url`). The games do. Add the hosts entry before starting them (the user does this, because it needs admin
rights):

    # Windows: C:\Windows\System32\drivers\etc\hosts     Linux: /etc/hosts
    127.0.0.1 infinity.test

If the user declines the hosts edit, fall back to a one-entry fake directory: a small HTTP server that answers
Beholder's v1 list with the dev server, which the mod core falls back to. Say plainly that Beholder itself was then
not exercised.

## Starting the stack (`tools/dev/stack.ps1` in the template)

The template's script does all of this, writes PIDs to `scratch/dev/pids.txt`, and `-Stop` kills exactly those
PIDs:

1. Build: `cargo build --release --manifest-path rust/Cargo.toml` (the game's `server`), and
   `cargo build --release --manifest-path <beholder>/Cargo.toml -p beholder`.
2. IdP key: `server keygen id1`. Line 2 of its output is the seed. Write it to `scratch/dev/keys/identity.key`.
3. IdP config `scratch/dev/identity.toml`:
   - `[identity] bind = "127.0.0.1:7999"`, `public_url = "http://infinity.test:7999"`
   - `[token] kid = "id1"`, `private_key_file = ...`
   - `[registry] file = "scratch/dev/identity.db"`
   - `[games] <game id> = "<Name>"`
   - `[privacy] enforce = false`

   Start: `server identity scratch/dev/identity.toml`.
4. Beholder: copy `<beholder>/crates/server/games.toml`, append the new `[[game]]`, then start with
   `BEHOLDER_BIND=127.0.0.1:7100` and `BEHOLDER_GAMES=<copy>`.
5. Game server: `server host --beholder` refuses a non-public `--public-ip` ("a listed server must be reachable
   from the internet"), so do what `host` does, in two processes:
   - `server host --public-ip 127.0.0.1 --name "<Name> dev" --seat-bind 127.0.0.1:7000
     --identity http://infinity.test:7999 --endpoint http://infinity.test:7000 --data scratch/dev/server --init-only`
     makes the keys, the lobby's certificate and `server.toml`.
   - Copy that file to `dev.toml` and change three things:
     - every `"0.0.0.0:` listener becomes `"127.0.0.1:`
     - `[identity] internal_url = "http://127.0.0.1:7999"`, so the server reaches the IdP without the hosts entry
       while players are still told `url`
     - `beholder_url = "http://127.0.0.1:7100"` appended (`[announce]` is the file's last table)
   - From the data folder, run `server seat dev.toml` and `server lobby dev.toml`.
6. Wait about 5 s, then check `GET http://127.0.0.1:7100/v2/<game id>/listings`. It must list the server with
   `identity`, and the seat log says `announce: listed`. If not, read the seat log's announce line and Beholder's
   refusal reason before going on.

This path was run end to end from the scaffold on Windows: IdP, Beholder, seat and lobby up, the listing showing
the dev server with its identity, and `/seat/v1/status` serving `lobbyCa`.

## The two instances

Each instance needs its own writable state. Otherwise the second overwrites the first's save, settings or account:

| State | Separate it with |
| --- | --- |
| saves, per-player settings, ini, log | the runtime's instance flag or save-dir variable (`--instance 2`); add one in Phase 2 if missing |
| the mod core's account store | `APPDATA=<scratch>/instance-N/appdata` (Windows) or `XDG_CONFIG_HOME=...` (Linux), or the mod's data-dir variable |
| the mod's dev options | `<ENV>_DIRECTORY=http://127.0.0.1:7100`, `<ENV>_VERBOSE=1`, and optionally `<ENV>_PIN_NAME=PlayerOne` / `PlayerTwo` |
| install folder | usually shared. If the runtime writes into it (shader cache, build output), make the second a copy that shares the read-only game data with junctions or symlinks |

Install the mod into the runtime (`python native/build_plugin.py --install <game dir>`), enable it the way players
do, and start instance 1, then instance 2, windowed, side by side.

## The script of the test

Do it through the real UI, the way a player would. Use an autopilot option only to repeat a path that you already
walked by hand.

1. Instance 1: mod menu, Account, create gamertag `PlayerOne`. Instance 2: `PlayerTwo`.
2. Both: the server list shows "<Name> dev" from the local Beholder. Choose it, and the seat is taken.
3. Friends: send a request from one, accept on the other, and each sees the other online.
4. In the game's own menu, go online. Either one invites the other or both search, and they land in one session.
5. Play one full round, match or session. Confirm both see the other's actions, then leave cleanly.
6. Collect both mod logs, both runtime logs, the server log and one screenshot per instance into `scratch/dev/run-<date>/`.

## Stop and verify

    tools/dev/stack.ps1 -Stop          # kills the PIDs it started
    Get-Process server, beholder, <runtime exe> -ErrorAction SilentlyContinue   # must be empty

Close both game windows yourself, by PID. Never stop processes you didn't start.

## When it doesn't connect

Read `pitfalls.md`. Then, in order: the mod's verbose log (which call failed?), the server log (did the seat and the
lobby see the player?), and the trace of overridden system-library calls (which question did the game ask that
nothing answered?).
