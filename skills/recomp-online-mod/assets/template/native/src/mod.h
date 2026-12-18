// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// __NAME__: what the mod's files share.
#ifndef __ENV___MOD_H
#define __ENV___MOD_H

#include <stddef.h>

// The text of key in the mod's catalogs for the player's language, else en (i18n.c).
const char *mod_tr(const char *key, const char *en);

// One line into __MOD_ID__.log and the runtime's log.
void mod_log(const char *fmt, ...) __attribute__((format(printf, 1, 2)));

// 1 when text asks printf for what en asks: the same conversions, in the same order (core_host.c).
int mod_same_conversions(const char *text, const char *en);

#endif
