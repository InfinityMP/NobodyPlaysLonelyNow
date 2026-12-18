// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/tests/test_zipw.c).
// zipw.c: archives read back by the updater's reader (updater/upd_zip.c), entry by entry: text that repeats, bytes
// that do not (stored), an empty entry, runs longer than a match, data past the 32 KiB window, the budget, the CRC.
//
//   $zig = "C:\Users\alcmo\tools\zig-x86_64-windows-0.15.2\zig.exe"; $s = "native\probe\src"
//   & $zig cc -target x86_64-windows-gnu -O2 -Wall -Wextra -Werror -o scratch\test_zipw.exe `
//       native\probe\tests\test_zipw.c $s\zipw.c $s\updater\upd_zip.c
//   scratch\test_zipw.exe
#undef NDEBUG   // -O2 defines it: the checks are asserts
#include "../src/product.h"
#include "../src/zipw.h"
#include "../src/updater/upd_zip.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint32_t g_seed = 12345;
static uint32_t rnd(void) { return g_seed = g_seed * 1103515245u + 12345u; }

static void roundtrip_deflate(const uint8_t *in, size_t n) {
    size_t cap = n + n / 8 + 64;
    uint8_t *packed = malloc(cap), *back = malloc(n + 1);
    size_t c = zipw_deflate(in, n, packed, cap);
    assert(c > 0);
    assert(upd_inflate(packed, c, back, n));
    assert(!memcmp(back, in, n));
    free(packed), free(back);
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : getenv("TEMP");
    char path[512];
    snprintf(path, sizeof path, "%s/" NPLN_PRODUCT_ID "-test-zipw.zip", dir ? dir : ".");

    // the data: a log (repeats), noise (stored), runs, a big text past the window
    enum { BIG = 3 << 20 };
    static char log_text[200000];
    size_t ln = 0;
    for (int i = 0; ln < sizeof log_text - 200; i++)
        ln += (size_t)snprintf(log_text + ln, sizeof log_text - ln, "[host] frametime: 60 s: %d frames, mean %d.%d fps, over 25 ms %d\n",
                               3400 + i % 97, 57 + i % 3, i % 10, i % 13);
    uint8_t *noise = malloc(70000), *runs = malloc(100000), *big = malloc(BIG);
    for (int i = 0; i < 70000; i++) noise[i] = (uint8_t)(rnd() >> 16);
    memset(runs, 'a', 100000);
    for (int i = 0; i < 100000; i += 997) runs[i] = 'b';
    for (size_t i = 0; i < BIG; i++) big[i] = (uint8_t)("abcdefghij\n"[rnd() % 11]);

    roundtrip_deflate((const uint8_t *)log_text, ln);
    roundtrip_deflate(runs, 100000);
    roundtrip_deflate(big, BIG);
    roundtrip_deflate((const uint8_t *)"x", 1);
    roundtrip_deflate((const uint8_t *)"abcabcabcabc", 12);
    roundtrip_deflate((const uint8_t *)"", 0);
    {   // every length 0..600 of a pattern with matches of every length
        uint8_t p[600];
        for (int i = 0; i < 600; i++) p[i] = (uint8_t)("aaab"[i % 4] + (i / 300));
        for (size_t n = 0; n <= 600; n += 7) roundtrip_deflate(p, n);
    }
    printf("deflate: inflated back byte for byte\n");

    ZipW *z = zipw_new(fopen(path, "wb"));
    assert(z);
    assert(zipw_add(z, "logs/game.log", log_text, ln, 1764700000, 0) == 1);
    assert(zipw_add(z, "noise.bin", noise, 70000, 1764700000, 0) == 1);
    assert(zipw_add(z, "empty.txt", "", 0, 0, 0) == 1);
    assert(zipw_add(z, "runs.txt", runs, 100000, 1764700000, 0) == 1);
    assert(zipw_add(z, "perf/run.prof.f4939", big, BIG, 1764700000, 0) == 1);
    uint64_t now = zipw_size(z);
    assert(zipw_add(z, "too-big.bin", noise, 70000, 0, now + 1000) == 2);   // over the budget: left out
    assert(zipw_size(z) == now);
    assert(zipw_add(z, "name ç.txt", "utf-8", 5, 0, now + 1000) == 1);
    assert(zipw_close(z) == 1);

    UpdZip u;
    char why[200];
    FILE *f = fopen(path, "rb");
    assert(f && upd_zip_open(&u, f, why, sizeof why));
    assert(u.n == 6 && !upd_zip_find(&u, "too-big.bin"));
    struct { const char *name; const void *data; size_t n; uint16_t method; } want[] = {
        {"logs/game.log", log_text, ln, 8}, {"noise.bin", noise, 70000, 0},       {"empty.txt", "", 0, 0},
        {"runs.txt", runs, 100000, 8},     {"perf/run.prof.f4939", big, BIG, 8}, {"name ç.txt", "utf-8", 5, 0},
    };
    for (size_t i = 0; i < sizeof want / sizeof want[0]; i++) {
        const UpdZipEntry *e = upd_zip_find(&u, want[i].name);
        assert(e && e->usize == want[i].n && e->method == want[i].method);
        uint8_t *got = upd_zip_read(&u, e, why, sizeof why);
        assert(got && !memcmp(got, want[i].data, want[i].n));
        free(got);
    }
    const UpdZipEntry *logs = upd_zip_find(&u, "logs/game.log");
    printf("zip: 6 entries read back; the log %u -> %u bytes, the big text %u -> %u\n", logs->usize, logs->csize,
           upd_zip_find(&u, "perf/run.prof.f4939")->usize, upd_zip_find(&u, "perf/run.prof.f4939")->csize);
    upd_zip_close(&u);
    remove(path);
    free(noise), free(runs), free(big);
    printf("test_zipw: OK\n");
    return 0;
}
