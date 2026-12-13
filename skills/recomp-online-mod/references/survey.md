# Phase 1: survey the recomp

The survey takes about an hour of reading and saves days. Write every finding with a file path, in `scratch/PLAN.md`
(gitignored). Spawning parallel read-only agents works well here, one per question below. Give each the question,
the paths, and "read only, start nothing".

## 0. The project's rules and shape

- Read `README`, `AGENTS.md`, `CONTRIBUTING.md`, `.claude/`, `.github/CODEOWNERS` and the PR template. Note every
  rule that constrains a contributor: line endings, commit trailer, how changes must be tested, files that need the
  owner's permission, where game-specific code lives, and whether AI agents may push.
- Remotes and fork chain (`git remote -v`, `gh repo view --json parent`), commits ahead of upstream, and the release
  tag format.
- Build system per platform, and how a player gets a runnable game (prebuilt runtime plus a player-side build? a
  launcher?). The answer decides how a mod's hooks get built (see `recomp-plugin-api.md`, "Build-time hooks").
- Game builds supported, and how the runtime tells them apart (build id, hash of the main executable, a version
  string).

## 1. Can the runtime load a native mod?

Search for: `plugin`, `mod_init`, `mods/`, `dlopen`, `LoadLibrary`, `hooks`, `override`, `call_original`,
`extension(`.

| Finding | Branch |
| --- | --- |
| A plugin table (size-prefixed, `override_symbol`, `override_address`, `stock`, `call_original`) | **Use it.** Vendor the header into the mod with a provenance line |
| Another native SDK (an init entry point, a mod manifest, named hook points) | **Use it.** List what the mod needs that it lacks (raw sockets? hooks on system-library internals? a blocking-wait seam? richer UI?) and add those as generic entries, upstream first. Don't add a second plugin system next to it: maintainers rarely accept duplicate mechanisms |
| Script or data mods only, or nothing | **Fork and add a plugin API** (Phase 2) |

For the chosen API, also record:

- Where plugins are discovered (`<game>/mods/<mod>/plugin/*.dll|so`?) and how one is enabled (ini key, `--mod`,
  launcher prompt).
- Whether hooks catch **direct** calls. In a static recomp a direct call is a plain C call. An address override only
  sees indirect calls unless the target was built as a hook site.
- How the hook list gets into the build (a hook file merged by the build, a launcher-made hook plan with a partial
  rebuild).
- UI surfaces: a settings tab, pages, an overlay, toasts, an on-screen keyboard.
- Threading: whether guest threads are host threads (overrides may block), and whether fibers are used.
- Memory: a 1:1 guest mapping (raw pointers fine), or a base that differs per target (use `mem_read`/`mem_write`).

## 2. What online machinery does the game have?

Search the runtime's system-service layer and the game's strings and imports for: `socket`, `ssl`, `tls`, `grpc`,
`account`, `friends`, `matchmaking`, `session`, `lobby`, `dns`, `resolve`. Also find what the runtime does with them
now: offline stubs? A redirect to a community server? Its own relay or co-op?

| The game has | Strategy |
| --- | --- |
| An online client whose lobby protocol the NPLN lobby serves (sign-in, matchmaking, game sessions, shared documents) | **Redirect.** The mod answers the account, sign-in token (the seat ticket), network-availability, name-resolution, socket and TLS-trust calls so the game's own client reaches the chosen server's lobby. Game-to-game traffic stays the game's own P2P, with the lobby's TURN as relay. The server is `npln_server` plus `GameRules` |
| Local or LAN sessions only | Carry those sessions over a server (a `room` or `server` Beholder game). Look for an existing session-backend seam in the runtime first |
| Nothing | Custom netcode (state sync, lockstep or rollback), usually a `room` Beholder game. A separate, larger plan: agree it with the user before anything else |

If the runtime already ships its own online path for the game (relays, co-op, a cloud redirect), write down what
NPLN and Beholder would add on top: one account and friends across every game on the network, a public server
directory, and private lobbies. Give that list to the user with the strategy. Don't build a rival to a working
feature without their decision.

## 3. Can two instances run on one PC?

The final test needs two instances that share nothing writable:

- Save directory and per-player settings (look for a save-dir or profile-dir variable).
- Config or ini file, and log file.
- The mod's own data. The mod core keeps accounts under `%APPDATA%` (Windows) or `$XDG_CONFIG_HOME` (Linux), one
  store per OS user, so separate them with `APPDATA` / `XDG_CONFIG_HOME` per instance or the mod's data-dir override.
- Single-instance locks, named mutexes, fixed listening ports, and shader or pipeline cache write locks.
- Window and input focus: both windows must take input. Controller-only games may need the second on keyboard.

A missing flag is a small generic runtime change (`--instance N` that suffixes the save, config and log paths).
Add it in Phase 2.

## What PLAN.md ends with

1. The inputs table (names and ids).
2. The branch for each of the three questions, with evidence.
3. The recomp changes needed, each marked as generic or upstreamable.
4. The mod's first milestone: which in-game menu the player uses to go online, and what the first redirected call is.
5. Open questions for the user.
