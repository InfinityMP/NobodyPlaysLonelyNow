// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/zipw.c).
// zipw.h: the zip writer.
#include "zipw.h"

#include <stdlib.h>
#include <string.h>

// ---- CRC-32 (the zip's: reflected 0xEDB88320)
uint32_t zipw_crc32(uint32_t crc, const void *data, size_t n) {
    static uint32_t table[256];
    static int made;
    if (!made) {
        for (uint32_t i = 0; i < 256; i++) {
            uint32_t c = i;
            for (int k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
            table[i] = c;
        }
        made = 1;
    }
    const uint8_t *p = data;
    crc = ~crc;
    for (size_t i = 0; i < n; i++) crc = table[(crc ^ p[i]) & 0xff] ^ (crc >> 8);
    return ~crc;
}

// ---- deflate: one final block of fixed Huffman codes, LZ77 matches found through hash chains
typedef struct {
    uint8_t *out;
    size_t cap, pos;
    uint64_t bits;
    int nbits, over;
} Bits;

static void put(Bits *b, uint32_t v, int n) {   // n bits of v, least significant first
    b->bits |= (uint64_t)v << b->nbits;
    b->nbits += n;
    while (b->nbits >= 8) {
        if (b->pos < b->cap) b->out[b->pos++] = (uint8_t)b->bits;
        else b->over = 1;
        b->bits >>= 8;
        b->nbits -= 8;
    }
}

static uint32_t rev(uint32_t v, int n) {   // a Huffman code goes out most significant bit first
    uint32_t r = 0;
    for (int i = 0; i < n; i++) r = (r << 1) | (v & 1), v >>= 1;
    return r;
}

static void sym(Bits *b, int c) {   // a literal/length symbol in the fixed code (RFC 1951 3.2.6)
    if (c < 144) put(b, rev(0x30 + (uint32_t)c, 8), 8);
    else if (c < 256) put(b, rev(0x190 + (uint32_t)c - 144, 9), 9);
    else if (c < 280) put(b, rev((uint32_t)c - 256, 7), 7);
    else put(b, rev(0xc0 + (uint32_t)c - 280, 8), 8);
}

static const uint16_t kLenBase[29] = {3,  4,  5,  6,  7,  8,  9,  10, 11,  13,  15,  17,  19,  23, 27,
                                      31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
static const uint8_t kLenExtra[29] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
static const uint16_t kDistBase[30] = {1,   2,   3,   4,   5,   7,    9,    13,   17,   25,   33,   49,   65,    97,    129,
                                       193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
static const uint8_t kDistExtra[30] = {0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};

static void copy(Bits *b, int len, int dist) {
    int i = 28;
    while (kLenBase[i] > len) i--;
    sym(b, 257 + i);
    if (kLenExtra[i]) put(b, (uint32_t)(len - kLenBase[i]), kLenExtra[i]);
    int d = 29;
    while (kDistBase[d] > dist) d--;
    put(b, rev((uint32_t)d, 5), 5);
    if (kDistExtra[d]) put(b, (uint32_t)(dist - kDistBase[d]), kDistExtra[d]);
}

enum { WSIZE = 1 << 15, HBITS = 15, HSIZE = 1 << HBITS, CHAIN = 48, MINM = 3, MAXM = 258 };

static uint32_t hash3(const uint8_t *p) { return ((uint32_t)p[0] << 10 ^ (uint32_t)p[1] << 5 ^ p[2]) & (HSIZE - 1); }

size_t zipw_deflate(const uint8_t *in, size_t n, uint8_t *out, size_t cap) {
    if (n > 0x7fffffff) return 0;   // positions are kept in 32 bits
    int32_t *head = malloc(HSIZE * sizeof *head), *prev = malloc(WSIZE * sizeof *prev);
    if (!head || !prev) {
        free(head), free(prev);
        return 0;
    }
    for (int i = 0; i < HSIZE; i++) head[i] = -1;
    Bits b = {out, cap, 0, 0, 0, 0};
    put(&b, 1, 1);   // BFINAL
    put(&b, 1, 2);   // BTYPE 01: fixed Huffman codes
    size_t i = 0;
#define INSERT(pos)                                     \
    do {                                                \
        uint32_t h_ = hash3(in + (pos));                \
        prev[(pos) & (WSIZE - 1)] = head[h_];           \
        head[h_] = (int32_t)(pos);                      \
    } while (0)
    while (i < n && !b.over) {
        size_t best = 0, dist = 0;
        if (i + MINM <= n) {
            size_t most = n - i < MAXM ? n - i : MAXM;
            int32_t p = head[hash3(in + i)];
            for (int chain = CHAIN; p >= 0 && i - (size_t)p <= WSIZE && chain > 0; chain--) {
                if (in[(size_t)p + best] == in[i + best]) {
                    size_t l = 0;
                    while (l < most && in[(size_t)p + l] == in[i + l]) l++;
                    if (l > best) {
                        best = l, dist = i - (size_t)p;
                        if (l == most) break;
                    }
                }
                int32_t next = prev[p & (WSIZE - 1)];
                if (next >= p) break;   // the slot was taken by a newer position: the chain ends here
                p = next;
            }
        }
        if (best >= MINM) {
            copy(&b, (int)best, (int)dist);
            for (size_t k = 0; k < best; k++)
                if (i + k + MINM <= n) INSERT(i + k);
            i += best;
        } else {
            sym(&b, in[i]);
            if (i + MINM <= n) INSERT(i);
            i++;
        }
    }
#undef INSERT
    sym(&b, 256);   // end of block
    if (b.nbits) put(&b, 0, 8 - b.nbits);
    free(head), free(prev);
    return b.over ? 0 : b.pos;
}

// ---- the archive
typedef struct {
    char *name;
    uint32_t crc, csize, usize, offset;
    uint16_t method, time, date;
} Entry;

struct ZipW {
    FILE *f;
    Entry *e;
    int n, cap, failed;
    uint64_t pos, dir_bytes;
};

static void le16(uint8_t *p, uint32_t v) { p[0] = (uint8_t)v, p[1] = (uint8_t)(v >> 8); }
static void le32(uint8_t *p, uint32_t v) { le16(p, v & 0xffff), le16(p + 2, v >> 16); }

static void out(ZipW *z, const void *p, size_t n) {
    if (n && fwrite(p, 1, n, z->f) != n) z->failed = 1;
    z->pos += n;
}

// Unix seconds as the zip's DOS time and date (UTC; 1980 at the earliest)
static void dos_time(int64_t t, uint16_t *time, uint16_t *date) {
    if (t < 315532800) t = 315532800;   // 1980-01-01
    int64_t days = t / 86400, secs = t % 86400;
    // civil from days (Howard Hinnant's algorithm)
    int64_t zd = days + 719468, era = zd / 146097, doe = zd - era * 146097;
    int64_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365, doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    int64_t mp = (5 * doy + 2) / 153, d = doy - (153 * mp + 2) / 5 + 1, m = mp < 10 ? mp + 3 : mp - 9;
    int64_t y = yoe + era * 400 + (m <= 2);
    *time = (uint16_t)((secs / 3600) << 11 | ((secs / 60) % 60) << 5 | (secs % 60) / 2);
    *date = (uint16_t)((y - 1980) << 9 | m << 5 | d);
}

ZipW *zipw_new(FILE *f) {
    if (!f) return NULL;
    ZipW *z = calloc(1, sizeof *z);
    if (!z) fclose(f);
    else z->f = f, z->dir_bytes = 22;
    return z;
}

uint64_t zipw_size(const ZipW *z) { return z ? z->pos + z->dir_bytes : 0; }

int zipw_add(ZipW *z, const char *name, const void *data, size_t n, int64_t mtime, uint64_t budget) {
    if (!z || !name || z->failed) return 0;
    size_t name_len = strlen(name);
    if (n >= 0xffffffffu || name_len > 0xffff) return 0;
    if (z->n == z->cap) {
        int cap = z->cap ? z->cap * 2 : 32;
        Entry *e = realloc(z->e, (size_t)cap * sizeof *e);
        if (!e) return 0;
        z->e = e, z->cap = cap;
    }
    size_t cap = n + n / 8 + 64;
    uint8_t *packed = n ? malloc(cap) : NULL;
    size_t csize = packed ? zipw_deflate(data, n, packed, cap) : 0;
    int deflated = csize > 0 && csize < n;
    const void *body = deflated ? packed : data;
    if (!deflated) csize = n;
    uint64_t grows = 30 + name_len + csize + 46 + name_len;
    if (budget && zipw_size(z) + grows > budget) {
        free(packed);
        return 2;
    }
    Entry *e = &z->e[z->n];
    e->name = malloc(name_len + 1);
    if (!e->name || z->pos > 0xffffffffu) {
        free(e->name), free(packed);
        return 0;
    }
    memcpy(e->name, name, name_len + 1);
    e->crc = zipw_crc32(0, data, n), e->csize = (uint32_t)csize, e->usize = (uint32_t)n, e->offset = (uint32_t)z->pos;
    e->method = deflated ? 8 : 0;
    dos_time(mtime, &e->time, &e->date);
    uint8_t h[30];
    le32(h, 0x04034b50), le16(h + 4, 20), le16(h + 6, 0x0800), le16(h + 8, e->method), le16(h + 10, e->time);
    le16(h + 12, e->date), le32(h + 14, e->crc), le32(h + 18, e->csize), le32(h + 22, e->usize);
    le16(h + 26, (uint32_t)name_len), le16(h + 28, 0);
    out(z, h, sizeof h);
    out(z, name, name_len);
    out(z, body, csize);
    free(packed);
    z->n++;
    z->dir_bytes += 46 + name_len;
    return z->failed ? 0 : 1;
}

int zipw_close(ZipW *z) {
    if (!z) return 0;
    uint64_t start = z->pos;
    for (int i = 0; i < z->n; i++) {
        const Entry *e = &z->e[i];
        size_t len = strlen(e->name);
        uint8_t h[46];
        le32(h, 0x02014b50), le16(h + 4, 20), le16(h + 6, 20), le16(h + 8, 0x0800), le16(h + 10, e->method);
        le16(h + 12, e->time), le16(h + 14, e->date), le32(h + 16, e->crc), le32(h + 20, e->csize), le32(h + 24, e->usize);
        le16(h + 28, (uint32_t)len), le16(h + 30, 0), le16(h + 32, 0), le16(h + 34, 0), le16(h + 36, 0), le32(h + 38, 0);
        le32(h + 42, e->offset);
        out(z, h, sizeof h);
        out(z, e->name, len);
    }
    uint8_t end[22];
    le32(end, 0x06054b50), le16(end + 4, 0), le16(end + 6, 0), le16(end + 8, (uint32_t)z->n), le16(end + 10, (uint32_t)z->n);
    le32(end + 12, (uint32_t)(z->pos - start)), le32(end + 16, (uint32_t)start), le16(end + 20, 0);
    out(z, end, sizeof end);
    int closed = fclose(z->f) == 0;
    int ok = !z->failed && closed && z->n <= 0xffff;
    for (int i = 0; i < z->n; i++) free(z->e[i].name);
    free(z->e);
    free(z);
    return ok;
}
