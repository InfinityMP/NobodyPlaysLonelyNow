// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// __NAME__: the entry point __RUNTIME__ calls, and the wiring of everything else.
//
// RUNTIME: replace the stand-in below with __RUNTIME__'s real entry point and API table:
//   - a plugin API like the one references/recomp-plugin-api.md describes: int <prefix>_plugin_init(
//     const <Prefix>PluginApi *api, uint32_t version, const char **message);
//   - or the runtime's own native mod SDK entry point.
//   Vendor the runtime's header into native/src with a provenance line.
// Then, in order (references/mod.md, "What the mod provides to the mod core"):
//   1. check the API's size and the game's build, and decline with a message the player can read when unknown;
//   2. providers_set (the official Beholder, or <ENV>_DIRECTORY when set), online_core_start(&host), servers_follow();
//   3. register the redirect's overrides, dormant until the player chooses online play;
//   4. the game's hooks by address, one table per build, each guarded by a check word.
#include "mod.h"

#include <stdint.h>

#if defined(_WIN32)
#define MOD_EXPORT __declspec(dllexport)
#else
#define MOD_EXPORT __attribute__((visibility("default")))
#endif

MOD_EXPORT int __MOD_ID___plugin_init(const void *api, uint32_t api_version, const char **message) {
    (void)api;
    (void)api_version;
    mod_log("__NAME__ %s: loaded (no runtime API wired yet)", __ENV___VERSION);
    if (message) *message = "__NAME__ is not wired to this runtime yet";
    return 1;   // declines until the real entry point is written
}
