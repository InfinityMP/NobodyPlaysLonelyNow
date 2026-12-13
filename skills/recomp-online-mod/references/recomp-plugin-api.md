# Phase 2: make the recomp load native mods

Do this phase only when the survey found no usable native mod API. The recipe below gives a small, append-only
plugin table that any recomp can carry and that a mod can be ported between with little change.

## Recipe, in commit order

1. **Design commit: header plus doc, no loader.** `runtime/plugin/<prefix>_plugin.h` and `docs/PLUGIN-ABI.md`.
   Name it for the port, not for any service or product. Getting the table right first is cheaper than reshaping it
   after a mod uses it.
2. **Loader and API table.** `plugin.c`/`plugin.cpp`:
   - Discovery: for each enabled mod (`mods =` in the ini, `--mod NAME`, `<PREFIX>_MODS` env, additive), open every
     `<game>/mods/<mod>/plugin/*.dll` (Windows) or `*.so` (Linux). Use `LoadLibraryExA` or
     `dlopen(RTLD_NOW|RTLD_LOCAL)`.
   - Load point: after the system-service layer is initialized and **before guest code is bound or dispatch is
     finalized**, so that symbol overrides take effect.
   - Entry: one export, `int <prefix>_plugin_init(const <Prefix>PluginApi *api, uint32_t api_version, const char **message)`.
     Non-zero declines: unload it and show `message`.
   - Limits: a fixed number of libraries, and a mod listed twice loads once. Log one summary line, counting declined
     plugins separately.
3. **Probe plugin and self-test.** `tools/plugin/probe_plugin.c` calls every entry. A `--probe-plugin` flag or a
   test loads it. Add an `example_plugin.c` for mod authors.
4. **Later additions append to the table.** Never reorder or remove entries. Bump the version for a released change.
   Put UI and other large surfaces behind `extension(name, version)` so they never bump the core number.

## The minimum table

Every table starts with `uint32_t size; uint32_t version;`. A mod checks `api->size` before it uses a later field
(`HAS(f)`), which lets an old runtime and a new mod coexist.

| Group | Entries | Why an online mod needs it |
| --- | --- | --- |
| Identity | `port_version`, `game_version`, `game_id` (build id or hash of the main executable), `mod_dir`, `mod_name` | choose the address table, decline on an unknown build |
| Hooks | `override_symbol(name, fn)`, `override_address(addr, fn)`, `stock(name)`, `call_original(cpu)`, `call(cpu, fn, n, ...)`, `on_game_loaded(cb)`, `guest_symbol`, `module_base` | answer the system library's account, network, socket, TLS and name-resolution calls by name; game hooks by address. Allow overrides only in init or `on_game_loaded` |
| CPU | `current_cpu`; a `Cpu` struct (general registers, stack pointer, program counter) that is a `static_assert`ed prefix of the runtime's; `vreg_get/set` when the struct lacks vector registers | read and write arguments and results |
| Memory | `guest_ptr` (1:1 mapping), or `mem_read/mem_write`; `guest_alloc/guest_free` (a pool the guest can address) | buffers the game reads |
| Threads | `core_away/core_back` (or documented no-ops when guest threads are host threads); `fiber_to_thread` if the game uses fibers; `on_guest_frame` to run plugin-thread work on a game thread | a blocking socket wait must not stall the scheduler; plugin threads never call guest code |
| Input | `input_filter(pad)`, `session_lock` (fixed-step pacing for lockstep) | menus, autopilot for tests |
| UI | `notice`, `setting_get/set` (`<player folder>/mod-settings/<mod>.ini`), `extension("ui", 1)` with pages, toasts, `ask` and an on-screen keyboard | the Account page and wizard, server list, friends |
| Life cycle | `on_exit`, `quit`, `game_clock`, `log`, `cfg_get` | |

**No networking in the runtime.** Don't add host sockets to the runtime. The runtime stays offline, and the mod
answers the game's socket API on host sockets through the generic override entries. Most recomps' maintainers
require this, and it keeps the runtime free of any service.

## Build-time hooks

In a static recomp, a direct call compiles to a direct C call, so an address override sees only indirect, import or
dispatch-table calls. To catch direct calls, the target must be built as a hook site. Common shapes:

- **A hook file per mod** (`hooks.txt`: `main 0x...`, `lib <symbol>`). The build merges every enabled mod's file
  with the runtime's own, rebuilds only what changed, and records which sites were built. Enabling or disabling a
  mod then never needs a rebuild.
- **Named hook points** in the mod's manifest, resolved per game build from a mappings file. The launcher makes a
  hook plan, rebuilds the affected units, and the runtime reads which points were built. A point that isn't built
  turns the mod off.
- **Bind-time only:** overrides by symbol when guest code is bound, and address overrides that empty a dispatch
  slot. Indirect calls only.

A new hook site costs players a partial rebuild. Keep the list short and say so in the CHANGELOG.

## Two instances (if the survey found it missing)

Add one generic flag, `--instance N` (also `<PREFIX>_INSTANCE`). For N > 1 it suffixes the save directory, ini,
log and caches, and skips single-instance locks. Keep it separate from the plugin commits. It's useful to anyone and
easy to upstream.

## Ship it

- Add a tag-triggered release workflow to the fork, if it has none (Windows build, Linux AppImage or archive,
  SHA256SUMS, draft release).
- Version the fork as `v<upstream>-<mod id>` until upstream merges the API.
- In the mod, set `<ENV>_RECOMP_MIN` to the first runtime with the API, and check capabilities by table size, not by
  version string.
