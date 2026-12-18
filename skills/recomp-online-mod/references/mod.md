# Phases 3-4: the mod

## Repo layout (the template's)

| Path | What | Tracked |
| --- | --- | --- |
| `native/src/` | the mod, C11 | yes |
| `native/tests/` | tests against a fake runtime table | yes |
| `native/hooks.txt` | build-time hook sites, if the runtime uses them | yes |
| `native/package/i18n/<lang>.json` | the mod's catalogs, one per runtime menu language | yes |
| `native/package/assets/` | pictures the UI shows | yes |
| `native/build_plugin.py` | the build: both targets, tests, package, install | yes |
| `rust/` | the server workspace: `rules/` and `server/` (`server.md`) | yes |
| `npln/` | submodule `InfinityMP/NobodyPlaysLonelyNow` | yes |
| `config/` | example `server.toml` | yes |
| `deploy/docker/`, `compose.yaml`, `.env.example` | self-hosting | yes |
| `tools/dev/` | the local stack and two-instance scripts (`local-test.md`) | yes |
| `tools/release/release.py` | zip and SHA256SUMS for CI | yes |
| `.github/workflows/` | `release.yml`, `ci.yml` | yes |
| `VERSION`, `CHANGELOG.md`, `README.md`, `NOTICE.md`, `LICENSE` (AGPL-3.0-or-later) | | yes |
| `research/`, `scratch/` | notes, plans, keys, logs, traces | **no** (gitignored) |

## The build (`native/build_plugin.py`)

This is Python driving `zig cc` 0.15.x. It imports `npln/mod-core/modcore.py` and compiles the mod core's sources
into the same library. The mod core is never a separate library.

- Windows: `-target x86_64-windows-gnu` gives `<id>.dll`. The mod core's Windows layer links WinHTTP, Schannel,
  Crypt32 and DPAPI (`modcore.PLAT["windows"]`).
- Linux: `-target x86_64-linux-gnu.2.31` gives `lib<id>.so`, which loads on older distributions and container
  runtimes too. Add `-fPIC -D_GNU_SOURCE= -Wl,--no-undefined`. libcurl and OpenSSL load at run time.
- Both: `-shared -fvisibility=hidden -O2 -s -Wall -Wextra -Werror -std=c11`, plus the product defines:

      PRODUCT = modcore.product_defines(id=MOD_ID, name=MOD_NAME, repo=MOD_REPO, env=ENV,
                                        runtime=RUNTIME_NAME, game=GAME_ID)

  `npln/mod-core/src/product.h` documents every name.
- `--package` stages `native/build/mods/<id>/` (manifest, plugin, hooks, i18n, assets, `<id>-updater[.exe|.sh]`
  from `modcore.updater_command`) and zips it as `<id>-mod-<VERSION>.zip`. That zip extracts into the runtime's
  `mods/` folder and is the asset the updater downloads.
- `--install <game dir>` copies the staged folder into `<game dir>/mods/`.
- `--test` builds the tests for the host and runs them against a fake runtime and the mod core's fakes
  (`npln/mod-core/tests/fake_*.py`).
- The build fails when a catalog key is missing or a translated text's printf conversions differ from the English
  text's (`check_catalogs`, `modcore.check_catalog`).

The template's `build_plugin.py` has all of this, with the manifest writer marked `RUNTIME:` for you to fit to the
runtime's manifest format.

## What the mod provides to the mod core

The mod core does accounts, the Account page and wizard, the server list, friends, updates and bug reports. It needs
these from the mod:

1. **`npln_tr(key, en)`**: the text of `npln.<key>` in the mod's catalogs, falling back to `en` when the
   conversions differ (template `core_host.c`). Merge `npln/mod-core/i18n/<lang>.json` into the mod's catalogs at
   build time.
2. **An `OnlineHost`** (`online/core.h`): `ctx`, `where` (`ONLINE_HOST_GAME` or `ONLINE_HOST_START_SCREEN`), `log`,
   `setting_get`/`setting_set` (the runtime's per-player mod settings), and `invalidate` (rebuild the shown page).
3. **Providers** (`online/providers.h`): `{id, name, about, directory}`, where `directory` is a Beholder URL. Let
   `<ENV>_DIRECTORY` replace the directory for development. The local test needs it.
4. **An `InfUi`** (`infinity/inf_ui.h`): the builder vtable over the runtime's UI. Required: `heading section text busy
   spacer disabled card field button row ask list_*`. The rest are optional. Then `inf_page(&ui)` draws the Account
   page.
5. **Start order:** `providers_set`, then `online_core_start(&host)`, then `servers_follow()` once (follow the chosen
   server's Identity Provider), then `inf_start()` and `inf_set_links(...)`.
6. **Trust the lobby's certificate.** A server's lobby has a self-signed certificate, and `/seat/v1/status` carries
   it (`lobbyCa`, `seatapi_status` gives `lobby_ca`). Add it to what the game trusts before the game connects. Test
   on a fresh install: a certificate copied by a dev script hides a missing step.

## The redirect (strategy "redirect the game's client")

The game's own online client does the talking. The mod makes its environment say "online, signed in, and the server
is the one the player chose":

| Game asks | Mod answers |
| --- | --- |
| account: user, nickname, "is an online account available", sign-in token | the gamertag, and the **seat ticket** as the token |
| network availability: internet up, request accepted | yes, once the player chose online play |
| name resolution: the lobby's host names | the chosen server's lobby address; refuse every other name |
| sockets | real host sockets (the runtime has none) |
| TLS: trusted CAs | the lobby's certificate only |
| system-library crypto the recompiler can't translate (special CPU instructions) | C replacements |
| fiber-to-thread conversion | the runtime's `fiber_to_thread` |
| a game config value that enables the online flow | on |

Keep every override dormant until the player picks online play in the game's menu. Offline play must behave exactly
as without the mod.

Ports the game reaches: lobby gRPC/TLS 8905, documents 8906, TURN UDP 3478, NAT probe UDP 10025, and the seat API
over HTTP 7000. Game-to-game traffic is the game's own P2P, with the lobby handing out its TURN relay.

## Game hooks by address

- `gameaddrs.c`: one row per supported build, with each address paired with a check word read from guest memory. A
  failed check skips that hook and logs it. It never crashes.
- Choose the row from the runtime's `game_id` or `game_version`. Decline at init on an unknown build, with a message
  the player can read.
- Bare constants only. The why goes in `research/` (gitignored).

## Logs, options and tests

- Log to `<mod dir>/<id>.log` and the runtime's log. Have a `<ENV>_VERBOSE=1` option, and a call tracer for the
  system-library names you override. The first online bring-up is mostly reading traces.
- Dev options read from the environment: `<ENV>_DIRECTORY`, `<ENV>_SEAT`, `<ENV>_IDENTITY`, `<ENV>_PIN_NAME`,
  `<ENV>_AUTOPILOT` (scripted button presses for unattended tests).
- `native/tests/test_plugin.c`: a fake API table that records overrides, plus fake servers on 127.0.0.1. Test the
  redirect's answers, the address-table selection and the declines.

## The player's way in

The player goes online from the game's own online menu. Account setup (gamertag and PIN, or an external sign-in the
Identity Provider offers), the server list and friends live in the runtime's mod menu, through the `ui` extension,
built from the mod core's Account page. If the game has an invite or friends entry, route it to the mod's friends
picker rather than adding a new menu.
