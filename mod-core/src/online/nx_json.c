// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/nx_json.c).
// See nx_json.h.
#include "nx_json.h"

#include <string.h>

enum { MAX_DEPTH = 32 };

static const char *blanks(const char *p) {
    while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
    return p;
}

const char *nxj_value(const char *text) { return text ? blanks(text) : NULL; }

static const char *string_end(const char *p) {   // p at the opening quote
    for (p++; *p && *p != '"'; p++)
        if (*p == '\\' && !*++p) return NULL;
    return *p == '"' ? p + 1 : NULL;
}

static const char *end_at(const char *v, int depth) {
    if (!v || depth > MAX_DEPTH) return NULL;
    if (*v == '"') return string_end(v);
    if (*v == '{' || *v == '[') {
        char close = *v == '{' ? '}' : ']';
        const char *p = blanks(v + 1);
        if (*p == close) return p + 1;
        for (;;) {
            if (close == '}') {
                if (*p != '"' || !(p = string_end(p))) return NULL;
                p = blanks(p);
                if (*p != ':') return NULL;
                p = blanks(p + 1);
            }
            if (!(p = end_at(p, depth + 1))) return NULL;
            p = blanks(p);
            if (*p == close) return p + 1;
            if (*p != ',') return NULL;
            p = blanks(p + 1);
        }
    }
    if (!strncmp(v, "true", 4)) return v + 4;
    if (!strncmp(v, "false", 5)) return v + 5;
    if (!strncmp(v, "null", 4)) return v + 4;
    const char *p = v;
    if (*p == '-') p++;
    if (*p < '0' || *p > '9') return NULL;
    while ((*p >= '0' && *p <= '9') || *p == '.' || *p == 'e' || *p == 'E' || *p == '+' || *p == '-') p++;
    return p;
}

const char *nxj_end(const char *v) { return end_at(v, 0); }

int nxj_is_object(const char *v) { return v && *v == '{'; }
int nxj_is_array(const char *v) { return v && *v == '['; }
int nxj_is_string(const char *v) { return v && *v == '"'; }

// 1 when the string at p (its opening quote) is exactly key, with no escape in it (the keys asked for have none).
static int key_is(const char *p, const char *key) {
    size_t n = strlen(key);
    return !strncmp(p + 1, key, n) && p[1 + n] == '"';
}

const char *nxj_get(const char *obj, const char *key) {
    if (!nxj_is_object(obj) || !nxj_end(obj)) return NULL;   // walked only when it is whole
    const char *p = blanks(obj + 1);
    while (*p == '"') {
        int hit = key_is(p, key);
        p = blanks(string_end(p));
        p = blanks(p + 1);   // the colon
        if (hit) return p;
        p = blanks(nxj_end(p));
        if (*p != ',') break;
        p = blanks(p + 1);
    }
    return NULL;
}

const char *nxj_first(const char *array) {
    if (!nxj_is_array(array) || !nxj_end(array)) return NULL;
    const char *p = blanks(array + 1);
    return *p == ']' ? NULL : p;
}

const char *nxj_next(const char *element) {
    const char *p = nxj_end(element);
    if (!p) return NULL;
    p = blanks(p);
    return *p == ',' ? blanks(p + 1) : NULL;
}

static int hex4(const char *p, unsigned *out) {
    unsigned v = 0;
    for (int i = 0; i < 4; i++) {
        char c = p[i];
        int d = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1;
        if (d < 0) return 0;
        v = v << 4 | (unsigned)d;
    }
    *out = v;
    return 1;
}

static int utf8(unsigned cp, char out[4]) {
    if (cp < 0x80) return out[0] = (char)cp, 1;
    if (cp < 0x800) return out[0] = (char)(0xc0 | cp >> 6), out[1] = (char)(0x80 | (cp & 63)), 2;
    if (cp < 0x10000) return out[0] = (char)(0xe0 | cp >> 12), out[1] = (char)(0x80 | ((cp >> 6) & 63)), out[2] = (char)(0x80 | (cp & 63)), 3;
    return out[0] = (char)(0xf0 | cp >> 18), out[1] = (char)(0x80 | ((cp >> 12) & 63)), out[2] = (char)(0x80 | ((cp >> 6) & 63)),
           out[3] = (char)(0x80 | (cp & 63)), 4;
}

// The length of the UTF-8 character that starts with byte c (1 for a byte that starts none).
static int char_len(unsigned char c) { return c < 0x80 ? 1 : (c & 0xe0) == 0xc0 ? 2 : (c & 0xf0) == 0xe0 ? 3 : (c & 0xf8) == 0xf0 ? 4 : 1; }

// whole: 1 = fail unless everything fits. Returns 1 when v is a closed string (and, with whole, it fit).
static int unescape(const char *v, char *out, size_t cap, int whole) {
    if (cap) out[0] = 0;
    if (!nxj_is_string(v) || !string_end(v) || !cap) return 0;
    size_t k = 0;
    int full = 0;
    for (const char *p = v + 1; *p != '"';) {
        char piece[4];
        int n;
        if (*p == '\\') {
            p++;
            unsigned cp = 0xfffd;
            switch (*p) {
            case 'n': cp = '\n'; break;
            case 't': cp = '\t'; break;
            case 'r': cp = '\r'; break;
            case 'b': cp = '\b'; break;
            case 'f': cp = '\f'; break;
            case 'u': {
                unsigned lo;
                if (!hex4(p + 1, &cp)) {
                    out[0] = 0;
                    return 0;
                }
                p += 4;
                if (cp >= 0xd800 && cp < 0xdc00 && p[1] == '\\' && p[2] == 'u' && hex4(p + 3, &lo) && lo >= 0xdc00 && lo < 0xe000) {
                    cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                    p += 6;
                } else if (cp >= 0xd800 && cp < 0xe000) {
                    cp = 0xfffd;   // half of a pair
                }
                break;
            }
            default: cp = (unsigned char)*p; break;   // \" \\ \/
            }
            p++;
            n = utf8(cp, piece);
        } else {
            n = char_len((unsigned char)*p);
            for (int i = 0; i < n; i++) {
                if (p[i] == '"' || !p[i]) n = i;   // a character cut by the string's end: what is there
            }
            if (!n) n = 1;
            memcpy(piece, p, (size_t)n);
            p += n;
        }
        if (full) continue;
        if (k + (size_t)n >= cap) {
            if (whole) {
                out[0] = 0;
                return 0;
            }
            full = 1;   // nothing after the cut, never half a character
            continue;
        }
        memcpy(out + k, piece, (size_t)n);
        k += (size_t)n;
    }
    out[k] = 0;
    return 1;
}

int nxj_str(const char *v, char *out, size_t cap) { return unescape(v, out, cap, 1); }
int nxj_text(const char *v, char *out, size_t cap) { return unescape(v, out, cap, 0); }

int nxj_int(const char *v, int64_t *out) {
    if (!v || !(*v == '-' || (*v >= '0' && *v <= '9'))) return 0;
    int neg = *v == '-';
    const char *p = v + neg;
    if (*p < '0' || *p > '9') return 0;
    uint64_t n = 0;
    for (; *p >= '0' && *p <= '9'; p++) {
        if (n > (uint64_t)INT64_MAX / 10) return 0;
        n = n * 10 + (uint64_t)(*p - '0');
        if (n > (uint64_t)INT64_MAX) return 0;
    }
    *out = neg ? -(int64_t)n : (int64_t)n;
    return 1;
}

int nxj_id(const char *v, int64_t *out) {
    if (nxj_is_string(v)) {
        char text[24];
        if (!nxj_str(v, text, sizeof text) || !text[0]) return 0;
        for (const char *p = text; *p; p++)
            if (*p < '0' || *p > '9') return 0;
        return nxj_int(text, out);
    }
    return v && *v != '-' && nxj_int(v, out);
}

int nxj_bool(const char *v, int *out) {
    if (v && !strncmp(v, "true", 4)) return *out = 1, 1;
    if (v && !strncmp(v, "false", 5)) return *out = 0, 1;
    return 0;
}

size_t nxj_escape(const char *s, char *out, size_t cap) {
    static const char kHex[] = "0123456789abcdef";
    size_t k = 0;
    for (; *s; s++) {
        unsigned char c = (unsigned char)*s;
        char piece[6];
        size_t n;
        if (c == '"' || c == '\\') piece[0] = '\\', piece[1] = (char)c, n = 2;
        else if (c < 0x20) piece[0] = '\\', piece[1] = 'u', piece[2] = '0', piece[3] = '0', piece[4] = kHex[c >> 4], piece[5] = kHex[c & 15], n = 6;
        else piece[0] = (char)c, n = 1;
        if (k + n >= cap) {
            if (cap) out[0] = 0;
            return 0;
        }
        memcpy(out + k, piece, n);
        k += n;
    }
    if (cap) out[k] = 0;
    return k;
}
