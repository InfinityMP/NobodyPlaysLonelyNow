// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_crypto.c).
// See upd_crypto.h.
#include "../product.h"
#include "upd_crypto.h"

#include "upd_tables.h"

#include <stdio.h>
#include <string.h>

// ---- SHA-256 (FIPS 180-4)
static uint32_t ror32(uint32_t x, int n) { return (x >> n) | (x << (32 - n)); }

static void sha256_block(uint32_t h[8], const uint8_t *p) {
    uint32_t w[64], a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], k = h[7];
    for (int i = 0; i < 16; i++)
        w[i] = (uint32_t)p[4 * i] << 24 | (uint32_t)p[4 * i + 1] << 16 | (uint32_t)p[4 * i + 2] << 8 | p[4 * i + 3];
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = ror32(w[i - 15], 7) ^ ror32(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = ror32(w[i - 2], 17) ^ ror32(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    for (int i = 0; i < 64; i++) {
        uint32_t t1 = k + (ror32(e, 6) ^ ror32(e, 11) ^ ror32(e, 25)) + ((e & f) ^ (~e & g)) + kSha256K[i] + w[i];
        uint32_t t2 = (ror32(a, 2) ^ ror32(a, 13) ^ ror32(a, 22)) + ((a & b) ^ (a & c) ^ (b & c));
        k = g, g = f, f = e, e = d + t1, d = c, c = b, b = a, a = t1 + t2;
    }
    h[0] += a, h[1] += b, h[2] += c, h[3] += d, h[4] += e, h[5] += f, h[6] += g, h[7] += k;
}

void upd_sha256_init(UpdSha256 *s) {
    memcpy(s->h, kSha256H, sizeof s->h);
    s->n = 0;
}

void upd_sha256_update(UpdSha256 *s, const void *data, size_t n) {
    const uint8_t *p = data;
    size_t have = (size_t)(s->n & 63);
    s->n += n;
    if (have) {
        size_t take = 64 - have < n ? 64 - have : n;
        memcpy(s->block + have, p, take);
        p += take, n -= take;
        if (have + take < 64) return;
        sha256_block(s->h, s->block);
    }
    for (; n >= 64; p += 64, n -= 64) sha256_block(s->h, p);
    memcpy(s->block, p, n);
}

void upd_sha256_final(UpdSha256 *s, uint8_t out[32]) {
    uint64_t bits = s->n * 8;
    uint8_t pad[72] = {0x80};
    size_t have = (size_t)(s->n & 63), n = (have < 56 ? 56 : 120) - have;
    for (int i = 0; i < 8; i++) pad[n + i] = (uint8_t)(bits >> (56 - 8 * i));
    upd_sha256_update(s, pad, n + 8);
    for (int i = 0; i < 8; i++)
        for (int j = 0; j < 4; j++) out[4 * i + j] = (uint8_t)(s->h[i] >> (24 - 8 * j));
}

void upd_hex(const uint8_t *bytes, size_t n, char *out) {
    static const char kHex[] = "0123456789abcdef";
    for (size_t i = 0; i < n; i++) out[2 * i] = kHex[bytes[i] >> 4], out[2 * i + 1] = kHex[bytes[i] & 15];
    out[2 * n] = 0;
}

// ---- SHA-512 (FIPS 180-4)
static uint64_t ror64(uint64_t x, int n) { return (x >> n) | (x << (64 - n)); }

static void sha512_block(uint64_t h[8], const uint8_t *p) {
    uint64_t w[80], a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], k = h[7];
    for (int i = 0; i < 16; i++) {
        w[i] = 0;
        for (int j = 0; j < 8; j++) w[i] = w[i] << 8 | p[8 * i + j];
    }
    for (int i = 16; i < 80; i++) {
        uint64_t s0 = ror64(w[i - 15], 1) ^ ror64(w[i - 15], 8) ^ (w[i - 15] >> 7);
        uint64_t s1 = ror64(w[i - 2], 19) ^ ror64(w[i - 2], 61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    for (int i = 0; i < 80; i++) {
        uint64_t t1 = k + (ror64(e, 14) ^ ror64(e, 18) ^ ror64(e, 41)) + ((e & f) ^ (~e & g)) + kSha512K[i] + w[i];
        uint64_t t2 = (ror64(a, 28) ^ ror64(a, 34) ^ ror64(a, 39)) + ((a & b) ^ (a & c) ^ (b & c));
        k = g, g = f, f = e, e = d + t1, d = c, c = b, b = a, a = t1 + t2;
    }
    h[0] += a, h[1] += b, h[2] += c, h[3] += d, h[4] += e, h[5] += f, h[6] += g, h[7] += k;
}

typedef struct { uint64_t h[8]; uint64_t n; uint8_t block[128]; } Sha512;

static void sha512_init(Sha512 *s) {
    memcpy(s->h, kSha512H, sizeof s->h);
    s->n = 0;
}

static void sha512_update(Sha512 *s, const void *data, size_t n) {
    const uint8_t *p = data;
    size_t have = (size_t)(s->n & 127);
    s->n += n;
    if (have) {
        size_t take = 128 - have < n ? 128 - have : n;
        memcpy(s->block + have, p, take);
        p += take, n -= take;
        if (have + take < 128) return;
        sha512_block(s->h, s->block);
    }
    for (; n >= 128; p += 128, n -= 128) sha512_block(s->h, p);
    memcpy(s->block, p, n);
}

static void sha512_final(Sha512 *s, uint8_t out[64]) {
    uint64_t bits = s->n * 8;
    uint8_t pad[144] = {0x80};
    size_t have = (size_t)(s->n & 127), n = (have < 112 ? 112 : 240) - have;
    for (int i = 0; i < 8; i++) pad[n + 8 + i] = (uint8_t)(bits >> (56 - 8 * i));   // the length's high 64 bits are 0
    sha512_update(s, pad, n + 16);
    for (int i = 0; i < 8; i++)
        for (int j = 0; j < 8; j++) out[8 * i + j] = (uint8_t)(s->h[i] >> (56 - 8 * j));
}

void upd_sha512(const void *data, size_t n, uint8_t out[64]) {
    Sha512 s;
    sha512_init(&s);
    sha512_update(&s, data, n);
    sha512_final(&s, out);
}

// ---- Ed25519 (RFC 8032). A field element is 16 limbs of 16 bits in int64_t, least first.
typedef int64_t gf[16];
static const gf kZero = {0}, kOne = {1};

static void gf_set(gf r, const gf a) { memcpy(r, a, sizeof(gf)); }

static void gf_carry(gf o) {
    for (int i = 0; i < 16; i++) {
        o[i] += 65536;
        int64_t c = o[i] >> 16;   // an arithmetic shift: the limb may be negative
        o[(i + 1) * (i < 15)] += c - 1 + 37 * (c - 1) * (i == 15);
        o[i] -= c * 65536;
    }
}

static void gf_select(gf p, gf q, int swap) {
    int64_t mask = ~((int64_t)swap - 1);
    for (int i = 0; i < 16; i++) {
        int64_t t = mask & (p[i] ^ q[i]);
        p[i] ^= t, q[i] ^= t;
    }
}

static void gf_pack(uint8_t out[32], const gf n) {
    gf m, t;
    gf_set(t, n);
    gf_carry(t), gf_carry(t), gf_carry(t);
    for (int j = 0; j < 2; j++) {
        m[0] = t[0] - 0xffed;
        for (int i = 1; i < 15; i++) {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        int b = (int)((m[15] >> 16) & 1);
        m[14] &= 0xffff;
        gf_select(t, m, 1 - b);
    }
    for (int i = 0; i < 16; i++) out[2 * i] = (uint8_t)(t[i] & 0xff), out[2 * i + 1] = (uint8_t)(t[i] >> 8);
}

static int gf_differ(const gf a, const gf b) {
    uint8_t c[32], d[32];
    gf_pack(c, a), gf_pack(d, b);
    return memcmp(c, d, 32) != 0;
}

static int gf_parity(const gf a) {
    uint8_t d[32];
    gf_pack(d, a);
    return d[0] & 1;
}

static void gf_unpack(gf o, const uint8_t n[32]) {
    for (int i = 0; i < 16; i++) o[i] = n[2 * i] + ((int64_t)n[2 * i + 1] << 8);
    o[15] &= 0x7fff;
}

static void gf_add(gf o, const gf a, const gf b) {
    for (int i = 0; i < 16; i++) o[i] = a[i] + b[i];
}

static void gf_sub(gf o, const gf a, const gf b) {
    for (int i = 0; i < 16; i++) o[i] = a[i] - b[i];
}

static void gf_mul(gf o, const gf a, const gf b) {
    int64_t t[31] = {0};
    for (int i = 0; i < 16; i++)
        for (int j = 0; j < 16; j++) t[i + j] += a[i] * b[j];
    for (int i = 0; i < 15; i++) t[i] += 38 * t[i + 16];
    memcpy(o, t, sizeof(gf));
    gf_carry(o), gf_carry(o);
}

static void gf_sq(gf o, const gf a) { gf_mul(o, a, a); }

static void gf_invert(gf o, const gf in) {   // in^(p - 2)
    gf c;
    gf_set(c, in);
    for (int a = 253; a >= 0; a--) {
        gf_sq(c, c);
        if (a != 2 && a != 4) gf_mul(c, c, in);
    }
    gf_set(o, c);
}

static void gf_pow2523(gf o, const gf in) {   // in^((p - 5) / 8)
    gf c;
    gf_set(c, in);
    for (int a = 250; a >= 0; a--) {
        gf_sq(c, c);
        if (a != 1) gf_mul(c, c, in);
    }
    gf_set(o, c);
}

// A point in extended coordinates (X, Y, Z, T).
static void pt_add(gf p[4], gf q[4]) {
    gf a, b, c, d, t, e, f, g, h;
    gf_sub(a, p[1], p[0]), gf_sub(t, q[1], q[0]), gf_mul(a, a, t);
    gf_add(b, p[0], p[1]), gf_add(t, q[0], q[1]), gf_mul(b, b, t);
    gf_mul(c, p[3], q[3]), gf_mul(c, c, kEdD2);
    gf_mul(d, p[2], q[2]), gf_add(d, d, d);
    gf_sub(e, b, a), gf_sub(f, d, c), gf_add(g, d, c), gf_add(h, b, a);
    gf_mul(p[0], e, f), gf_mul(p[1], h, g), gf_mul(p[2], g, f), gf_mul(p[3], e, h);
}

static void pt_swap(gf p[4], gf q[4], int b) {
    for (int i = 0; i < 4; i++) gf_select(p[i], q[i], b);
}

static void pt_pack(uint8_t r[32], gf p[4]) {
    gf tx, ty, zi;
    gf_invert(zi, p[2]);
    gf_mul(tx, p[0], zi), gf_mul(ty, p[1], zi);
    gf_pack(r, ty);
    r[31] ^= (uint8_t)(gf_parity(tx) << 7);
}

static void pt_scalarmult(gf p[4], gf q[4], const uint8_t s[32]) {
    gf_set(p[0], kZero), gf_set(p[1], kOne), gf_set(p[2], kOne), gf_set(p[3], kZero);
    for (int i = 255; i >= 0; i--) {
        int b = (s[i / 8] >> (i & 7)) & 1;
        pt_swap(p, q, b);
        pt_add(q, p);
        pt_add(p, p);
        pt_swap(p, q, b);
    }
}

static void pt_scalarbase(gf p[4], const uint8_t s[32]) {
    gf q[4];
    gf_set(q[0], kEdX), gf_set(q[1], kEdY), gf_set(q[2], kOne), gf_mul(q[3], kEdX, kEdY);
    pt_scalarmult(p, q, s);
}

// The point a key names, negated. 0 when the bytes name no point.
static int pt_unpack_neg(gf r[4], const uint8_t p[32]) {
    gf t, chk, num, den, den2, den4, den6;
    gf_set(r[2], kOne);
    gf_unpack(r[1], p);
    gf_sq(num, r[1]), gf_mul(den, num, kEdD), gf_sub(num, num, r[2]), gf_add(den, r[2], den);
    gf_sq(den2, den), gf_sq(den4, den2), gf_mul(den6, den4, den2);
    gf_mul(t, den6, num), gf_mul(t, t, den);
    gf_pow2523(t, t);
    gf_mul(t, t, num), gf_mul(t, t, den), gf_mul(t, t, den), gf_mul(r[0], t, den);
    gf_sq(chk, r[0]), gf_mul(chk, chk, den);
    if (gf_differ(chk, num)) gf_mul(r[0], r[0], kEdI);
    gf_sq(chk, r[0]), gf_mul(chk, chk, den);
    if (gf_differ(chk, num)) return 0;
    if (gf_parity(r[0]) == (p[31] >> 7)) gf_sub(r[0], kZero, r[0]);
    gf_mul(r[3], r[0], r[1]);
    return 1;
}

// The group's order, least byte first.
static const uint8_t kOrder[32] = {0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
                                   0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0,    0x10};

static void reduce_mod_order(uint8_t r[64]) {   // r (64 bytes, least first) mod the order, into r[0..31]
    int64_t x[64], carry;
    for (int i = 0; i < 64; i++) x[i] = r[i];
    for (int i = 63; i >= 32; i--) {
        carry = 0;
        int j;
        for (j = i - 32; j < i - 12; j++) {
            x[j] += carry - 16 * x[i] * kOrder[j - (i - 32)];
            carry = (x[j] + 128) >> 8;
            x[j] -= carry * 256;
        }
        x[j] += carry;
        x[i] = 0;
    }
    carry = 0;
    for (int j = 0; j < 32; j++) {
        x[j] += carry - (x[31] >> 4) * kOrder[j];
        carry = x[j] >> 8;
        x[j] &= 255;
    }
    for (int j = 0; j < 32; j++) x[j] -= carry * kOrder[j];
    for (int i = 0; i < 32; i++) {
        x[i + 1] += x[i] >> 8;
        r[i] = (uint8_t)(x[i] & 255);
    }
}

int upd_ed25519_verify(const uint8_t key[32], const void *msg, size_t n, const uint8_t sig[64]) {
    // S must be below the order (RFC 8032 5.1.7): compared from the most significant byte
    for (int i = 31; i >= 0; i--) {
        if (sig[32 + i] < kOrder[i]) break;
        if (sig[32 + i] > kOrder[i] || i == 0) return 0;
    }
    gf p[4], q[4];
    if (!pt_unpack_neg(q, key)) return 0;
    uint8_t h[64], t[32];
    Sha512 s;
    sha512_init(&s);
    sha512_update(&s, sig, 32);
    sha512_update(&s, key, 32);
    sha512_update(&s, msg, n);
    sha512_final(&s, h);
    reduce_mod_order(h);
    pt_scalarmult(p, q, h);        // h * (-A)
    pt_scalarbase(q, sig + 32);    // S * B
    pt_add(p, q);
    pt_pack(t, p);
    return memcmp(t, sig, 32) == 0;
}

// ---- base64url
int upd_b64url_decode(const char *text, uint8_t *out, size_t cap) {
    uint32_t acc = 0;
    int bits = 0, ended = 0;
    size_t n = 0;
    for (const char *p = text; *p; p++) {
        char c = *p;
        int v;
        if (c == ' ' || c == '\t' || c == '\r' || c == '\n') continue;
        if (c == '=') {
            ended = 1;
            continue;
        }
        if (ended) return -1;
        if (c >= 'A' && c <= 'Z') v = c - 'A';
        else if (c >= 'a' && c <= 'z') v = c - 'a' + 26;
        else if (c >= '0' && c <= '9') v = c - '0' + 52;
        else if (c == '-') v = 62;
        else if (c == '_') v = 63;
        else return -1;
        acc = acc << 6 | (uint32_t)v, bits += 6;
        if (bits >= 8) {
            bits -= 8;
            if (n == cap) return -1;
            out[n++] = (uint8_t)(acc >> bits);
        }
    }
    if (bits >= 6) return -1;   // a lone character carries no byte
    return (int)n;
}

// ---- the signed list
static void say(char *why, size_t cap, const char *text) {
    if (why && cap) snprintf(why, cap, "%s", text);
}

static int is_hex64(const char *p) {
    for (int i = 0; i < 64; i++)
        if (!((p[i] >= '0' && p[i] <= '9') || (p[i] >= 'a' && p[i] <= 'f') || (p[i] >= 'A' && p[i] <= 'F'))) return 0;
    return 1;
}

// The line that starts at p (within end): its length without the line end, and where the next one starts.
static size_t line_at(const char *p, const char *end, const char **next) {
    const char *nl = memchr(p, '\n', (size_t)(end - p));
    size_t len = (size_t)((nl ? nl : end) - p);
    *next = nl ? nl + 1 : end;
    while (len && p[len - 1] == '\r') len--;
    return len;
}

int upd_sums_verify(const char *sums, size_t n, const char *sig_text, const char *const *keys, int nkeys,
                    const char *version, char *why, size_t why_cap) {
    uint8_t sig[64], key[33];
    if (n == 0 || n > UPD_SUMS_MAX) return say(why, why_cap, "SHA256SUMS is empty or too large"), 0;
    if (upd_b64url_decode(sig_text, sig, sizeof sig) != 64) return say(why, why_cap, "malformed signature"), 0;
    int trusted = 0;
    for (int i = 0; i < nkeys && !trusted; i++) {
        const char *colon = keys[i] ? strchr(keys[i], ':') : NULL;
        if (!colon || upd_b64url_decode(colon + 1, key, sizeof key) != 32) continue;
        trusted = upd_ed25519_verify(key, sums, n, sig);
    }
    if (!trusted) return say(why, why_cap, "SHA256SUMS signature does not verify"), 0;
    return upd_sums_check(sums, n, version, why, why_cap);
}

int upd_sums_check(const char *sums, size_t n, const char *version, char *why, size_t why_cap) {
    if (n == 0 || n > UPD_SUMS_MAX) return say(why, why_cap, "SHA256SUMS is empty or too large"), 0;
    if (memchr(sums, 0, n)) return say(why, why_cap, "SHA256SUMS is not text"), 0;
    const char *end = sums + n, *next;
    char want[96];
    size_t len = line_at(sums, end, &next);
    int wn = snprintf(want, sizeof want, "# " NPLN_PRODUCT_ID " %s", version);
    if (wn < 0 || wn >= (int)sizeof want || len != (size_t)wn || memcmp(sums, want, len))
        return say(why, why_cap, "SHA256SUMS is for another version"), 0;
    for (const char *p = next; p < end; p = next) {
        len = line_at(p, end, &next);
        size_t blank = 0;
        while (blank < len && (p[blank] == ' ' || p[blank] == '\t')) blank++;
        if (blank == len) continue;
        if (len < 67 || !is_hex64(p) || p[64] != ' ' || p[65] != ' ') return say(why, why_cap, "malformed SHA256SUMS line"), 0;
    }
    return 1;
}

int upd_sums_find(const char *sums, size_t n, const char *name, char out[65]) {
    const char *end = sums + n, *next;
    size_t want = strlen(name);
    line_at(sums, end, &next);   // the header
    for (const char *p = next; p < end; p = next) {
        size_t len = line_at(p, end, &next);
        if (len != 66 + want || memcmp(p + 66, name, want)) continue;
        for (int i = 0; i < 64; i++) out[i] = (char)(p[i] >= 'A' && p[i] <= 'F' ? p[i] + 32 : p[i]);
        out[64] = 0;
        return 1;
    }
    return 0;
}
