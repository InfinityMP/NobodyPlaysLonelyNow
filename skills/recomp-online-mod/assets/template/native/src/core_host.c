// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// __NAME__'s side of the NPLN mod core (npln/mod-core): the symbols it leaves to the mod.
//   - npln_tr(key, English): the text of "npln." + key in the mod's catalogs. The mod core fills these texts with
//     printf, so a catalog's text is used only when its conversions are the English text's, in the same order.
//   - mod_log: one line into the mod's log (also the OnlineHost.log the mod gives online_core_start).
#include "mod.h"

#include <stdarg.h>
#include <stdio.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));

static const char *conversion(const char *s, size_t *len) {
    while ((s = strchr(s, '%')) != NULL) {
        if (s[1] == '%') {
            s += 2;
            continue;
        }
        size_t n = 1 + strspn(s + 1, "-+ #0123456789.hlzjt");
        *len = s[n] ? n + 1 : n;
        return s;
    }
    return NULL;
}

int mod_same_conversions(const char *text, const char *en) {
    for (;;) {
        size_t a = 0, b = 0;
        text = conversion(text, &a), en = conversion(en, &b);
        if (!text || !en) return !text && !en;
        if (a != b || strncmp(text, en, a)) return 0;
        text += a, en += b;
    }
}

const char *npln_tr(const char *key, const char *en) {
    char full[64];
    if (!key || (size_t)snprintf(full, sizeof full, "npln.%s", key) >= sizeof full) return en;
    const char *text = mod_tr(full, en);
    return text && (text == en || mod_same_conversions(text, en)) ? text : en;
}

// RUNTIME: also hand each line to the runtime's log entry once plugin.c has the API table.
void mod_log(const char *fmt, ...) {
    char line[1024];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    fprintf(stderr, "[__MOD_ID__] %s\n", line);
}
