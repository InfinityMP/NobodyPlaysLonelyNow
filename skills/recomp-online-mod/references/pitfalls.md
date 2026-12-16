# Pitfalls

| Symptom | Cause | Fix |
| --- | --- | --- |
| Override never fires | direct call in recompiled code; address overrides see indirect calls only | add the target to the build-time hook list and rebuild |
| Game crashes or hangs in a crypto routine once online | special CPU instructions the recompiler doesn't translate | replace those system-library crypto functions in C |
| Online flow stops at a fiber-to-thread call | a fiber-to-thread call with no runtime meaning | runtime `fiber_to_thread`, overridden by the mod |
| Server missing from the in-game list, server log fine | Beholder refused the endpoint: loopback or private IP literal | announce a DNS name (`infinity.test` in the hosts file) |
| `server host` exits: "not a public address, and a listed server must be reachable" | `--beholder` with a loopback or LAN `--public-ip` | for local tests use `--init-only`, then `server seat` and `server lobby` with `beholder_url` added (`local-test.md`) |
| Seat log: `identity: .../identity/v1/keys: error sending request` | the IdP's public name doesn't resolve on the server machine | `[identity] internal_url = "http://127.0.0.1:7999"` |
| Mod refuses the directory URL | plain `http://` to a host the mod core doesn't count as local | use `127.0.0.1`, `localhost` or `*.test` for development; HTTPS otherwise |
| Seat refused: wrong audience | the IdP token is bound to `[announce] endpoint`, and the player added the server by another URL | add the server by exactly the endpoint; for a server that moved, its old address in `[identity] also_accept` |
| TLS handshake to the lobby fails | the lobby's self-signed certificate isn't trusted yet | read `lobbyCa` from `/seat/v1/status` and add it to the game's trusted CAs before connecting; test on a fresh install |
| Second instance overwrites the first's account or save | shared account store under `%APPDATA%` or a shared save dir | separate `APPDATA`/`XDG_CONFIG_HOME` and the save dir per instance |
| `cargo build` fails after bumping `npln` | NPLN changed a struct (example: `Product.game` was added) | read NPLN's log since the old pin and apply each breaking change |
| CI fails on "tag but VERSION is" | tag and `VERSION` disagree | bump `VERSION`, commit, retag; never move a published tag |
| The release job can't find notes | no `## <version>` in `CHANGELOG.md` | add the section |
| Linux `.so` fails to load on an older distribution | linked against a newer glibc | target `x86_64-linux-gnu.2.31` |
| `-std=c11` hides `clock_gettime` or pthread rwlocks on Linux | strict C11 | `-D_GNU_SOURCE=` |
| A `server host` change to `server.toml` disappears | `host` rewrites it every start | use flags, the environment, or `server.local.toml` |
| Offline play changed after installing the mod | overrides active before the player chose online | gate every override behind the online choice |
| Hook lands on the wrong function after a game update | the address table belongs to another build | check words per address; choose the table by build id; decline unknown builds |
