// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/servers.c).
// The server list: see servers.h. Part 1 is pure (addresses, a small JSON reader, parsing, ranking); part 2 the state
// behind one lock and the jobs on the online core's worker. The lock is held for copies only: never over a request, a
// file, a setting or a call into the host.
#include "../product.h"
#include "servers.h"

#include "../plat.h"
#include "../plat_http.h"
#include "../seatapi.h"
#include "core.h"

#include <ctype.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <wchar.h>
#else
#include <sys/stat.h>
#endif

// ================================================================ part 1: pure

// ---- addresses
static int is_space(int c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; }

// Trims into out. 0 when it does not fit.
static int trimmed(const char *s, char *out, size_t cap) {
    if (!s) s = "";
    while (is_space((unsigned char)*s)) s++;
    size_t n = strlen(s);
    while (n && is_space((unsigned char)s[n - 1])) n--;
    if (n >= cap) return 0;
    memcpy(out, s, n);
    out[n] = 0;
    return 1;
}

int servers_base(const char *address, char *out, size_t cap) {
    char tmp[600];
    if (cap) out[0] = 0;
    if (!cap || !trimmed(address, tmp, sizeof tmp)) return 0;
    if (!tmp[0]) return 1;
    int scheme = strstr(tmp, "://") != NULL;
    size_t n = strlen(tmp);
    while (n && tmp[n - 1] == '/') tmp[--n] = 0;
    int w = snprintf(out, cap, "%s%s", scheme ? "" : "http://", tmp);
    // an old address of the official server is the official server (seatapi.h): a listing that still announces one is
    // the server in use, and choosing it keeps the address now
    if (w > 0 && (size_t)w < cap && seatapi_retired(out)) w = snprintf(out, cap, "%s", SEATAPI_DEFAULT_SERVER);
    if (w < 0 || (size_t)w >= cap) {
        out[0] = 0;
        return 0;
    }
    return 1;
}

static int ieq(const char *a, const char *b) {
    for (; *a && *b; a++, b++)
        if (tolower((unsigned char)*a) != tolower((unsigned char)*b)) return 0;
    return *a == *b;
}

int servers_same(const char *a, const char *b) {
    char x[600], y[600];
    return servers_base(a, x, sizeof x) && servers_base(b, y, sizeof y) && ieq(x, y);
}

typedef struct {
    char scheme[8];
    char authority[300];
    char host[260];
    const char *rest;   // after the authority: "", "/..." or "?..." / "#..."
    int userinfo;
} Url;

// scheme://authority rest. 0 when it is not an http(s) URL with a host.
static int url_split(const char *s, Url *u) {
    memset(u, 0, sizeof *u);
    const char *c = strstr(s, "://");
    if (!c || c - s <= 0 || c - s >= (int)sizeof u->scheme) return 0;
    for (int i = 0; i < c - s; i++) u->scheme[i] = (char)tolower((unsigned char)s[i]);
    if (strcmp(u->scheme, "http") && strcmp(u->scheme, "https")) return 0;
    const char *a = c + 3, *e = a;
    while (*e && *e != '/' && *e != '?' && *e != '#') e++;
    size_t n = (size_t)(e - a);
    if (!n || n >= sizeof u->authority) return 0;
    memcpy(u->authority, a, n);
    u->rest = e;
    const char *host = u->authority;
    if (strchr(u->authority, '@')) {
        u->userinfo = 1;
        host = strchr(u->authority, '@') + 1;
    }
    size_t hn;
    if (*host == '[') {
        const char *close = strchr(host, ']');
        if (!close) return 0;
        hn = (size_t)(close - host - 1);
        host++;
    } else {
        const char *colon = strchr(host, ':');
        hn = colon ? (size_t)(colon - host) : strlen(host);
    }
    if (!hn || hn >= sizeof u->host) return 0;
    memcpy(u->host, host, hn);
    return 1;
}

static int has_suffix(const char *s, const char *suffix) {
    size_t n = strlen(s), m = strlen(suffix);
    return n >= m && ieq(s + n - m, suffix);
}

int servers_is_local(const char *host) {
    if (!host || !*host) return 0;
    if (ieq(host, "localhost") || has_suffix(host, ".local") || has_suffix(host, ".lan") || has_suffix(host, ".test"))
        return 1;
    if (!strcmp(host, "::1")) return 1;
    int a, b, c, d;
    char tail;
    if (sscanf(host, "%d.%d.%d.%d%c", &a, &b, &c, &d, &tail) != 4) return 0;
    if ((unsigned)a > 255 || (unsigned)b > 255 || (unsigned)c > 255 || (unsigned)d > 255) return 0;
    return a == 127 || a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168) || (a == 169 && b == 254);
}

int servers_beholder_base(const char *url, char *out, size_t cap) {
    char t[600];
    Url u;
    if (cap) out[0] = 0;
    if (!cap || !trimmed(url, t, sizeof t) || !url_split(t, &u)) return 0;
    if (!strcmp(u.scheme, "http") && !servers_is_local(u.host)) return 0;
    int w = snprintf(out, cap, "%s://%s", u.scheme, u.authority);
    if (w < 0 || (size_t)w >= cap) {
        out[0] = 0;
        return 0;
    }
    return 1;
}

int servers_endpoint(const char *endpoint, char *out, size_t cap) {
    Url u;
    if (cap) out[0] = 0;
    if (!endpoint || !cap) return 0;
    size_t n = strlen(endpoint);
    if (!n || n > 255) return 0;
    for (size_t i = 0; i < n; i++)
        if ((unsigned char)endpoint[i] <= 0x20 || (unsigned char)endpoint[i] >= 0x7f) return 0;
    if (!url_split(endpoint, &u) || u.userinfo) return 0;
    if (u.rest[0] && strcmp(u.rest, "/")) return 0;
    int w = snprintf(out, cap, "%s://%s", u.scheme, u.authority);
    if (w < 0 || (size_t)w >= cap) {
        out[0] = 0;
        return 0;
    }
    return 1;
}

// ---- a small JSON reader: values are spans [begin, end). Tolerant of nothing it does not need.
static const char *js_ws(const char *p, const char *end) {
    while (p < end && is_space((unsigned char)*p)) p++;
    return p;
}

static const char *js_skip(const char *p, const char *end, int depth) {
    p = js_ws(p, end);
    if (p >= end) return NULL;
    if (*p == '"') {
        for (p++; p < end; p++) {
            if (*p == '\\') p++;
            else if (*p == '"') return p + 1;
        }
        return NULL;
    }
    if (*p == '{' || *p == '[') {
        char close = *p == '{' ? '}' : ']';
        int object = *p == '{';
        if (depth >= 24) return NULL;
        p = js_ws(p + 1, end);
        if (p < end && *p == close) return p + 1;
        for (;;) {
            if (object) {
                p = js_ws(p, end);
                if (p >= end || *p != '"') return NULL;
                p = js_skip(p, end, depth + 1);
                if (!p) return NULL;
                p = js_ws(p, end);
                if (p >= end || *p != ':') return NULL;
                p++;
            }
            p = js_skip(p, end, depth + 1);
            if (!p) return NULL;
            p = js_ws(p, end);
            if (p >= end) return NULL;
            if (*p == ',') {
                p++;
                continue;
            }
            return *p == close ? p + 1 : NULL;
        }
    }
    const char *q = p;
    while (q < end && !strchr(",]} \t\r\n", *q)) q++;
    return q > p ? q : NULL;
}

// The value of key in the object at obj (its '{'). 1 found. A malformed rest of the object is not looked at.
static int js_member(const char *obj, const char *end, const char *key, const char **vb, const char **ve) {
    size_t klen = strlen(key);
    const char *p = js_ws(obj, end);
    if (p >= end || *p != '{') return 0;
    p = js_ws(p + 1, end);
    while (p < end && *p == '"') {
        const char *kb = p + 1, *ke = js_skip(p, end, 1);
        if (!ke) return 0;
        p = js_ws(ke, end);
        if (p >= end || *p != ':') return 0;
        const char *v = js_ws(p + 1, end), *e = js_skip(v, end, 1);
        if (!e) return 0;
        if ((size_t)(ke - 1 - kb) == klen && !memcmp(kb, key, klen)) {
            *vb = v, *ve = e;
            return 1;
        }
        p = js_ws(e, end);
        if (p < end && *p == ',') p = js_ws(p + 1, end);
        else break;
    }
    return 0;
}

// Elements of the array at *pp (after its '[' or the previous element). 1 an element, 0 the end, -1 malformed.
static int js_next(const char **pp, const char *end, const char **vb, const char **ve) {
    const char *p = js_ws(*pp, end);
    if (p < end && *p == ',') p = js_ws(p + 1, end);
    if (p >= end) return -1;
    if (*p == ']') {
        *pp = p + 1;
        return 0;
    }
    const char *e = js_skip(p, end, 1);
    if (!e) return -1;
    *vb = p, *ve = e, *pp = e;
    return 1;
}

static int js_hex4(const char *p, const char *end, unsigned *out) {
    if (end - p < 4) return 0;
    unsigned v = 0;
    for (int i = 0; i < 4; i++) {
        int c = (unsigned char)p[i];
        v <<= 4;
        if (c >= '0' && c <= '9') v |= (unsigned)(c - '0');
        else if (c >= 'a' && c <= 'f') v |= (unsigned)(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') v |= (unsigned)(c - 'A' + 10);
        else return 0;
    }
    *out = v;
    return 1;
}

static int utf8_put(char *out, unsigned cp) {
    if (cp < 0x80) return out[0] = (char)cp, 1;
    if (cp < 0x800) return out[0] = (char)(0xC0 | cp >> 6), out[1] = (char)(0x80 | (cp & 0x3F)), 2;
    if (cp < 0x10000)
        return out[0] = (char)(0xE0 | cp >> 12), out[1] = (char)(0x80 | ((cp >> 6) & 0x3F)),
               out[2] = (char)(0x80 | (cp & 0x3F)), 3;
    out[0] = (char)(0xF0 | cp >> 18), out[1] = (char)(0x80 | ((cp >> 12) & 0x3F)), out[2] = (char)(0x80 | ((cp >> 6) & 0x3F)),
    out[3] = (char)(0x80 | (cp & 0x3F));
    return 4;
}

static int printable_cp(unsigned cp) {
    if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) return 0;
    if (cp >= 0xD800 && cp <= 0xDFFF) return 0;
    if (cp == 0x200E || cp == 0x200F || (cp >= 0x202A && cp <= 0x202E) || (cp >= 0x2066 && cp <= 0x2069)) return 0;
    return cp <= 0x10FFFF;
}

// The string value [vb, ve) decoded into out (UTF-8, NUL). printable: control characters, bidirectional marks and
// lone surrogates left out, ends trimmed, at most max_cp code points. Returns the length, -1 when it is not a string.
static int js_str(const char *vb, const char *ve, char *out, size_t cap, int printable, int max_cp) {
    char tmp[1200];
    size_t n = 0;
    if (cap) out[0] = 0;
    if (!cap || ve - vb < 2 || *vb != '"' || ve[-1] != '"') return -1;
    const char *p = vb + 1, *e = ve - 1;
    while (p < e) {
        unsigned cp;
        unsigned char c = (unsigned char)*p++;
        if (c == '\\') {
            if (p >= e) break;
            char x = *p++;
            switch (x) {
            case 'n': cp = '\n'; break;
            case 't': cp = '\t'; break;
            case 'r': cp = '\r'; break;
            case 'b': cp = '\b'; break;
            case 'f': cp = '\f'; break;
            case 'u':
                if (!js_hex4(p, e, &cp)) return -1;
                p += 4;
                if (cp >= 0xD800 && cp < 0xDC00 && e - p >= 6 && p[0] == '\\' && p[1] == 'u') {
                    unsigned lo;
                    if (js_hex4(p + 2, e, &lo) && lo >= 0xDC00 && lo <= 0xDFFF) {
                        cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                        p += 6;
                    }
                }
                break;
            default: cp = (unsigned char)x; break;   // \" \\ \/
            }
        } else if (c < 0x80) {
            cp = c;
        } else {   // UTF-8 in the source: decode it so the filter sees the code point
            int len = c >= 0xF0 ? 3 : c >= 0xE0 ? 2 : c >= 0xC0 ? 1 : 0;
            if (!len || e - p < len) continue;   // a stray byte: left out
            cp = c & (0x3Fu >> len);
            int ok = 1;
            for (int i = 0; i < len; i++) {
                unsigned char t = (unsigned char)p[i];
                if ((t & 0xC0) != 0x80) ok = 0;
                cp = cp << 6 | (t & 0x3F);
            }
            if (!ok) continue;
            p += len;
        }
        if (printable ? !printable_cp(cp) : cp == 0) continue;
        if (printable && cp == ' ' && n == 0) continue;   // trimmed at the start
        if (n + 4 >= sizeof tmp) break;
        n += (size_t)utf8_put(tmp + n, cp);
    }
    if (printable)
        while (n && tmp[n - 1] == ' ') n--;
    tmp[n] = 0;
    // at most max_cp code points, and what fits in out
    size_t w = 0;
    int cps = 0;
    for (size_t i = 0; i < n;) {
        size_t len = 1;
        unsigned char c = (unsigned char)tmp[i];
        if (c >= 0xF0) len = 4;
        else if (c >= 0xE0) len = 3;
        else if (c >= 0xC0) len = 2;
        if (i + len > n || (max_cp > 0 && cps >= max_cp) || w + len >= cap) break;
        memcpy(out + w, tmp + i, len);
        w += len, i += len, cps++;
    }
    out[w] = 0;
    return (int)w;
}

// An integer value (no fraction, no exponent). 1 when it is one.
static int js_int(const char *vb, const char *ve, long long *out) {
    const char *p = vb;
    int neg = 0;
    if (p < ve && *p == '-') neg = 1, p++;
    if (p >= ve) return 0;
    long long v = 0;
    for (; p < ve; p++) {
        if (*p < '0' || *p > '9') return 0;
        if (v < (long long)1e15) v = v * 10 + (*p - '0');
    }
    *out = neg ? -v : v;
    return 1;
}

static int clamp100k(long long v) { return v < 0 ? 0 : v > 100000 ? 100000 : (int)v; }

// ---- the listing
int servers_parse(const char *json, size_t len, ServerEntry *out, int max) {
    const char *end = json + len, *vb, *ve;
    if (!json || !js_member(json, end, "items", &vb, &ve) || *vb != '[') return -1;
    const char *p = vb + 1;
    int n = 0;
    for (;;) {
        const char *eb, *ee;
        int r = js_next(&p, ve, &eb, &ee);
        if (r < 0) return -1;
        if (!r) break;
        if (n >= max) continue;   // read on: a malformed rest still makes the whole answer malformed
        ServerEntry e;
        memset(&e, 0, sizeof e);
        e.latency_ms = -1, e.online = -1;
        const char *fb, *fe;
        char raw[300], key[160];
        if (*eb != '{' || !js_member(eb, ee, "endpoint", &fb, &fe) || js_str(fb, fe, raw, sizeof raw, 0, 0) < 0 ||
            !servers_endpoint(raw, e.address, sizeof e.address))
            continue;
        if (!js_member(eb, ee, "publicKey", &fb, &fe) || js_str(fb, fe, key, sizeof key, 0, 0) < 1 || strlen(key) > 128)
            continue;
        int bad = 0;
        for (const char *k = key; *k; k++) bad |= (unsigned char)*k < 0x20;
        if (bad) continue;
        int dup = 0;
        for (int i = 0; i < n; i++) dup |= servers_same(out[i].address, e.address);
        if (dup) continue;
        memcpy(e.key, key, strlen(key) + 1);
        if (js_member(eb, ee, "name", &fb, &fe)) js_str(fb, fe, e.name, sizeof e.name, 1, 64);
        if (!e.name[0]) snprintf(e.name, sizeof e.name, "%s", e.address);
        if (js_member(eb, ee, "region", &fb, &fe)) js_str(fb, fe, e.region, sizeof e.region, 1, 32);
        if (js_member(eb, ee, "version", &fb, &fe)) js_str(fb, fe, e.version, sizeof e.version, 1, 32);
        // (the Beholder says it, from the key the server announces with; nothing else makes a server official)
        e.official = js_member(eb, ee, "official", &fb, &fe) && fe - fb == 4 && !memcmp(fb, "true", 4);
        // an address by the same rules as the endpoint's, or none (a malformed one is no reason to drop the row)
        if (!js_member(eb, ee, "identity", &fb, &fe) || *fb != '"' || js_str(fb, fe, raw, sizeof raw, 0, 0) < 1 ||
            !servers_endpoint(raw, e.identity, sizeof e.identity) || servers_same(e.identity, e.address))
            e.identity[0] = 0;
        long long v;
        if (js_member(eb, ee, "capacity", &fb, &fe) && js_int(fb, fe, &v)) e.capacity = clamp100k(v);
        // v1 (and the cache file): seated, queued; v2 (/v2/<id>/listings): players, meta.queued
        if ((js_member(eb, ee, "seated", &fb, &fe) || js_member(eb, ee, "players", &fb, &fe)) && js_int(fb, fe, &v))
            e.seated = clamp100k(v);
        const char *mb, *me;
        if (js_member(eb, ee, "queued", &fb, &fe) && js_int(fb, fe, &v)) e.queued = clamp100k(v);
        else if (js_member(eb, ee, "meta", &mb, &me) && *mb == '{' && js_member(mb, me, "queued", &fb, &fe) && js_int(fb, fe, &v))
            e.queued = clamp100k(v);
        out[n++] = e;
    }
    return n;
}

// ---- writing JSON
typedef struct {
    char *p;
    size_t cap, n;
    int over;
} Out;

static void out_raw(Out *o, const char *s) {
    size_t n = strlen(s);
    if (o->n + n >= o->cap) o->over = 1;
    else memcpy(o->p + o->n, s, n + 1), o->n += n;
}

static void out_str(Out *o, const char *s) {
    out_raw(o, "\"");
    for (; *s; s++) {
        char one[8] = {0};
        if (*s == '"' || *s == '\\') one[0] = '\\', one[1] = *s;
        else if ((unsigned char)*s < 0x20) snprintf(one, sizeof one, "\\u%04x", (unsigned char)*s);
        else one[0] = *s;
        out_raw(o, one);
    }
    out_raw(o, "\"");
}

static void out_num(Out *o, int v) {
    char b[16];
    snprintf(b, sizeof b, "%d", v);
    out_raw(o, b);
}

size_t servers_serialize(const ServerEntry *list, int n, char *out, size_t cap) {
    Out o = {out, cap, 0, 0};
    if (cap) out[0] = 0;
    out_raw(&o, "{\"items\":[");
    for (int i = 0; i < n; i++) {
        const ServerEntry *e = &list[i];
        if (i) out_raw(&o, ",");
        out_raw(&o, "{\"publicKey\":"), out_str(&o, e->key);
        out_raw(&o, ",\"name\":"), out_str(&o, e->name);
        out_raw(&o, ",\"endpoint\":"), out_str(&o, e->address);
        out_raw(&o, ",\"region\":"), e->region[0] ? out_str(&o, e->region) : out_raw(&o, "null");
        out_raw(&o, ",\"version\":"), e->version[0] ? out_str(&o, e->version) : out_raw(&o, "null");
        out_raw(&o, ",\"capacity\":"), out_num(&o, e->capacity);
        out_raw(&o, ",\"seated\":"), out_num(&o, e->seated);
        out_raw(&o, ",\"queued\":"), out_num(&o, e->queued);
        if (e->identity[0]) out_raw(&o, ",\"identity\":"), out_str(&o, e->identity);
        if (e->official) out_raw(&o, ",\"official\":true");
        out_raw(&o, "}");
    }
    out_raw(&o, "]}\n");
    return o.over ? 0 : o.n;
}

size_t servers_hidden_serialize(const HiddenEntry *h, int n, char *out, size_t cap) {
    Out o = {out, cap, 0, 0};
    if (cap) out[0] = 0;
    out_raw(&o, "{\"hidden\":[");
    for (int i = 0; i < n; i++) {
        if (i) out_raw(&o, ",");
        out_raw(&o, "{\"id\":"), out_str(&o, h[i].id);
        out_raw(&o, ",\"name\":"), out_str(&o, h[i].name);
        out_raw(&o, ",\"address\":"), out_str(&o, h[i].address);
        out_raw(&o, "}");
    }
    out_raw(&o, "]}\n");
    return o.over ? 0 : o.n;
}

int servers_hidden_parse(const char *json, size_t len, HiddenEntry *out, int max) {
    const char *end = json + len, *vb, *ve;
    if (!json || !js_member(json, end, "hidden", &vb, &ve) || *vb != '[') return -1;
    const char *p = vb + 1;
    int n = 0;
    for (;;) {
        const char *eb, *ee, *fb, *fe;
        int r = js_next(&p, ve, &eb, &ee);
        if (r < 0) return -1;
        if (!r) break;
        HiddenEntry h;
        memset(&h, 0, sizeof h);
        if (n >= max || *eb != '{' || !js_member(eb, ee, "id", &fb, &fe) || js_str(fb, fe, h.id, sizeof h.id, 1, 0) < 1) continue;
        if (js_member(eb, ee, "name", &fb, &fe)) js_str(fb, fe, h.name, sizeof h.name, 1, 64);
        if (js_member(eb, ee, "address", &fb, &fe)) js_str(fb, fe, h.address, sizeof h.address, 1, 0);
        int dup = 0;
        for (int i = 0; i < n; i++) dup |= !strcmp(out[i].id, h.id);
        if (!dup) out[n++] = h;
    }
    return n;
}

// ---- ranking
const char *servers_entry_id(const ServerEntry *e) { return e->key[0] ? e->key : e->address; }

int servers_hidden_is(const HiddenEntry *h, const ServerEntry *e) {
    return h && e && (!strcmp(h->id, servers_entry_id(e)) || servers_same(h->id, e->address));
}

static int is_hidden(const ServerEntry *e, const HiddenEntry *hidden, int nhidden) {
    for (int i = 0; i < nhidden; i++)
        if (servers_hidden_is(&hidden[i], e)) return 1;
    return 0;
}

static int rank_class(const ServerEntry *e) { return e->online == 1 ? 0 : e->online == -1 ? 1 : 2; }

static int rank_before(const ServerEntry *a, const ServerEntry *b) {   // a sorts strictly before b
    int ca = rank_class(a), cb = rank_class(b);
    if (ca != cb) return ca < cb;
    int la = a->latency_ms < 0 ? INT_MAX : a->latency_ms, lb = b->latency_ms < 0 ? INT_MAX : b->latency_ms;
    if (la != lb) return la < lb;
    for (const char *x = a->name, *y = b->name;; x++, y++) {
        int cx = toupper((unsigned char)*x), cy = toupper((unsigned char)*y);
        if (cx != cy) return cx < cy;
        if (!*x) return 0;
    }
}

int servers_rank(const ServerEntry *list, int n, const HiddenEntry *hidden, int nhidden, int closest, int *idx) {
    int m = 0;
    for (int i = 0; i < n; i++) {
        if (is_hidden(&list[i], hidden, nhidden)) continue;
        int at = m++;
        if (closest)   // stable insertion: after every one that does not sort after it
            while (at > 0 && rank_before(&list[i], &list[idx[at - 1]])) idx[at] = idx[at - 1], at--;
        idx[at] = i;
    }
    return m;
}

int servers_to_measure(const ServerEntry *list, int n, const HiddenEntry *hidden, int nhidden, const char *const *used,
                       int nused, int at_most, int *idx) {
    int m = 0, shown = 0;
    for (int i = 0; i < n; i++) {
        if (is_hidden(&list[i], hidden, nhidden)) continue;
        if (shown++ < at_most) {
            idx[m++] = i;
            continue;
        }
        for (int u = 0; u < nused; u++)
            if (used[u] && used[u][0] && servers_same(used[u], list[i].address)) {
                idx[m++] = i;
                break;
            }
    }
    return m;
}

double servers_median(double *v, int n) {
    for (int i = 1; i < n; i++)
        for (int j = i; j > 0 && v[j] < v[j - 1]; j--) {
            double t = v[j];
            v[j] = v[j - 1], v[j - 1] = t;
        }
    return n > 0 ? v[n / 2] : 0;
}

void servers_row_id(const char *entry_id, char out[16]) {
    uint32_t h = 2166136261u;
    for (const char *p = entry_id; *p; p++) h = (h ^ (unsigned char)*p) * 16777619u;
    snprintf(out, 16, "s.%08x", (unsigned)h);
}

// ================================================================ part 2: state and work

#define SETTING_SERVER "server"
#define SETTING_BEHOLDER "beholder"
#define SETTING_CLOSEST "closest_servers"
#define CACHE_FILE "beholder-cache.json"
#define HIDDEN_FILE "hidden-servers.json"
#define MAX_USED 16

enum { W_LOAD = 1, W_USE = 2, W_SAVE_HIDDEN = 4, W_SAVE_SETTINGS = 8, W_CHECK = 16, W_REFRESH = 32, W_MEASURE = 64,
       W_MEASURE_NEW = 128, W_PROBE = 256, W_FOLLOW = 512, W_QUICK = W_USE | W_SAVE_HIDDEN | W_SAVE_SETTINGS | W_CHECK | W_LOAD | W_PROBE };

static struct {
    ServerEntry list[SERVERS_MAX_LIST];
    int nlist;
    int order[SERVERS_MAX_LIST], norder;   // the ranking of list, without the hidden ones
    HiddenEntry hidden[SERVERS_MAX_HIDDEN];
    int nhidden;
    int state, busy, closest, loaded;
    int note;
    char note_detail[120];
    char dir[400], dir_loaded[400];
    char beholder[256];           // the setting as typed
    char used[MAX_USED][256];
    int nused;
    int typed_state;
    char typed[256], typed_name[97], want_check[256];
    int typed_seats, typed_seated, typed_queued, typed_latency;
    char typed_version[49], typed_identity[256];
    // the server in use, as the last probe found it: cur is the address it was asked at
    int cur_state, cur_seats, cur_seated, cur_queued, cur_latency;
    char cur[256], cur_name[97], cur_version[49], cur_identity[256];
    char want_server[256], want_identity[256];
    unsigned want;                // W_* asked and not taken yet by job_run
    uint64_t last_measure_ms;
    uint32_t rev;
} S = {.closest = 1, .state = SERVERS_LOADING};
static PlatLock g_lock = PLAT_LOCK_INIT;
void (*servers_on_selected)(const char *base, const char *identity);

static void changed(void) { online_core_edit(NULL, NULL); }

// g_lock held (exclusive).
static void rerank(void) {
    S.norder = servers_rank(S.list, S.nlist, S.hidden, S.nhidden, S.closest, S.order);
    S.rev++;
}

void servers_set_dir(const char *dir) {
    plat_lock(&g_lock);
    snprintf(S.dir, sizeof S.dir, "%s", dir ? dir : "");
    plat_unlock(&g_lock);
}

void servers_reset(void) {
    plat_lock(&g_lock);
    char dir[sizeof S.dir];
    memcpy(dir, S.dir, sizeof dir);
    memset(&S, 0, sizeof S);
    S.closest = 1, S.state = SERVERS_LOADING;
    memcpy(S.dir, dir, sizeof dir);
    plat_unlock(&g_lock);
}

void servers_set_used(const char *const *addresses, int n) {
    plat_lock(&g_lock);
    S.nused = 0;
    for (int i = 0; i < n && S.nused < MAX_USED; i++)
        if (addresses[i] && addresses[i][0]) snprintf(S.used[S.nused++], sizeof S.used[0], "%s", addresses[i]);
    plat_unlock(&g_lock);
}

// ---- files
#ifdef _WIN32
static int wide(const char *s, wchar_t *out, int cap) { return MultiByteToWideChar(CP_UTF8, 0, s, -1, out, cap) > 0; }
#endif

static int path_of(const char *dir, const char *name, char *out, size_t cap) {
    int w = snprintf(out, cap, "%s/%s", dir, name);
    return w > 0 && (size_t)w < cap;
}

// Writes dir/name whole (through name.tmp and a replace). 1 done.
static int file_write(const char *dir, const char *name, const char *data, size_t n) {
    char path[560], tmp[600];
    if (!dir[0] || !path_of(dir, name, path, sizeof path) || snprintf(tmp, sizeof tmp, "%s.tmp", path) >= (int)sizeof tmp)
        return 0;
#ifdef _WIN32
    wchar_t wdir[420], wtmp[620], wpath[580];
    if (!wide(dir, wdir, 420) || !wide(tmp, wtmp, 620) || !wide(path, wpath, 580)) return 0;
    for (wchar_t *c = wdir + 1; *c; c++)   // every missing level, from the top
        if ((*c == L'/' || *c == L'\\') && c[-1] != L':') {
            wchar_t keep = *c;
            *c = 0;
            CreateDirectoryW(wdir, NULL);
            *c = keep;
        }
    CreateDirectoryW(wdir, NULL);
    FILE *f = _wfopen(wtmp, L"wb");
#else
    char made[460];
    snprintf(made, sizeof made, "%s", dir);
    for (char *c = made + 1; *c; c++)
        if (*c == '/') {
            *c = 0;
            mkdir(made, 0755);
            *c = '/';
        }
    mkdir(dir, 0755);
    FILE *f = fopen(tmp, "wb");
#endif
    if (!f) return 0;
    int ok = fwrite(data, 1, n, f) == n;
    ok = fclose(f) == 0 && ok;
#ifdef _WIN32
    ok = ok && MoveFileExW(wtmp, wpath, MOVEFILE_REPLACE_EXISTING);
    if (!ok) DeleteFileW(wtmp);
#else
    ok = ok && rename(tmp, path) == 0;
    if (!ok) remove(tmp);
#endif
    return ok;
}

// The file whole into a malloc'd buffer (NUL after the last byte); NULL when there is none or it is over max bytes.
static char *file_read(const char *dir, const char *name, size_t max, size_t *len) {
    char path[560];
    if (!dir[0] || !path_of(dir, name, path, sizeof path)) return NULL;
    char *buf = malloc(max + 2);
    if (!buf) return NULL;
    long n = plat_read_file(path, buf, max + 1);
    if (n < 0 || (size_t)n > max) {
        free(buf);
        return NULL;
    }
    buf[n] = 0;
    *len = (size_t)n;
    return buf;
}

// ---- the work
static int post_run(void);

// One job_run is posted for each ask (it takes whatever bits are set and returns at once when another took them): a
// job a stop of the core dropped can never leave a flag behind that keeps the next ask from posting.
static int ask(unsigned what) {
    plat_lock(&g_lock);
    S.want |= what;
    if (what & (W_REFRESH | W_MEASURE | W_MEASURE_NEW)) S.busy = 1;
    plat_unlock(&g_lock);
    if (post_run()) return 1;
    plat_lock(&g_lock);
    S.want = 0, S.busy = 0;
    plat_unlock(&g_lock);
    return 0;
}

// A quick action of the player (or a stop) waits: the measure in progress ends early.
static int quick_pending(void) {
    plat_lock_shared(&g_lock);
    int q = (S.want & W_QUICK) != 0;
    plat_unlock_shared(&g_lock);
    return q || !online_core_running();
}

static char g_default_beholder[256];   // servers_set_default_beholder; under g_lock. Not S's: a reset keeps it

void servers_set_default_beholder(const char *address) {
    plat_lock(&g_lock);
    snprintf(g_default_beholder, sizeof g_default_beholder, "%s", address ? address : "");
    plat_unlock(&g_lock);
}

static int beholder_base(char *out, size_t cap) {
    char typed[256];
    plat_lock_shared(&g_lock);
    snprintf(typed, sizeof typed, "%s", S.beholder[0] ? S.beholder : g_default_beholder);
    plat_unlock_shared(&g_lock);
    return servers_beholder_base(typed[0] ? typed : SERVERS_DEFAULT_BEHOLDER, out, cap);
}

static void do_load(void) {
    char dir[400], closest[8] = "", beholder[256] = "";
    plat_lock_shared(&g_lock);
    snprintf(dir, sizeof dir, "%s", S.dir);
    int again = S.loaded && !strcmp(dir, S.dir_loaded);
    plat_unlock_shared(&g_lock);
    if (again) return;
    online_core_setting_get(SETTING_CLOSEST, closest, sizeof closest);
    online_core_setting_get(SETTING_BEHOLDER, beholder, sizeof beholder);
    ServerEntry *cached = NULL;
    HiddenEntry *hidden = NULL;
    int ncached = 0, nhidden = 0;
    size_t len;
    char *text = file_read(dir, CACHE_FILE, 4 * SERVERS_MAX_BYTES, &len);
    if (text) {
        cached = malloc(sizeof *cached * SERVERS_MAX_LIST);
        if (cached && (ncached = servers_parse(text, len, cached, SERVERS_MAX_LIST)) < 0) ncached = 0;
        free(text);
    }
    text = file_read(dir, HIDDEN_FILE, 1 << 20, &len);
    if (text) {
        hidden = malloc(sizeof *hidden * SERVERS_MAX_HIDDEN);
        if (hidden && (nhidden = servers_hidden_parse(text, len, hidden, SERVERS_MAX_HIDDEN)) < 0) nhidden = 0;
        free(text);
    }
    char base[300];
    plat_lock(&g_lock);
    S.closest = strcmp(closest, "0") != 0;
    snprintf(S.beholder, sizeof S.beholder, "%s", beholder);
    if (S.nlist == 0 && ncached > 0) {
        memcpy(S.list, cached, sizeof *cached * (size_t)ncached);
        S.nlist = ncached;
    }
    if (S.nhidden == 0 && nhidden > 0) {
        memcpy(S.hidden, hidden, sizeof *hidden * (size_t)nhidden);
        S.nhidden = nhidden;
    }
    S.loaded = 1;
    snprintf(S.dir_loaded, sizeof S.dir_loaded, "%s", dir);
    plat_unlock(&g_lock);
    free(cached);
    free(hidden);
    int allowed = beholder_base(base, sizeof base);
    plat_lock(&g_lock);
    // (a list the beholder gave this run stays READY: the files read again, for another folder, are only the fallback)
    S.state = !allowed ? SERVERS_OFF : S.state == SERVERS_READY ? SERVERS_READY : S.nlist > 0 ? SERVERS_CACHED : SERVERS_LOADING;
    rerank();
    plat_unlock(&g_lock);
    online_core_log("servers: %d listed (file), %d hidden", ncached, nhidden);
    changed();
}

static void do_save_hidden(void) {
    HiddenEntry *copy = malloc(sizeof *copy * SERVERS_MAX_HIDDEN);
    char dir[400];
    if (!copy) return;
    plat_lock_shared(&g_lock);
    int n = S.nhidden;
    memcpy(copy, S.hidden, sizeof *copy * (size_t)n);
    snprintf(dir, sizeof dir, "%s", S.dir);
    plat_unlock_shared(&g_lock);
    size_t cap = (size_t)n * 1500 + 64;
    char *text = malloc(cap);
    size_t len = text ? servers_hidden_serialize(copy, n, text, cap) : 0;
    int ok = len && file_write(dir, HIDDEN_FILE, text, len);
    free(text);
    free(copy);
    if (!ok && dir[0]) {
        plat_lock(&g_lock);
        S.note = SERVERS_NOTE_SAVE;
        plat_unlock(&g_lock);
        online_core_log("servers: the hidden list could not be saved");
        changed();
    }
}

static void do_save_settings(void) {
    char beholder[256];
    plat_lock_shared(&g_lock);
    int closest = S.closest;
    snprintf(beholder, sizeof beholder, "%s", S.beholder);
    plat_unlock_shared(&g_lock);
    online_core_setting_set(SETTING_CLOSEST, closest ? "1" : "0");
    online_core_setting_set(SETTING_BEHOLDER, beholder);
}

// The server and the Identity Provider it names go into the settings together: the account follows them first.
static void select_now(const char *base, const char *identity) {
    if (servers_on_selected) servers_on_selected(base, identity);
    online_core_setting_set(SETTING_SERVER, base);
    online_core_setting_set(ONLINE_IDENTITY_KEY, identity[0] ? identity : NULL);
    online_core_reload();
}

static void do_use(void) {
    char base[256], identity[256];
    plat_lock_shared(&g_lock);
    snprintf(base, sizeof base, "%s", S.want_server);
    snprintf(identity, sizeof identity, "%s", base[0] ? S.want_identity : "");
    plat_unlock_shared(&g_lock);
    select_now(base, identity);
    online_core_log("servers: %s", base[0] ? "a server was selected" : "disconnected");
    changed();
}

// The server in use names this Identity Provider (its status: always; a listing: only when it names one, as a beholder
// that does not carry the field says nothing). One that differs from the settings' takes their place, with the account
// kept for it: the server itself stays as the settings have it. Not once the game went online with that account (core.h
// online_core_setup_locked): the next start asks again. The worker's.
static void follow_identity(const char *base, const char *identity) {
    char server[256] = "", had[256] = "", was[300] = "";
    if (online_core_setup_locked()) return;
    online_core_setting_get(online_core_server_key(), server, sizeof server);
    online_core_setting_get(ONLINE_IDENTITY_KEY, had, sizeof had);
    if (!server[0] || !servers_same(server, base)) return;
    if (had[0] && !servers_base(had, was, sizeof was)) was[0] = 0;
    if (servers_same(was, identity) || (!was[0] && !identity[0])) return;
    if (servers_on_selected) servers_on_selected(server, identity);
    online_core_setting_set(ONLINE_IDENTITY_KEY, identity[0] ? identity : NULL);
    online_core_reload();
    online_core_log("servers: the server in use names %s for its accounts now", identity[0] ? "an Identity Provider" : "its own");
}

// ---- measuring
static PlatHttpResult get(const char *base, const char *path, char *out, size_t cap, int timeout_ms) {
    char url[600];
    snprintf(url, sizeof url, "%s%s", base, path);
    return plat_http("GET", url, NULL, NULL, out, cap, timeout_ms);
}

static int ok_status(int s) { return s >= 200 && s < 300; }

// A status body as a server of the product's: the answer's own name, seats, and whether it has a lobby.
typedef struct {
    int valid, has_lobby, seats, seated, queued;
    char name[97];
    char version[49];   // "" when the status says none
    char identity[256]; // the Identity Provider it names, as a base URL; "" when its own accounts
} Status;

static Status status_parse(const char *body, size_t len) {
    Status s;
    memset(&s, 0, sizeof s);
    const char *end = body + len, *vb, *ve;
    long long total, seated, queued;
    if (!js_member(body, end, "name", &vb, &ve) || js_str(vb, ve, s.name, sizeof s.name, 1, 64) < 0) return s;
    if (!js_member(body, end, "seatsTotal", &vb, &ve) || !js_int(vb, ve, &total)) return s;
    if (!js_member(body, end, "seated", &vb, &ve) || !js_int(vb, ve, &seated)) return s;
    if (!js_member(body, end, "queued", &vb, &ve) || !js_int(vb, ve, &queued)) return s;
    s.valid = 1, s.seats = clamp100k(total), s.seated = clamp100k(seated), s.queued = clamp100k(queued);
    s.has_lobby = js_member(body, end, "lobbyEndpoint", &vb, &ve) && *vb == '"';
    if (js_member(body, end, "version", &vb, &ve) && *vb == '"' && js_str(vb, ve, s.version, sizeof s.version, 1, 32) < 0) s.version[0] = 0;
    char raw[300];
    if (js_member(body, end, "identity", &vb, &ve) && *vb == '"' && js_str(vb, ve, raw, sizeof raw, 0, 0) > 0 &&
        !servers_endpoint(raw, s.identity, sizeof s.identity))
        s.identity[0] = 0;
    return s;
}

enum { STATUS_OK, STATUS_UNREACHABLE, STATUS_NOT_OURS };

// GET /seat/v1/status. out must hold at least `cap` bytes; the answer's status code is not an error by itself.
static int status_get(const char *base, int timeout_ms, Status *st) {
    enum { CAP = 24 * 1024 };
    char *body = malloc(CAP);
    if (!body) return STATUS_UNREACHABLE;
    PlatHttpResult h = get(base, "/seat/v1/status", body, CAP, timeout_ms);
    int r;
    if (h.status == 0 || h.status >= 500) {
        r = STATUS_UNREACHABLE;
    } else if (!ok_status(h.status)) {
        r = STATUS_NOT_OURS;
    } else {
        *st = status_parse(body, h.length);
        r = st->valid ? STATUS_OK : STATUS_NOT_OURS;
    }
    free(body);
    return r;
}

static double ms_since(const int64_t began[2]) {
    int64_t now[2];
    plat_monotonic(now);
    return (double)(now[0] - began[0]) * 1000.0 + (double)(now[1] - began[1]) / 1e6;
}

// The round trip to a server itself: the median of SERVERS_SAMPLES timed GET /ping (its status for a server that has
// none), after one status request that says who it is. 1 when it answered as a server of the product.
static int ping_one(const char *base, int *latency, Status *st) {
    double times[SERVERS_SAMPLES];
    if (status_get(base, SERVERS_PING_TIMEOUT_MS, st) != STATUS_OK) return 0;
    int ping = 1;
    for (int i = 0; i < SERVERS_SAMPLES; i++) {
        int64_t began[2];
        char tiny[64];
        if (!online_core_running()) return 0;
        plat_monotonic(began);
        if (ping) {
            PlatHttpResult h = get(base, "/ping", tiny, sizeof tiny, SERVERS_PING_TIMEOUT_MS);
            if (h.status == 0) return 0;
            if (h.status != 204) {
                ping = 0;
                plat_monotonic(began);
            }
        }
        if (!ping && status_get(base, SERVERS_PING_TIMEOUT_MS, st) != STATUS_OK) return 0;
        times[i] = ms_since(began);
    }
    double m = servers_median(times, SERVERS_SAMPLES);
    *latency = (int)(m + 0.5);
    return 1;
}

typedef struct {
    char (*address)[256];
    int total;
    int32_t next, done;
} Measure;

static void apply_measure(const char *address, int ok, int latency, const Status *st) {
    plat_lock(&g_lock);
    for (int i = 0; i < S.nlist; i++) {
        if (!servers_same(S.list[i].address, address)) continue;
        ServerEntry *e = &S.list[i];
        if (ok) {
            e->latency_ms = latency, e->online = 1;
            e->capacity = st->seats, e->seated = st->seated, e->queued = st->queued;
        } else {
            e->latency_ms = -1, e->online = 0;
        }
        break;
    }
    rerank();
    plat_unlock(&g_lock);
    changed();
}

static void pinger(void *arg) {
    Measure *m = arg;
    for (;;) {
        int i = (int)plat_add(&m->next, 1) - 1;
        if (i >= m->total || quick_pending()) break;
        int latency = -1;
        Status st;
        memset(&st, 0, sizeof st);
        int ok = ping_one(m->address[i], &latency, &st);
        if (!online_core_running()) break;
        apply_measure(m->address[i], ok, latency, &st);
    }
    plat_add(&m->done, 1);
}

// Times the servers worth a number, six at once; each row is updated as its answer arrives. only_new: the ones never
// measured. A quick action of the player (use, hide, save, check) ends it early: the rest follows from W_MEASURE_NEW.
static void do_measure(int only_new) {
    ServerEntry *snap = malloc(sizeof *snap * SERVERS_MAX_LIST);
    HiddenEntry *hidden = malloc(sizeof *hidden * SERVERS_MAX_HIDDEN);
    int *idx = malloc(sizeof *idx * SERVERS_MAX_LIST);
    if (!snap || !hidden || !idx) {
        free(snap), free(hidden), free(idx);
        return;
    }
    char used_store[MAX_USED + 1][256];
    const char *used[MAX_USED + 1];
    int nused, nlist, nhidden, closest;
    char selected[256];
    OnlineSnapshot core;
    online_core_snapshot(&core);
    snprintf(selected, sizeof selected, "%s", core.server);
    plat_lock(&g_lock);
    closest = S.closest;
    nlist = S.nlist, nhidden = S.nhidden;
    memcpy(snap, S.list, sizeof *snap * (size_t)nlist);
    memcpy(hidden, S.hidden, sizeof *hidden * (size_t)nhidden);
    nused = S.nused;
    for (int i = 0; i < nused; i++) snprintf(used_store[i], sizeof used_store[0], "%s", S.used[i]);
    S.last_measure_ms = plat_ms();
    plat_unlock(&g_lock);
    for (int i = 0; i < nused; i++) used[i] = used_store[i];
    used[nused++] = selected;
    int n = closest ? servers_to_measure(snap, nlist, hidden, nhidden, used, nused, SERVERS_MEASURED_AT_MOST, idx) : 0;
    int todo = 0;
    for (int i = 0; i < n; i++)
        if (!only_new || snap[idx[i]].online == -1) idx[todo++] = idx[i];
    if (todo) {
        Measure m = {.total = todo};
        m.address = malloc(sizeof *m.address * (size_t)todo);
        if (m.address) {
            for (int i = 0; i < todo; i++) snprintf(m.address[i], 256, "%s", snap[idx[i]].address);
            int threads = todo < SERVERS_PARALLEL ? todo : SERVERS_PARALLEL, started = 0;
            for (int t = 0; t < threads; t++) started += plat_thread_start(pinger, &m) ? 1 : 0;
            if (!started) pinger(&m);   // no thread to be had: here, one after the other
            while (plat_load(&m.done) < started) plat_sleep_ms(2);   // the threads use m: wait for every one
            free(m.address);
        }
    }
    free(snap), free(hidden), free(idx);
}

// ---- the beholder's list
static void do_refresh(void) {
    char base[300], dir[400];
    if (!beholder_base(base, sizeof base)) {
        plat_lock(&g_lock);
        S.nlist = 0, S.state = SERVERS_OFF, S.note = SERVERS_NOTE_NONE;
        rerank();
        plat_unlock(&g_lock);
        changed();
        return;
    }
    plat_lock(&g_lock);
    S.note = SERVERS_NOTE_NONE, S.note_detail[0] = 0;
    if (!S.nlist) S.state = SERVERS_LOADING;
    snprintf(dir, sizeof dir, "%s", S.dir);
    S.last_measure_ms = plat_ms();
    S.rev++;
    plat_unlock(&g_lock);
    changed();

    char *body = malloc(SERVERS_MAX_BYTES + 2);
    ServerEntry *fresh = malloc(sizeof *fresh * SERVERS_MAX_LIST);
    int note = SERVERS_NOTE_NONE, n = 0;
    char detail[120] = "";
    if (!body || !fresh) {
        note = SERVERS_NOTE_UNREACHABLE;
    } else {
        // Beholder v2 (one directory for several products); a beholder that only knows v1 (rust/beholder) says 404
        PlatHttpResult h = get(base, "/v2/" NPLN_PRODUCT_GAME "/listings", body, SERVERS_MAX_BYTES + 2, SERVERS_LIST_TIMEOUT_MS);
        if (h.status == 404) h = get(base, "/beholder/v1/servers", body, SERVERS_MAX_BYTES + 2, SERVERS_LIST_TIMEOUT_MS);
        if (h.status == 0) {
            note = SERVERS_NOTE_UNREACHABLE;
            snprintf(detail, sizeof detail, "%s", plat_http_error());
        } else if (h.status != 200) {
            note = SERVERS_NOTE_UNREACHABLE;
            snprintf(detail, sizeof detail, "HTTP %d", h.status);
        } else if (h.length > SERVERS_MAX_BYTES) {
            note = SERVERS_NOTE_TOO_LARGE;
        } else if ((n = servers_parse(body, h.length, fresh, SERVERS_MAX_LIST)) < 0) {
            note = SERVERS_NOTE_BAD_ANSWER;
            n = 0;
        }
    }
    free(body);
    if (note == SERVERS_NOTE_NONE) {
        // what was measured before stays on the rows until the new measure arrives
        plat_lock(&g_lock);
        for (int i = 0; i < n; i++)
            for (int j = 0; j < S.nlist; j++)
                if (servers_same(S.list[j].address, fresh[i].address)) {
                    fresh[i].latency_ms = S.list[j].latency_ms, fresh[i].online = S.list[j].online;
                    break;
                }
        memcpy(S.list, fresh, sizeof *fresh * (size_t)n);
        S.nlist = n;
        S.state = SERVERS_READY;
        rerank();
        plat_unlock(&g_lock);
        for (int i = 0; i < n; i++)   // a listing that names an Identity Provider for the server in use
            if (fresh[i].identity[0]) follow_identity(fresh[i].address, fresh[i].identity);
        size_t cap = (size_t)n * 1700 + 64;
        char *text = malloc(cap);
        size_t len = text ? servers_serialize(fresh, n, text, cap) : 0;
        if (len) file_write(dir, CACHE_FILE, text, len);   // a read-only folder only loses the fallback
        free(text);
        online_core_log("servers: the beholder listed %d", n);
    } else {
        plat_lock(&g_lock);
        S.state = S.nlist > 0 ? SERVERS_CACHED : SERVERS_FAILED;
        S.note = note;
        snprintf(S.note_detail, sizeof S.note_detail, "%s", detail);
        plat_unlock(&g_lock);
        online_core_log("servers: the beholder's list could not be read (%d)", note);
    }
    free(fresh);
    changed();
}

// Who answers at base, for a page that asks about one server: its status (5 s), and for a server of the product the
// round trip as a row's (the timed pings). SERVERS_TYPED_OK, TOO_OLD, NOT_OURS or UNREACHABLE.
static int who_is(const char *base, Status *st, int *latency) {
    *latency = -1;
    switch (status_get(base, 5000, st)) {
    case STATUS_OK: break;
    case STATUS_NOT_OURS: return SERVERS_TYPED_NOT_OURS;
    default: return SERVERS_TYPED_UNREACHABLE;
    }
    if (!st->has_lobby) return SERVERS_TYPED_TOO_OLD;
    Status again;
    memset(&again, 0, sizeof again);
    int ms = -1;
    if (ping_one(base, &ms, &again)) *latency = ms;   // a server that stops answering now keeps what it said
    return SERVERS_TYPED_OK;
}

// ---- a typed address
static void do_check(void) {
    char typed[256], base[256];
    plat_lock_shared(&g_lock);
    snprintf(typed, sizeof typed, "%s", S.want_check);
    plat_unlock_shared(&g_lock);
    Url u;
    int state = SERVERS_TYPED_INVALID, latency = -1;
    Status st;
    memset(&st, 0, sizeof st);
    if (servers_base(typed, base, sizeof base) && base[0] && url_split(base, &u)) state = who_is(base, &st, &latency);
    plat_lock(&g_lock);
    if (!strcmp(S.want_check, typed)) {   // not an older answer to a newer question
        S.typed_state = state;
        snprintf(S.typed_name, sizeof S.typed_name, "%s", st.name);
        snprintf(S.typed_version, sizeof S.typed_version, "%s", st.version);
        snprintf(S.typed_identity, sizeof S.typed_identity, "%s", st.identity);
        S.typed_seats = st.seats, S.typed_seated = st.seated, S.typed_queued = st.queued;
        S.typed_latency = latency;
        S.rev++;
    }
    plat_unlock(&g_lock);
    changed();
}

// ---- the server in use
static void do_probe(void) {
    char base[256];
    plat_lock_shared(&g_lock);
    snprintf(base, sizeof base, "%s", S.cur);
    plat_unlock_shared(&g_lock);
    if (!base[0]) return;
    int latency = -1;
    Status st;
    memset(&st, 0, sizeof st);
    int state = who_is(base, &st, &latency);
    plat_lock(&g_lock);
    if (!strcmp(S.cur, base)) {   // still the one asked about
        S.cur_state = state;
        snprintf(S.cur_name, sizeof S.cur_name, "%s", st.name);
        snprintf(S.cur_version, sizeof S.cur_version, "%s", st.version);
        snprintf(S.cur_identity, sizeof S.cur_identity, "%s", servers_same(st.identity, base) ? "" : st.identity);   // (itself: its own)
        S.cur_seats = st.seats, S.cur_seated = st.seated, S.cur_queued = st.queued;
        S.cur_latency = latency;
        S.rev++;
    }
    plat_unlock(&g_lock);
    if (state == SERVERS_TYPED_OK) follow_identity(base, st.identity);   // its own word, whichever way
    changed();
}

// servers_follow: the server as the settings have it now (the core may not have read them yet), one request, no page.
static void do_follow(void) {
    char server[256] = "", base[256];
    Url u;
    Status st;
    memset(&st, 0, sizeof st);
    if (online_core_setup_locked()) return;
    online_core_setting_get(online_core_server_key(), server, sizeof server);
    if (!servers_base(server, base, sizeof base) || !base[0] || !url_split(base, &u)) return;
    if (status_get(base, SERVERS_PING_TIMEOUT_MS, &st) == STATUS_OK && st.has_lobby) follow_identity(base, st.identity);
}

static void job_run(void *arg) {
    (void)arg;
    for (;;) {
        plat_lock(&g_lock);
        unsigned w = S.want;
        S.want = 0;
        plat_unlock(&g_lock);
        if (!w) return;
        if (w & W_LOAD) do_load();
        if (w & W_USE) do_use();
        if (w & W_SAVE_HIDDEN) do_save_hidden();
        if (w & W_SAVE_SETTINGS) do_save_settings();
        if (w & W_CHECK) do_check();
        if (w & W_FOLLOW) do_follow();
        if (w & W_PROBE) do_probe();
        if (w & W_REFRESH) {
            do_load();
            do_refresh();
            w |= W_MEASURE;
        }
        if (w & (W_MEASURE | W_MEASURE_NEW)) {
            do_measure(!(w & W_MEASURE));
            // a quick action of the player interrupted it: what it did not reach follows after that action
            if (quick_pending() && online_core_running()) {
                plat_lock(&g_lock);
                S.want |= W_MEASURE_NEW;
                plat_unlock(&g_lock);
            }
        }
        plat_lock(&g_lock);
        if (!S.want) S.busy = 0;   // nothing more asked: the list work is over
        S.rev++;
        plat_unlock(&g_lock);
        changed();
        if (!online_core_running()) {
            plat_lock(&g_lock);
            S.want = 0, S.busy = 0;
            plat_unlock(&g_lock);
            return;
        }
    }
}

static int post_run(void) { return online_core_post(job_run, NULL); }

int servers_load(void) { return ask(W_LOAD); }
int servers_refresh(void) { return ask(W_REFRESH); }
int servers_measure(void) { return ask(W_MEASURE); }

void servers_poll(void) {
    plat_lock_shared(&g_lock);
    int due = S.loaded && !S.busy && S.closest && S.nlist > 0 &&
              plat_ms() - S.last_measure_ms >= SERVERS_REMEASURE_MS;
    plat_unlock_shared(&g_lock);
    if (due) servers_measure();
}

// ---- the view
void servers_view(ServersView *out, int limit) {
    OnlineSnapshot core;
    char base[300];
    online_core_snapshot(&core);
    if (limit > SERVERS_MAX_VIEW) limit = SERVERS_MAX_VIEW;
    memset(out, 0, offsetof(ServersView, rows));
    out->beholder_ok = beholder_base(base, sizeof base);
    plat_lock_shared(&g_lock);
    out->state = S.state, out->busy = S.busy, out->closest = S.closest, out->loaded = S.loaded;
    out->total = S.norder, out->nhidden = S.nhidden;
    out->note = S.note;
    snprintf(out->note_detail, sizeof out->note_detail, "%s", S.note_detail);
    snprintf(out->beholder, sizeof out->beholder, "%s", S.beholder);
    snprintf(out->default_beholder, sizeof out->default_beholder, "%s", g_default_beholder[0] ? g_default_beholder : SERVERS_DEFAULT_BEHOLDER);
    snprintf(out->selected, sizeof out->selected, "%s", core.server);
    out->typed_state = S.typed_state;
    snprintf(out->typed, sizeof out->typed, "%s", S.typed);
    snprintf(out->typed_name, sizeof out->typed_name, "%s", S.typed_name);
    out->typed_seats = S.typed_seats, out->typed_seated = S.typed_seated, out->typed_queued = S.typed_queued;
    out->typed_latency_ms = S.typed_state == SERVERS_TYPED_OK ? S.typed_latency : -1;
    snprintf(out->typed_version, sizeof out->typed_version, "%s", S.typed_version);
    snprintf(out->typed_identity, sizeof out->typed_identity, "%s", S.typed_identity);
    out->current_latency_ms = -1;
    if (core.server[0] && S.cur[0] && servers_same(core.server, S.cur)) {
        out->current_state = S.cur_state;
        snprintf(out->current_name, sizeof out->current_name, "%s", S.cur_name);
        snprintf(out->current_version, sizeof out->current_version, "%s", S.cur_version);
        snprintf(out->current_identity, sizeof out->current_identity, "%s", S.cur_identity);
        out->current_seats = S.cur_seats, out->current_seated = S.cur_seated, out->current_queued = S.cur_queued;
        if (S.cur_state == SERVERS_TYPED_OK) out->current_latency_ms = S.cur_latency;
    }
    for (int i = 0; core.server[0] && i < S.nlist; i++) {   // listed: what the listing says where the server said nothing
        const ServerEntry *e = &S.list[i];
        if (!servers_same(core.server, e->address)) continue;
        if (!out->current_name[0]) snprintf(out->current_name, sizeof out->current_name, "%s", e->name);
        if (!out->current_version[0]) snprintf(out->current_version, sizeof out->current_version, "%s", e->version);
        break;
    }
    out->rev = S.rev;
    int n = S.norder < limit ? S.norder : limit;
    for (int i = 0; i < n; i++) {
        const ServerEntry *e = &S.list[S.order[i]];
        ServerRow *r = &out->rows[i];
        memset(r, 0, sizeof *r);
        servers_row_id(servers_entry_id(e), r->id);
        snprintf(r->name, sizeof r->name, "%s", e->name);
        snprintf(r->region, sizeof r->region, "%s", e->region);
        snprintf(r->version, sizeof r->version, "%s", e->version);
        Url u;
        snprintf(r->host, sizeof r->host, "%s", url_split(e->address, &u) ? u.authority : e->address);
        r->capacity = e->capacity, r->seated = e->seated, r->queued = e->queued;
        r->latency_ms = S.closest ? e->latency_ms : -1;   // a measure taken while it was on is not shown
        r->online = S.closest ? e->online : -1;
        r->in_use = core.server[0] && servers_same(core.server, e->address);
        r->official = e->official;
        if (e->identity[0])
            snprintf(r->identity_host, sizeof r->identity_host, "%s", url_split(e->identity, &u) ? u.authority : e->identity);
        char accounts[300];
        r->same_accounts = core.has_pin && core.accounts[0] && seatapi_accounts_base(e->address, e->identity, accounts, sizeof accounts) &&
                           !strcmp(accounts, core.accounts);
    }
    out->nrows = n;
    plat_unlock_shared(&g_lock);
}

int servers_hidden_list(HiddenEntry *out, int max) {
    plat_lock_shared(&g_lock);
    int n = S.nhidden < max ? S.nhidden : max;
    memcpy(out, S.hidden, sizeof *out * (size_t)n);
    plat_unlock_shared(&g_lock);
    return n;
}

// ---- what the player does
// The server is fixed once the game went online with it (core.h online_core_setup_locked); before that the game's
// process may choose one too.
static int in_game(void) { return online_core_setup_locked(); }

static int select_base(const char *base, const char *identity) {
    if (in_game()) return SERVERS_LOCKED;
    plat_lock(&g_lock);
    snprintf(S.want_server, sizeof S.want_server, "%s", base);
    snprintf(S.want_identity, sizeof S.want_identity, "%s", identity);
    plat_unlock(&g_lock);
    return ask(W_USE) ? SERVERS_OK : SERVERS_LOCKED;
}

// g_lock held: the entry of a row id, or -1.
static int entry_of_row(const char *row_id) {
    char id[16];
    for (int i = 0; i < S.nlist; i++) {
        servers_row_id(servers_entry_id(&S.list[i]), id);
        if (!strcmp(id, row_id) && S.norder > 0) {
            for (int k = 0; k < S.norder; k++)
                if (S.order[k] == i) return i;
        }
    }
    return -1;
}

int servers_use(const char *row_id) {
    char base[256], identity[256];
    plat_lock_shared(&g_lock);
    int at = row_id ? entry_of_row(row_id) : -1;
    if (at >= 0) {
        // an official server listed at an old address is chosen at its new one (seatapi.h)
        snprintf(base, sizeof base, "%s", seatapi_retired(S.list[at].address) ? SEATAPI_DEFAULT_SERVER : S.list[at].address);
        snprintf(identity, sizeof identity, "%s", S.list[at].identity);
    }
    plat_unlock_shared(&g_lock);
    return at < 0 ? SERVERS_NO_SUCH : select_base(base, identity);
}

int servers_auto(char out[16]) {
    int at = -1;
    plat_lock_shared(&g_lock);
    for (int k = 0; k < S.norder && at < 0; k++)   // (the order: the best first; the hidden ones left out)
        if (S.list[S.order[k]].official && S.list[S.order[k]].online != 0) at = S.order[k];
    for (int k = 0; k < S.norder && at < 0; k++)
        if (S.list[S.order[k]].online != 0) at = S.order[k];
    if (at >= 0) servers_row_id(servers_entry_id(&S.list[at]), out);
    plat_unlock_shared(&g_lock);
    return at >= 0;
}

int servers_use_address(const char *address) {
    char base[256], identity[256];
    plat_lock_shared(&g_lock);
    int ok = S.typed_state == SERVERS_TYPED_OK && address && servers_same(address, S.typed);
    snprintf(base, sizeof base, "%s", S.typed);
    snprintf(identity, sizeof identity, "%s", S.typed_identity);
    plat_unlock_shared(&g_lock);
    return ok ? select_base(base, identity) : SERVERS_NO_SUCH;
}

int servers_disconnect(void) { return select_base("", ""); }

int servers_hide(const char *row_id) {
    OnlineSnapshot core;
    online_core_snapshot(&core);
    plat_lock(&g_lock);
    int at = row_id ? entry_of_row(row_id) : -1;
    int r = SERVERS_OK;
    if (at < 0) {
        r = SERVERS_NO_SUCH;
    } else if (core.server[0] && servers_same(core.server, S.list[at].address)) {
        r = SERVERS_IN_USE;   // the server in use stays in sight: disconnect first
    } else {
        HiddenEntry h;
        memset(&h, 0, sizeof h);
        snprintf(h.id, sizeof h.id, "%s", servers_entry_id(&S.list[at]));
        snprintf(h.name, sizeof h.name, "%s", S.list[at].name);
        snprintf(h.address, sizeof h.address, "%s", S.list[at].address);
        int kept = 0;
        for (int i = 0; i < S.nhidden; i++)
            if (strcmp(S.hidden[i].id, h.id)) S.hidden[kept++] = S.hidden[i];
        if (kept == SERVERS_MAX_HIDDEN) {
            memmove(S.hidden, S.hidden + 1, sizeof S.hidden[0] * (SERVERS_MAX_HIDDEN - 1));
            kept--;
        }
        S.hidden[kept++] = h;
        S.nhidden = kept;
        rerank();
    }
    plat_unlock(&g_lock);
    if (r == SERVERS_OK) {
        ask(W_SAVE_HIDDEN | W_MEASURE_NEW);   // the one that took its place has no number yet
        changed();
    }
    return r;
}

int servers_show(const char *hidden_id) {
    plat_lock(&g_lock);
    int kept = 0;
    for (int i = 0; i < S.nhidden; i++)
        if (!hidden_id || strcmp(S.hidden[i].id, hidden_id)) S.hidden[kept++] = S.hidden[i];
    int found = kept != S.nhidden;
    S.nhidden = kept;
    if (found) rerank();
    plat_unlock(&g_lock);
    if (!found) return SERVERS_NO_SUCH;
    ask(W_SAVE_HIDDEN | W_MEASURE_NEW);
    changed();
    return SERVERS_OK;
}

int servers_set_closest(int on) {
    plat_lock(&g_lock);
    int was = S.closest;
    S.closest = on != 0;
    rerank();
    plat_unlock(&g_lock);
    if (was != (on != 0)) ask(W_SAVE_SETTINGS | (on ? W_MEASURE : 0));
    changed();
    return SERVERS_OK;
}

int servers_set_beholder(const char *address) {
    char t[300], base[300];
    if (!trimmed(address, t, sizeof t)) return SERVERS_BAD_ADDRESS;
    if (t[0] && !servers_beholder_base(t, base, sizeof base)) return SERVERS_BAD_ADDRESS;
    plat_lock(&g_lock);
    int same = !strcmp(S.beholder, t);
    snprintf(S.beholder, sizeof S.beholder, "%s", t);
    plat_unlock(&g_lock);
    if (!same) ask(W_SAVE_SETTINGS | W_REFRESH);
    return SERVERS_OK;
}

int servers_check(const char *address) {
    char base[256];
    Url u;
    plat_lock(&g_lock);
    int valid = servers_base(address, base, sizeof base) && base[0] && url_split(base, &u);
    for (const char *c = base; valid && *c; c++) valid = (unsigned char)*c > 0x20 && (unsigned char)*c < 0x7f;
    snprintf(S.typed, sizeof S.typed, "%s", valid ? base : "");
    S.typed_name[0] = S.typed_version[0] = 0;
    S.typed_seats = S.typed_seated = S.typed_queued = 0;
    S.typed_latency = -1;
    S.typed_state = !address || !address[0] ? SERVERS_TYPED_NONE : valid ? SERVERS_TYPED_CHECKING : SERVERS_TYPED_INVALID;
    snprintf(S.want_check, sizeof S.want_check, "%s", valid ? base : "");
    int state = S.typed_state;
    S.rev++;
    plat_unlock(&g_lock);
    changed();
    if (state != SERVERS_TYPED_CHECKING) return state == SERVERS_TYPED_NONE ? SERVERS_OK : SERVERS_BAD_ADDRESS;
    return ask(W_CHECK) ? SERVERS_OK : SERVERS_LOCKED;
}

int servers_follow(void) { return ask(W_FOLLOW); }

int servers_probe(void) {
    OnlineSnapshot core;
    char base[256];
    online_core_snapshot(&core);
    if (!core.server[0] || !servers_base(core.server, base, sizeof base) || !base[0]) return 0;
    plat_lock(&g_lock);
    if (strcmp(S.cur, base)) {   // another server than the last one asked: nothing is known of it
        snprintf(S.cur, sizeof S.cur, "%s", base);
        S.cur_name[0] = S.cur_version[0] = S.cur_identity[0] = 0;
        S.cur_seats = S.cur_seated = S.cur_queued = 0;
        S.cur_latency = -1;
        S.cur_state = SERVERS_TYPED_NONE;
    }
    if (S.cur_state == SERVERS_TYPED_NONE) S.cur_state = SERVERS_TYPED_CHECKING;
    S.rev++;
    plat_unlock(&g_lock);
    changed();
    return ask(W_PROBE);
}