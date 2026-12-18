// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_zip.c).
// See upd_zip.h.
#ifndef _WIN32
#define _FILE_OFFSET_BITS 64
#endif
#include "upd_zip.h"

#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#define fseek64 _fseeki64
#define ftell64 _ftelli64
#else
#define fseek64 fseeko
#define ftell64 ftello
#endif

static int fail(char *why, size_t cap, const char *text) {
    if (why && cap) snprintf(why, cap, "%s", text);
    return 0;
}

static uint16_t le16(const uint8_t *p) { return (uint16_t)(p[0] | p[1] << 8); }
static uint32_t le32(const uint8_t *p) { return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }

uint32_t upd_crc32(uint32_t crc, const void *data, size_t n) {
    static uint32_t table[256];
    if (!table[1]) {
        for (uint32_t i = 0; i < 256; i++) {
            uint32_t c = i;
            for (int k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
            table[i] = c;
        }
    }
    const uint8_t *p = data;
    crc = ~crc;
    for (size_t i = 0; i < n; i++) crc = table[(crc ^ p[i]) & 0xff] ^ (crc >> 8);
    return ~crc;
}

int upd_zip_name_ok(const char *name) {
    if (!name[0] || name[0] == '/') return 0;
    const char *part = name;
    for (const char *p = name;; p++) {
        unsigned char c = (unsigned char)*p;
        if (c == '/' || c == 0) {
            size_t len = (size_t)(p - part);
            if (len == 0 && c == '/') return 0;                               // "a//b"
            if (len == 1 && part[0] == '.') return 0;
            if (len == 2 && part[0] == '.' && part[1] == '.') return 0;
            if (c == 0) return 1;
            part = p + 1;
            if (!*part) return 1;                                             // a folder's entry: "a/"
            continue;
        }
        if (c < 0x20 || c == 0x7f || c == '\\' || c == ':') return 0;
    }
}

// ---- inflate (RFC 1951)
typedef struct {
    const uint8_t *in;
    size_t in_n, in_at;
    uint8_t *out;
    size_t out_n, out_at;
    uint32_t bitbuf;
    int bitcnt;
    int bad;
} Inflate;

static int bits(Inflate *s, int need) {
    uint32_t val = s->bitbuf;
    while (s->bitcnt < need) {
        if (s->in_at == s->in_n) {
            s->bad = 1;
            return 0;
        }
        val |= (uint32_t)s->in[s->in_at++] << s->bitcnt;
        s->bitcnt += 8;
    }
    s->bitbuf = val >> need;
    s->bitcnt -= need;
    return (int)(val & ((1u << need) - 1));
}

enum { MAXBITS = 15, MAXLCODES = 286, MAXDCODES = 30, FIXLCODES = 288 };
typedef struct { short count[MAXBITS + 1]; short symbol[FIXLCODES]; } Huffman;

// The canonical code of n lengths. 0 complete, negative over-subscribed, positive incomplete.
static int construct(Huffman *h, const short *length, int n) {
    short offs[MAXBITS + 1];
    for (int len = 0; len <= MAXBITS; len++) h->count[len] = 0;
    for (int sym = 0; sym < n; sym++) h->count[length[sym]]++;
    if (h->count[0] == n) return 0;
    int left = 1;
    for (int len = 1; len <= MAXBITS; len++) {
        left <<= 1;
        left -= h->count[len];
        if (left < 0) return left;
    }
    offs[1] = 0;
    for (int len = 1; len < MAXBITS; len++) offs[len + 1] = (short)(offs[len] + h->count[len]);
    for (int sym = 0; sym < n; sym++)
        if (length[sym] != 0) h->symbol[offs[length[sym]]++] = (short)sym;
    return left;
}

static int decode(Inflate *s, const Huffman *h) {
    int code = 0, first = 0, index = 0;
    for (int len = 1; len <= MAXBITS; len++) {
        code |= bits(s, 1);
        if (s->bad) return -1;
        int count = h->count[len];
        if (code - count < first) return h->symbol[index + (code - first)];
        index += count;
        first += count;
        first <<= 1;
        code <<= 1;
    }
    s->bad = 1;
    return -1;
}

static int codes(Inflate *s, const Huffman *lencode, const Huffman *distcode) {
    static const short lens[29] = {3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
    static const short lext[29] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
    static const short dists[30] = {1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
    static const short dext[30] = {0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};
    for (;;) {
        int symbol = decode(s, lencode);
        if (symbol < 0) return 0;
        if (symbol < 256) {
            if (s->out_at == s->out_n) return 0;
            s->out[s->out_at++] = (uint8_t)symbol;
        } else if (symbol == 256) {
            return 1;
        } else {
            symbol -= 257;
            if (symbol >= 29) return 0;
            size_t len = (size_t)lens[symbol] + (size_t)bits(s, lext[symbol]);
            symbol = decode(s, distcode);
            if (symbol < 0 || symbol >= 30) return 0;
            size_t dist = (size_t)dists[symbol] + (size_t)bits(s, dext[symbol]);
            if (s->bad || dist > s->out_at || len > s->out_n - s->out_at) return 0;
            for (; len; len--, s->out_at++) s->out[s->out_at] = s->out[s->out_at - dist];
        }
    }
}

static int stored(Inflate *s) {
    s->bitbuf = 0, s->bitcnt = 0;
    if (s->in_n - s->in_at < 4) return 0;
    unsigned len = le16(s->in + s->in_at), nlen = le16(s->in + s->in_at + 2);
    s->in_at += 4;
    if (len != (~nlen & 0xffff) || len > s->in_n - s->in_at || len > s->out_n - s->out_at) return 0;
    memcpy(s->out + s->out_at, s->in + s->in_at, len);
    s->in_at += len, s->out_at += len;
    return 1;
}

static int fixed(Inflate *s) {
    static Huffman lencode, distcode;
    static int built;
    if (!built) {
        short lengths[FIXLCODES];
        int sym = 0;
        for (; sym < 144; sym++) lengths[sym] = 8;
        for (; sym < 256; sym++) lengths[sym] = 9;
        for (; sym < 280; sym++) lengths[sym] = 7;
        for (; sym < FIXLCODES; sym++) lengths[sym] = 8;
        construct(&lencode, lengths, FIXLCODES);
        for (sym = 0; sym < MAXDCODES; sym++) lengths[sym] = 5;
        construct(&distcode, lengths, MAXDCODES);
        built = 1;
    }
    return codes(s, &lencode, &distcode);
}

static int dynamic(Inflate *s) {
    static const short order[19] = {16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15};
    short lengths[MAXLCODES + MAXDCODES];
    Huffman lencode, distcode;
    int nlen = bits(s, 5) + 257, ndist = bits(s, 5) + 1, ncode = bits(s, 4) + 4;
    if (s->bad || nlen > MAXLCODES || ndist > MAXDCODES) return 0;
    int index = 0;
    for (; index < ncode; index++) lengths[order[index]] = (short)bits(s, 3);
    for (; index < 19; index++) lengths[order[index]] = 0;
    if (s->bad || construct(&lencode, lengths, 19) != 0) return 0;
    index = 0;
    while (index < nlen + ndist) {
        int symbol = decode(s, &lencode);
        if (symbol < 0) return 0;
        if (symbol < 16) {
            lengths[index++] = (short)symbol;
            continue;
        }
        int len = 0, repeat;
        if (symbol == 16) {
            if (index == 0) return 0;
            len = lengths[index - 1];
            repeat = 3 + bits(s, 2);
        } else if (symbol == 17) {
            repeat = 3 + bits(s, 3);
        } else {
            repeat = 11 + bits(s, 7);
        }
        if (s->bad || index + repeat > nlen + ndist) return 0;
        while (repeat--) lengths[index++] = (short)len;
    }
    if (lengths[256] == 0) return 0;   // no end of block
    int err = construct(&lencode, lengths, nlen);
    if (err < 0 || (err > 0 && nlen != lencode.count[0] + lencode.count[1])) return 0;   // incomplete: only a single code
    err = construct(&distcode, lengths + nlen, ndist);
    if (err < 0 || (err > 0 && ndist != distcode.count[0] + distcode.count[1])) return 0;
    return codes(s, &lencode, &distcode);
}

int upd_inflate(const uint8_t *in, size_t n, uint8_t *out, size_t out_n) {
    Inflate s = {.in = in, .in_n = n, .out = out, .out_n = out_n};
    for (;;) {
        int last = bits(&s, 1), type = bits(&s, 2);
        if (s.bad) return 0;
        int ok = type == 0 ? stored(&s) : type == 1 ? fixed(&s) : type == 2 ? dynamic(&s) : 0;
        if (!ok || s.bad) return 0;
        if (last) break;
    }
    return s.out_at == out_n;
}

// ---- the archive
static int read_at(UpdZip *z, uint64_t at, void *buf, size_t n) {
    if (at > z->size || n > z->size - at) return 0;
    if (fseek64(z->f, (long long)at, SEEK_SET)) return 0;
    return fread(buf, 1, n, z->f) == n;
}

void upd_zip_close(UpdZip *z) {
    if (z->f) fclose(z->f);
    free(z->e);
    free(z->names);
    memset(z, 0, sizeof *z);
}

int upd_zip_open(UpdZip *z, FILE *f, char *why, size_t why_cap) {
    memset(z, 0, sizeof *z);
    z->f = f;
    uint8_t *dir = NULL;
    const char *bad = NULL;
    if (fseek64(f, 0, SEEK_END)) bad = "the zip cannot be read";
    long long size = bad ? 0 : ftell64(f);
    if (!bad && size < 22) bad = "not a zip";
    if (!bad) {
        z->size = (uint64_t)size;
        // the end record: in the last 22 + 65535 bytes, the last one whose comment ends with the file
        uint8_t tail[22 + 65535];
        size_t span = z->size < sizeof tail ? (size_t)z->size : sizeof tail;
        long found = -1;
        if (!read_at(z, z->size - span, tail, span)) bad = "the zip cannot be read";
        for (long i = (long)span - 22; !bad && i >= 0; i--) {
            if (le32(tail + i) == 0x06054b50u && (size_t)i + 22 + le16(tail + i + 20) == span) {
                found = i;
                break;
            }
        }
        if (!bad && found < 0) bad = "not a zip";
        if (!bad) {
            const uint8_t *e = tail + found;
            unsigned total = le16(e + 10);
            uint32_t dir_size = le32(e + 12), dir_at = le32(e + 16);
            if (le16(e + 4) || le16(e + 6) || le16(e + 8) != total || total == 0xffff || dir_size == 0xffffffffu || dir_at == 0xffffffffu)
                bad = "a zip in several parts or zip64: not supported";
            else if (dir_at > z->size || dir_size > z->size - dir_at) bad = "the zip is cut short";
            else if (!(dir = malloc(dir_size + 1)) || !(z->e = calloc(total + 1, sizeof *z->e)) || !(z->names = malloc(dir_size + total + 1)))
                bad = "out of memory";
            else if (!read_at(z, dir_at, dir, dir_size)) bad = "the zip cannot be read";
            size_t at = 0, names_at = 0;
            for (unsigned i = 0; !bad && i < total; i++) {
                if (dir_size - at < 46 || le32(dir + at) != 0x02014b50u) {
                    bad = "the zip's directory is damaged";
                    break;
                }
                const uint8_t *c = dir + at;
                size_t name_n = le16(c + 28), extra_n = le16(c + 30), comment_n = le16(c + 32);
                if (dir_size - at - 46 < name_n + extra_n + comment_n) {
                    bad = "the zip's directory is damaged";
                    break;
                }
                UpdZipEntry *en = &z->e[z->n];
                en->name = z->names + names_at;
                memcpy(en->name, c + 46, name_n);
                en->name[name_n] = 0;
                names_at += name_n + 1;
                en->flags = le16(c + 8), en->method = le16(c + 10);
                en->crc = le32(c + 16), en->csize = le32(c + 20), en->usize = le32(c + 24), en->offset = le32(c + 42);
                en->mode = (c[5] == 3) ? le32(c + 38) >> 16 : 0;   // "version made by": 3 is Unix
                if (strlen(en->name) != name_n || !upd_zip_name_ok(en->name)) bad = "the zip holds an unsafe file name";
                else if (en->csize == 0xffffffffu || en->usize == 0xffffffffu || en->offset == 0xffffffffu) bad = "zip64: not supported";
                else if (en->flags & 1) bad = "the zip is encrypted";
                else if (en->method != 0 && en->method != 8) bad = "the zip uses a compression this updater does not read";
                else if (en->usize > UPD_ZIP_MAX_FILE) bad = "the zip holds a file that is too large";
                z->n++;
                at += 46 + name_n + extra_n + comment_n;
            }
        }
    }
    free(dir);
    if (bad) {
        upd_zip_close(z);
        return fail(why, why_cap, bad);
    }
    return 1;
}

const UpdZipEntry *upd_zip_find(const UpdZip *z, const char *name) {
    for (int i = 0; i < z->n; i++)
        if (!strcmp(z->e[i].name, name)) return &z->e[i];
    return NULL;
}

uint8_t *upd_zip_read(UpdZip *z, const UpdZipEntry *e, char *why, size_t why_cap) {
    uint8_t local[30];
    if (!read_at(z, e->offset, local, 30) || le32(local) != 0x04034b50u) return fail(why, why_cap, "the zip is damaged (an entry's header)"), NULL;
    uint64_t data = (uint64_t)e->offset + 30 + le16(local + 26) + le16(local + 28);
    uint8_t *out = malloc((size_t)e->usize + 1), *in = NULL;
    const char *bad = NULL;
    if (!out) bad = "out of memory";
    else if (e->method == 0) {
        if (e->csize != e->usize || !read_at(z, data, out, e->usize)) bad = "the zip is damaged (an entry's data)";
    } else {
        if (!(in = malloc((size_t)e->csize + 1))) bad = "out of memory";
        else if (!read_at(z, data, in, e->csize) || !upd_inflate(in, e->csize, out, e->usize)) bad = "the zip is damaged (an entry's data)";
    }
    if (!bad && upd_crc32(0, out, e->usize) != e->crc) bad = "the zip is damaged (a checksum)";
    free(in);
    if (bad) {
        free(out);
        return fail(why, why_cap, bad), NULL;
    }
    return out;
}
