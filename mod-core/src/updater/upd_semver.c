// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_semver.c).
// See upd_semver.h.
#include "upd_semver.h"

#include <stdio.h>
#include <string.h>

static int digit(char c) { return c >= '0' && c <= '9'; }
static int ident_char(char c) { return digit(c) || (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || c == '-'; }
static int all_digits(const char *p, size_t n) {
    for (size_t i = 0; i < n; i++)
        if (!digit(p[i])) return 0;
    return n > 0;
}

// Dot-separated identifiers, none empty; numeric_strict: a numeric one has no leading zero.
static int identifiers_ok(const char *p, size_t n, int numeric_strict) {
    size_t start = 0;
    for (size_t i = 0; i <= n; i++) {
        if (i < n && p[i] != '.') {
            if (!ident_char(p[i])) return 0;
            continue;
        }
        size_t len = i - start;
        if (len == 0) return 0;
        if (numeric_strict && len > 1 && p[start] == '0' && all_digits(p + start, len)) return 0;
        start = i + 1;
    }
    return 1;
}

static int number(const char *p, size_t n, uint32_t *out) {
    if (n == 0 || n > 9 || !all_digits(p, n) || (n > 1 && p[0] == '0')) return 0;
    uint32_t v = 0;
    for (size_t i = 0; i < n; i++) v = v * 10 + (uint32_t)(p[i] - '0');
    *out = v;
    return 1;
}

int upd_semver_parse(const char *text, UpdSemVer *out) {
    UpdSemVer v = {0};
    if (!text || !text[0] || strlen(text) >= UPD_SEMVER_TEXT) return 0;
    size_t n = strlen(text);
    const char *plus = memchr(text, '+', n);
    if (plus) {
        if (!identifiers_ok(plus + 1, n - (size_t)(plus + 1 - text), 0)) return 0;
        n = (size_t)(plus - text);
    }
    const char *dash = memchr(text, '-', n);
    size_t core = n;
    if (dash) {
        size_t pre_n = n - (size_t)(dash + 1 - text);
        if (!identifiers_ok(dash + 1, pre_n, 1)) return 0;
        memcpy(v.pre, dash + 1, pre_n);
        v.pre[pre_n] = 0;
        core = (size_t)(dash - text);
    }
    const char *d1 = memchr(text, '.', core);
    const char *d2 = d1 ? memchr(d1 + 1, '.', core - (size_t)(d1 + 1 - text)) : NULL;
    if (!d2 || memchr(d2 + 1, '.', core - (size_t)(d2 + 1 - text))) return 0;
    if (!number(text, (size_t)(d1 - text), &v.major) || !number(d1 + 1, (size_t)(d2 - d1 - 1), &v.minor) ||
        !number(d2 + 1, core - (size_t)(d2 + 1 - text), &v.patch))
        return 0;
    if (out) *out = v;
    return 1;
}

static int cmp_u(uint32_t a, uint32_t b) { return a < b ? -1 : a > b; }

int upd_semver_cmp(const UpdSemVer *a, const UpdSemVer *b) {
    int c = cmp_u(a->major, b->major);
    if (!c) c = cmp_u(a->minor, b->minor);
    if (!c) c = cmp_u(a->patch, b->patch);
    if (c) return c;
    if (!a->pre[0] || !b->pre[0]) return a->pre[0] ? -1 : b->pre[0] ? 1 : 0;
    const char *p = a->pre, *q = b->pre;
    for (;;) {
        size_t pn = strcspn(p, "."), qn = strcspn(q, ".");
        int pd = all_digits(p, pn), qd = all_digits(q, qn);
        if (pd && qd) {   // no leading zeros: the longer number is the larger
            c = pn != qn ? (pn < qn ? -1 : 1) : memcmp(p, q, pn);
        } else if (pd != qd) {
            c = pd ? -1 : 1;
        } else {
            c = memcmp(p, q, pn < qn ? pn : qn);
            if (!c) c = pn < qn ? -1 : pn > qn;
        }
        if (c) return c < 0 ? -1 : 1;
        p += pn, q += qn;
        if (!*p || !*q) return *p ? 1 : *q ? -1 : 0;   // the one with more identifiers is the newer
        p++, q++;
    }
}

int upd_semver_is_rc(const UpdSemVer *v) {
    return !strncmp(v->pre, "rc.", 3) && all_digits(v->pre + 3, strlen(v->pre + 3));
}

int upd_semver_older(const char *a, const char *b) {
    UpdSemVer x, y;
    return upd_semver_parse(a, &x) && upd_semver_parse(b, &y) && upd_semver_cmp(&x, &y) < 0;
}

int upd_tag_version(const char *tag, UpdSemVer *out, char text[UPD_SEMVER_TEXT]) {
    UpdSemVer v;
    const char *version;
    if (!tag) return 0;
    if (!strncmp(tag, "alpha-v", 7)) {
        version = tag + 7;
        if (!upd_semver_parse(version, &v) || !upd_semver_is_rc(&v)) return 0;
    } else if (tag[0] == 'v') {
        version = tag + 1;
        if (!upd_semver_parse(version, &v)) return 0;
    } else {
        return 0;
    }
    if (out) *out = v;
    if (text) snprintf(text, UPD_SEMVER_TEXT, "%s", version);
    return 1;
}
