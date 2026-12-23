// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The account and the providers: src/online/account.c and src/online/providers.c. Never a real server:
// tests/fake_seat.py listens on 127.0.0.1.
//
//   test_account PORTFILE TMPDIR
//
// Parts:
//   - pure: every error code of the seat server to its result, the key a server's profile is kept under, the
//     providers' list;
//   - the account against the fake: a name that is no name, one that is someone's, a registration (the PIN shown once,
//     never in the snapshot and never in the log), the check, a PIN typed (wrong, right, a purged profile restored,
//     one someone else took), each refusal of the server, a server that does not answer (the PIN kept), the PIN per
//     server, the consent, signing out, deleting, and a game that went online (nothing changes);
//   - an Identity Provider: the profile goes along, also when the server is found to name one at a start (servers_follow);
//   - Sign in with Discord (src/online/signin.c): a new player picks a gamertag (and keeps its PIN), a second device gets a
//     key of its own (no PIN shown, signs in, never logged), a refusal, a code that lapsed, a cancel;
//   - the providers: the setting read and written, and the announcer the server list asks by default.
// The server's setting is `seat` here, as a mod sets it whose `server` is something else.
#undef NDEBUG
#include "../src/online/account.h"
#include "../src/online/core.h"
#include "../src/online/providers.h"
#include "../src/online/servers.h"
#include "../src/online/signin.h"
#include "../src/online/store.h"
#include "../src/plat.h"
#include "../src/plat_http.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define DEAD "http://127.0.0.1:9"   // nothing listens there: a server that does not answer

static char g_server[64];   // the fake seat server: http://127.0.0.1:port
static char g_dir[400];

// ---- a host of the core: the settings in memory (a NULL value removes the key), the log kept
static struct {
    PlatLock lock;
    char key[64][40], value[64][300];
    int n;
    char log[1 << 16];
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
    if (!value) {
        if (i < G.n) {
            G.n--;
            memcpy(G.key[i], G.key[G.n], sizeof G.key[i]);
            memcpy(G.value[i], G.value[G.n], sizeof G.value[i]);
        }
    } else {
        assert(i < 64);
        if (i == G.n) G.n++, snprintf(G.key[i], sizeof G.key[i], "%s", key);
        snprintf(G.value[i], sizeof G.value[i], "%s", value);
    }
    plat_unlock(&G.lock);
    return 1;
}
static void h_log(void *ctx, const char *line) {
    (void)ctx;
    plat_lock(&G.lock);
    size_t at = strlen(G.log);
    snprintf(G.log + at, sizeof G.log - at, "%s\n", line);
    plat_unlock(&G.lock);
}
static int setting_is(const char *key, const char *want) {
    char v[300] = "";
    h_get(NULL, key, v, sizeof v);
    return !strcmp(v, want);
}
static int setting_none(const char *key) {
    char v[8];
    return !h_get(NULL, key, v, sizeof v);
}
static int logged(const char *text) {
    plat_lock_shared(&G.lock);
    int found = strstr(G.log, text) != NULL;
    plat_unlock_shared(&G.lock);
    return found;
}
static OnlineHost host_of(int where) {
    return (OnlineHost){.where = where, .log = h_log, .setting_get = h_get, .setting_set = h_set};
}

// Each part its own shared account store, in the test's folder: never the user's.
static void own_store(const char *name) {
    char dir[600];
    snprintf(dir, sizeof dir, "%s/store-%s", g_dir, name);
    store_set_dir(dir);
}

static OnlineSnapshot snap(void) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    return s;
}
static void wait_read(void) {
    for (uint64_t until = plat_ms() + 10000; plat_ms() < until; plat_sleep_ms(1))
        if (snap().account_read) return;
    assert(!"the account was not read");
}
// An action a test asks for: waited for, and how it ended.
static int done(int queued) {
    assert(queued);
    for (uint64_t until = plat_ms() + 60000; plat_ms() < until; plat_sleep_ms(1))
        if (!snap().acct.busy) return snap().acct.result;
    assert(!"the action did not end");
    return 0;
}
// Something that is the worker's to do, done there, and waited for.
static PlatEvent *g_ran;
static char g_listed[ACCOUNT_SERVERS_MAX][256];
static int g_nlisted;
static void job_select(void *arg) {
    account_server_selected(arg, "");
    plat_event_set(g_ran);
}
static void job_list(void *arg) {
    (void)arg;
    g_nlisted = account_servers(g_listed, ACCOUNT_SERVERS_MAX);
    plat_event_set(g_ran);
}
static void job_nothing(void *arg) {
    (void)arg;
    plat_event_set(g_ran);
}
static void on_worker(void (*job)(void *), const char *arg) {
    if (!g_ran) g_ran = plat_event_new(0);
    assert(g_ran && online_core_post(job, (void *)(uintptr_t)arg) && plat_event_wait(g_ran, 60000));
}
static int listed(const char *server) {
    for (int i = 0; i < g_nlisted; i++)
        if (!strcmp(g_listed[i], server)) return 1;
    return 0;
}

static char g_answer[4096];
static const char *fake(const char *method, const char *path, const char *json) {
    char url[160];
    snprintf(url, sizeof url, "%s%s", g_server, path);
    PlatHttpResult r = plat_http(method, url, NULL, json, g_answer, sizeof g_answer, 5000);
    assert(r.status == 200 || r.status == 204);
    return g_answer;
}

// ---- pure
static AccountResult of(AccountOp op, int status, const char *code) {
    SeatApiResult r = {.status = status};
    snprintf(r.code, sizeof r.code, "%s", code);
    return account_result_of(op, &r);
}

static void test_pure(void) {
    assert(of(ACCOUNT_OP_REGISTER, 0, "OFFLINE") == ACCOUNT_E_UNREACHABLE);
    assert(of(ACCOUNT_OP_REGISTER, 0, "") == ACCOUNT_E_BAD_ANSWER);
    assert(of(ACCOUNT_OP_REGISTER, 400, "NAME_INVALID") == ACCOUNT_E_NAME_INVALID);
    assert(of(ACCOUNT_OP_REGISTER, 409, "NAME_REGISTERED") == ACCOUNT_E_NAME_TAKEN);
    assert(of(ACCOUNT_OP_USE_PIN, 409, "NAME_REGISTERED") == ACCOUNT_E_EXPIRED_TAKEN);
    assert(of(ACCOUNT_OP_REGISTER, 403, "NAME_RESERVED") == ACCOUNT_E_NAME_RESERVED);
    assert(of(ACCOUNT_OP_USE_PIN, 401, "PIN_WRONG") == ACCOUNT_E_PIN_WRONG);
    assert(of(ACCOUNT_OP_CHECK, 404, "PROFILE_NOT_FOUND") == ACCOUNT_E_NOT_REGISTERED);
    assert(of(ACCOUNT_OP_CHECK, 403, "BANNED") == ACCOUNT_E_BANNED);
    assert(of(ACCOUNT_OP_CHECK, 429, "RATE_LIMITED") == ACCOUNT_E_RATE_LIMITED && of(ACCOUNT_OP_CHECK, 429, "") == ACCOUNT_E_RATE_LIMITED);
    assert(of(ACCOUNT_OP_CHECK, 409, "NAME_TAKEN") == ACCOUNT_E_NAME_IN_USE);
    assert(of(ACCOUNT_OP_CHECK, 403, "PRIVACY_REQUIRED") == ACCOUNT_E_PRIVACY_REQUIRED);
    assert(of(ACCOUNT_OP_CONSENT, 409, "PRIVACY_VERSION") == ACCOUNT_E_PRIVACY_VERSION);
    assert(of(ACCOUNT_OP_CHECK, 403, "DISCORD_REQUIRED") == ACCOUNT_E_DISCORD_REQUIRED);
    assert(of(ACCOUNT_OP_USE_PIN, 403, "DISCORD_REQUIRED") == ACCOUNT_E_DISCORD_REQUIRED);
    assert(of(ACCOUNT_OP_CONSENT, 401, "PRESENCE_NOT_FOUND") == ACCOUNT_E_SIGNED_OUT);
    assert(of(ACCOUNT_OP_CHECK, 503, "QUEUE_FULL") == ACCOUNT_E_SERVER && of(ACCOUNT_OP_CHECK, 500, "REGISTRY_ERROR") == ACCOUNT_E_SERVER);
    assert(of(ACCOUNT_OP_CHECK, 502, "") == ACCOUNT_E_SERVER);
    assert(of(ACCOUNT_OP_DELETE, 403, "") == ACCOUNT_E_PIN_WRONG && of(ACCOUNT_OP_CHECK, 403, "") == ACCOUNT_E_REFUSED);
    assert(of(ACCOUNT_OP_CHECK, 400, "REQUEST_INVALID") == ACCOUNT_E_REFUSED);
    assert(of(ACCOUNT_OP_REGISTER, 200, "") == ACCOUNT_E_BAD_ANSWER && of(ACCOUNT_OP_REGISTER, 302, "") == ACCOUNT_E_BAD_ANSWER);
    assert(account_failed(ACCOUNT_E_NAME_INVALID) && !account_failed(ACCOUNT_CONSENT_WITHDRAWN));

    char a[17], b[17], c[17], host[64];
    assert(account_server_key("play.example", a) && account_server_key("https://PLAY.example/", b) && !strcmp(a, b));
    assert(account_server_key("https://other.example", c) && strcmp(a, c) && strlen(a) == 16);
    assert(!account_server_key("", a) && !a[0] && !account_server_key(NULL, a));
    account_server_host("https://play.example:8905/", host, sizeof host);
    assert(!strcmp(host, "play.example:8905"));
    account_server_host("", host, sizeof host);
    assert(!host[0]);

    static const OnlineProvider two[] = {{"alpha", "Alpha", "The first.", ""}, {"beta", "Beta", NULL, "http://127.0.0.1:1"},
                                         {NULL, "ends the list", NULL, NULL}, {"gamma", "Gamma", NULL, NULL}};
    assert(providers_count() == 0 && providers_current() == -1 && !providers_chosen() && !providers_at(0));
    assert(providers_choose(0) == PROVIDERS_NO_SUCH);
    providers_set(two, 4);
    assert(providers_count() == 2 && providers_current() == 0 && providers_chosen() == &two[0]);
    assert(providers_find("beta") == 1 && providers_find("BETA") == 1 && providers_find("bet") == -1 && providers_find("") == -1 &&
           providers_find(NULL) == -1 && providers_find("gamma") == -1);
    assert(providers_at(1) == &two[1] && !providers_at(2) && !providers_at(-1));
    assert(providers_choose(1) == PROVIDERS_LOCKED && providers_current() == 0);   // no core runs
}

// ---- the providers with a core: the setting, and the announcer the list asks by default
static ServersView V;
static void view_loaded(void) {
    for (uint64_t until = plat_ms() + 30000; plat_ms() < until; plat_sleep_ms(2)) {
        on_worker(job_nothing, NULL);
        servers_view(&V, 1);
        if (V.loaded) return;
    }
    assert(!"the server list was not loaded");
}

static void test_providers(void) {
    own_store("providers");
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    h_set(NULL, "provider", "Beta");
    servers_reset();
    servers_set_dir(g_dir);
    assert(online_core_start(&host));
    assert(providers_load());
    on_worker(job_nothing, NULL);
    assert(providers_current() == 1 && !strcmp(providers_chosen()->name, "Beta") && providers_picked());
    assert(servers_load());
    view_loaded();
    assert(V.beholder_ok && !V.beholder[0] && V.state != SERVERS_OFF);   // Beta's announcer: none typed, one to ask

    assert(providers_choose(7) == PROVIDERS_NO_SUCH);
    assert(providers_choose(0) == PROVIDERS_OK && providers_current() == 0);
    on_worker(job_nothing, NULL);
    assert(setting_is("provider", "alpha") && logged("providers: alpha"));
    servers_view(&V, 1);
    assert(!V.beholder_ok);                                             // Alpha has none: the player names one
    assert(servers_set_beholder("http://127.0.0.1:1") == SERVERS_OK);
    on_worker(job_nothing, NULL);
    servers_view(&V, 1);
    assert(V.beholder_ok && !strcmp(V.beholder, "http://127.0.0.1:1"));  // the player's own wins over any provider's
    assert(servers_set_beholder("") == SERVERS_OK);
    on_worker(job_nothing, NULL);

    assert(providers_choose(1) == PROVIDERS_OK);
    on_worker(job_nothing, NULL);
    assert(setting_is("provider", "beta"));
    h_set(NULL, "provider", "nobody");   // a provider this build does not know: the first
    assert(providers_load());
    on_worker(job_nothing, NULL);
    assert(providers_current() == 0 && !providers_picked());
    assert(providers_choose(0) == PROVIDERS_OK && providers_picked());   // the first, chosen: the setting says so now
    on_worker(job_nothing, NULL);
    assert(setting_is("provider", "alpha"));

    online_core_mark_online();           // the game went online: the provider is fixed
    assert(providers_choose(1) == PROVIDERS_LOCKED && providers_current() == 0);
    online_core_stop();
    servers_set_default_beholder("");
    servers_reset();
}

// ---- the account against the fake seat server
static void pin_is_secret(const char *pin) {
    OnlineSnapshot s = snap();
    const unsigned char *bytes = (const unsigned char *)&s;
    for (size_t i = 0; i + SEATAPI_PIN_LEN <= sizeof s; i++) assert(memcmp(bytes + i, pin, SEATAPI_PIN_LEN) != 0);
    assert(!logged(pin));
}

static void test_account(void) {
    own_store("account");
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    char pin[SEATAPI_PIN_LEN + 1], first[SEATAPI_PIN_LEN + 1];
    plat_lock(&G.lock);
    G.n = 0, G.log[0] = 0;
    plat_unlock(&G.lock);
    h_set(NULL, "server", "lobby.example:8905");   // the mod's own: not the account's, and never touched
    online_core_set_server_key("seat");
    assert(!strcmp(online_core_server_key(), "seat"));
    assert(!account_register("Fox"));              // no core: nothing queued
    assert(online_core_start(&host));
    wait_read();
    assert(!snap().server[0] && !snap().name[0] && !snap().has_pin);

    // no server chosen yet: never a server the player did not choose
    assert(done(account_register("Fox")) == ACCOUNT_E_NO_SERVER);
    assert(done(account_use_pin("Rafa", "222222")) == ACCOUNT_E_NO_SERVER);
    assert(done(account_check()) == ACCOUNT_E_NO_ACCOUNT);
    assert(done(account_set_server(g_server, NULL)) == ACCOUNT_SERVER_SET);
    assert(setting_is("seat", g_server) && setting_is("server", "lobby.example:8905") && !strcmp(snap().server, g_server));

    // its status: the lobby, and the certificate a mod makes its game trust there
    SeatApiStatus st;
    assert(seatapi_status(g_server, &st).status == 200 && !strcmp(st.lobby, "lobby.example:443"));
    assert(st.lobby_ca && strstr(st.lobby_ca, "MIIBC8r+AQIDBAUG") && strstr(st.lobby_ca, "-----END CERTIFICATE-----"));
    free(st.lobby_ca);
    fake("POST", "/test/v1/config", "{\"lobbyCa\":\"\"}");
    assert(seatapi_status(g_server, &st).status == 200 && !st.lobby_ca);   // a server without one

    // names the server does not give
    assert(done(account_register("ab")) == ACCOUNT_E_NAME_INVALID);
    assert(done(account_register("Rafa")) == ACCOUNT_E_NAME_TAKEN && !strcmp(snap().acct.about, "Rafa"));
    assert(done(account_register("admin")) == ACCOUNT_E_NAME_RESERVED);
    assert(done(account_register("t_banned")) == ACCOUNT_E_BANNED);
    assert(done(account_register("t_limited")) == ACCOUNT_E_RATE_LIMITED && snap().acct.retry_after == 120);
    assert(done(account_register("t_broken")) == ACCOUNT_E_SERVER);
    assert(done(account_register("t_refused")) == ACCOUNT_E_REFUSED && snap().acct.detail[0]);
    assert(done(account_register("t_garbage")) == ACCOUNT_E_BAD_ANSWER);
    assert(setting_none("pin_name") && setting_none("pin") && !snap().has_pin);

    // a registration: the name and its PIN saved, the PIN shown until the player has it, and nowhere else
    uint32_t seq = snap().acct.seq;
    assert(done(account_register("Fox")) == ACCOUNT_REGISTERED);
    OnlineSnapshot s = snap();
    assert(s.acct.seq == seq + 1 && s.acct.op == ACCOUNT_OP_REGISTER && !strcmp(s.name, "Fox") && s.has_pin);
    assert(s.acct.pin_new && s.acct.pin_shown && s.acct.checked);
    assert(account_pin(pin) && seatapi_pin_ok(pin) && setting_is("pin", pin) && setting_is("pin_name", "Fox"));
    snprintf(first, sizeof first, "%s", pin);
    pin_is_secret(first);
    assert(logged("account: registered Fox"));
    account_pin_seen();
    assert(!account_pin(pin) && !pin[0] && !snap().acct.pin_new && !snap().acct.pin_shown);
    assert(account_show_pin(1));
    on_worker(job_nothing, NULL);
    assert(account_pin(pin) && !strcmp(pin, first) && !snap().acct.pin_new);
    assert(account_show_pin(0) && !account_pin(pin));
    assert(done(account_check()) == ACCOUNT_SIGNED_IN && snap().acct.checked);
    assert(!strstr(fake("GET", "/test/v1/state", NULL), "\"presences\": [\"Fox\"]"));   // the check's sign-in was ended

    // a gamertag the player has the PIN of
    assert(done(account_use_pin("Rafa", "12345")) == ACCOUNT_E_PIN_INVALID);
    assert(done(account_use_pin("Rafa", "000000")) == ACCOUNT_E_PIN_WRONG);
    assert(setting_is("pin_name", "Fox") && setting_is("pin", first));   // a wrong PIN saves nothing
    assert(done(account_use_pin("rafa", "222222")) == ACCOUNT_SIGNED_IN);
    assert(setting_is("pin_name", "Rafa") && setting_is("pin", "222222") && !snap().acct.pin_new && !account_pin(pin));
    assert(done(account_use_pin("Nobody", "000000")) == ACCOUNT_RESTORED);   // the server had no such profile: registered
    assert(setting_is("pin_name", "Nobody") && setting_is("pin", "000000"));  // again with the PIN the player has
    assert(done(account_use_pin("t_lapsed", "555555")) == ACCOUNT_E_EXPIRED_TAKEN && setting_is("pin_name", "Nobody"));
    assert(done(account_use_pin("t_inuse", "555555")) == ACCOUNT_E_NAME_IN_USE);

    // the consent: on the server, then here
    assert(done(account_set_consent(1, NULL)) == ACCOUNT_CONSENT_STORED && setting_is("consent18", "1") && snap().consent);
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"accepted\": [\"Nobody\"]"));
    assert(done(account_set_consent(1, "00000000000000000000000000000000000000000000000000000000000000aa")) == ACCOUNT_E_PRIVACY_VERSION && setting_is("consent18", "1"));
    // a new policy has to be accepted again: the mod asks at its start, and no action of the player's is needed
    uint32_t said = snap().acct.seq;
    assert(account_consent_sync(0));
    on_worker(job_nothing, NULL);
    assert(setting_is("consent18", "1") && snap().consent);   // still the one accepted
    fake("POST", "/test/v1/config", "{\"text\":\"# Privacy\\n\\nA new policy.\\n\"}");
    assert(account_consent_sync(0));
    on_worker(job_nothing, NULL);
    s = snap();
    assert(setting_is("consent18", "0") && !s.consent && s.acct.privacy_known && !s.acct.privacy_accepted);
    assert(s.acct.seq == said && !s.acct.busy && logged("it has to be accepted again"));
    assert(!strstr(fake("GET", "/test/v1/state", NULL), "\"presences\": [\"Nobody\"]"));   // its sign-in was ended
    assert(done(account_set_consent(1, s.acct.privacy_version)) == ACCOUNT_CONSENT_STORED && setting_is("consent18", "1"));
    assert(account_consent_sync(0) && account_consent_sync(1));
    on_worker(job_nothing, NULL);
    assert(setting_is("consent18", "1") && snap().consent);
    assert(done(account_set_consent(0, NULL)) == ACCOUNT_CONSENT_WITHDRAWN && setting_is("consent18", "0"));

    // the PIN per server: another server gets none of it, and it is back with the server
    on_worker(job_select, DEAD);
    s = snap();
    assert(setting_is("seat", DEAD) && !strcmp(s.server, DEAD) && !strcmp(s.name, "Nobody") && !s.has_pin && setting_none("pin"));
    assert(s.acct.result == ACCOUNT_CONSENT_WITHDRAWN);   // the seam is no action of the account's
    assert(done(account_register("Fox2")) == ACCOUNT_E_UNREACHABLE && setting_none("pin"));
    assert(done(account_use_pin("Nobody", "777777")) == ACCOUNT_PIN_KEPT);   // it cannot say now: tried at the next sign-in
    assert(setting_is("pin", "777777") && !snap().acct.checked);
    assert(done(account_check()) == ACCOUNT_E_UNREACHABLE);
    assert(done(account_set_server(g_server, NULL)) == ACCOUNT_SERVER_SET);
    assert(setting_is("seat", g_server) && setting_is("pin", "000000") && snap().has_pin);
    on_worker(job_list, NULL);
    assert(g_nlisted == 2 && listed(g_server) && listed(DEAD));
    assert(done(account_set_server("not an address", NULL)) == ACCOUNT_E_NO_SERVER && setting_is("seat", g_server));

    // signing out forgets the account here; the profile stays on the server, and the server stays chosen
    assert(done(account_sign_out()) == ACCOUNT_SIGNED_OUT);
    assert(setting_none("pin_name") && setting_none("pin") && !snap().has_pin && !snap().name[0]);
    assert(setting_is("seat", g_server) && snap().server[0]);
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"Nobody\""));
    assert(done(account_delete()) == ACCOUNT_E_NO_ACCOUNT);
    // deleting takes it from the server too
    assert(done(account_use_pin("Luz", "333333")) == ACCOUNT_SIGNED_IN);
    h_set(NULL, "pin", "111111");   // (the settings edited by hand: a PIN the server does not take)
    assert(done(account_delete()) == ACCOUNT_E_PIN_WRONG && setting_is("pin_name", "Luz"));
    h_set(NULL, "pin", "333333");
    assert(done(account_delete()) == ACCOUNT_DELETED && setting_none("pin_name") && setting_none("pin"));
    assert(!strstr(fake("GET", "/test/v1/state", NULL), "\"Luz\""));

    // the game went online with the account: fixed for this run (a check still asks)
    assert(done(account_use_pin("Rafa", "222222")) == ACCOUNT_SIGNED_IN);
    online_core_mark_online();
    assert(done(account_register("Late")) == ACCOUNT_E_IN_GAME && done(account_sign_out()) == ACCOUNT_E_IN_GAME);
    assert(done(account_set_server(DEAD, NULL)) == ACCOUNT_E_IN_GAME && setting_is("seat", g_server) && setting_is("pin_name", "Rafa"));
    assert(done(account_check()) == ACCOUNT_SIGNED_IN);

    // no PIN was ever logged or put in the snapshot
    pin_is_secret(first);
    pin_is_secret("222222");
    pin_is_secret("333333");
    pin_is_secret("777777");
    assert(setting_is("server", "lobby.example:8905"));
    online_core_stop();
    assert(!account_pin(pin) && !account_check());
    online_core_set_server_key(NULL);
    assert(!strcmp(online_core_server_key(), "server"));
}

// ---- a server that names an Identity Provider: the fake is one too, reached under another spelling (another origin)
static int calls_identity(void) {
    const char *s = strstr(fake("GET", "/test/v1/state", NULL), "\"identity\": ");
    return s ? atoi(s + 12) : -1;
}

static void test_identity(void) {
    own_store("identity");
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    char idp[160], accounts[300];
    snprintf(idp, sizeof idp, "http://localhost:%s", strrchr(g_server, ':') + 1);
    plat_lock(&G.lock);
    G.n = 0, G.log[0] = 0;
    plat_unlock(&G.lock);
    assert(online_core_start(&host));
    wait_read();

    // the server keeps its own accounts at first: a profile kept for it
    assert(done(account_set_server(g_server, NULL)) == ACCOUNT_SERVER_SET && setting_none("identity"));
    assert(done(account_use_pin("Rafa", "222222")) == ACCOUNT_SIGNED_IN);
    int before = calls_identity();
    assert(before >= 0);

    // it names an Identity Provider now: the profile goes along, and the account's calls go there
    assert(done(account_set_server(g_server, idp)) == ACCOUNT_SERVER_SET && setting_is("identity", idp));
    assert(setting_is("pin_name", "Rafa") && setting_is("pin", "222222") && snap().has_pin);
    assert(logged("account: the server's accounts moved to its Identity Provider"));
    assert(online_core_accounts(accounts, sizeof accounts) && seatapi_is_identity(accounts) && strstr(accounts, "localhost"));
    assert(done(account_check()) == ACCOUNT_SIGNED_IN && calls_identity() > before);
    // its own name, read from its status and kept with it for the next start
    for (uint64_t until = plat_ms() + 10000; !snap().identity_name[0] && plat_ms() < until; plat_sleep_ms(5)) on_worker(job_nothing, NULL);
    assert(!strcmp(snap().identity_name, "fake"));
    char kept[400];
    snprintf(kept, sizeof kept, "%s fake", idp);
    assert(setting_is("identity_name", kept));

    // a seat on it: a token from the Identity Provider, addressed to the server
    SeatApiView v;
    SeatApiResult r = seatapi_join_account(g_server, accounts, "Rafa", "222222", &v);
    assert(r.status == 201 && !strcmp(v.state, "seated"));
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"token_seats\": 1"));
    seatapi_leave(g_server, v.session_id, v.session_key);

    // another server of the same Identity Provider: the same profile, nothing asked again
    assert(done(account_set_server(DEAD, idp)) == ACCOUNT_SERVER_SET && setting_is("pin", "222222") && snap().has_pin);
    on_worker(job_list, NULL);
    assert(listed(g_server) && listed(accounts));   // the server's own origin, and the Identity Provider's
    // a server with its own accounts again: its own profile
    assert(done(account_set_server(g_server, NULL)) == ACCOUNT_SERVER_SET && setting_none("identity") && setting_is("pin", "222222"));
    pin_is_secret("222222");
    online_core_stop();
}

// ---- Sign in with Discord, at the Identity Provider: the fake plays the browser's part (POST /test/v1/discord)
static char g_opened[300];
static int g_nopened;
static void opener(const char *url) {
    snprintf(g_opened, sizeof g_opened, "%s", url);
    g_nopened++;
}
static SigninView wait_signin(int state) {
    SigninView v;
    for (uint64_t until = plat_ms() + 20000; plat_ms() < until; plat_sleep_ms(5)) {
        signin_view(&v);
        if (v.state == state) return v;
    }
    fprintf(stderr, "signin: state %d, not %d (%s)\n", v.state, state, v.error_code);
    assert(!"the sign-in did not get there");
    return v;
}
static SigninView browser(const char *json, int then) {
    fake("POST", "/test/v1/discord", json);
    return wait_signin(then);
}

static void test_discord(void) {
    own_store("discord");
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    char idp[160], json[200], pin[SEATAPI_SECRET_MAX + 1];
    snprintf(idp, sizeof idp, "http://localhost:%s", strrchr(g_server, ':') + 1);
    plat_lock(&G.lock);
    G.n = 0, G.log[0] = 0;
    plat_unlock(&G.lock);
    signin_set_pace(20);   // the fake's second between polls: 20 ms
    signin_set_opener(opener);
    signin_set_device("Test Rig");
    assert(!signin_start());   // no core
    fake("POST", "/test/v1/config", "{\"discord\":true}");
    assert(online_core_start(&host));
    wait_read();
    assert(done(account_set_server(g_server, idp)) == ACCOUNT_SERVER_SET);
    // the Identity Provider's status says it signs in with Discord (until it is read, the page waits for it)
    for (uint64_t until = plat_ms() + 10000; !snap().discord_sign_in && plat_ms() < until; plat_sleep_ms(5)) on_worker(job_nothing, NULL);
    assert(snap().discord_sign_in && snap().identity_read && !snap().has_pin);

    // a new player: the code and the page, opened in the browser; the gamertag is chosen; a taken one is refused
    assert(signin_start());
    SigninView v = wait_signin(SIGNIN_WAITING);
    assert(strlen(v.code) == 9 && v.code[4] == '-' && !strncmp(v.url, idp, strlen(idp)) && v.seconds_left > 590);
    assert(g_nopened == 1 && !strcmp(g_opened, v.url));
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"signinDevices\": [\"Test Rig\"]"));
    assert(signin_reopen());
    for (uint64_t until = plat_ms() + 5000; g_nopened < 2 && plat_ms() < until; plat_sleep_ms(5)) {}
    assert(g_nopened == 2);
    v = browser("{\"username\":\"nova_star\"}", SIGNIN_CHOOSE);
    assert(!strcmp(v.suggested, "nova_star") && !strcmp(v.discord_name, "nova_star"));
    // whether a name is free, before the rules: a taken one is said, a free one is "checked"; still CHOOSE
    assert(!signin_check("no"));   // not a gamertag: said at once
    signin_view(&v);
    assert(v.state == SIGNIN_CHOOSE && !strcmp(v.error_code, "NAME_INVALID"));
    assert(signin_check("rafa"));
    for (uint64_t until = plat_ms() + 10000; plat_ms() < until; plat_sleep_ms(5)) {
        signin_view(&v);
        if (v.state == SIGNIN_CHOOSE) break;
    }
    assert(v.state == SIGNIN_CHOOSE && !strcmp(v.error_code, "NAME_REGISTERED") && !v.checked[0]);
    assert(signin_check("Nova"));
    for (uint64_t until = plat_ms() + 10000; plat_ms() < until; plat_sleep_ms(5)) {
        signin_view(&v);
        if (v.state == SIGNIN_CHOOSE) break;
    }
    assert(v.state == SIGNIN_CHOOSE && !v.error_code[0] && !strcmp(v.checked, "Nova"));
    assert(!signin_finish("no"));   // not a gamertag: refused at once
    assert(signin_finish("Rafa"));
    for (uint64_t until = plat_ms() + 10000; plat_ms() < until; plat_sleep_ms(5)) {
        signin_view(&v);
        if (v.state == SIGNIN_CHOOSE && v.error_code[0]) break;
    }
    assert(v.state == SIGNIN_CHOOSE && !strcmp(v.error_code, "NAME_REGISTERED"));
    assert(signin_finish("Nova"));
    v = wait_signin(SIGNIN_IDLE);
    assert(!v.error_code[0] && !v.code[0]);
    assert(!strcmp(snap().name, "Nova") && snap().has_pin && !snap().pin_is_key && snap().acct.result == ACCOUNT_SIGNED_IN);
    assert(setting_is("pin_name", "Nova") && h_get(NULL, "pin", pin, sizeof pin) && strlen(pin) == 6);   // its PIN, kept
    assert(snap().discord_made && setting_is(DISCORD_KEY, "1"));   // made with Discord: that PIN is not shown
    assert(done(account_check()) == ACCOUNT_SIGNED_IN);
    char made[8];
    snprintf(made, sizeof made, "%s", pin);
    assert(done(account_sign_out()) == ACCOUNT_SIGNED_OUT && !snap().has_pin && !snap().discord_made && setting_none(DISCORD_KEY));

    // another device of the same Discord account: a key of its own, no PIN to show, and it signs in
    assert(signin_start());
    wait_signin(SIGNIN_WAITING);
    v = browser("{\"as\":\"Nova\"}", SIGNIN_IDLE);
    assert(!v.error_code[0]);
    assert(!strcmp(snap().name, "Nova") && snap().has_pin && snap().pin_is_key);
    assert(h_get(NULL, "pin", pin, sizeof pin) && seatapi_is_device_key(pin) && seatapi_pin_ok(pin));
    char shown[SEATAPI_SECRET_MAX + 1];
    assert(!account_pin(shown));
    assert(done(account_check()) == ACCOUNT_SIGNED_IN);
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"devices\": [\"Nova\"]"));
    pin_is_secret(pin);
    pin_is_secret(made);

    // refused at Discord's end: the reason, and nothing changes
    assert(done(account_sign_out()) == ACCOUNT_SIGNED_OUT);
    assert(signin_start());
    wait_signin(SIGNIN_WAITING);
    v = browser("{\"fail\":\"BANNED\"}", SIGNIN_IDLE);
    assert(!strcmp(v.error_code, "BANNED") && !snap().has_pin);
    signin_clear_error();
    signin_view(&v);
    assert(!v.error_code[0]);
    // a sign-in the server forgot (it lapsed): EXPIRED
    assert(signin_start());
    wait_signin(SIGNIN_WAITING);
    v = browser("{\"drop\":true}", SIGNIN_IDLE);
    assert(!strcmp(v.error_code, "EXPIRED"));
    // cancelled: no error, and the browser's answer after it goes nowhere
    assert(signin_start());
    wait_signin(SIGNIN_WAITING);
    signin_cancel();
    signin_view(&v);
    assert(v.state == SIGNIN_IDLE && !v.error_code[0]);
    fake("POST", "/test/v1/discord", "{\"as\":\"Nova\"}");
    plat_sleep_ms(200);
    assert(!snap().has_pin);

    // Link Discord: a gamertag made with a PIN, tied through the browser; its PIN stays, a hidden key from then on
    assert(!signin_link());   // nobody signed in: nothing to link
    assert(!account_failed(done(account_use_pin("Luz", "333333"))) && !snap().discord_made);   // (restored, if it lapsed)
    assert(signin_link());
    v = wait_signin(SIGNIN_WAITING);
    assert(v.linking && v.code[0]);
    v = browser("{\"as\":\"Luz\"}", SIGNIN_IDLE);
    assert(!v.error_code[0]);
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"linked\": [\"Luz\"]"));
    assert(!strcmp(snap().name, "Luz") && snap().discord_made && !snap().pin_is_key && setting_is(DISCORD_KEY, "1"));
    assert(h_get(NULL, "pin", pin, sizeof pin) && !strcmp(pin, "333333"));   // the same PIN, kept
    // tied already: refused at the start
    assert(signin_link());
    v = wait_signin(SIGNIN_IDLE);
    assert(!strcmp(v.error_code, "GAMERTAG_HAS_DISCORD"));
    // a Discord account that has a gamertag of its own: refused, named; nothing changes
    assert(!account_failed(done(account_use_pin("Rafa", "222222"))) && !snap().discord_made && setting_none(DISCORD_KEY));
    assert(signin_link());
    wait_signin(SIGNIN_WAITING);
    v = browser("{\"as\":\"Nova\"}", SIGNIN_IDLE);
    assert(!strcmp(v.error_code, "DISCORD_HAS_GAMERTAG") && !strcmp(v.gamertag, "Nova") && strstr(v.error, "Nova"));
    assert(!strcmp(snap().name, "Rafa") && !snap().discord_made);
    // a PIN that isn't the gamertag's any more: refused before any page
    h_set(NULL, "pin", "999999");
    assert(signin_link());
    v = wait_signin(SIGNIN_IDLE);
    assert(!strcmp(v.error_code, "PIN_WRONG") && !v.code[0]);
    h_set(NULL, "pin", "222222");
    signin_clear_error();

    online_core_stop();
    assert(signin_threads() == 0 && !signin_start());
    snprintf(json, sizeof json, "{\"discord\":false}");
    fake("POST", "/test/v1/config", json);
    signin_set_opener(NULL);
}

// ---- apps: a sign-in that ends with a play key, tokens that name their game, a launcher's keys for its games
#define DOCK "app_dock_0123456789abcdef01234567"
static int calls_say(const char *what, const char *value) {
    char want[120];
    snprintf(want, sizeof want, "\"%s\": \"%s\"", what, value);
    return strstr(fake("GET", "/test/v1/state", NULL), want) != NULL;
}
static int is(const SeatApiResult *r, int status, const char *code) { return r->status == status && !strcmp(r->code, code); }

static void test_apps(void) {
    char id[180], token[SEATAPI_TOKEN_MAX + 1];
    const char *aud = "https://play.example.net";
    snprintf(id, sizeof id, "http://localhost:%s" SEATAPI_IDENTITY_TAG, strrchr(g_server, ':') + 1);
    SeatApiSignin b;
    SeatApiSigninState st;
    SeatApiPresence dock, game;
    SeatApiPlayKey k;
    SeatApiResult r;

    static const char *const bad[] = {NULL, "", "app_dock", "app__0123456789abcdef01234567", "app_dock_0123456789ABCDEF01234567", "secret_dock_0123456789abcdef01234567",
                                      "app_do\"ck_0123456789abcdef01234567", "app_dock_0123456789abcdef012345678", "app_abcdefghijklmnopqrstuvwxy_0123456789abcdef01234567",
                                      "app_ab_0123456789abcdef01234567", "app_a-1_0123456789abcdef01234567", "app_Dock_0123456789abcdef01234567"};
    for (size_t i = 0; i < sizeof bad / sizeof *bad; i++) {
        assert(!seatapi_app_key_ok(bad[i]));
        r = seatapi_signin_begin_app(id, "PC", bad[i], &b);
        assert(is(&r, 400, "APP_KEY_INVALID"));
    }
    assert(seatapi_app_key_ok(DOCK) && seatapi_app_key_ok("app_abcdefghijklmnopqrstuvwx_0123456789abcdef01234567") && seatapi_app_key_ok("app_ab1_0123456789abcdef01234567"));

    // no apps there: the key is no matter, the page is its own, the key is the device's; tokens name nothing
    fake("POST", "/test/v1/config", "{\"discord\":true}");
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(r.status == 200 && !strncmp(b.url, "http://localhost:", 17));
    fake("POST", "/test/v1/discord", "{\"as\":\"Rafa\"}");
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_DONE && !st.only_plays && seatapi_is_device_key(st.secret));
    r = seatapi_sign_in(id, "Rafa", st.secret, &dock);
    assert(r.status == 200 && !dock.apps && !dock.only_plays && !dock.only_game[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", DOCK, aud, token, sizeof token);
    assert(r.status == 200 && token[0] && calls_say("game", "") && calls_say("appKey", ""));

    // an answer that is too long is none: cut, it would be another key, PIN, name or page
    SeatApiSigninState cut;
    char body[160];
    static const char *const longer[] = {"\"pin\":\"1234567\"", "\"playKey\":\"d.0123abcd.0123456789abcdef0123456789abcdef0\"",
                                         "\"deviceKey\":\"d.0123abcd.0123456789abcdef0123456789abcdef0\""};
    assert(seatapi_signin_parse("{\"state\":\"done\",\"name\":\"Rafa\",\"pin\":\"123456\"}", &cut) && !strcmp(cut.secret, "123456"));
    assert(!seatapi_signin_parse("{\"state\":\"done\",\"name\":\"Rafa567890123456789\",\"pin\":\"123456\"}", &cut));
    for (size_t i = 0; i < sizeof longer / sizeof *longer; i++) {
        snprintf(body, sizeof body, "{\"state\":\"done\",\"name\":\"Rafa\",%s}", longer[i]);
        assert(!seatapi_signin_parse(body, &cut) && !cut.secret[0]);
    }
    char page[400] = "{\"apps\":\"https://play.example.net/";
    memset(page + strlen(page), 'a', 300);
    snprintf(page + strlen(page), 4, "\"}");
    fake("POST", "/test/v1/config", page);
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(is(&r, 0, "BAD_ANSWER") && !b.url[0]);

    // with apps, the page is on the network's site, and nowhere that a browser shouldn't go
    static const char *const nowhere[] = {"file:///C:", "javascript:alert(1)//", "https://a b", "https://", "https:///x", "https://play.example.net@elsewhere.example",
                                          "HTTPS:play.example.net", "https://a<b"};
    for (size_t i = 0; i < sizeof nowhere / sizeof *nowhere; i++) {
        char json[100];
        snprintf(json, sizeof json, "{\"apps\":\"%s\"}", nowhere[i]);
        fake("POST", "/test/v1/config", json);
        r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
        assert(is(&r, 0, "BAD_ANSWER") && !b.url[0]);
    }
    fake("POST", "/test/v1/config", "{\"apps\":\"https://play.example.net\"}");
    r = seatapi_signin_begin_app(id, "Handheld", "app_gone_0123456789abcdef01234567", &b);
    assert(is(&r, 403, "APP_KEY_ENDED"));
    r = seatapi_signin_begin(id, "Handheld", &b);
    assert(r.status == 200 && !strncmp(b.url, "http://localhost:", 17));   // no app's: as ever
    r = seatapi_signin_begin_app(id, "Handheld", NULL, &b);
    assert(is(&r, 400, "APP_KEY_INVALID"));   // this product has no key
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(r.status == 200 && !strncmp(b.url, "https://play.example.net/authorize?code=", 40) && strlen(b.code) == 9);
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_WAITING);
    fake("POST", "/test/v1/discord", "{\"as\":\"Rafa\"}");
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_DONE && st.only_plays && !strcmp(st.name, "Rafa") && !st.pin[0] && !st.created);
    r = seatapi_sign_in(id, st.name, st.secret, &dock);
    assert(r.status == 200 && dock.apps && dock.only_plays && !dock.only_game[0] && !dock.keeps_friends);

    // a token names a game, this one unless told another, and whose copy asks
    r = seatapi_identity_token(id, dock.token, aud, token, sizeof token);
    assert(is(&r, 403, "APP_REQUIRED") && !token[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", DOCK, aud, token, sizeof token);
    assert(r.status == 200 && token[0] && calls_say("game", "somegame") && calls_say("appKey", DOCK));
    r = seatapi_identity_token_as(id, &dock, "some\"game", DOCK, aud, token, sizeof token);
    assert(is(&r, 400, "GAME_INVALID"));
    r = seatapi_identity_token_as(id, &dock, "somegame", "app_gone_0123456789abcdef01234567", aud, token, sizeof token);
    assert(is(&r, 403, "APP_KEY_ENDED") && !token[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", "dock", aud, token, sizeof token);
    assert(is(&r, 400, "APP_KEY_INVALID"));
    r = seatapi_identity_token_for(id, "Rafa", "222222", aud, token, sizeof token);
    assert(r.status == 200 && calls_say("game", NPLN_PRODUCT_GAME) && calls_say("appKey", ""));

    // the launcher gives a game a key of its own: it plays that game, and makes none itself
    r = seatapi_play_key(id, dock.token, NULL, &k);
    assert(is(&r, 400, "GAME_INVALID"));
    SeatApiPlayKey first, none;
    r = seatapi_play_key(id, dock.token, "nobodys", &none);
    assert(is(&r, 403, "APP_UNKNOWN") && !none.id[0]);
    r = seatapi_play_key(id, dock.token, "somegame", &first);
    assert(r.status == 201);
    r = seatapi_play_key(id, dock.token, "somegame", &k);
    assert(r.status == 201 && seatapi_is_device_key(k.key) && strlen(k.id) == 8 && strcmp(k.key, st.secret));
    r = seatapi_sign_in(id, "Rafa", first.key, &game);
    assert(is(&r, 401, "PIN_WRONG"));   // one for each game: the last
    r = seatapi_sign_in(id, "Rafa", k.key, &game);
    assert(r.status == 200 && game.apps && game.only_plays && !strcmp(game.only_game, "somegame") && game.keeps_friends);
    fake("POST", "/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"friends\"}");
    r = seatapi_friend_remove(id, game.token, "Luz");
    assert(is(&r, 403, "KEY_LIMITED"));       // a game removes no friend ...
    r = seatapi_friend_remove(id, dock.token, "Luz");
    assert(r.status == 204);                  // ... and the launcher does
    fake("POST", "/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"request\"}");
    r = seatapi_friend_remove(id, game.token, "Luz");
    assert(r.status == 204);
    r = seatapi_identity_token_as(id, &game, NULL, NULL, aud, token, sizeof token);
    assert(r.status == 200 && calls_say("game", "somegame"));
    r = seatapi_identity_token_as(id, &game, "othergame", NULL, aud, token, sizeof token);
    assert(is(&r, 403, "KEY_LIMITED"));
    r = seatapi_play_key(id, game.token, "somegame", &none);
    assert(is(&r, 403, "KEY_LIMITED") && !none.key[0]);
    char own[9] = "";
    memcpy(own, st.secret + 2, 8);   // the launcher's own
    r = seatapi_play_key_end(id, game.token, own);
    assert(is(&r, 403, "KEY_LIMITED"));
    r = seatapi_play_key_end(id, dock.token, "../../x");
    assert(is(&r, 404, "KEY_NOT_FOUND"));
    r = seatapi_play_key_end(id, dock.token, k.id);
    assert(r.status == 204);
    r = seatapi_play_key_end(id, dock.token, k.id);
    assert(is(&r, 404, "KEY_NOT_FOUND"));
    r = seatapi_sign_in(id, "Rafa", k.key, &game);
    assert(is(&r, 401, "PIN_WRONG"));
    fake("POST", "/test/v1/config", "{\"apps\":\"\",\"discord\":false}");
}

// ---- servers_follow: the settings of a version that knew no Identity Provider, and a server that names one by now
static int calls_status(void) {
    const char *s = strstr(fake("GET", "/test/v1/state", NULL), "\"status\": ");
    return s ? atoi(s + 10) : -1;
}
static void old_settings(const char *server) {
    plat_lock(&G.lock);
    G.n = 0, G.log[0] = 0;
    plat_unlock(&G.lock);
    h_set(NULL, "server", "lobby.example:8905");   // the mod's own: the account's is `seat`
    h_set(NULL, "seat", server);
    h_set(NULL, "pin_name", "Rafa");
    h_set(NULL, "pin", "222222");
    h_set(NULL, "consent18", "1");
}
static void test_follow(void) {
    own_store("follow");
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    char idp[160], json[200];
    snprintf(idp, sizeof idp, "http://localhost:%s", strrchr(g_server, ':') + 1);
    snprintf(json, sizeof json, "{\"identity\":\"%s\"}", idp);
    online_core_set_server_key("seat");
    servers_on_selected = account_server_selected;
    servers_reset();
    assert(!servers_follow());                     // no core: nothing queued

    // the server keeps its own accounts: nothing changes
    old_settings(g_server);
    assert(online_core_start(&host) && servers_follow());   // right after the start: the settings not read yet
    on_worker(job_nothing, NULL);
    assert(setting_none("identity") && setting_is("pin", "222222") && !logged("servers: the server in use names"));
    online_core_stop();

    // it names one: found at the start with one request, the account goes along, the server stays as it was
    fake("POST", "/test/v1/config", json);
    old_settings(g_server);
    int before = calls_status();
    assert(online_core_start(&host) && servers_follow());
    on_worker(job_nothing, NULL);
    assert(setting_is("identity", idp) && setting_is("seat", g_server) && setting_is("server", "lobby.example:8905"));
    assert(setting_is("pin_name", "Rafa") && setting_is("pin", "222222") && setting_is("consent18", "1"));
    assert(logged("account: the server's accounts moved to its Identity Provider"));
    on_worker(job_nothing, NULL);                  // (the reload it queued)
    assert(snap().has_pin && seatapi_is_identity(snap().accounts) && done(account_check()) == ACCOUNT_SIGNED_IN);
    assert(before >= 0 && calls_status() - before <= 2);   // the server's, and the Identity Provider's own for its name
    // asked again: nothing more to follow
    plat_lock(&G.lock);
    G.log[0] = 0;
    plat_unlock(&G.lock);
    assert(servers_follow());
    on_worker(job_nothing, NULL);
    assert(setting_is("identity", idp) && !logged("servers: the server in use names"));
    online_core_stop();

    // the game went online with the account: fixed for this run, and nobody is asked
    old_settings(g_server);
    assert(online_core_start(&host));
    wait_read();
    online_core_mark_online();
    before = calls_status();
    assert(servers_follow());
    on_worker(job_nothing, NULL);
    assert(setting_none("identity") && calls_status() == before);
    online_core_stop();

    // a server that does not answer, and none chosen: the settings stay, an Identity Provider known before too
    old_settings(DEAD);
    h_set(NULL, "identity", idp);
    assert(online_core_start(&host) && servers_follow());
    on_worker(job_nothing, NULL);
    assert(setting_is("identity", idp) && setting_is("seat", DEAD) && setting_is("pin", "222222"));
    online_core_stop();
    old_settings("");
    assert(online_core_start(&host) && servers_follow());
    on_worker(job_nothing, NULL);
    assert(setting_none("identity") && setting_is("seat", ""));
    online_core_stop();

    fake("POST", "/test/v1/config", "{\"identity\":\"\"}");
    servers_on_selected = NULL;
    online_core_set_server_key(NULL);
}

// ---- the shared account store (store.h), as another game sees it: the test thread writes it as that game would
static int wait_setting(const char *key, const char *want) {   // want NULL: until the key is gone
    for (uint64_t until = plat_ms() + 20000; plat_ms() < until; plat_sleep_ms(20))
        if (want ? setting_is(key, want) : setting_none(key)) return 1;
    return 0;
}
static StoreAccount stored(const char *name, const char *pin) {
    StoreAccount a;
    memset(&a, 0, sizeof a);
    snprintf(a.name, sizeof a.name, "%s", name);
    snprintf(a.pin, sizeof a.pin, "%s", pin);
    a.consent = 1;
    return a;
}
static void start_shared(void) {
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    assert(online_core_start(&host));
    wait_read();
    assert(wait_setting("infinity.store", "1"));   // the migration ran at the start
    on_worker(job_nothing, NULL);
}

static void test_shared(void) {
    own_store("shared");
    StoreAccount got;
    online_core_set_server_key("seat");

    // the first start of this version: the account of the settings goes to the store, nothing asked of the player
    old_settings(g_server);
    assert(store_get(g_server, &got) == 0);
    start_shared();
    assert(store_get(g_server, &got) == 1 && !strcmp(got.name, "Rafa") && !strcmp(got.pin, "222222") && got.consent);
    assert(setting_is("pin_name", "Rafa") && logged("account: moved to the shared account store"));

    // another game signs in with another gamertag: this one follows, while it runs
    StoreAccount luz = stored("Luz", "333333");
    assert(store_put(g_server, &luz));
    assert(wait_setting("pin_name", "Luz") && setting_is("pin", "333333") && setting_is("consent18", "1"));
    on_worker(job_nothing, NULL);
    assert(!strcmp(snap().name, "Luz") && snap().has_pin);
    // ... and signs out: here too
    assert(store_remove(g_server, "Luz"));
    assert(wait_setting("pin_name", NULL) && setting_none("pin"));
    on_worker(job_nothing, NULL);
    assert(!snap().has_pin && logged("was signed out in another game"));

    // here: a sign-in goes to the store, a sign-out leaves it (every game signs out)
    assert(done(account_use_pin("Rafa", "222222")) == ACCOUNT_SIGNED_IN);
    assert(store_get(g_server, &got) == 1 && !strcmp(got.name, "Rafa"));
    assert(done(account_sign_out()) == ACCOUNT_SIGNED_OUT);
    assert(store_get(g_server, &got) == 0 && !strcmp(got.out_name, "Rafa"));
    online_core_stop();

    // the migration, the store holding another gamertag (another game came first): the store's is the one
    assert(store_put(g_server, &luz));
    old_settings(g_server);
    start_shared();
    assert(setting_is("pin_name", "Luz") && setting_is("pin", "333333"));
    assert(store_get(g_server, &got) == 1 && !strcmp(got.name, "Luz"));
    online_core_stop();

    // ... holding this gamertag with another PIN: the one the server takes stays, in both
    StoreAccount stale = stored("Rafa", "999999");
    assert(store_put(g_server, &stale));
    old_settings(g_server);
    start_shared();
    assert(store_get(g_server, &got) == 1 && !strcmp(got.pin, "222222"));
    assert(setting_is("pin_name", "Rafa") && setting_is("pin", "222222"));
    online_core_stop();

    // ... saying this gamertag was signed out: signed out here too
    assert(store_remove(g_server, "Rafa"));
    old_settings(g_server);
    start_shared();
    assert(setting_none("pin_name") && setting_none("pin"));
    online_core_stop();

    // ... unreadable: the settings stay, and the migration is tried at the next start
    old_settings(g_server);
    char path[1100];
    assert(store_path(path, sizeof path) && plat_write_private(path, "not a store", 11));
    OnlineHost host = host_of(ONLINE_HOST_GAME);
    assert(online_core_start(&host));
    wait_read();
    on_worker(job_nothing, NULL);
    on_worker(job_nothing, NULL);
    assert(setting_is("pin_name", "Rafa") && setting_is("pin", "222222") && setting_none("infinity.store"));
    online_core_stop();
    pin_is_secret("222222");
    pin_is_secret("333333");
    online_core_set_server_key(NULL);
}

int main(int argc, char **argv) {
    assert(argc == 3);
    char text[32];
    long len = plat_read_file(argv[1], text, sizeof text - 1);
    assert(len > 0);
    text[len] = 0;
    snprintf(g_server, sizeof g_server, "http://127.0.0.1:%d", atoi(text));
    snprintf(g_dir, sizeof g_dir, "%s", argv[2]);
    test_pure();
    test_providers();
    test_account();
    test_identity();
    test_follow();
    test_discord();
    test_apps();
    test_shared();
    printf("test_account: ok\n");
    return 0;
}
