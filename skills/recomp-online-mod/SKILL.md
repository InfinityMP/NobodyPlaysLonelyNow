---
name: recomp-online-mod
description: Build an online-multiplayer mod for a static recompilation ("recomp") of a game, end to end, on NobodyPlaysLonelyNow (its server and mod core for the NPLN protocol) and Beholder. Covers surveying the recomp, forking it to load native mods when it can't, writing the C mod on the NPLN mod core, writing the Rust server on the NPLN server crates, registering the game with an Identity Provider and Beholder, proving it with two game instances on one PC against a local stack, and shipping the repo with tag-triggered CI releases. Use this whenever someone wants to add online play, netplay, multiplayer, lobbies, friends or matchmaking to a recomp or port, to add a game to NPLN and Beholder, start a new "GameMP" repo, fork a recomp for mods or plugins, or run NPLN plus Beholder locally for a game, even if they don't say "skill" or name every step.
---

# Recomp online mod

This skill takes one recomp and finishes with:

1. The recomp loading native mods, through its own mod API or a fork that adds one.
2. A new public repo `<Name>MP` holding the C mod (Windows `.dll` and Linux `.so`) and its Rust server.
3. The game registered as an app on the network it is played on, which is how its Identity Provider and its Beholder know it.
4. Two instances of the recomp on one PC, playing together online through the game's own menus, against a local Identity Provider, Beholder and game server.
5. A tag-triggered GitHub Actions workflow that builds both platforms and drafts a release.

The names used throughout are NPLN's own placeholders: `ExampleMP` (product), `examplemp` (mod and game id), `EXMP` / `EXAMPLEMP` (env prefixes), `exmp1` (ticket prefix), `example.net` (domains), and `ExampleRecomp` for the recomp.

## Ground rules

These hold in every phase, because breaking one makes the work unpublishable or unsafe:

- **Languages are fixed.** The mod is C11, built with `zig cc` so one machine builds Windows and Linux. The server is Rust, on the `npln` crates. Use no C++ in the mod unless the runtime's own UI forces it.
- **Nothing of the game goes in any repo:** no game data, no tool output from the game's binaries, no symbol dumps, no commented address maps, no notes on how the game works. Addresses may appear in code as bare constants guarded by a check word. Notes, plans, traces and handoffs stay in a gitignored folder (`research/`, `scratch/`). The mod repo is public.
- **Nothing contacts a platform's or studio's official servers.** The mod points the game's online client at servers the player chose. It never relays to or impersonates an official service.
- **The recomp's own rules win inside the recomp.** Read its `AGENTS.md`, `CONTRIBUTING.md` or equivalent before touching it, and obey them: line endings, commit trailers, test rules, review owners. Expect "no online services in the runtime": the runtime stays service-agnostic, and going online is the mod's job.
- **Outward actions need the user's yes:** creating GitHub repos, forking, pushing, opening PRs, pushing tags, publishing a draft release, and editing the hosts file. Prepare everything, then ask once with the exact list.
- **Stop what you start.** Every server, fake and game window started for a test is stopped by PID at the end of the test, and you check that none are left.

## Inputs to settle first

Ask only for what you can't find. Propose defaults from the recomp's name:

| Input | Example | Rule |
| --- | --- | --- |
| Recomp repo (path or URL) | `someone/ExampleRecomp` | |
| Product name | `ExampleMP` | `<Game or recomp>MP`, the repo name |
| Mod id | `examplemp` | `[a-z0-9]`, 1-24 characters: file names, data folder, settings |
| Game id | `examplemp` | `[a-z0-9]`, 1-24 characters, **no hyphen** (Beholder refuses one). Used at Beholder and the Identity Provider. Usually equals the mod id |
| Mod env prefix | `EXMP` | short, for dev options (`EXMP_DIRECTORY`) |
| Server env prefix | `EXAMPLEMP` | `Product.env_prefix` |
| Ticket prefix | `exmp1` | `Product.ticket_prefix` |
| GitHub org | `InfinityMP` | where the mod repo lives |
| Game builds supported | `1.0.0` | the builds the mod's address tables cover |

## The phases

Track these as a task list. Each phase ends with a check you can show the user. Don't move on while a check fails. A later phase built on a broken earlier one wastes hours.

### Phase 1: Survey the recomp and choose a strategy

Read `references/survey.md` and follow it. It answers three questions, and each answer picks a branch:

1. **Can the runtime load a native mod?** (a) A plugin API with symbol and address overrides: use it. (b) Its own native mod SDK: use it, and add only generic, upstreamable entries it lacks. (c) Nothing: fork and add a plugin API (Phase 2).
2. **What online machinery does the game itself have?** (a) An online client whose lobby protocol the NPLN lobby serves: **redirect it.** This gives in-game menus, matchmaking and friends for free. (b) Local or LAN sessions only: carry them over a server. (c) Nothing: custom netcode. That is a much bigger project, so say so and get agreement first.
3. **Can two instances run on one PC?** Look for separate save, config and profile directories and an instance flag. A missing one is a small generic runtime change in Phase 2.

**Check:** write the survey to `scratch/PLAN.md` in the future mod repo (gitignored), with file paths for every claim, and present the chosen strategy and the inputs table to the user. **Wait for the user's agreement here.** The strategy decides weeks of work.

### Phase 2: Make the recomp load the mod (only if needed)

Read `references/recomp-plugin-api.md`. It has the recipe for adding a plugin API to a recomp, the minimum API table, how build-time hooks work in a static recomp, and the instance-isolation flag.

- Fork under the user's or org's account and work on a branch named for the change (`plugin-abi`).
- Keep every change generic: no service names, no product names, nothing that only this mod could use. The goal is that upstream could merge it.
- Ship a probe plugin that calls every API entry, and a `--probe-plugin`-style self-test or equivalent. This is the check.

**Check:** the probe plugin loads in the real game, logs every entry working, and the game plays normally with it.

### Phase 3: Scaffold the mod repo

Run the scaffold script. It copies `assets/template/` with your names filled in:

    python skills/recomp-online-mod/scripts/scaffold.py --out ../ExampleMP \
        --name ExampleMP --mod-id examplemp --game-id examplemp --runtime ExampleRecomp \
        --repo InfinityMP/ExampleMP --env EXMP --server-env EXAMPLEMP --ticket exmp1

Then `git init`, `git submodule add https://github.com/InfinityMP/NobodyPlaysLonelyNow.git npln`, and commit. `references/mod.md` and `references/server.md` explain every file.

**Check:** `cargo build --manifest-path rust/Cargo.toml` succeeds, and `python native/build_plugin.py --target all` builds both a `.dll` and a `.so`. They do nothing yet.

### Phase 4: Write the mod

Read `references/mod.md`. In order:

1. The plugin entry point against the runtime's API, with a version and game-build check that declines cleanly.
2. The mod-core glue: `npln_tr`, an `OnlineHost`, the providers list (Beholder URL), the `InfUi` builder over the runtime's UI, `online_core_start` then `servers_follow()`.
3. The redirect: answer the game's account, network-availability, name-resolution, socket and TLS-trust questions so that its online client reaches the chosen server's lobby. Keep it dormant until the player picks online play.
4. Game hooks by address, one table per supported build, each guarded by a check word.
5. Tests against a fake runtime and the mod core's fakes, and translation catalogs checked at build time.

**Check:** `python native/build_plugin.py --test` passes, and one instance reaches the game's online menu and signs in to a local server (Phase 7's stack, one game).

### Phase 5: Write the server

Read `references/server.md`. The server is `npln_server::run(PRODUCT, rules)`. All the game-specific work is a `lobby::GameRules` implementation: tenant, user-id length, capacity, modes and queues, teams, and documents. Start from `NoRules` behaviour and add only what the game's flow proves it needs, each with a `lobby::testkit` test.

**Check:** `cargo test --manifest-path rust/Cargo.toml` passes, and `server host --public-ip 127.0.0.1 --init-only` writes a config.

### Phase 6: Put the game on the network

Read `references/network.md`. No game is in the Identity Provider's or Beholder's code: it is an app that its developer registers and the network's operators approve. For the local test it is one line in the Identity Provider's settings and one entry in a games file, which the stack script writes.

**Check:** a local Beholder answers `GET /v2/<game id>/listings`. The app's text for the site is ready for the user to send.

### Phase 7: Two instances, one PC, local stack

Read `references/local-test.md`, and use the template's `tools/dev/stack.ps1` (or write the bash twin). The stack is:

- Identity Provider on `:7999`.
- Beholder on `:7100`, with a games file of this game.
- The game server on `:7000` (seat) and `:8905` (lobby), announcing to that Beholder and trusting that IdP.
- A hosts entry `127.0.0.1 infinity.test`, because Beholder lists only DNS names or public IPs. The mod core treats `*.test` as local, so plain `http://` is accepted.
- Two game instances, each with its own save, settings and account store, and each with a different gamertag.

**Check:** both instances list the local server in the game's own server browser, sign in as two gamertags, become friends or find each other through matchmaking, and play one full match or session together. Capture both logs and a screenshot per instance. Then stop everything and confirm nothing is left running.

### Phase 8: CI and releases

Read `references/release.md`. The template ships `.github/workflows/release.yml`. It works like this:

- A `v<VERSION>` or `alpha-v<X.Y.Z-rc.N>` tag triggers it. A `VERSION` file and a `CHANGELOG.md` `## <version>` entry must agree with the tag.
- It uses pinned Zig.
- It runs the mod's tests and `npln/mod-core` tests.
- It builds the zip and `SHA256SUMS`, with the CHANGELOG section as the notes.
- It creates a **draft** release. Publishing stays a person's click.

Running it by hand builds artifacts only. `ci.yml` builds and tests on push and PR.

**Check:** a `workflow_dispatch` run on the pushed repo goes green and its artifact unzips into a working `mods/` folder.

### Phase 9: Publish

Prepare these, then ask the user to approve them all at once:

1. Create `<org>/<Name>MP` (public) and push `main`.
2. Push the recomp fork branch, and open the upstream PR if the user wants it.
3. Register the app on the network's site, and wait for its operators' approval. The user does this: it is their account.
4. Push the first tag, and tell the user the draft release is waiting for them.

Write a README for players (install, play online, host a server) and keep `NOTICE.md` accurate. A commit subject states what is now true ("Online play reaches the lobby through the game's own menu"), with an optional `scope:` prefix and a plain prose body.

## Reading map

| When | Read |
| --- | --- |
| Phase 1 | `references/survey.md` |
| Phase 2 | `references/recomp-plugin-api.md` |
| Phases 3-4 | `references/mod.md` |
| Phase 5 | `references/server.md` |
| Phase 6 | `references/network.md` |
| Phase 7 | `references/local-test.md` |
| Phase 8 | `references/release.md` |
| Something breaks | `references/pitfalls.md` |
