// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The shared account store: src/online/store.c, in a folder of the test's own (never the user's).
//
//   test_store TMPDIR
//
// Parts: the key of an origin; an account written, read, written again unchanged (the file untouched), replaced and
// signed out; the file protected (Windows: not readable as text; elsewhere mode 0600); keys of a later version kept;
// a later version read and never written; a damaged file; the lock (held: no write; given back: written); two threads
// writing at once; store_changed.
#undef NDEBUG
#include "../src/online/store.h"
#include "../src/plat.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifndef _WIN32
#include <sys/stat.h>
#endif

#define IDP "https://id.example#identity"
#define OWN "play.example:8905"

static char g_dir[600];

static StoreAccount account(const char *name, const char *pin, int consent) {
    StoreAccount a;
    memset(&a, 0, sizeof a);
    snprintf(a.name, sizeof a.name, "%s", name);
    snprintf(a.pin, sizeof a.pin, "%s", pin);
    a.consent = consent;
    return a;
}

static void fresh(const char *name) {
    char dir[700];
    snprintf(dir, sizeof dir, "%s/%s", g_dir, name);
    store_set_dir(dir);
}

// The file as text (what plat_secret gives back), into out.
static long raw_get(char *out, size_t cap) {
    char path[1100];
    assert(store_path(path, sizeof path));
    long n = plat_secret_get(path, STORE_PURPOSE, out, cap - 1);
    if (n >= 0) out[n] = 0;
    return n;
}
static void raw_set(const char *text) {
    char path[1100], dir[1100];
    assert(store_path(path, sizeof path));
    snprintf(dir, sizeof dir, "%s", path);
    *strrchr(dir, strchr(dir, '\\') ? '\\' : '/') = 0;
    assert(plat_mkdirs(dir) && plat_secret_set(path, STORE_PURPOSE, text, strlen(text)));
}

#ifdef _WIN32
static int has_bytes(const char *hay, size_t n, const char *needle) {
    size_t k = strlen(needle);
    for (size_t i = 0; i + k <= n; i++)
        if (!memcmp(hay + i, needle, k)) return 1;
    return 0;
}
#endif

static void test_key(void) {
    char a[17], b[17], c[17], d[17];
    assert(store_key("https://id.example", a) && store_key("ID.example/", b) && store_key(IDP, c) && store_key("id.example", d));
    assert(!strcmp(a, b) && !strcmp(a, c) && !strcmp(a, d) && strlen(a) == 16);
    // FNV-1a 64 of "https://id.example"
    uint64_t h = 14695981039346656037ull;
    for (const char *p = "https://id.example"; *p; p++) h = (h ^ (unsigned char)*p) * 1099511628211ull;
    char want[17];
    snprintf(want, sizeof want, "%016llx", (unsigned long long)h);
    assert(!strcmp(a, want));
    assert(store_key(OWN, b) && strcmp(a, b));
    assert(!store_key("", a) && !store_key(NULL, a) && !a[0]);
    // Infinity's Identity Provider under its new name keeps the accounts saved under its first one
    assert(store_key("https://id.anarqz.dev", a) && store_key("https://id.infinitymp.dev", b) && !strcmp(a, b));
    assert(store_key("ID.InfinityMP.dev/", c) && !strcmp(a, c));
    assert(store_key("https://id.infinitymp.dev:8443", d) && strcmp(a, d));   // another port is another server
}

static void test_accounts(void) {
    fresh("accounts");
    StoreAccount got, a = account("Racer_7", "123456", 1);
    snprintf(a.privacy, sizeof a.privacy, "%s", "ab12");
    assert(store_get(IDP, &got) == 0 && !got.name[0]);   // no file yet: an empty store
    assert(store_changed() == 1 && store_changed() == 0);
    assert(store_put(IDP, &a) == 1 && store_changed() == 1);
    assert(store_get(IDP, &got) == 1 && !strcmp(got.name, "Racer_7") && !strcmp(got.pin, "123456") && got.consent);
    assert(!strcmp(got.privacy, "ab12") && got.updated > 0 && !got.out);
    assert(store_get("https://id.example", &got) == 1);   // tagged or not: one origin
    assert(store_get(OWN, &got) == 0);                     // another origin: nothing

    // the same again: nothing written
    assert(store_put(IDP, &a) == 1 && store_changed() == 0);

    // the file: protected, and in the form store.h says
    char text[STORE_MAX + 1];
    char path[1100];
    assert(store_path(path, sizeof path));
    long n = plat_read_file(path, text, sizeof text - 1);
    assert(n > 0);
    text[n] = 0;
#ifdef _WIN32
    assert(!has_bytes(text, (size_t)n, "123456") && !has_bytes(text, (size_t)n, "Racer_7"));   // not readable as text
#else
    struct stat st;
    assert(!stat(path, &st) && (st.st_mode & 0777) == 0600);
#endif
    assert(raw_get(text, sizeof text) > 0 && !strncmp(text, "v=1\n", 4) && strstr(text, "rev=1\n"));
    char k[17], line[100];
    assert(store_key(IDP, k));
    snprintf(line, sizeof line, "acct.%s.origin=https://id.example\n", k);
    assert(strstr(text, line));
    snprintf(line, sizeof line, "acct.%s.identity=1\n", k);
    assert(strstr(text, line));
    snprintf(line, sizeof line, "acct.%s.name=Racer_7\n", k);
    assert(strstr(text, line));

    // another gamertag at that origin: one account per origin, the new one
    StoreAccount b = account("Luz", "333333", 0);
    assert(store_put(IDP, &b) == 1 && store_get(IDP, &got) == 1 && !strcmp(got.name, "Luz") && !got.consent && !got.privacy[0]);

    // signed out: only the gamertag the store holds
    assert(store_remove(IDP, "Racer_7") == 1 && store_get(IDP, &got) == 1 && !strcmp(got.name, "Luz"));
    assert(store_remove(IDP, "luz") == 1 && store_get(IDP, &got) == 0 && got.out > 0 && !strcmp(got.out_name, "luz"));
    store_changed();
    assert(store_remove(IDP, "Luz") == 1 && store_changed() == 0);   // gone already: nothing written
    assert(store_put(IDP, &a) == 1 && store_get(IDP, &got) == 1 && !got.out && !got.out_name[0]);   // back
    assert(!store_put(IDP, &(StoreAccount){0}) && !store_remove(IDP, "x"));   // no account, no gamertag
    assert(!store_read_only());
}

static void test_versions(void) {
    char text[STORE_MAX + 1], k[17], body[600];
    StoreAccount got, a = account("Racer_7", "123456", 0);
    assert(store_key(IDP, k));

    // keys this version does not know stay
    fresh("later-keys");
    snprintf(body, sizeof body, "v=1\nrev=7\n# a comment\nfuture.thing=keep me\nacct.%s.name=Racer_7\nacct.%s.pin=123456\nacct.%s.device=tok\n", k, k, k);
    raw_set(body);
    assert(store_get(IDP, &got) == 1 && !strcmp(got.name, "Racer_7"));
    assert(store_put(IDP, &(StoreAccount){.name = "Luz", .pin = "333333"}) == 1);
    assert(raw_get(text, sizeof text) > 0 && strstr(text, "future.thing=keep me\n") && strstr(text, "rev=8\n"));
    char dev[80];
    snprintf(dev, sizeof dev, "acct.%s.device=tok\n", k);
    assert(strstr(text, dev));

    // a later version: read, never written
    fresh("later-version");
    snprintf(body, sizeof body, "v=2\nacct.%s.name=Racer_7\nacct.%s.pin=123456\n", k, k);
    raw_set(body);
    assert(store_get(IDP, &got) == 1 && store_read_only());
    assert(store_put(IDP, &a) == 1);   // holds it already: nothing to write
    assert(store_put(IDP, &(StoreAccount){.name = "Luz", .pin = "333333"}) == 0 && store_remove(IDP, "Racer_7") == 0);
    assert(raw_get(text, sizeof text) > 0 && !strncmp(text, "v=2\n", 4) && strstr(text, "Racer_7"));

    // damaged: unreadable, and so not written over
    fresh("damaged");
    raw_set("this is not a store\n");
    assert(store_get(IDP, &got) == -1 && store_put(IDP, &a) == 0);
    fresh("crlf");
    snprintf(body, sizeof body, "\xEF\xBB\xBFv=1\r\nacct.%s.name=Racer_7\r\nacct.%s.pin=123456\r\n", k, k);
    raw_set(body);
    assert(store_get(IDP, &got) == 1 && !strcmp(got.pin, "123456"));
}

static void test_lock(void) {
    fresh("lock");
    StoreAccount got, a = account("Racer_7", "123456", 1);
    assert(store_put(IDP, &a) == 1);
    char path[1100], lock[1100];
    assert(store_path(path, sizeof path));
    snprintf(lock, sizeof lock, "%s", path);
    strcpy(strrchr(lock, '.'), ".lock");
    assert(plat_lock_file(lock) == 1 && plat_lock_file(lock) == 0);   // another process holds it
    uint64_t t0 = plat_ms();
    assert(store_put(IDP, &(StoreAccount){.name = "Luz", .pin = "333333"}) == 0);   // no write while it is held
    assert(plat_ms() - t0 >= 1500 && plat_ms() - t0 < 10000);
    assert(store_get(IDP, &got) == 1 && !strcmp(got.name, "Racer_7"));   // reading takes no lock
    assert(plat_remove(lock));
    assert(store_put(IDP, &(StoreAccount){.name = "Luz", .pin = "333333"}) == 1 && plat_lock_file(lock) == 1);
    plat_remove(lock);
}

// two writers at once, as two games: every write lands, and the file stays whole
static volatile int g_left;
static void writer(void *arg) {
    const char *origin = arg;
    for (int i = 0; i < 40; i++) {
        char pin[8];
        snprintf(pin, sizeof pin, "%06d", i);
        StoreAccount a = account("Racer_7", pin, i & 1);
        assert(store_put(origin, &a) == 1);
    }
    plat_add(&g_left, -1);
}
static void test_two_writers(void) {
    fresh("two");
    g_left = 2;
    assert(plat_thread_start(writer, IDP) && plat_thread_start(writer, OWN));
    for (uint64_t until = plat_ms() + 60000; plat_load(&g_left) && plat_ms() < until;) plat_sleep_ms(5);
    assert(!plat_load(&g_left));
    StoreAccount got;
    assert(store_get(IDP, &got) == 1 && !strcmp(got.pin, "000039"));
    assert(store_get(OWN, &got) == 1 && !strcmp(got.pin, "000039"));
    char text[STORE_MAX + 1];
    assert(raw_get(text, sizeof text) > 0 && strstr(text, "rev=80\n"));
}

int main(int argc, char **argv) {
    assert(argc == 2);
    snprintf(g_dir, sizeof g_dir, "%s", argv[1]);
    test_key();
    test_accounts();
    test_versions();
    test_lock();
    test_two_writers();
    printf("test_store: ok\n");
    return 0;
}
