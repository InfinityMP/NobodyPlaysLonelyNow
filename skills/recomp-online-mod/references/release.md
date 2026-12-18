# Phase 8: CI and releases

## Versions and tags

- `VERSION` holds `X.Y.Z` (or `X.Y.Z-rc.N` for a test build) and equals `rust/Cargo.toml`'s workspace version.
- `CHANGELOG.md` has a `## X.Y.Z` section for every release, newest first. It ships inside the mod for the What's New
  page and becomes the release notes.
- Stable releases are tagged `vX.Y.Z` and marked Latest. Test builds `X.Y.Z-rc.N` are tagged `alpha-vX.Y.Z-rc.N` as
  prereleases. The mod core's updater offers Stable and Alpha channels from these. A version is never reused.

## `release.yml` (template)

Triggers on `push: tags: ["v*", "alpha-v*"]` and `workflow_dispatch`.

**Job `build`** (`windows-latest`; it builds both targets, since Zig cross-compiles):

1. Checkout with `submodules: true`.
2. The tag matches `VERSION` (`v$v`, or `alpha-v$v` for `-rc.`).
3. Python 3.13, and Zig pinned by URL and SHA-256 (cached, checked every run).
4. `native/build_plugin.py --test`, then `npln/mod-core/modcore.py --test`.
5. `tools/release/release.py --skip-tests`: `<id>-mod-<v>.zip` and `SHA256SUMS` (first line `# <id> <v>`).
6. Upload artifact `<id>-mod`.

**Job `release`** (tags only, `contents: write`):

1. Download, then check `SHA256SUMS` against the files and the version.
2. Notes: `awk -v v="$v" '$1 == "##" { f = ($2 == v); next } f' CHANGELOG.md`. It fails when the entry is missing.
3. `gh release create "$TAG" --draft --verify-tag [--prerelease] --title "<Name> $v" --notes-file notes.md dist/*`,
   or `gh release upload --clobber` when the release exists.

The draft is deliberate. The updater never sees a draft, and publishing is a person's click (or
`gh release edit <tag> --draft=false` when the user says so). Don't publish it yourself without that instruction.

A manual run builds artifacts without touching releases. Use it to test packaging changes.

## `ci.yml` (template)

Push and pull request: build both targets, run the mod tests and `cargo test` for the server, with the same pinned
Zig. Add a Linux job if the tests need the `.so` loaded on Linux.

## Server binaries (optional, later)

A mod can also ship `<id>-server-<v>.zip`, built with `cargo zigbuild` for `x86_64-unknown-linux-musl` and
`x86_64-pc-windows-gnu`, and sign `SHA256SUMS` with an Ed25519 release key (`SHA256SUMS.sig`). The mod core's
updater verifies signatures when a mod is built with `release_key`. Starting unsigned is fine. Adding a key later
means every older mod keeps asking for none, so decide before 1.0.

## The first release checklist

- README for players: what it is, install (zip into the runtime's `mods/`), going online, hosting a server (Docker
  and native), and the non-affiliation statement.
- `NOTICE.md`: where the code comes from, and the NPLN submodule.
- `LICENSE`: AGPL-3.0-or-later, the same as NPLN, with its additional terms (`npln/ADDITIONAL-TERMS.md`): the release
  shows the line "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow" on a page the player can reach.
- Push `main`, run `release.yml` by hand, unzip its artifact into a clean runtime and play once. Then tag.
