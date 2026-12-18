// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/tests/test_servers.c).
// The server list: src/online/servers.c. Never the real beholder or a real server: tests/fake_beholder.py
// listens on 127.0.0.1.
//
//   test_servers PORTFILE_A PORTFILE_B TMPDIR      (A: 7 servers 150 ms apart; B: 60 servers at once)
//
// Parts:
//   - the rules, with no state (the launcher's ServerListTests: order, the window of 5, hidden, the bound of 50 measured,
//     show-closest off) and the reader of the beholder's list, the address rules, the hidden file;
//   - the module against fake A: the listing, the cache file, the latency median and the ranking by it, hiding and
//     showing (saved in a file, only the server that took a place measured), the server in use, "closest" off (nothing
//     contacted), a beholder that fails, answers junk or too much, the four kinds of typed address, selection;
//   - the module against fake B: 60 listed, 51 contacted (the first 50 and the one the player has a profile on);
//   - the pages: Options > Servers and the page hidden-servers built over the fake extension, the player's events
//     coming back, and the game's host (everything disabled, nothing contacted, nothing selected).
#undef NDEBUG
#include "../src/product.h"
#include "../src/online/core.h"
#include "../src/online/servers.h"
#include "../src/plat.h"
#include "../src/plat_http.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WAIT(cond)                                               \
    do {                                                         \
        uint64_t until_ = plat_ms() + 30000;                     \
        while (!(cond)) {                                        \
            assert(plat_ms() < until_ && "timed out: " #cond);   \
            plat_sleep_ms(5);                                    \
        }                                                        \
    } while (0)

#define EXPECT_TEXT(got, want)                                                                  \
    do {                                                                                        \
        if (strcmp((got), (want))) {                                                            \
            fprintf(stderr, "%s:%d: got\n%s\nwanted\n%s\n", __FILE__, __LINE__, (got), (want)); \
            assert(!"the text differs");                                                        \
        }                                                                                       \
    } while (0)

// ================================================================ the rules
static ServerEntry mk(const char *name, int latency, int online, const char *key) {
    ServerEntry e;
    memset(&e, 0, sizeof e);
    snprintf(e.name, sizeof e.name, "%s", name);
    char lower[64];
    size_t i = 0;
    for (; name[i] && i + 1 < sizeof lower; i++) lower[i] = (char)(name[i] >= 'A' && name[i] <= 'Z' ? name[i] + 32 : name[i]);
    lower[i] = 0;
    snprintf(e.address, sizeof e.address, "https://%s.test", lower);
    snprintf(e.key, sizeof e.key, "%s", key ? key : "");
    if (!key) snprintf(e.key, sizeof e.key, "key-%s", name);
    e.capacity = 32, e.latency_ms = latency, e.online = online;
    return e;
}

static HiddenEntry hid(const char *id, const char *name, const char *address) {
    HiddenEntry h;
    memset(&h, 0, sizeof h);
    snprintf(h.id, sizeof h.id, "%s", id), snprintf(h.name, sizeof h.name, "%s", name);
    snprintf(h.address, sizeof h.address, "%s", address);
    return h;
}

static void names(const ServerEntry *list, const int *idx, int n, char *out, size_t cap) {
    out[0] = 0;
    for (int i = 0; i < n; i++) {
        size_t at = strlen(out);
        snprintf(out + at, cap - at, "%s%s", i ? "," : "", list[idx[i]].name);
    }
}

static ServerEntry g_many[SERVERS_MAX_LIST + 100];

static void test_ranking(void) {
    int idx[SERVERS_MAX_LIST + 100];
    char text[512];
    ServerEntry listed[] = {mk("Gone", -1, 0, NULL), mk("Waiting", -1, -1, NULL), mk("Far", 240, 1, NULL), mk("Near", 12, 1, NULL),
                            mk("Mid", 90, 1, NULL),  mk("Also", 90, 1, NULL),     mk("Other", 130, 1, NULL), mk("Slow", 400, 1, NULL)};
    int n = servers_rank(listed, 8, NULL, 0, 1, idx);
    names(listed, idx, n, text, sizeof text);
    EXPECT_TEXT(text, "Near,Also,Mid,Other,Far,Slow,Waiting,Gone");
    for (int i = 0; i < SERVERS_PAGE_SIZE; i++) assert(listed[idx[i]].online == 1);   // the first page: all answered
    assert(SERVERS_PAGE_SIZE == 5);
    // fewer than five answered: the ones not measured, then the ones that did not answer, fill in
    ServerEntry few[] = {mk("Gone", -1, 0, NULL), mk("Waiting", -1, -1, NULL), mk("Near", 12, 1, NULL)};
    n = servers_rank(few, 3, NULL, 0, 1, idx);
    names(few, idx, n, text, sizeof text);
    EXPECT_TEXT(text, "Near,Waiting,Gone");

    // a hidden server is out and the next takes its place: by key, and by address however it is written
    ServerEntry eight[8];
    char name[8];
    for (int i = 0; i < 8; i++) snprintf(name, sizeof name, "S%d", i + 1), eight[i] = mk(name, (i + 1) * 10, 1, NULL);
    HiddenEntry hidden[] = {hid("key-S2", "S2", "https://s2.test"), hid("https://S4.test/", "S4", "https://s4.test")};
    n = servers_rank(eight, 8, hidden, 2, 1, idx);
    assert(n == 6);
    names(eight, idx, 5, text, sizeof text);
    EXPECT_TEXT(text, "S1,S3,S5,S6,S7");
    // the key wins over the address: the same server on a new address stays hidden, another server on the old address
    // under another key does not
    ServerEntry moved = mk("Moved", 5, 1, "key-S2"), other = mk("S2", 5, 1, "another-key");
    assert(servers_hidden_is(&hidden[0], &moved) && !servers_hidden_is(&hidden[0], &other));
    ServerEntry keyless = mk("Bare", -1, -1, "");
    snprintf(keyless.address, sizeof keyless.address, "https://bare.test");
    assert(!strcmp(servers_entry_id(&keyless), "https://bare.test"));
    HiddenEntry bare = hid(servers_entry_id(&keyless), "Bare", keyless.address);
    assert(servers_hidden_is(&bare, &keyless));

    // a long list: only the first 50 not hidden are measured, plus the ones the player used, never a hidden one
    for (int i = 0; i < 300; i++) snprintf(name, sizeof name, "S%d", i + 1), g_many[i] = mk(name, -1, -1, NULL);
    HiddenEntry two[] = {hid("key-S1", "S1", ""), hid("key-S250", "S250", "")};
    const char *used[] = {"https://s200.test", "http://unlisted.test", "s250.test", ""};
    assert(SERVERS_MEASURED_AT_MOST == 50);
    n = servers_to_measure(g_many, 300, two, 2, used, 4, SERVERS_MEASURED_AT_MOST, idx);
    assert(n == 51);
    for (int i = 0; i < 50; i++) assert(idx[i] == i + 1);   // S2..S51: the order of the list, the hidden one not counted
    assert(!strcmp(g_many[idx[50]].name, "S200"));
    for (int i = 0; i < n; i++) assert(strcmp(g_many[idx[i]].name, "S1") && strcmp(g_many[idx[i]].name, "S250"));
    assert(servers_to_measure(g_many, 7, NULL, 0, NULL, 0, SERVERS_MEASURED_AT_MOST, idx) == 7);   // a short list whole

    // "show closest to me" off: the list's order, every measure left out of the order
    ServerEntry plain[] = {mk("Far", 240, 1, NULL), mk("Gone", -1, 0, NULL), mk("Near", 12, 1, NULL), mk("Waiting", -1, -1, NULL),
                           mk("Mid", 90, 1, NULL)};
    HiddenEntry mid[] = {hid("key-Mid", "Mid", "")};
    n = servers_rank(plain, 5, mid, 1, 0, idx);
    names(plain, idx, n, text, sizeof text);
    EXPECT_TEXT(text, "Far,Gone,Near,Waiting");
    n = servers_rank(plain, 5, NULL, 0, 1, idx);
    names(plain, idx, n, text, sizeof text);
    EXPECT_TEXT(text, "Near,Mid,Far,Waiting,Gone");

    double three[] = {5, 1, 3}, two_v[] = {4, 1};
    assert(servers_median(three, 3) == 3 && servers_median(two_v, 2) == 4 && SERVERS_SAMPLES == 3);
    printf("rules: order, the window of 5, hidden by key and address, 50 measured plus the used, closest off, median\n");
}

static void test_addresses(void) {
    char out[300];
    assert(servers_base("  play.example.net:8080/ ", out, sizeof out) && !strcmp(out, "http://play.example.net:8080"));
    assert(servers_base("https://Play.Example.net//", out, sizeof out) && !strcmp(out, "https://Play.Example.net"));
    assert(servers_base("   ", out, sizeof out) && !out[0]);
    assert(servers_same("PLAY.example.net", "http://play.example.net/") && !servers_same("https://a.test", "http://a.test"));
    assert(servers_beholder_base("https://beholder.example.org/anything", out, sizeof out) && !strcmp(out, "https://beholder.example.org"));
    assert(servers_beholder_base("http://127.0.0.1:7100", out, sizeof out) && !strcmp(out, "http://127.0.0.1:7100"));
    assert(servers_beholder_base("http://192.168.1.5", out, sizeof out) && servers_beholder_base("http://box.lan", out, sizeof out));
    assert(!servers_beholder_base("http://beholder.example.org", out, sizeof out) && !servers_beholder_base("ftp://x.test", out, sizeof out));
    assert(!servers_beholder_base("", out, sizeof out) && !servers_beholder_base("https://", out, sizeof out) &&
           !servers_beholder_base("beholder.example.org", out, sizeof out));
    const char *local[] = {"localhost", "127.0.0.1", "127.8.9.1", "10.1.2.3", "172.16.0.1", "172.31.255.1", "192.168.0.7",
                           "169.254.1.1", "::1", "pc.local", "pc.LAN", "x.test"};
    const char *remote[] = {"example.org", "172.32.0.1", "172.15.0.1", "8.8.8.8", "192.169.0.1", "11.0.0.1", "300.1.1.1", ""};
    for (size_t i = 0; i < sizeof local / sizeof local[0]; i++) assert(servers_is_local(local[i]));
    for (size_t i = 0; i < sizeof remote / sizeof remote[0]; i++) assert(!servers_is_local(remote[i]));
    // a listed endpoint: http(s)://host[:port] and nothing after it
    assert(servers_endpoint("https://s.example.org/", out, sizeof out) && !strcmp(out, "https://s.example.org"));
    assert(servers_endpoint("HTTP://s.example.org:81", out, sizeof out) && !strcmp(out, "http://s.example.org:81"));
    assert(servers_endpoint("http://[::1]:80", out, sizeof out));
    const char *bad[] = {"", "s.example.org", "ftp://s.example.org", "https://u:p@s.example.org", "https://s.example.org/x",
                         "https://s.example.org?x=1", "https://s.example.org#f", "https://", "https://s.example.org\n", "https:// s.test"};
    for (size_t i = 0; i < sizeof bad / sizeof bad[0]; i++) assert(!servers_endpoint(bad[i], out, sizeof out));
    printf("rules: addresses (base, same server, the beholder's, local networks, a listed endpoint)\n");
}

static void test_parse(void) {
    ServerEntry out[SERVERS_MAX_LIST];
    const char *json =
        "{\"items\":["
        "{\"publicKey\":\"k1\",\"name\":\"  Sunset \\\"Club\\\"  \",\"endpoint\":\"https://sun.example.org/\",\"region\":\"sa-east\","
        "\"version\":\"1.4.0\",\"capacity\":32,\"seated\":3,\"queued\":1,\"firstSeen\":\"2026-11-20T14:00:00Z\"},"
        "{\"publicKey\":\"k2\",\"name\":\"Ev\\u202eil\\u0007 \\ud83d\\ude00\",\"endpoint\":\"HTTP://Moon.example.org:8080\",\"capacity\":-5},"
        "{\"publicKey\":\"k3\",\"name\":\"dup\",\"endpoint\":\"https://SUN.example.org\"},"
        "{\"publicKey\":\"k4\",\"name\":\"path\",\"endpoint\":\"https://x.example.org/path\"},"
        "{\"publicKey\":\"k5\",\"name\":\"user\",\"endpoint\":\"https://u:p@x.example.org\"},"
        "{\"publicKey\":\"\",\"name\":\"nokey\",\"endpoint\":\"https://nokey.example.org\"},"
        "{\"name\":\"nokey2\",\"endpoint\":\"https://nokey2.example.org\"},"
        "{\"publicKey\":\"k6\",\"endpoint\":\"http://noname.example.org\",\"capacity\":999999,\"seated\":1.5},"
        "42,\"str\",null,[1,2],"
        "{\"publicKey\":\"k7\",\"name\":\"q\",\"endpoint\":\"https://q.example.org?x=1\"}"
        "]}";
    int n = servers_parse(json, strlen(json), out, SERVERS_MAX_LIST);
    assert(n == 3);
    assert(!strcmp(out[0].key, "k1") && !strcmp(out[0].name, "Sunset \"Club\"") && !strcmp(out[0].address, "https://sun.example.org") &&
           !strcmp(out[0].region, "sa-east") && !strcmp(out[0].version, "1.4.0") && out[0].capacity == 32 && out[0].seated == 3 &&
           out[0].queued == 1 && out[0].latency_ms == -1 && out[0].online == -1);
    // bidirectional marks and control characters left out, the trailing space trimmed, an emoji (a surrogate pair) kept
    assert(!strcmp(out[1].name, "Evil \xF0\x9F\x98\x80") && !strcmp(out[1].address, "http://Moon.example.org:8080") && out[1].capacity == 0);
    assert(!strcmp(out[2].name, "http://noname.example.org") && out[2].capacity == 100000 && out[2].seated == 0);   // clamped; 1.5 is not a count

    // a v2 item (/v2/<id>/listings): players and meta.queued
    const char *v2 = "{\"game\":\"" NPLN_PRODUCT_GAME "\",\"kind\":\"server\",\"items\":[{\"id\":\"k9\",\"publicKey\":\"k9\",\"name\":\"V2\","
                     "\"endpoint\":\"https://v2.example.org\",\"region\":\"eu\",\"version\":\"1.8.0\",\"players\":5,\"capacity\":32,"
                     "\"meta\":{\"queued\":2},\"firstSeen\":\"2026-12-06T10:00:00Z\",\"lastSeen\":\"2026-12-06T10:00:30Z\"}]}";
    ServerEntry one;
    assert(servers_parse(v2, strlen(v2), &one, 1) == 1 && !strcmp(one.key, "k9") && one.seated == 5 && one.queued == 2 &&
           one.capacity == 32 && !strcmp(one.version, "1.8.0") && !one.identity[0]);
    // the Identity Provider it names: kept, and written with the list; naming itself is its own accounts
    const char *named = "{\"items\":[{\"publicKey\":\"a\",\"name\":\"A\",\"endpoint\":\"https://a.example.org\",\"identity\":\"https://id.example.org/\"},"
                        "{\"publicKey\":\"b\",\"name\":\"B\",\"endpoint\":\"https://b.example.org\",\"identity\":\"https://b.example.org\"}]}";
    ServerEntry two[2];
    assert(servers_parse(named, strlen(named), two, 2) == 2 && !strcmp(two[0].identity, "https://id.example.org") && !two[1].identity[0]);
    char written[2048];
    size_t wl = servers_serialize(two, 2, written, sizeof written);
    assert(wl > 0 && servers_parse(written, wl, two, 2) == 2 && !strcmp(two[0].identity, "https://id.example.org"));
    // official: only the listing's own true; kept with the list
    const char *off = "{\"items\":[{\"publicKey\":\"a\",\"endpoint\":\"https://a.example.org\",\"official\":\"true\"},"
                      "{\"publicKey\":\"b\",\"endpoint\":\"https://b.example.org\",\"official\":true}]}";
    assert(servers_parse(off, strlen(off), two, 2) == 2 && !two[0].official && two[1].official);
    wl = servers_serialize(two, 2, written, sizeof written);
    assert(wl > 0 && servers_parse(written, wl, two, 2) == 2 && !two[0].official && two[1].official);

    // not a list
    const char *notlist[] = {"", "[]", "{}", "{\"items\":{}}", "{\"items\":[1,", "{\"items\":[{\"a\":}]}", "not json"};
    for (size_t i = 0; i < sizeof notlist / sizeof notlist[0]; i++) assert(servers_parse(notlist[i], strlen(notlist[i]), out, SERVERS_MAX_LIST) == -1);
    assert(servers_parse("{\"items\":[]}", 12, out, SERVERS_MAX_LIST) == 0);

    // a long name is cut at 64 characters, at most 500 rows, one per endpoint
    size_t cap = 700 * 140;
    char *big = malloc(cap), *p = big;
    p += sprintf(p, "{\"items\":[{\"publicKey\":\"k\",\"name\":\"%.*s\",\"endpoint\":\"https://long.test\"}", 80,
                 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    for (int i = 0; i < 600; i++) p += sprintf(p, ",{\"publicKey\":\"k%d\",\"name\":\"n\",\"endpoint\":\"https://h%d.test\"}", i, i);
    strcpy(p, "]}");
    n = servers_parse(big, strlen(big), g_many, SERVERS_MAX_LIST);
    assert(n == 500 && strlen(g_many[0].name) == 64);
    free(big);

    // the cache file: what is written reads back the same
    n = servers_parse(json, strlen(json), out, SERVERS_MAX_LIST);
    char *text = malloc(8192);
    size_t len = servers_serialize(out, n, text, 8192);
    ServerEntry back[8];
    assert(len > 0 && servers_parse(text, len, back, 8) == 3);
    for (int i = 0; i < 3; i++)
        assert(!strcmp(back[i].key, out[i].key) && !strcmp(back[i].name, out[i].name) && !strcmp(back[i].address, out[i].address) &&
               !strcmp(back[i].region, out[i].region) && back[i].capacity == out[i].capacity && back[i].seated == out[i].seated);
    assert(servers_serialize(out, n, text, 40) == 0);   // does not fit: nothing half written
    free(text);

    // the hidden file
    HiddenEntry h[2] = {hid("ed25519:AbC+/=", "Sunset \"Circuit\" Club", "https://sunset.example.org"),
                        hid("http://192.168.0.7:8080", "", "http://192.168.0.7:8080")};
    char file[1024];
    len = servers_hidden_serialize(h, 2, file, sizeof file);
    assert(strstr(file, "\"id\":\"ed25519:AbC+/=\"") && strstr(file, "\\\"Circuit\\\""));
    HiddenEntry hb[4];
    assert(len > 0 && servers_hidden_parse(file, len, hb, 4) == 2 && !strcmp(hb[0].id, h[0].id) && !strcmp(hb[0].name, h[0].name) &&
           !strcmp(hb[1].address, h[1].address));
    const char *odd = "{\"hidden\":[{\"name\":\"no id\"},{\"id\":\"k\"},{\"id\":\"k\",\"name\":\"again\"},5]}";
    assert(servers_hidden_parse(odd, strlen(odd), hb, 4) == 1 && !strcmp(hb[0].id, "k") && !hb[0].name[0]);
    assert(servers_hidden_parse("{}", 2, hb, 4) == -1 && servers_hidden_parse("{\"hidden\":[]}", 13, hb, 4) == 0);
    printf("rules: the beholder's list (rows dropped, text made printable, bounds), the cache and the hidden file\n");
}

// ================================================================ the module and the pages, against fakes
typedef struct {
    int beholder;
    int servers[64];
    int plain, old, noping, gone;
    int n;
} Ports;

static Ports read_ports(const char *file, int n) {
    Ports p;
    memset(&p, 0, sizeof p);
    p.n = n;
    char text[4096];
    long len = plat_read_file(file, text, sizeof text - 1);
    assert(len > 0);
    text[len] = 0;
    for (char *line = strtok(text, "\r\n"); line; line = strtok(NULL, "\r\n")) {
        char name[32];
        int port;
        if (sscanf(line, "%31s %d", name, &port) != 2) continue;
        if (!strcmp(name, "beholder")) p.beholder = port;
        else if (!strcmp(name, "plain")) p.plain = port;
        else if (!strcmp(name, "old")) p.old = port;
        else if (!strcmp(name, "noping")) p.noping = port;
        else if (!strcmp(name, "gone")) p.gone = port;
        else if (name[0] == 's' && atoi(name + 1) >= 1 && atoi(name + 1) <= 63) p.servers[atoi(name + 1)] = port;
    }
    assert(p.beholder && p.servers[n] && p.gone);
    return p;
}

static char g_ctl[16384];
static const char *ctl(const Ports *p, const char *path) {
    char url[128];
    snprintf(url, sizeof url, "http://127.0.0.1:%d%s", p->beholder, path);
    PlatHttpResult r = plat_http("GET", url, NULL, NULL, g_ctl, sizeof g_ctl, 5000);
    assert(r.status == 200);
    return g_ctl;
}

// the distinct server ports contacted (a ping or a status) since the last clear; the beholder's own are not counted
static int contacted(const Ports *p, int *ports, int max) {
    static char log[1 << 18];
    snprintf(log, sizeof log, "%s", ctl(p, "/ctl/log"));
    int n = 0;
    for (char *line = strtok(log, "\n"); line; line = strtok(NULL, "\n")) {
        int port;
        char path[64];
        if (sscanf(line, "%d %63s", &port, path) != 2 || port == p->beholder) continue;
        if (strcmp(path, "/ping") && strcmp(path, "/seat/v1/status")) continue;
        int seen = 0;
        for (int i = 0; i < n; i++) seen |= ports[i] == port;
        if (!seen && n < max) ports[n++] = port;
    }
    return n;
}

static int listings(const Ports *p) {
    static char log[1 << 18];
    snprintf(log, sizeof log, "%s", ctl(p, "/ctl/log"));
    int n = 0;
    for (char *line = strtok(log, "\n"); line; line = strtok(NULL, "\n")) n += strstr(line, "/v2/" NPLN_PRODUCT_GAME "/listings") != NULL;
    return n;
}

static int v1_listings(const Ports *p) {
    static char log[1 << 18];
    snprintf(log, sizeof log, "%s", ctl(p, "/ctl/log"));
    int n = 0;
    for (char *line = strtok(log, "\n"); line; line = strtok(NULL, "\n")) n += strstr(line, "/beholder/v1/servers") != NULL;
    return n;
}

static int has_port(const int *ports, int n, int port) {
    for (int i = 0; i < n; i++)
        if (ports[i] == port) return 1;
    return 0;
}

// ---- a host of the core: the settings in memory
static struct {
    PlatLock lock;
    char key[16][32], value[16][300];
    int n;
} G = {.lock = PLAT_LOCK_INIT};

static int h_get(void *ctx, const char *key, char *out, size_t cap) {
    (void)ctx;
    plat_lock_shared(&G.lock);
    int found = 0;
    for (int i = 0; i < G.n && !found; i++)
        if (!strcmp(G.key[i], key)) snprintf(out, cap, "%s", G.value[i]), found = 1;
    plat_unlock_shared(&G.lock);
    return found;
}
static int h_set(void *ctx, const char *key, const char *value) {
    (void)ctx;
    plat_lock(&G.lock);
    int i = 0;
    while (i < G.n && strcmp(G.key[i], key)) i++;
    if (i == G.n) G.n++, snprintf(G.key[i], sizeof G.key[i], "%s", key);
    snprintf(G.value[i], sizeof G.value[i], "%s", value ? value : "");   // NULL removes the key: absent reads as ""
    plat_unlock(&G.lock);
    return 1;
}
static void h_clear(void) {
    plat_lock(&G.lock);
    G.n = 0;
    plat_unlock(&G.lock);
}
static int setting_is(const char *key, const char *want) {
    char v[300] = "";
    h_get(NULL, key, v, sizeof v);
    return !strcmp(v, want);
}
static OnlineHost host_of(int where) { return (OnlineHost){.where = where, .setting_get = h_get, .setting_set = h_set}; }

static ServersView V;   // the test's copy
static int idle(void) {
    servers_view(&V, SERVERS_MAX_VIEW);
    return V.loaded && !V.busy;
}
static int typed_done(void) {
    servers_view(&V, 0);
    return V.typed_state != SERVERS_TYPED_CHECKING;
}
static int row_of(const char *name) {
    for (int i = 0; i < V.nrows; i++)
        if (!strcmp(V.rows[i].name, name)) return i;
    return -1;
}
static void rows_text(char *out, size_t cap, int n) {
    out[0] = 0;
    for (int i = 0; i < V.nrows && i < n; i++) {
        size_t at = strlen(out);
        snprintf(out + at, cap - at, "%s%s", i ? "," : "", V.rows[i].name);
    }
}

static const char *g_selected_base;
static int g_selected_calls;
static void on_selected(const char *base, const char *identity) {
    (void)identity; g_selected_base = base[0] ? "set" : "", g_selected_calls++; }

static char g_dir[400];

static void test_module(const Ports *a) {
    char url[128], text[512], dir[460];
    int ports[80];
    snprintf(dir, sizeof dir, "%s/a", g_dir);
    h_clear();
    snprintf(url, sizeof url, "http://127.0.0.1:%d", a->beholder);
    h_set(NULL, "beholder", url);
    OnlineHost host = host_of(ONLINE_HOST_START_SCREEN);
    servers_reset();
    servers_set_dir(dir);
    assert(!servers_refresh() && servers_use("s.00000000") == SERVERS_NO_SUCH);   // no core: nothing queued
    assert(online_core_start(&host));
    ctl(a, "/ctl/clear");

    // ---- the listing, the measures, the ranking by the median
    servers_view(&V, 0);
    assert(V.state == SERVERS_LOADING && !V.loaded);
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_READY && V.total == 7 && V.nrows == 7 && V.note == SERVERS_NOTE_NONE && V.beholder_ok);
    rows_text(text, sizeof text, 7);
    EXPECT_TEXT(text, "S1,S2,S3,S4,S5,S6,S7");   // 150 ms apart: nearest first
    for (int i = 0; i < 7; i++) assert(V.rows[i].online == 1 && V.rows[i].latency_ms >= 0);
    assert(V.rows[0].latency_ms < V.rows[3].latency_ms && V.rows[3].latency_ms < V.rows[6].latency_ms && V.rows[6].latency_ms >= 6 * 100);
    assert(V.rows[2].seated == 3 && V.rows[2].capacity == 32);   // what the server itself answered, not the listing
    assert(!strcmp(V.rows[0].region, "test") && !strcmp(V.rows[0].version, "1.4.0"));
    assert(contacted(a, ports, 80) == 7 && listings(a) == 1 && v1_listings(a) == 0);   // v2 answered: v1 not asked
    // the last good list is kept in a file
    char file[600], *body = malloc(1 << 16);
    snprintf(file, sizeof file, "%s/beholder-cache.json", dir);
    long len = plat_read_file(file, body, 1 << 16);
    assert(len > 0 && servers_parse(body, (size_t)len, g_many, 100) == 7 && !strcmp(g_many[0].name, "S1"));
    assert(setting_is("beholder", url));

    // ---- hide: the next takes its place, saved in a file, never contacted again
    ctl(a, "/ctl/clear");
    char second[16];
    snprintf(second, sizeof second, "%s", V.rows[1].id);
    assert(servers_hide(second) == SERVERS_OK);
    WAIT(idle());
    rows_text(text, sizeof text, 7);
    EXPECT_TEXT(text, "S1,S3,S4,S5,S6,S7");
    assert(V.total == 6 && V.nhidden == 1);
    assert(contacted(a, ports, 80) == 0);   // everybody had a number: nobody to ask
    assert(servers_hide(second) == SERVERS_NO_SUCH);   // it is not in the list any more
    len = plat_read_file((snprintf(file, sizeof file, "%s/hidden-servers.json", dir), file), body, 1 << 16);
    assert(len > 0 && strstr(body, "\"id\":\"key-2\"") && strstr(body, "\"name\":\"S2\""));
    ctl(a, "/ctl/clear");
    assert(servers_measure());
    WAIT(idle());
    assert(contacted(a, ports, 80) == 6 && !has_port(ports, 6, a->servers[2]));   // a hidden server is not contacted

    // "Another start": the hidden list and the list come from the files before anything is asked
    servers_reset();
    assert(servers_load());
    WAIT((servers_view(&V, SERVERS_MAX_VIEW), V.loaded));
    assert(V.nhidden == 1 && V.total == 6 && V.state == SERVERS_CACHED && V.rows[0].online == -1);
    ctl(a, "/ctl/clear");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_READY && V.total == 6 && contacted(a, ports, 80) == 6);
    // show again: back in its place, with a number of its own, and out of the file; only it is contacted
    ctl(a, "/ctl/clear");
    HiddenEntry hidden[4];
    assert(servers_hidden_list(hidden, 4) == 1 && !strcmp(hidden[0].id, "key-2") && servers_show("key-2") == SERVERS_OK);
    WAIT(idle());
    assert(contacted(a, ports, 80) == 1 && has_port(ports, 1, a->servers[2]));
    rows_text(text, sizeof text, 3);
    EXPECT_TEXT(text, "S1,S2,S3");
    assert(V.nhidden == 0 && servers_show("key-2") == SERVERS_NO_SUCH);
    len = plat_read_file(file, body, 1 << 16);
    assert(len > 0 && servers_hidden_parse(body, (size_t)len, hidden, 4) == 0);

    // ---- the server in use stays in sight; selecting, disconnecting
    servers_on_selected = on_selected;
    snprintf(second, sizeof second, "%s", V.rows[row_of("S3")].id);
    char s4[16];
    snprintf(s4, sizeof s4, "%s", V.rows[row_of("S4")].id);
    assert(servers_use(second) == SERVERS_OK);
    char base3[64];
    snprintf(base3, sizeof base3, "http://127.0.0.1:%d", a->servers[3]);
    WAIT(setting_is("server", base3));
    // the server in use, asked who it is: its own name and seats, and the round trip
    WAIT((servers_view(&V, 0), !strcmp(V.selected, base3)));
    assert(V.current_state == SERVERS_TYPED_NONE && V.current_latency_ms == -1);
    assert(servers_probe());
    WAIT((servers_view(&V, 0), V.current_state != SERVERS_TYPED_CHECKING && V.current_state != SERVERS_TYPED_NONE));
    assert(V.current_state == SERVERS_TYPED_OK && !strcmp(V.current_name, "fake-3") && V.current_seats == 32 && V.current_seated == 3);
    assert(V.current_latency_ms >= 0 && V.current_latency_ms < 3000);
    WAIT((servers_view(&V, SERVERS_MAX_VIEW), !strcmp(V.selected, base3)));
    assert(g_selected_calls == 1 && !strcmp(g_selected_base, "set"));
    assert(V.rows[row_of("S3")].in_use && !V.rows[row_of("S4")].in_use);
    assert(servers_hide(second) == SERVERS_IN_USE);
    assert(servers_hide(s4) == SERVERS_OK);
    WAIT(idle());
    assert(row_of("S4") < 0 && V.nhidden == 1);
    assert(servers_show("key-4") == SERVERS_OK);
    WAIT(idle());
    assert(servers_use("s.deadbeef") == SERVERS_NO_SUCH);
    assert(servers_disconnect() == SERVERS_OK);
    WAIT(setting_is("server", ""));
    WAIT((servers_view(&V, 0), !V.selected[0]));
    assert(g_selected_calls == 2 && !strcmp(g_selected_base, ""));
    servers_on_selected = NULL;

    // ---- "show closest to me" off: nothing is contacted, the list's order, no numbers shown
    ctl(a, "/ctl/reverse?on=1");
    ctl(a, "/ctl/clear");
    assert(servers_set_closest(0) == SERVERS_OK);
    WAIT(setting_is("closest_servers", "0"));
    assert(servers_refresh());
    WAIT(idle());
    rows_text(text, sizeof text, 7);
    EXPECT_TEXT(text, "S1,S2,S3,S4,S5,S6,S7");
    assert(!V.closest && V.rows[0].latency_ms == -1 && V.rows[0].online == -1);
    assert(contacted(a, ports, 80) == 0 && listings(a) == 1);
    assert(servers_measure());
    WAIT(idle());
    assert(contacted(a, ports, 80) == 0);
    // on: measured at once, nearest first (reversed: S7 answers at once)
    assert(servers_set_closest(1) == SERVERS_OK);
    WAIT(setting_is("closest_servers", "1"));
    WAIT(idle());
    rows_text(text, sizeof text, 7);
    EXPECT_TEXT(text, "S7,S6,S5,S4,S3,S2,S1");
    assert(contacted(a, ports, 80) == 7);
    ctl(a, "/ctl/reverse?on=0");

    // ---- the answers that are not a list: the last good list stays, said to be that
    const char *modes[] = {"503", "junk", "big"};
    int notes[] = {SERVERS_NOTE_UNREACHABLE, SERVERS_NOTE_BAD_ANSWER, SERVERS_NOTE_TOO_LARGE};
    for (int i = 0; i < 3; i++) {
        snprintf(url, sizeof url, "/ctl/mode?m=%s", modes[i]);
        ctl(a, url);
        assert(servers_refresh());
        WAIT(idle());
        assert(V.state == SERVERS_CACHED && V.note == notes[i] && V.total == 7);
        if (i == 0) assert(!strcmp(V.note_detail, "HTTP 503"));
    }
    ctl(a, "/ctl/mode?m=ok");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_READY && V.note == SERVERS_NOTE_NONE);
    // a beholder that only knows v1 (rust/beholder): the v2 404 falls back to /beholder/v1/servers, the same list
    ctl(a, "/ctl/v1only?on=1");
    ctl(a, "/ctl/clear");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_READY && V.note == SERVERS_NOTE_NONE && V.total == 7);
    assert(listings(a) == 1 && v1_listings(a) == 1);
    ctl(a, "/ctl/v1only?on=0");
    // no earlier list: failed
    servers_reset();
    snprintf(dir, sizeof dir, "%s/empty", g_dir);
    servers_set_dir(dir);
    ctl(a, "/ctl/mode?m=503");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_FAILED && V.total == 0 && V.note == SERVERS_NOTE_UNREACHABLE);
    ctl(a, "/ctl/mode?m=ok");

    // ---- the announcer's address: one that may not be asked is refused (https, or http on a private network)
    assert(servers_set_beholder("http://beholder.example.org") == SERVERS_BAD_ADDRESS && servers_set_beholder("ftp://x.test") == SERVERS_BAD_ADDRESS);
    snprintf(text, sizeof text, "http://127.0.0.1:%d", a->beholder);
    assert(setting_is("beholder", text));   // the refused ones changed nothing
    snprintf(url, sizeof url, "http://127.0.0.1:%d/", a->beholder);
    assert(servers_set_beholder(url) == SERVERS_OK);   // another way of writing the same address: saved, read again
    WAIT(setting_is("beholder", url));
    WAIT(idle());

    // ---- the kinds of server on the side: one before /ping (its status is timed), one without a lobby, a web page, nobody
    ctl(a, "/ctl/extras?on=1");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.total == 11);
    assert(V.rows[row_of("Noping")].online == 1 && V.rows[row_of("Old")].online == 1);
    assert(V.rows[row_of("Plain")].online == 0 && V.rows[row_of("Gone")].online == 0);
    assert(V.rows[9].online == 0 && V.rows[10].online == 0 && !strcmp(V.rows[9].name, "Gone") && !strcmp(V.rows[10].name, "Plain"));
    ctl(a, "/ctl/extras?on=0");

    // ---- a typed address: who it is, before it can be used
    char typed[64];
    snprintf(typed, sizeof typed, "127.0.0.1:%d", a->servers[1]);
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_OK && !strcmp(V.typed_name, "fake-1") && V.typed_seats == 32 && V.typed_seated == 1);
    assert(V.typed_latency_ms >= 0 && V.typed_latency_ms < 3000);   // and how far it is, as a row says it
    snprintf(base3, sizeof base3, "http://127.0.0.1:%d", a->servers[1]);
    assert(!strcmp(V.typed, base3));
    snprintf(typed, sizeof typed, "127.0.0.1:%d", a->plain);
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_NOT_OURS && V.typed_latency_ms == -1);
    assert(servers_use_address(typed) == SERVERS_NO_SUCH);   // only one that was found to be a server
    snprintf(typed, sizeof typed, "127.0.0.1:%d", a->old);
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_TOO_OLD);
    snprintf(typed, sizeof typed, "127.0.0.1:%d", a->gone);
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_UNREACHABLE);
    assert(servers_check("ftp://x.test") == SERVERS_BAD_ADDRESS && servers_check("has a space:80") == SERVERS_BAD_ADDRESS);
    servers_view(&V, 0);
    assert(V.typed_state == SERVERS_TYPED_INVALID);
    assert(servers_check("") == SERVERS_OK && (servers_view(&V, 0), V.typed_state == SERVERS_TYPED_NONE));
    snprintf(typed, sizeof typed, "http://127.0.0.1:%d/", a->servers[1]);
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_OK && servers_use_address(typed) == SERVERS_OK);
    WAIT(setting_is("server", base3));
    // the game's host cannot change it once it went online (before, it sets up as the start screen does)
    online_core_stop();
    host = host_of(ONLINE_HOST_GAME);
    assert(online_core_start(&host));
    assert(!online_core_setup_locked());
    online_core_mark_online();
    assert(servers_check(typed) == SERVERS_OK);
    WAIT(typed_done());
    assert(V.typed_state == SERVERS_TYPED_OK && servers_use_address(typed) == SERVERS_LOCKED && servers_disconnect() == SERVERS_LOCKED);
    assert(setting_is("server", base3));
    online_core_stop();
    free(body);
    assert(online_core_threads() == 0);
    printf("module: listing, cache, median and ranking, hide / show (file, only the new one measured), server in use, "
           "closest off, bad answers, typed addresses, the game's lock\n");
}

static void test_bounded(const Ports *b) {
    char url[128], dir[460];
    int ports[128];
    snprintf(dir, sizeof dir, "%s/b", g_dir);
    h_clear();
    snprintf(url, sizeof url, "http://127.0.0.1:%d", b->beholder);
    h_set(NULL, "beholder", url);
    OnlineHost host = host_of(ONLINE_HOST_START_SCREEN);
    servers_reset();
    servers_set_dir(dir);
    assert(online_core_start(&host));
    // a profile on S58, far down the list: it is measured whatever its place
    char s58[64];
    snprintf(s58, sizeof s58, "http://127.0.0.1:%d", b->servers[58]);
    const char *used[] = {s58};
    servers_set_used(used, 1);
    ctl(b, "/ctl/clear");
    assert(servers_refresh());
    WAIT(idle());
    assert(V.state == SERVERS_READY && V.total == 60);
    int n = contacted(b, ports, 128);
    assert(n == 51 && has_port(ports, n, b->servers[50]) && has_port(ports, n, b->servers[58]) && !has_port(ports, n, b->servers[51]));
    int answered = 0;
    for (int i = 0; i < V.nrows; i++) answered += V.rows[i].online == 1;
    assert(answered == 51);
    for (int i = 0; i < 51; i++) assert(V.rows[i].online == 1);   // the others, not measured, after every one that answered
    for (int i = 51; i < 60; i++) assert(V.rows[i].online == -1);
    // hiding one of the first 50 lets the 51st in: it alone is contacted now
    ctl(b, "/ctl/clear");
    char id[16];
    snprintf(id, sizeof id, "%s", V.rows[row_of("S7")].id);
    assert(servers_hide(id) == SERVERS_OK);
    WAIT(idle());
    n = contacted(b, ports, 128);
    assert(n == 1 && ports[0] == b->servers[51] && V.total == 59 && V.rows[row_of("S51")].online == 1);
    ctl(b, "/ctl/clear");
    assert(servers_measure());
    WAIT(idle());
    n = contacted(b, ports, 128);
    assert(n == 51 && !has_port(ports, n, b->servers[7]));
    online_core_stop();
    printf("module: 60 listed, 51 contacted (the first 50 and the one with a profile), hiding one lets the 51st in\n");
}

// ---- the mod's debug log of each request: the URL without its query, the status, or why there was no answer
static char g_logged[700];
static int g_logs;
static void on_http(const char *method, const char *url, int status, size_t bytes, unsigned ms, const char *err) {
    (void)ms;
    g_logs++;
    snprintf(g_logged, sizeof g_logged, "%s %s %d %d %s", method, url, status, bytes > 0, err ? (err[0] ? "err" : "empty") : "-");
}
static void test_http_log(const Ports *p) {
    char url[160];
    snprintf(url, sizeof url, "http://127.0.0.1:%d/ctl/reverse?on=0&code=secret", p->beholder);
    ctl(p, "/ctl/clear");   // (no log set: nothing seen)
    assert(g_logs == 0);
    plat_http_set_logger(on_http);
    PlatHttpResult r = plat_http("GET", url, "bearer-never-logged", NULL, g_ctl, sizeof g_ctl, 5000);
    assert(r.status == 200);
    char want[200];
    snprintf(want, sizeof want, "GET http://127.0.0.1:%d/ctl/reverse 200 %d -", p->beholder, r.length > 0);
    assert(g_logs == 1 && !strcmp(g_logged, want));
    assert(!strstr(g_logged, "secret") && !strstr(g_logged, "bearer"));
    const PlatHttpRequest q = {.method = "GET", .url = "http://127.0.0.1:1/nobody?code=secret", .timeout_ms = 2000};
    r = plat_http_ex(&q, g_ctl, sizeof g_ctl);
    assert(r.status == 0 && g_logs == 2 && !strcmp(g_logged, "GET http://127.0.0.1:1/nobody 0 0 err"));
    plat_http_set_logger(NULL);
    ctl(p, "/ctl/clear");
    assert(g_logs == 2);
}

int main(int argc, char **argv) {
    assert(argc == 4);
    snprintf(g_dir, sizeof g_dir, "%s", argv[3]);
    test_ranking();
    test_addresses();
    test_parse();
    Ports a = read_ports(argv[1], 7), b = read_ports(argv[2], 60);
    test_module(&a);
    test_bounded(&b);
    test_http_log(&a);
    printf("test_servers: ok\n");
    return 0;
}
