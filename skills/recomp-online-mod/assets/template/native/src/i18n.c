// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod's catalogs: native/package/i18n/<lang>.json, shipped as mods/__MOD_ID__/i18n/<lang>.json.
// For now every key answers its English text. Load the player's language at start (the runtime gives it)
// and merge npln/mod-core/i18n/<lang>.json under "npln.".
#include "mod.h"

const char *mod_tr(const char *key, const char *en) {
    (void)key;
    return en;
}
