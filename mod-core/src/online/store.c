// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The shared account store: see store.h. The core's worker only (and tests), so the statics need no lock.
#include "store.h"

#include "../plat.h"

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { LINES_MAX = 512, KEY_CAP = 64, VALUE_CAP = 1024, LOCK_STALE_MS = 10000, LOCK_TRIES = 40, TRY_MS = 50 };

static char g_dir[1024];             // store_set_dir's; "" the user's own
static uint64_t g_seen_ms, g_seen_size;
static int g_seen, g_read_only;

#ifdef _WIN32
#define STORE_APP "Infinity"
#define SEP "\\"
#else
#define STORE_APP "infinity"
#define SEP "/"
#endif

void store_set_dir(const char *dir) {
    snprintf(g_dir, sizeof g_dir, "%s", dir ? dir : "");
    g_seen = 0, g_read_only = 0;
}

static int dir_of(char *out, size_t cap) {
    if (!g_dir[0]) return plat_config_dir(out, cap, STORE_APP);
    size_t n = strlen(g_dir);
    int ends = g_dir[n - 1] == '/' || g_dir[n - 1] == '\\';
    return snprintf(out, cap, "%s%s", g_dir, ends ? "" : SEP) < (int)cap;
}

static int file_in(const char *name, char *out, size_t cap) {
    char dir[1024];
    return dir_of(dir, sizeof dir) && snprintf(out, cap, "%s%s", dir, name) < (int)cap;
}

int store_path(char *out, size_t cap) { return file_in("accounts.dat", out, cap); }

// Other names of one Identity Provider, and the name its accounts were first kept under: an account saved under one
// is the same account under the other, so a server that names the new one finds what the old one saved.
static const char *const kSameIdp[][2] = {
    {"https://id.infinitymp.dev", "https://id.anarqz.dev"},
};

static int same_ci(const char *a, const char *b) {
    for (; *a && tolower((unsigned char)*a) == tolower((unsigned char)*b); a++, b++) {}
    return tolower((unsigned char)*a) == tolower((unsigned char)*b);
}

int store_key(const char *accounts, char out[17]) {
    char untagged[300], base[300];
    out[0] = 0;
    if (!accounts || !*accounts) return 0;
    seatapi_untag(accounts, untagged, sizeof untagged);
    if (!seatapi_base(untagged, base, sizeof base)) return 0;
    const char *named = base;
    for (size_t i = 0; i < sizeof kSameIdp / sizeof kSameIdp[0]; i++)
        if (same_ci(base, kSameIdp[i][0])) named = kSameIdp[i][1];
    uint64_t h = 14695981039346656037ull;   // FNV-1a
    for (const char *p = named; *p; p++) h = (h ^ (uint64_t)(unsigned char)tolower((unsigned char)*p)) * 1099511628211ull;
    snprintf(out, 17, "%016llx", (unsigned long long)h);
    return 1;
}

// ---- the text
typedef struct Line { char key[KEY_CAP], value[VALUE_CAP]; } Line;
typedef struct Doc { int n, version; Line lines[LINES_MAX]; } Doc;

static const char *doc_get(const Doc *d, const char *key) {
    for (int i = 0; i < d->n; i++)
        if (!strcmp(d->lines[i].key, key)) return d->lines[i].value;
    return NULL;
}

// value NULL or "": the key goes. 0 when it does not fit.
static int doc_set(Doc *d, const char *key, const char *value) {
    int at = -1;
    for (int i = 0; i < d->n && at < 0; i++)
        if (!strcmp(d->lines[i].key, key)) at = i;
    if (!value || !*value) {
        if (at >= 0) memmove(&d->lines[at], &d->lines[at + 1], (size_t)(d->n - at - 1) * sizeof d->lines[0]), d->n--;
        return 1;
    }
    if (strlen(key) >= KEY_CAP || strlen(value) >= VALUE_CAP) return 0;
    if (at < 0) {
        if (d->n == LINES_MAX) return 0;
        at = d->n++;
        snprintf(d->lines[at].key, KEY_CAP, "%s", key);
    }
    snprintf(d->lines[at].value, VALUE_CAP, "%s", value);
    return 1;
}

// 1 parsed; 0 not a store (no v line first, a line without '=').
static int doc_parse(Doc *d, char *text, size_t len) {
    d->n = 0, d->version = 0;
    text[len] = 0;
    if (len >= 3 && (unsigned char)text[0] == 0xEF && (unsigned char)text[1] == 0xBB && (unsigned char)text[2] == 0xBF) text += 3;
    int first = 1;
    for (char *line = text, *next; line && *line; line = next) {
        next = strchr(line, '\n');
        if (next) *next++ = 0;
        size_t n = strlen(line);
        if (n && line[n - 1] == '\r') line[--n] = 0;
        if (!n || line[0] == '#') continue;
        char *eq = strchr(line, '=');
        if (!eq || eq == line) return 0;
        *eq = 0;
        if (first) {
            if (strcmp(line, "v")) return 0;
            d->version = atoi(eq + 1);
            if (d->version < 1) return 0;
            first = 0;
            continue;
        }
        if (strlen(line) >= KEY_CAP || strlen(eq + 1) >= VALUE_CAP || d->n == LINES_MAX) continue;   // never ours
        doc_set(d, line, eq + 1);
    }
    return !first;
}

static size_t doc_text(const Doc *d, char *out, size_t cap) {
    size_t n = (size_t)snprintf(out, cap, "v=%d\n", d->version > STORE_VERSION ? d->version : STORE_VERSION);
    for (int i = 0; i < d->n && n < cap; i++) n += (size_t)snprintf(out + n, cap - n, "%s=%s\n", d->lines[i].key, d->lines[i].value);
    return n < cap ? n : 0;
}

// 1 read (an absent file is an empty store), -1 there and unreadable.
static int doc_load(Doc *d) {
    char path[1100];
    d->n = 0, d->version = STORE_VERSION;
    if (!store_path(path, sizeof path)) return -1;
    if (!plat_file_stamp(path, NULL, NULL)) return 1;
    char *buf = malloc(STORE_MAX + 1);
    if (!buf) return -1;
    int ok = 0;
    for (int tries = 0; tries < 2 && !ok; tries++) {   // a rename at that very moment: once more
        if (tries) plat_sleep_ms(TRY_MS);
        long got = plat_secret_get(path, STORE_PURPOSE, buf, STORE_MAX);
        ok = got > 0 && doc_parse(d, buf, (size_t)got);
        if (!ok && !plat_file_stamp(path, NULL, NULL)) ok = 1, d->n = 0, d->version = STORE_VERSION;   // gone meanwhile
    }
    memset(buf, 0, STORE_MAX + 1);
    free(buf);
    if (ok) g_read_only = d->version > STORE_VERSION;
    return ok ? 1 : -1;
}

static int lock_take(char *lock, size_t cap) {
    if (!file_in("accounts.lock", lock, cap)) return 0;
    for (int i = 0; i < LOCK_TRIES; i++) {
        int got = plat_lock_file(lock);
        if (got == 1) return 1;
        if (got < 0) return 0;
        uint64_t at = 0;
        int64_t now[2];
        plat_realtime(now);
        if (plat_file_stamp(lock, &at, NULL) && (uint64_t)now[0] * 1000u > at + LOCK_STALE_MS) {
            plat_remove(lock);   // left behind by a process that ended while it held it
            continue;
        }
        plat_sleep_ms(TRY_MS);
    }
    return 0;
}

// Read, change (edit returns 1 for a change, 0 for none, -1 to give up), write: under the lock. 1 written or nothing
// to change; 0 not written.
typedef int (*DocEdit)(Doc *d, void *arg);
static int doc_change(DocEdit edit, void *arg) {
    char dir[1024], path[1100], lock[1100];
    if (!dir_of(dir, sizeof dir) || !store_path(path, sizeof path) || !plat_mkdirs(dir)) return 0;
    if (!lock_take(lock, sizeof lock)) return 0;
    Doc *d = malloc(sizeof *d);
    char *text = d ? malloc(STORE_MAX) : NULL;
    int done = 0;
    if (d && text && doc_load(d) == 1) {
        int e = edit(d, arg);
        if (e == 0) done = 1;
        else if (e > 0 && !g_read_only) {
            const char *rev = doc_get(d, "rev");
            char next[24];
            snprintf(next, sizeof next, "%lld", (rev ? atoll(rev) : 0) + 1);
            doc_set(d, "rev", next);
            size_t n = doc_text(d, text, STORE_MAX);
            for (int tries = 0; n && tries < 5 && !done; tries++) {   // a reader holding the file a moment
                if (tries) plat_sleep_ms(TRY_MS);
                done = plat_secret_set(path, STORE_PURPOSE, text, n);
            }
            memset(text, 0, STORE_MAX);
        }
    }
    if (d) memset(d, 0, sizeof *d);
    free(text);
    free(d);
    plat_remove(lock);
    return done;
}

// ---- accounts
static void field(const char *k, const char *name, char *out, size_t cap) { snprintf(out, cap, "acct.%s.%s", k, name); }

static const char *acct_get(const Doc *d, const char *k, const char *name) {
    char key[KEY_CAP];
    field(k, name, key, sizeof key);
    const char *v = doc_get(d, key);
    return v ? v : "";
}

static void acct_set(Doc *d, const char *k, const char *name, const char *value) {
    char key[KEY_CAP];
    field(k, name, key, sizeof key);
    doc_set(d, key, value);
}

static int same_name(const char *a, const char *b) {
    for (; *a && *b; a++, b++)
        if (tolower((unsigned char)*a) != tolower((unsigned char)*b)) return 0;
    return *a == *b;
}

static void read_account(const Doc *d, const char *k, StoreAccount *out) {
    memset(out, 0, sizeof *out);
    snprintf(out->name, sizeof out->name, "%s", acct_get(d, k, "name"));
    snprintf(out->pin, sizeof out->pin, "%s", acct_get(d, k, "pin"));
    out->consent = !strcmp(acct_get(d, k, "consent"), "1");
    snprintf(out->privacy, sizeof out->privacy, "%s", acct_get(d, k, "privacy"));
    out->discord = !strcmp(acct_get(d, k, "discord"), "1");
    out->updated = atoll(acct_get(d, k, "updated"));
    out->out = atoll(acct_get(d, k, "out"));
    snprintf(out->out_name, sizeof out->out_name, "%s", acct_get(d, k, "out_name"));
}

static int has_account(const StoreAccount *a) { return seatapi_name_ok(a->name) && seatapi_pin_ok(a->pin); }

int store_get(const char *accounts, StoreAccount *out) {
    char k[17];
    memset(out, 0, sizeof *out);
    if (!store_key(accounts, k)) return 0;
    Doc *d = malloc(sizeof *d);
    if (!d) return -1;
    int got = doc_load(d);
    if (got == 1) {
        read_account(d, k, out);
        got = has_account(out);
        if (!got) out->name[0] = out->pin[0] = 0;
    }
    memset(d, 0, sizeof *d);
    free(d);
    return got;
}

static long long now_s(void) {
    int64_t t[2];
    plat_realtime(t);
    return (long long)t[0];
}

typedef struct Put { const char *accounts; const StoreAccount *a; char k[17]; } Put;
static int put_edit(Doc *d, void *arg) {
    const Put *p = arg;
    StoreAccount was;
    read_account(d, p->k, &was);
    if (has_account(&was) && !strcmp(was.name, p->a->name) && !strcmp(was.pin, p->a->pin) && was.consent == (p->a->consent != 0) &&
        !strcmp(was.privacy, p->a->privacy) && was.discord == (p->a->discord != 0))
        return 0;
    char origin[300], untagged[300], when[24];
    seatapi_untag(p->accounts, untagged, sizeof untagged);
    if (!seatapi_base(untagged, origin, sizeof origin)) return -1;
    snprintf(when, sizeof when, "%lld", now_s());
    acct_set(d, p->k, "origin", origin);
    acct_set(d, p->k, "identity", seatapi_is_identity(p->accounts) ? "1" : NULL);
    acct_set(d, p->k, "name", p->a->name);
    acct_set(d, p->k, "pin", p->a->pin);
    acct_set(d, p->k, "consent", p->a->consent ? "1" : "0");
    acct_set(d, p->k, "privacy", p->a->privacy);
    acct_set(d, p->k, "discord", p->a->discord ? "1" : NULL);
    acct_set(d, p->k, "updated", when);
    acct_set(d, p->k, "out", NULL);
    acct_set(d, p->k, "out_name", NULL);
    return 1;
}

int store_put(const char *accounts, const StoreAccount *a) {
    Put p = {accounts, a, ""};
    if (!a || !has_account(a) || !store_key(accounts, p.k)) return 0;
    return doc_change(put_edit, &p);
}

typedef struct Remove { const char *name; char k[17]; } Remove;
static int remove_edit(Doc *d, void *arg) {
    const Remove *r = arg;
    StoreAccount was;
    read_account(d, r->k, &was);
    if (has_account(&was) && !same_name(was.name, r->name)) return 0;   // another account is the one now
    if (!has_account(&was) && was.out && same_name(was.out_name, r->name)) return 0;   // gone already
    char when[24];
    snprintf(when, sizeof when, "%lld", now_s());
    acct_set(d, r->k, "name", NULL);
    acct_set(d, r->k, "pin", NULL);
    acct_set(d, r->k, "consent", NULL);
    acct_set(d, r->k, "privacy", NULL);
    acct_set(d, r->k, "discord", NULL);
    acct_set(d, r->k, "updated", when);
    acct_set(d, r->k, "out", when);
    acct_set(d, r->k, "out_name", r->name);
    return 1;
}

int store_remove(const char *accounts, const char *name) {
    Remove r = {name, ""};
    if (!name || !seatapi_name_ok(name) || !store_key(accounts, r.k)) return 0;
    return doc_change(remove_edit, &r);
}

int store_changed(void) {
    char path[1100];
    uint64_t ms = 0, size = 0;
    if (!store_path(path, sizeof path)) return 0;
    plat_file_stamp(path, &ms, &size);
    int changed = !g_seen || ms != g_seen_ms || size != g_seen_size;
    g_seen = 1, g_seen_ms = ms, g_seen_size = size;
    return changed;
}

int store_read_only(void) { return g_read_only; }
