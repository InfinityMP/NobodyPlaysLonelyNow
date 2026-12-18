// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Sign in with Discord: see signin.h. g_life orders start and stop (never taken by the thread); g_lock guards the
// view and the request the thread takes (held for copies only, never over a request).
#include "signin.h"

#include "account.h"
#include "core.h"

#include "../plat.h"

#include <stdio.h>
#include <string.h>

static PlatLock g_life = PLAT_LOCK_INIT;
static PlatLock g_lock = PLAT_LOCK_INIT;
static SigninView g_view;
static char g_poll[SEATAPI_SIGNIN_TOKEN_MAX + 1];   // the sign-in's poll token (never in the view)
static char g_accounts[300];                         // the Identity Provider it runs at
static char g_finish[SEATAPI_NAME_MAX + 1];          // a name to finish with, for the thread
static char g_check[SEATAPI_NAME_MAX + 1];           // a name to look up, for the thread
static int g_reopen;                                 // open the page again, for the thread
static int g_link;                                   // the run is a Link Discord (the gamertag and PIN read at its start)
static uint32_t g_run;                               // counts signin_start / cancel: a request of an older run is dropped
static uint64_t g_expires_ms, g_interval_ms = 2000;
static char g_device[48];
static void (*volatile g_open)(const char *url);
static int32_t g_on, g_quit, g_threads;
static PlatThread *g_thread;
static PlatEvent *g_wake;
static int g_ms_per_s = 1000;

void signin_set_pace(int ms_per_second) { g_ms_per_s = ms_per_second > 0 ? ms_per_second : 1000; }
int signin_threads(void) { return (int)plat_load(&g_threads); }
void signin_set_opener(void (*open_url)(const char *url)) { __atomic_store_n(&g_open, open_url, __ATOMIC_SEQ_CST); }

void signin_set_device(const char *label) {
    plat_lock(&g_lock);
    snprintf(g_device, sizeof g_device, "%s", label ? label : "");
    plat_unlock(&g_lock);
}

const char *signin_device(void) {
    if (g_device[0]) return g_device;
#ifdef _WIN32
    return "Windows PC";
#else
    char deck[8] = "";
    if (plat_getenv("SteamDeck", deck, sizeof deck) && !strcmp(deck, "1")) return "Steam Deck";
    return "Linux PC";
#endif
}

void signin_view(SigninView *out) {
    plat_lock_shared(&g_lock);
    *out = g_view;
    if (out->state == SIGNIN_WAITING || out->state == SIGNIN_CONFIRMING) {
        const uint64_t now = plat_ms();
        out->seconds_left = g_expires_ms > now ? (int)((g_expires_ms - now + 999) / 1000) : 0;
    }
    plat_unlock_shared(&g_lock);
}

static void changed(void) { online_core_edit(NULL, NULL); }   // the shown page is built again

// g_lock held: the sign-in is over, with an error or none.
static void end_locked(const char *code, const char *message, int retry_after) {
    memset(g_poll, 0, sizeof g_poll);
    g_finish[0] = g_check[0] = 0;
    g_reopen = 0;
    g_view.state = SIGNIN_IDLE;
    g_view.code[0] = g_view.url[0] = g_view.suggested[0] = g_view.discord_name[0] = g_view.checked[0] = 0;
    snprintf(g_view.error_code, sizeof g_view.error_code, "%s", code ? code : "");
    snprintf(g_view.error, sizeof g_view.error, "%s", message ? message : "");
    g_view.retry_after = retry_after;
    g_view.gamertag[0] = 0;
    g_view.rev++;
}

static void end_run(uint32_t run, const char *code, const char *message, int retry_after) {
    plat_lock(&g_lock);
    if (run == g_run) end_locked(code, message, retry_after);
    plat_unlock(&g_lock);
    changed();
}

// ---- the thread
static int pause_ms(uint32_t ms) {
    if (!plat_load(&g_quit)) plat_event_wait(g_wake, ms ? ms : 1);
    return plat_load(&g_quit) != 0;
}

static void open_page(const char *url) {
    void (*open)(const char *) = __atomic_load_n(&g_open, __ATOMIC_SEQ_CST);
    if (open && url[0]) open(url);
}

// A sign-in's start: the code, and the page in the browser.
static void do_begin(uint32_t run, const char *accounts, int link) {
    SeatApiSignin b;
    SeatApiResult r;
    if (link) {   // the gamertag in use and its PIN prove it is the player's
        char name[SEATAPI_NAME_MAX + 1] = "", pin[SEATAPI_SECRET_MAX + 1] = "";
        online_core_setting_get("pin_name", name, sizeof name);
        online_core_setting_get("pin", pin, sizeof pin);
        r = seatapi_signin_begin_link(accounts, signin_device(), name, pin, &b);
        memset(pin, 0, sizeof pin);
    } else {
        r = seatapi_signin_begin(accounts, signin_device(), &b);
    }
    if (r.status != 200) {
        online_core_log("signin: %s not started (%d %s)", link ? "Link Discord" : "a sign-in", r.status, r.code);
        end_run(run, r.code, r.message, r.retry_after);
        return;
    }
    plat_lock(&g_lock);
    const int mine = run == g_run;
    if (mine) {
        snprintf(g_poll, sizeof g_poll, "%s", b.poll_token);
        snprintf(g_view.code, sizeof g_view.code, "%s", b.code);
        snprintf(g_view.url, sizeof g_view.url, "%s", b.url);
        g_view.state = SIGNIN_WAITING;
        g_view.rev++;
        g_expires_ms = plat_ms() + (uint64_t)b.expires_in * 1000u;
        g_interval_ms = (uint64_t)b.interval * (uint64_t)g_ms_per_s;
    }
    plat_unlock(&g_lock);
    memset(&b, 0, sizeof b);
    if (!mine) return;
    online_core_log("signin: a code is shown");
    changed();
    char url[300];
    plat_lock_shared(&g_lock);
    snprintf(url, sizeof url, "%s", g_view.url);
    plat_unlock_shared(&g_lock);
    open_page(url);
}

// What a poll or a finish said: the view follows; DONE hands the account over.
static void apply(uint32_t run, const SeatApiResult *r, const SeatApiSigninState *st, int finishing) {
    if (r->status == 404) {
        end_run(run, "EXPIRED", r->message, 0);
        return;
    }
    if (r->status != 200) {
        if (finishing) {   // a name refused: still choosing, with why
            plat_lock(&g_lock);
            if (run == g_run) {
                g_view.state = SIGNIN_CHOOSE;
                snprintf(g_view.error_code, sizeof g_view.error_code, "%s", r->code);
                snprintf(g_view.error, sizeof g_view.error, "%s", r->message);
                g_view.retry_after = r->retry_after;
                g_view.rev++;
            }
            plat_unlock(&g_lock);
            changed();
        }
        return;   // a poll that failed: asked again at the next interval (the code lapses on its own)
    }
    if (st->state == SEATAPI_SIGNIN_DONE) {
        plat_lock(&g_lock);
        const int mine = run == g_run;
        if (mine) {
            memset(g_poll, 0, sizeof g_poll);
            g_view.state = SIGNIN_SAVING;
            g_view.error_code[0] = g_view.error[0] = 0;
            snprintf(g_view.avatar_url, sizeof g_view.avatar_url, "%s", st->avatar_url);
            g_view.rev++;
        }
        plat_unlock(&g_lock);
        if (!mine) return;
        changed();
        // Link Discord: the gamertag in use, tied; kept with its PIN, as a Discord one from now on
        char pin[SEATAPI_SECRET_MAX + 1] = "";
        if (st->linked) online_core_setting_get("pin", pin, sizeof pin);
        // the account's one action slot may be taken a moment (a check that runs): a few tries
        int queued = 0;
        for (int i = 0; i < 50 && !queued && !plat_load(&g_quit); i++) {
            queued = account_take_signin(st->name, st->linked ? pin : st->secret);
            if (!queued) pause_ms(100);
        }
        memset(pin, 0, sizeof pin);
        // SAVING until the account's action ended, so the page goes from the sign-in straight to the account
        for (int i = 0; queued && i < 600 && !plat_load(&g_quit); i++) {
            OnlineSnapshot s;
            online_core_snapshot(&s);
            if (!s.running || s.acct.busy != ACCOUNT_OP_DISCORD) break;
            pause_ms(50);
        }
        online_core_log("signin: done (%s)%s", st->linked ? "linked" : st->created ? "a gamertag made" : "a device key", queued ? "" : ", but not saved");
        end_run(run, queued ? "" : "NOT_SAVED", queued ? "" : "the account could not be saved", 0);
        return;
    }
    if (st->state == SEATAPI_SIGNIN_FAILED) {
        online_core_log("signin: failed (%s)", st->code);
        plat_lock(&g_lock);
        if (run == g_run) {
            end_locked(st->code, st->message, 0);
            snprintf(g_view.gamertag, sizeof g_view.gamertag, "%s", st->gamertag);   // (DISCORD_HAS_GAMERTAG)
        }
        plat_unlock(&g_lock);
        changed();
        return;
    }
    plat_lock(&g_lock);
    if (run == g_run) {
        int state = st->state == SEATAPI_SIGNIN_CHOOSE ? SIGNIN_CHOOSE
                  : st->state == SEATAPI_SIGNIN_CONFIRMING ? SIGNIN_CONFIRMING : SIGNIN_WAITING;
        if (finishing) state = SIGNIN_CHOOSE;
        int moved = g_view.state != state;
        if (st->state == SEATAPI_SIGNIN_CHOOSE && strcmp(g_view.suggested, st->suggested)) {
            snprintf(g_view.suggested, sizeof g_view.suggested, "%s", st->suggested);
            snprintf(g_view.discord_name, sizeof g_view.discord_name, "%s", st->discord_name);
            snprintf(g_view.avatar_url, sizeof g_view.avatar_url, "%s", st->avatar_url);
            moved = 1;
        }
        g_view.state = state;
        if (moved) g_view.rev++;
    }
    plat_unlock(&g_lock);
    changed();
}

// Whether a name is free (signin_check): back to CHOOSE with the answer.
static void do_check(uint32_t run, const char *accounts, const char *name) {
    SeatApiProfile p;
    SeatApiResult r = seatapi_profile_get(accounts, name, &p);
    const char *code = r.status == 400 ? "NAME_INVALID"
                     : r.status == 200 && p.registered ? "NAME_REGISTERED"
                     : r.status == 200 && p.reserved ? "NAME_RESERVED" : "";
    plat_lock(&g_lock);
    if (run == g_run && g_view.state == SIGNIN_CHECKING) {
        g_view.state = SIGNIN_CHOOSE;
        snprintf(g_view.error_code, sizeof g_view.error_code, "%s", code);
        snprintf(g_view.error, sizeof g_view.error, "%s", code[0] ? r.message : "");
        snprintf(g_view.checked, sizeof g_view.checked, "%s", code[0] ? "" : name);   // (not asked: the finish says it)
        g_view.rev++;
    }
    plat_unlock(&g_lock);
    changed();
}

static void service(void *arg) {
    (void)arg;
    uint64_t next_poll = 0;
    while (!plat_load(&g_quit)) {
        char accounts[300], poll[SEATAPI_SIGNIN_TOKEN_MAX + 1], finish[SEATAPI_NAME_MAX + 1], check[SEATAPI_NAME_MAX + 1], url[300];
        plat_lock(&g_lock);
        const uint32_t run = g_run;
        const int state = g_view.state, reopen = g_reopen, link = g_link;
        const uint64_t expires = g_expires_ms, interval = g_interval_ms;
        snprintf(accounts, sizeof accounts, "%s", g_accounts);
        snprintf(poll, sizeof poll, "%s", g_poll);
        snprintf(finish, sizeof finish, "%s", g_finish);
        snprintf(check, sizeof check, "%s", g_check);
        snprintf(url, sizeof url, "%s", g_view.url);
        g_finish[0] = g_check[0] = 0, g_reopen = 0;
        if (finish[0] && state == SIGNIN_CHOOSE) g_view.state = SIGNIN_FINISHING, g_view.rev++;
        plat_unlock(&g_lock);

        const uint64_t now = plat_ms();
        if (state == SIGNIN_STARTING) {
            do_begin(run, accounts, link);
            next_poll = plat_ms() + interval;
        } else if ((state == SIGNIN_WAITING || state == SIGNIN_CONFIRMING) && now >= expires) {
            end_run(run, "EXPIRED", "the code is older than 10 minutes", 0);
        } else if (state == SIGNIN_CHECKING && check[0]) {
            do_check(run, accounts, check);
        } else if (state == SIGNIN_CHOOSE && finish[0]) {
            changed();
            SeatApiSigninState st;
            SeatApiResult r = seatapi_signin_finish(accounts, poll, finish, &st);
            apply(run, &r, &st, 1);
            memset(&st, 0, sizeof st);
        } else if ((state == SIGNIN_WAITING || state == SIGNIN_CONFIRMING) && now >= next_poll) {
            if (reopen) open_page(url);
            SeatApiSigninState st;
            SeatApiResult r = seatapi_signin_poll(accounts, poll, &st);
            apply(run, &r, &st, 0);
            memset(&st, 0, sizeof st);
            next_poll = plat_ms() + interval;
        } else {
            if (reopen) open_page(url);
            const int active = state == SIGNIN_WAITING || state == SIGNIN_CONFIRMING;
            uint64_t wait = active && next_poll > now ? next_poll - now : active ? 1 : 60000;
            if (pause_ms((uint32_t)(wait > 60000 ? 60000 : wait))) break;
        }
        memset(poll, 0, sizeof poll);
    }
    plat_add(&g_threads, -1);
}

// ---- life
void signin_stop(void) {
    plat_lock(&g_life);
    if (plat_load(&g_on)) {
        plat_store(&g_quit, 1);
        plat_event_set(g_wake);
        plat_thread_join(g_thread);
        g_thread = NULL;
        plat_store(&g_on, 0);
        plat_lock(&g_lock);
        g_run++;
        end_locked("", "", 0);
        plat_unlock(&g_lock);
    }
    plat_unlock(&g_life);
}

static int ensure_thread(void) {
    plat_lock(&g_life);
    int on = plat_load(&g_on);
    if (!on && online_core_running() && online_core_on_stop(signin_stop)) {
        if (!g_wake) g_wake = plat_event_new(0);
        if (g_wake) {
            plat_event_reset(g_wake);
            plat_store(&g_quit, 0);
            plat_store(&g_on, 1);
            plat_inc(&g_threads);
            g_thread = plat_thread_new(service, NULL);
            if (g_thread) on = 1;
            else {
                plat_add(&g_threads, -1);
                plat_store(&g_on, 0);
            }
        }
    }
    plat_unlock(&g_life);
    return on;
}

static int start(int link) {
    char accounts[300];
    if (!online_core_running() || online_core_setup_locked() || !online_core_accounts(accounts, sizeof accounts) ||
        !seatapi_is_identity(accounts) || !ensure_thread())
        return 0;
    plat_lock(&g_lock);
    g_run++;
    end_locked("", "", 0);
    snprintf(g_accounts, sizeof g_accounts, "%s", accounts);
    g_link = link;
    g_view.state = SIGNIN_STARTING;
    g_view.linking = link;
    g_view.avatar_url[0] = 0;
    g_view.rev++;
    plat_unlock(&g_lock);
    plat_event_set(g_wake);
    changed();
    return 1;
}

int signin_start(void) { return start(0); }

int signin_link(void) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    if (!s.has_pin || !s.name[0] || s.pin_is_key) return 0;   // a gamertag with its PIN, signed in
    return start(1);
}

int signin_check(const char *name) {
    plat_lock(&g_lock);
    const int ok = g_view.state == SIGNIN_CHOOSE;
    if (ok && !seatapi_name_ok(name)) {   // said at once: no request
        snprintf(g_view.error_code, sizeof g_view.error_code, "NAME_INVALID");
        g_view.error[0] = g_view.checked[0] = 0;
        g_view.rev++;
    } else if (ok) {
        snprintf(g_check, sizeof g_check, "%s", name);
        g_view.state = SIGNIN_CHECKING;
        g_view.error_code[0] = g_view.error[0] = g_view.checked[0] = 0;
        g_view.rev++;
    }
    plat_unlock(&g_lock);
    if (ok) plat_event_set(g_wake), changed();
    return ok && seatapi_name_ok(name);
}

int signin_finish(const char *name) {
    if (!seatapi_name_ok(name)) return 0;
    plat_lock(&g_lock);
    const int ok = g_view.state == SIGNIN_CHOOSE;
    if (ok) {
        snprintf(g_finish, sizeof g_finish, "%s", name);
        g_view.error_code[0] = g_view.error[0] = 0;
        g_view.rev++;
    }
    plat_unlock(&g_lock);
    if (ok) plat_event_set(g_wake), changed();
    return ok;
}

int signin_reopen(void) {
    plat_lock(&g_lock);
    const int ok = g_view.state == SIGNIN_WAITING && g_view.url[0];
    if (ok) g_reopen = 1;
    plat_unlock(&g_lock);
    if (ok) plat_event_set(g_wake);
    return ok;
}

void signin_cancel(void) {
    plat_lock(&g_lock);
    const int had = g_view.state != SIGNIN_IDLE || g_view.error[0];
    g_run++;
    end_locked("", "", 0);
    plat_unlock(&g_lock);
    if (had) changed();
}

void signin_clear_error(void) {
    plat_lock(&g_lock);
    const int had = g_view.state == SIGNIN_IDLE && (g_view.error[0] || g_view.error_code[0]);
    if (had) g_view.error[0] = g_view.error_code[0] = 0, g_view.rev++;
    plat_unlock(&g_lock);
    if (had) changed();
}
