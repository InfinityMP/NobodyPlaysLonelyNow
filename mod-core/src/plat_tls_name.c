// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The certificate name match of the Schannel client (plat_tls_win.c).
#include <ctype.h>
#include <string.h>

int plat_tls_name_match(const char *pattern, const char *host);

static int same_text(const char *a, size_t an, const char *b, size_t bn) {
    if (an != bn) return 0;
    for (size_t i = 0; i < an; i++)
        if (tolower((unsigned char)a[i]) != tolower((unsigned char)b[i])) return 0;
    return 1;
}

// 1 when a certificate's DNS name covers host. Case does not matter, nor a trailing dot. "*" only as the whole
// left-most label, for exactly one label, and only in a pattern of three labels or more.
int plat_tls_name_match(const char *pattern, const char *host) {
    if (!pattern || !host || !*pattern || !*host) return 0;
    size_t pn = strlen(pattern), hn = strlen(host);
    if (host[hn - 1] == '.') hn--;
    if (pattern[pn - 1] == '.') pn--;
    if (!pn || !hn) return 0;
    if (!memchr(pattern, '*', pn)) return same_text(pattern, pn, host, hn);
    if (pn < 3 || pattern[0] != '*' || pattern[1] != '.' || memchr(pattern + 1, '*', pn - 1)) return 0;
    const char *rest = pattern + 2;
    size_t rn = pn - 2;
    if (!memchr(rest, '.', rn)) return 0;
    const char *dot = memchr(host, '.', hn);
    if (!dot || dot == host) return 0;
    return same_text(rest, rn, dot + 1, hn - (size_t)(dot + 1 - host));
}
