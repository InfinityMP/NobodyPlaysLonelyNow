// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/core.c).
// The online core: see core.h. Two locks: g_life orders start and stop (held over the worker's join, never taken by
// the worker), g_lock guards the state, the queue and the host's table (held for copies only, never while a job, an
// edit's host call or the host's own code runs).
#include "core.h"

#include "../plat.h"
#include "../seatapi.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { MAX_JOBS = 32 };

static PlatLock g_life = PLAT_LOCK_INIT;
static PlatLock g_lock = PLAT_LOCK_INIT;
static OnlineSnapshot g_state;
static OnlineHost g_host;        // the running core's; zero otherwise
static int g_running, g_quit;
static PlatThread *g_thread;
static PlatEvent *g_wake;        // auto-reset, made once (plat events are never freed): a job waits, or the core stops
static struct { OnlineJob fn; void *arg; } g_jobs[MAX_JOBS];
static unsigned g_head, g_count;
static int32_t g_threads;

static OnlineHost host_now(void) {
    plat_lock_shared(&g_lock);
    OnlineHost h = g_host;
    plat_unlock_shared(&g_lock);
    return h;
}

static volatile int32_t g_went_online;   // online_core_mark_online, since the core last started

void online_core_mark_online(void) {
    if (!plat_xchg(&g_went_online, 1)) online_core_log("online: the game went online: its setup is fixed for this run");
}

int online_core_setup_locked(void) {
    plat_lock_shared(&g_lock);
    int game = g_running && g_host.where == ONLINE_HOST_GAME;
    plat_unlock_shared(&g_lock);
    return game && plat_load(&g_went_online);
}

int online_core_running(void) {
    plat_lock_shared(&g_lock);
    int on = g_running;
    plat_unlock_shared(&g_lock);
    return on;
}

int online_core_threads(void) { return (int)plat_load(&g_threads); }

void online_core_snapshot(OnlineSnapshot *out) {
    plat_lock_shared(&g_lock);
    *out = g_state;
    plat_unlock_shared(&g_lock);
}

static PlatLock g_change_lock = PLAT_LOCK_INIT;
static void (*g_change_hooks[4])(void);
static int g_nchange;

int online_core_on_change(void (*fn)(void)) {
    int kept = 0;
    plat_lock(&g_change_lock);
    for (int i = 0; i < g_nchange && !kept; i++) kept = g_change_hooks[i] == fn;
    if (!kept && fn && g_nchange < 4) g_change_hooks[g_nchange++] = fn, kept = 1;
    plat_unlock(&g_change_lock);
    return kept;
}

static void changed(void) {
    for (int i = 0;; i++) {
        plat_lock_shared(&g_change_lock);
        void (*fn)(void) = i < g_nchange ? g_change_hooks[i] : NULL;
        plat_unlock_shared(&g_change_lock);
        if (!fn) break;
        fn();
    }
}

void online_core_edit(OnlineEdit edit, void *arg) {
    plat_lock(&g_lock);
    uint32_t rev = g_state.rev;
    if (edit) edit(&g_state, arg);
    g_state.rev = rev + 1, g_state.running = g_running, g_state.where = g_running ? g_host.where : 0;   // the core's own
    void (*invalidate)(void *) = g_running ? g_host.invalidate : NULL;
    void *ctx = g_host.ctx;
    plat_unlock(&g_lock);
    if (invalidate) invalidate(ctx);
    changed();
}

int online_core_setting_get(const char *key, char *out, size_t cap) {
    OnlineHost h = host_now();
    if (cap) out[0] = 0;
    return h.setting_get ? h.setting_get(h.ctx, key, out, cap) : 0;
}

int online_core_setting_set(const char *key, const char *value) {
    OnlineHost h = host_now();
    return h.setting_set ? h.setting_set(h.ctx, key, value) : 0;
}

void online_core_log(const char *fmt, ...) {
    OnlineHost h = host_now();
    if (!h.log) return;
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    h.log(h.ctx, line);
}

int online_core_post(OnlineJob job, void *arg) {
    int queued = 0;
    plat_lock(&g_lock);
    if (g_running && job && g_count < MAX_JOBS) {
        unsigned at = (g_head + g_count++) % MAX_JOBS;
        g_jobs[at].fn = job, g_jobs[at].arg = arg;
        queued = 1;
    }
    plat_unlock(&g_lock);
    if (queued) plat_event_set(g_wake);
    return queued;
}

static const char *g_server_key = "server";   // written before the core starts, read by its worker

void online_core_set_server_key(const char *key) { g_server_key = key && *key ? key : "server"; }
const char *online_core_server_key(void) { return g_server_key; }

int online_core_accounts(char *out, size_t cap) {
    char server[256] = "", identity[256] = "";
    if (cap) out[0] = 0;
    online_core_setting_get(g_server_key, server, sizeof server);
    online_core_setting_get(ONLINE_IDENTITY_KEY, identity, sizeof identity);
    return server[0] && seatapi_accounts_base(server, identity, out, cap);
}

// ---- the Identity Provider's name (OnlineSnapshot.identity_name). The worker's thread only.
static char g_named[300];          // the accounts address whose name was asked for this run
static uint64_t g_named_at;        // when (plat_ms): asked again at most once a minute while it does not answer

// The name kept for the Identity Provider at accounts (ONLINE_IDENTITY_NAME_KEY: "<base> <name>"), or "".
static void kept_name(const char *accounts, char *out, size_t cap) {
    char kept[400] = "", base[300];
    out[0] = 0;
    if (!seatapi_is_identity(accounts)) return;
    seatapi_untag(accounts, base, sizeof base);
    online_core_setting_get(ONLINE_IDENTITY_NAME_KEY, kept, sizeof kept);
    size_t n = strlen(base);
    if (n && !strncmp(kept, base, n) && kept[n] == ' ') snprintf(out, cap, "%s", kept + n + 1);
}

typedef struct { char accounts[300], name[64]; int discord; } Named;
static void named_apply(OnlineSnapshot *s, void *arg) {
    const Named *n = arg;
    if (strcmp(s->accounts, n->accounts)) return;   // another server was chosen meanwhile
    snprintf(s->identity_name, sizeof s->identity_name, "%s", n->name);
    s->discord_sign_in = n->discord, s->identity_read = 1;
    s->reloads++;
}

static void job_identity_name(void *arg) {
    (void)arg;
    Named n = {0};
    SeatApiStatus st;
    if (!online_core_accounts(n.accounts, sizeof n.accounts) || !seatapi_is_identity(n.accounts)) return;
    SeatApiResult r = seatapi_status(n.accounts, &st);   // a tagged address: the Identity Provider's own status
    free(st.lobby_ca);
    if (r.status != 200 || !st.name[0]) {
        online_core_log("core: the Identity Provider's name was not read (%d %s)", r.status, r.code);
        return;
    }
    char base[300], kept[400];
    seatapi_untag(n.accounts, base, sizeof base);
    snprintf(n.name, sizeof n.name, "%s", st.name);
    n.discord = st.discord_sign_in;
    snprintf(kept, sizeof kept, "%s %s", base, n.name);
    online_core_setting_set(ONLINE_IDENTITY_NAME_KEY, kept);
    online_core_edit(named_apply, &n);
}

// ---- the account as the settings have it (<id>.ini: consent18, the server's key, identity, pin_name, pin)
typedef struct { int consent, has_pin, pin_is_key, discord_made; char server[256], identity[256], accounts[300], identity_name[64], name[64]; } Account;

// online_core_ask_identity: the Identity Provider's status asked again, at most every 5 s (any thread)
static uint64_t g_identity_asked;
int online_core_ask_identity(void) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    if (!s.running || s.identity_read || !seatapi_is_identity(s.accounts)) return 0;
    const uint64_t now = plat_ms(), was = __atomic_load_n(&g_identity_asked, __ATOMIC_ACQUIRE);
    if (was && now - was < 5000) return 0;
    uint64_t expect = was;
    if (!__atomic_compare_exchange_n(&g_identity_asked, &expect, now, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) return 0;
    return online_core_post(job_identity_name, NULL);
}

static void account_apply(OnlineSnapshot *s, void *arg) {
    const Account *a = arg;
    s->account_read = 1;
    if (strcmp(s->accounts, a->accounts)) s->discord_sign_in = s->identity_read = 0;   // another Identity Provider: asked again (job_reload)
    s->consent = a->consent, s->has_pin = a->has_pin, s->pin_is_key = a->pin_is_key, s->discord_made = a->discord_made;
    memcpy(s->server, a->server, sizeof s->server);
    memcpy(s->identity, a->identity, sizeof s->identity);
    memcpy(s->accounts, a->accounts, sizeof s->accounts);
    memcpy(s->identity_name, a->identity_name, sizeof s->identity_name);
    memcpy(s->name, a->name, sizeof s->name);
    s->reloads++;
}

static void job_reload(void *arg) {
    (void)arg;
    Account a = {0};
    char consent[8] = "", pin[SEATAPI_SECRET_MAX + 1] = "";
    online_core_setting_get("consent18", consent, sizeof consent);
    online_core_setting_get(g_server_key, a.server, sizeof a.server);
    online_core_setting_get(ONLINE_IDENTITY_KEY, a.identity, sizeof a.identity);
    online_core_accounts(a.accounts, sizeof a.accounts);
    kept_name(a.accounts, a.identity_name, sizeof a.identity_name);
    online_core_setting_get("pin_name", a.name, sizeof a.name);
    online_core_setting_get("pin", pin, sizeof pin);
    a.consent = !strcmp(consent, "1");
    a.has_pin = pin[0] != 0;
    a.pin_is_key = seatapi_is_device_key(pin);
    char discord[8] = "";
    online_core_setting_get(DISCORD_KEY, discord, sizeof discord);
    a.discord_made = !strcmp(discord, "1");
    memset(pin, 0, sizeof pin);
    online_core_edit(account_apply, &a);
    // its name is read once a run (it may have changed), or again a minute after a failure; behind the jobs queued now
    if (seatapi_is_identity(a.accounts) && (strcmp(g_named, a.accounts) || (!a.identity_name[0] && plat_ms() - g_named_at >= 60000))) {
        snprintf(g_named, sizeof g_named, "%s", a.accounts);
        g_named_at = plat_ms();
        online_core_post(job_identity_name, NULL);
    }
}

int online_core_reload(void) { return online_core_post(job_reload, NULL); }

// ---- what the worker does by itself (online_core_on_tick)
static PlatLock g_tick_lock = PLAT_LOCK_INIT;
static void (*g_tick_hooks[4])(void);
static int g_ntick;

int online_core_on_tick(void (*fn)(void)) {
    int kept = 0;
    plat_lock(&g_tick_lock);
    for (int i = 0; i < g_ntick && !kept; i++) kept = g_tick_hooks[i] == fn;
    if (!kept && fn && g_ntick < 4) g_tick_hooks[g_ntick++] = fn, kept = 1;
    plat_unlock(&g_tick_lock);
    return kept;
}

static void job_tick(void *arg) {
    (void)arg;
    for (int i = 0;; i++) {
        plat_lock_shared(&g_tick_lock);
        void (*fn)(void) = i < g_ntick ? g_tick_hooks[i] : NULL;
        plat_unlock_shared(&g_tick_lock);
        if (!fn) break;
        fn();
    }
}

// ---- the worker: the queue in order, asleep between jobs
static void worker(void *arg) {
    (void)arg;
    for (;;) {
        OnlineJob fn = NULL;
        void *job_arg = NULL;
        plat_lock(&g_lock);
        int quit = g_quit;
        if (!quit && g_count) {
            fn = g_jobs[g_head].fn, job_arg = g_jobs[g_head].arg;
            g_head = (g_head + 1) % MAX_JOBS, g_count--;
        }
        plat_unlock(&g_lock);
        if (quit) break;
        if (fn) fn(job_arg);
        else if (!plat_event_wait(g_wake, ONLINE_CORE_TICK_MS)) job_tick(NULL);   // nothing to do for a while
    }
    plat_add(&g_threads, -1);
}

static void running_set(const OnlineHost *host) {   // host NULL: stopped
    plat_lock(&g_lock);
    g_running = host != NULL, g_quit = host == NULL;
    g_head = g_count = 0;
    if (host) g_host = *host, g_named[0] = 0, g_named_at = 0;   // (no worker yet) the name is asked again this run
    else memset(&g_host, 0, sizeof g_host);
    g_state.rev++;
    g_state.running = g_running, g_state.where = host ? host->where : 0;
    if (host) {   // whatever a run before read may be another player's: empty until this one reads
        g_state.account_read = g_state.consent = g_state.has_pin = g_state.pin_is_key = g_state.discord_made = g_state.identity_read = 0;
        g_state.server[0] = g_state.name[0] = 0;
        g_state.reloads = 0;
        memset(&g_state.acct, 0, sizeof g_state.acct);
    }
    plat_unlock(&g_lock);
}

int online_core_start(const OnlineHost *host) {
    plat_lock(&g_life);
    int on = online_core_running();
    if (!on && host) {
        if (!g_wake) g_wake = plat_event_new(0);
        if (g_wake) {
            plat_store(&g_went_online, 0);   // a core started anew: its host goes online again first (the next
                                             // Online Play in the game marks it at once)
            running_set(host);
            plat_inc(&g_threads);
            g_thread = plat_thread_new(worker, NULL);
            if (g_thread) {
                on = 1;
                online_core_reload();
                online_core_post(job_tick, NULL);
            } else {
                plat_add(&g_threads, -1);
                running_set(NULL);
            }
        }
    }
    plat_unlock(&g_life);
    return on;
}

// ---- DISCORD_REQUIRED: one function of the product's, told from whichever thread got the answer
static void (*volatile g_discord_required)(void);

void online_core_on_discord_required(void (*fn)(void)) { __atomic_store_n(&g_discord_required, fn, __ATOMIC_SEQ_CST); }

void online_core_discord_required(void) {
    void (*fn)(void) = __atomic_load_n(&g_discord_required, __ATOMIC_SEQ_CST);
    if (fn) fn();
}

// ---- services with their own threads: told to stop first (their own lock: fn may be registered from any thread)
enum { MAX_STOP_HOOKS = 8 };
static PlatLock g_hooks_lock = PLAT_LOCK_INIT;
static void (*g_stop_hooks[MAX_STOP_HOOKS])(void);
static int g_nhooks;

int online_core_on_stop(void (*fn)(void)) {
    int kept = 0;
    plat_lock(&g_hooks_lock);
    for (int i = 0; i < g_nhooks && !kept; i++) kept = g_stop_hooks[i] == fn;
    if (!kept && fn && g_nhooks < MAX_STOP_HOOKS) g_stop_hooks[g_nhooks++] = fn, kept = 1;
    plat_unlock(&g_hooks_lock);
    return kept;
}

void online_core_stop(void) {
    plat_lock(&g_life);
    if (online_core_running()) {
        for (int i = 0;; i++) {   // the core still runs: a service's thread may be in a call of it
            plat_lock_shared(&g_hooks_lock);
            void (*fn)(void) = i < g_nhooks ? g_stop_hooks[i] : NULL;
            plat_unlock_shared(&g_hooks_lock);
            if (!fn) break;
            fn();
        }
        // no new jobs and no host calls from here on; the job that runs now ends on its own (not from a job: the
        // worker cannot wait for itself)
        plat_lock(&g_lock);
        g_running = 0, g_quit = 1;
        plat_unlock(&g_lock);
        plat_event_set(g_wake);
        plat_thread_join(g_thread);
        g_thread = NULL;
        running_set(NULL);
    }
    plat_unlock(&g_life);
}
