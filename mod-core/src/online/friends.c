// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/friendsvc.c).
// Friends on a server of the product: see friends.h. g_life orders start and stop (held over the join, never taken by the
// service's thread or a job); g_lock guards the view, the account in use and its token (held for copies only, never
// over a request or a seam's call).
#include "friends.h"

#include "core.h"

#include "../plat.h"

#include <stdio.h>
#include <string.h>

typedef struct Ident {
    int why;                          // FRIENDS_ON when there is an account to sign in with, else why not
    char base[300];                   // the accounts address (seatapi_accounts_base)
    char name[SEATAPI_NAME_MAX + 1];
    char pin[SEATAPI_SECRET_MAX + 2];
} Ident;

static PlatLock g_life = PLAT_LOCK_INIT;
static PlatLock g_lock = PLAT_LOCK_INIT;
static FriendsView g_view;
static Ident g_id;                    // the account the token and the list are of
static char g_token[160];
static int g_note_is_poll;            // the note is the list's own trouble: it goes when a list comes
static struct { int action; char name[SEATAPI_NAME_MAX + 1]; } g_job;   // the action g_view.busy is about
static int32_t g_on, g_quit, g_threads;
static PlatThread *g_thread;
static PlatEvent *g_wake;             // auto-reset, made once: stop, an action ended, the account may have changed
static void (*g_changed)(void);
// Polls at least 5 s apart: a long poll answers only a change to this player's list, and a server that answers
// every poll at once (an old one woke them all for any change anywhere) is asked at this pace, never once a second.
static int g_min_gap_ms = 5000, g_ms_per_s = 1000;
static uint64_t g_note_until;         // g_lock: when a rate limit's wait ends (plat_ms), for the note's minutes
static int g_refused;                 // the service's thread: sign-ins refused in a row with this account

void friends_on_changed(void (*fn)(void)) { g_changed = fn; }
void friends_set_pace(int min_gap_ms, int ms_per_second) {
    g_min_gap_ms = min_gap_ms >= 0 ? min_gap_ms : 5000;
    g_ms_per_s = ms_per_second > 0 ? ms_per_second : 1000;
}
int friends_threads(void) { return (int)plat_load(&g_threads); }

// ---- pure
static int ok_status(int status) { return status >= 200 && status < 300; }

FriendsNote friends_note_of(int action, const SeatApiResult *r, int accepted) {
    if (ok_status(r->status)) {
        switch (action) {
        case FRIENDS_ADD: return accepted ? FRIENDS_NOW : FRIENDS_REQUEST_SENT;
        case FRIENDS_ACCEPT: return FRIENDS_NOW;
        case FRIENDS_DECLINE: return FRIENDS_REQUEST_DECLINED;
        case FRIENDS_CANCEL: return FRIENDS_REQUEST_CANCELLED;
        case FRIENDS_REMOVE: return FRIENDS_REMOVED;
        default: return FRIENDS_NOTE_NONE;
        }
    }
    static const struct { const char *code; FriendsNote note; } kCodes[] = {
        {"RATE_LIMITED", FRIENDS_E_RATE_LIMITED},   {"NAME_INVALID", FRIENDS_E_NAME_INVALID},
        {"FRIEND_UNKNOWN", FRIENDS_E_UNKNOWN},      {"FRIEND_SELF", FRIENDS_E_SELF},
        {"FRIEND_EXISTS", FRIENDS_E_EXISTS},        {"FRIEND_PENDING", FRIENDS_E_PENDING},
        {"FRIEND_LIMIT", FRIENDS_E_LIMIT},          {"REQUEST_NOT_FOUND", FRIENDS_E_REQUEST_GONE},
        {"PRIVACY_REQUIRED", FRIENDS_E_PRIVACY},    {"PIN_WRONG", FRIENDS_E_PIN_WRONG},
        {"PROFILE_NOT_FOUND", FRIENDS_E_NOT_REGISTERED}, {"NAME_REGISTERED", FRIENDS_E_NOT_REGISTERED},
        {"BANNED", FRIENDS_E_BANNED},               {"PRESENCE_NOT_FOUND", FRIENDS_E_UNREACHABLE},
        {"DISCORD_REQUIRED", FRIENDS_E_DISCORD_REQUIRED},
    };
    if (r->status == 429) return FRIENDS_E_RATE_LIMITED;
    for (size_t i = 0; i < sizeof kCodes / sizeof kCodes[0]; i++)
        if (!strcmp(r->code, kCodes[i].code)) return kCodes[i].note;
    if (r->status <= 0 || r->status >= 500 || r->status == 401) return FRIENDS_E_UNREACHABLE;
    return FRIENDS_E_REFUSED;
}

static int same_name(const char *a, const char *b) {
    for (; *a && *b; a++, b++) {
        char x = *a >= 'A' && *a <= 'Z' ? (char)(*a + 32) : *a, y = *b >= 'A' && *b <= 'Z' ? (char)(*b + 32) : *b;
        if (x != y) return 0;
    }
    return !*a && !*b;
}

// ---- the view
static void changed(void) {
    online_core_edit(NULL, NULL);   // the shown page is built again
    void (*fn)(void) = g_changed;
    if (fn) fn();
}

void friends_view(FriendsView *out) {
    plat_lock_shared(&g_lock);
    *out = g_view;
    uint64_t until = g_note_until;
    plat_unlock_shared(&g_lock);
    if (out->note == FRIENDS_E_RATE_LIMITED && until) {   // the wait left now, not the one the server first said
        uint64_t now = plat_ms();
        out->note_seconds = until > now ? (int)((until - now + 999) / 1000) : 0;
    }
}

uint32_t friends_rev(void) {
    plat_lock_shared(&g_lock);
    uint32_t rev = g_view.rev;
    plat_unlock_shared(&g_lock);
    return rev;
}

void friends_counts(int *online, int *requests) {
    plat_lock_shared(&g_lock);
    if (online) *online = g_view.loaded ? g_view.online : 0;
    if (requests) *requests = g_view.loaded ? g_view.list.nincoming : 0;
    plat_unlock_shared(&g_lock);
}

int friends_me(char *avatar, size_t cap) {
    plat_lock_shared(&g_lock);
    const int loaded = g_view.loaded;
    if (avatar && cap) snprintf(avatar, cap, "%s", loaded ? g_view.list.my_avatar_url : "");
    plat_unlock_shared(&g_lock);
    return loaded;
}

void friends_note_clear(void) {
    plat_lock(&g_lock);
    int had = g_view.note != FRIENDS_NOTE_NONE && !g_note_is_poll;
    if (had) g_view.note = FRIENDS_NOTE_NONE, g_view.note_name[0] = g_view.note_detail[0] = 0, g_view.rev++;
    plat_unlock(&g_lock);
}

static void set_state(int state) {
    plat_lock(&g_lock);
    int moved = g_view.state != state;
    if (moved) g_view.state = state, g_view.rev++;
    plat_unlock(&g_lock);
    if (moved) changed();
}

// g_lock held. An action's note stays until the player moves on; the list's own trouble never covers it.
static void note_set(FriendsNote note, const SeatApiResult *r, const char *name, int poll) {
    if (poll && (g_view.busy || (g_view.note != FRIENDS_NOTE_NONE && !g_note_is_poll))) return;
    g_view.note = note;
    g_view.note_seconds = r && r->retry_after > 0 ? r->retry_after : 0;
    g_note_until = g_view.note_seconds ? plat_ms() + (uint64_t)g_view.note_seconds * 1000u : 0;
    snprintf(g_view.note_name, sizeof g_view.note_name, "%s", name ? name : "");
    snprintf(g_view.note_detail, sizeof g_view.note_detail, "%s", r && note == FRIENDS_E_REFUSED ? r->message : "");
    g_note_is_poll = poll;
    if (!poll) g_view.acted++;
    g_view.rev++;
}

// ---- the account in the settings
// The account at the chosen server's identity origin: its Identity Provider, or the server itself.
static void ident_read(Ident *id) {
    char name[64] = "", pin[SEATAPI_SECRET_MAX + 1] = "", consent[8] = "";
    online_core_setting_get("pin_name", name, sizeof name);
    online_core_setting_get("pin", pin, sizeof pin);
    online_core_setting_get("consent18", consent, sizeof consent);
    memset(id, 0, sizeof *id);
    if (!online_core_accounts(id->base, sizeof id->base) || !seatapi_name_ok(name) || !seatapi_pin_ok(pin)) {
        id->base[0] = 0;
        id->why = FRIENDS_NO_ACCOUNT;
        return;
    }
    snprintf(id->name, sizeof id->name, "%s", name);
    snprintf(id->pin, sizeof id->pin, "%s", pin);
    id->why = strcmp(consent, "1") ? FRIENDS_NO_CONSENT : FRIENDS_ON;
}

static int ident_same(const Ident *a, const Ident *b) {
    return a->why == b->why && !strcmp(a->base, b->base) && !strcmp(a->name, b->name) && !strcmp(a->pin, b->pin);
}

// Ends the presence of the account in use, when there is one: friends see the player offline at once.
static void presence_end(void) {
    char base[300], token[160];
    plat_lock(&g_lock);
    snprintf(base, sizeof base, "%s", g_id.base);
    snprintf(token, sizeof token, "%s", g_token);
    g_token[0] = 0;
    plat_unlock(&g_lock);
    if (token[0] && base[0]) seatapi_presence_end(base, token);
}

int friends_presence(char *base, size_t base_cap, char *token, size_t token_cap) {
    plat_lock_shared(&g_lock);
    int ok = g_token[0] && g_id.base[0] && snprintf(base, base_cap, "%s", g_id.base) < (int)base_cap &&
             snprintf(token, token_cap, "%s", g_token) < (int)token_cap;
    plat_unlock_shared(&g_lock);
    return ok;
}

void friends_presence_lapsed(const char *token) {
    plat_lock(&g_lock);
    int was = token && token[0] && !strcmp(g_token, token);
    if (was) g_token[0] = 0;
    plat_unlock(&g_lock);
    if (was && g_wake) plat_event_set(g_wake);
}

// ---- actions (the core's worker)
static void job_act(void *arg) {
    (void)arg;
    Ident id;
    char token[160], name[SEATAPI_NAME_MAX + 1];
    int action, accepted = 0;
    plat_lock_shared(&g_lock);
    id = g_id;
    snprintf(token, sizeof token, "%s", g_token);
    action = g_job.action;
    snprintf(name, sizeof name, "%s", g_job.name);
    for (int i = 0; i < g_view.list.nincoming; i++) accepted |= same_name(g_view.list.incoming[i].name, name);   // they asked first
    plat_unlock_shared(&g_lock);

    SeatApiResult r = {0};   // no sign-in yet: "can't reach the server right now"
    if (token[0] && id.base[0]) {
        switch (action) {
        case FRIENDS_ADD: r = seatapi_friend_request(id.base, token, name); break;
        case FRIENDS_ACCEPT: r = seatapi_friend_accept(id.base, token, name); break;
        default: r = seatapi_friend_remove(id.base, token, name); break;
        }
    }
    FriendsNote note = friends_note_of(action, &r, accepted);
    plat_lock(&g_lock);
    if (r.status == 401 && !strcmp(g_token, token)) g_token[0] = 0;   // the sign-in lapsed: the service signs in again
    g_view.busy = 0;
    note_set(note, &r, name, 0);
    plat_unlock(&g_lock);
    if (note == FRIENDS_E_DISCORD_REQUIRED) online_core_discord_required();
    if (friends_note_failed(note) && note != FRIENDS_E_UNREACHABLE)
        online_core_log("friends: an action was refused: %d %s", r.status, r.code);   // never who
    changed();
    plat_event_set(g_wake);   // a server without the long poll: the list is asked for now
}

int friends_act(int action, const char *name) {
    if (action < FRIENDS_ADD || action > FRIENDS_REMOVE || !name || !plat_load(&g_on)) return 0;
    plat_lock(&g_lock);
    int free_now = !g_view.busy;
    if (free_now) {
        g_view.busy = 1, g_view.rev++;
        g_job.action = action;
        snprintf(g_job.name, sizeof g_job.name, "%s", name);
    }
    plat_unlock(&g_lock);
    if (!free_now) return 0;
    if (!seatapi_name_ok(name) || !online_core_post(job_act, NULL)) {
        SeatApiResult none = {0};
        plat_lock(&g_lock);
        g_view.busy = 0;
        note_set(seatapi_name_ok(name) ? FRIENDS_E_UNREACHABLE : FRIENDS_E_NAME_INVALID, &none, NULL, 0);
        plat_unlock(&g_lock);
        changed();
        return 0;
    }
    return 1;
}

// The account in the settings is no longer the one signed in: its presence ends now, which also ends the poll the
// service's thread waits in. (The core's worker.)
static void job_ident(void *arg) {
    (void)arg;
    Ident now, was;
    ident_read(&now);
    plat_lock_shared(&g_lock);
    was = g_id;
    plat_unlock_shared(&g_lock);
    if (!ident_same(&now, &was)) presence_end();
    plat_event_set(g_wake);
}

void friends_wake(void) {
    if (plat_load(&g_on)) online_core_post(job_ident, NULL);
}

// ---- the service's thread
// Waits ms, or until something wakes the service. 1 when it must stop.
static int pause_ms(uint32_t ms) {
    if (!plat_load(&g_quit)) plat_event_wait(g_wake, ms ? ms : 1);
    return plat_load(&g_quit) != 0;
}

static uint64_t seconds_from(uint64_t now, int seconds) { return now + (uint64_t)seconds * (uint64_t)g_ms_per_s; }

// A sign-in or a list that failed: the note, and when it is tried again.
static uint64_t failed(const SeatApiResult *r, int *fails) {
    FriendsNote note = friends_note_of(0, r, 0);
    if (note == FRIENDS_E_DISCORD_REQUIRED) online_core_discord_required();
    int wait;
    if (note == FRIENDS_E_RATE_LIMITED) wait = r->retry_after > 900 ? 900 : r->retry_after > 0 ? r->retry_after : 60;
    else if (note == FRIENDS_E_UNREACHABLE) {
        wait = 5 << (*fails < 5 ? *fails : 5);
        if (wait > 120) wait = 120;
        ++*fails;
    } else {
        // refused (a wrong PIN, no profile, a ban, the policy): the player has something to change first, and the same
        // account asked again only counts against it (each wrong PIN does). 1, 2, 4 ... 30 min; another account, or a
        // list that comes, starts over.
        wait = 60 << (g_refused < 5 ? g_refused : 5);
        if (wait > 1800) wait = 1800;
        g_refused++;
    }
    plat_lock(&g_lock);
    int first = !g_note_is_poll || g_view.note != (int)note;
    note_set(note, r, NULL, 1);
    if (g_view.state != FRIENDS_WAITING) g_view.state = FRIENDS_WAITING, g_view.rev++;
    plat_unlock(&g_lock);
    if (first) online_core_log("friends: %d %s: trying again in %d s", r->status, r->code, wait);
    changed();
    return seconds_from(plat_ms(), wait);
}

// The sign-in, with a profile the server purged (30 days unused) registered again with the saved PIN.
static SeatApiResult sign_in(const Ident *id, char *token, size_t cap, int *keeps) {
    SeatApiPresence p;
    SeatApiResult r = seatapi_sign_in(id->base, id->name, id->pin, &p);
    snprintf(token, cap, "%s", p.token);
    if (!token[0] && r.status == 404 && !strcmp(r.code, "PROFILE_NOT_FOUND")) {
        SeatApiResult q = seatapi_restore(id->base, id->name, id->pin);
        if (q.status == 201) {
            online_core_log("friends: the profile was purged by the server: restored with the saved PIN");
            r = seatapi_sign_in(id->base, id->name, id->pin, &p);
            snprintf(token, cap, "%s", p.token);
        } else if (q.status == 409 || q.status == 403 || q.status == 400) r = q;
    }
    if (!token[0] && ok_status(r.status)) r.status = 0;   // an answer without a token is no sign-in
    *keeps = p.keeps_friends;
    return r;
}

static void list_apply(const SeatApiFriends *list) {
    int online = 0;
    for (int i = 0; i < list->nfriends; i++) online += strcmp(list->friends[i].state, "offline") != 0;
    plat_lock(&g_lock);
    if (!g_view.loaded || g_view.online != online || memcmp(&g_view.list, list, sizeof *list)) {
        g_view.list = *list;
        g_view.online = online, g_view.loaded = 1, g_view.rev++;
    }
    if (g_view.state != FRIENDS_ON) g_view.state = FRIENDS_ON, g_view.rev++;
    if (g_note_is_poll && !g_view.busy) {   // a problem that went away
        g_view.note = FRIENDS_NOTE_NONE, g_view.note_detail[0] = 0, g_note_is_poll = 0, g_view.rev++;
    }
    plat_unlock(&g_lock);
}

static void service(void *arg) {
    (void)arg;
    static SeatApiFriends list;                         // this thread's (one service at a time)
    char cursor[64] = "", next[64], token[160] = "";
    uint64_t retry_at = 0, last_poll = 0;
    int fails = 0, lapsed = 0;
    while (!plat_load(&g_quit)) {
        // the account now: another one (or none) ends what was held for the last
        Ident now, was;
        ident_read(&now);
        plat_lock_shared(&g_lock);
        was = g_id;
        snprintf(token, sizeof token, "%s", g_token);   // an action or the page's wake may have dropped it
        plat_unlock_shared(&g_lock);
        if (!ident_same(&now, &was)) {
            presence_end();
            token[0] = cursor[0] = 0, retry_at = 0, fails = lapsed = 0, g_refused = 0;
                    plat_lock(&g_lock);
            g_id = now;
            g_view.loaded = g_view.online = g_view.keeps_friends = 0;
            memset(&g_view.list, 0, sizeof g_view.list);
            snprintf(g_view.name, sizeof g_view.name, "%s", now.name);
            if (!g_view.busy) g_view.note = FRIENDS_NOTE_NONE, g_view.note_name[0] = g_view.note_detail[0] = 0, g_note_is_poll = 0;
            g_view.state = now.why == FRIENDS_ON ? FRIENDS_SIGNING_IN : now.why;
            g_view.rev++;
            plat_unlock(&g_lock);
            changed();
        }
        if (now.why != FRIENDS_ON) {   // nothing to ask anyone: looked at again in a while
            void (*tick)(void) = g_changed;
            if (tick) tick();
            if (pause_ms((uint32_t)(2 * g_ms_per_s))) break;
            continue;
        }
        uint64_t t = plat_ms();
        if (t < retry_at) {
            void (*tick)(void) = g_changed;
            if (tick) tick();
            uint64_t tick_ms = (uint64_t)(2 * g_ms_per_s);
            if (pause_ms(retry_at - t > tick_ms ? (uint32_t)tick_ms : (uint32_t)(retry_at - t))) break;
            continue;
        }
        if (!token[0]) {
            cursor[0] = 0;
            set_state(FRIENDS_SIGNING_IN);
            int keeps = 0;
            SeatApiResult r = sign_in(&now, token, sizeof token, &keeps);
            if (!token[0]) {
                retry_at = failed(&r, &fails);
                continue;
            }
            plat_lock(&g_lock);
            snprintf(g_token, sizeof g_token, "%s", token);
            if (g_view.keeps_friends != keeps) g_view.keeps_friends = keeps, g_view.rev++;
            plat_unlock(&g_lock);
            if (plat_load(&g_quit)) break;   // the stop ends this presence too
        }
        if (last_poll && t - last_poll < (uint64_t)g_min_gap_ms) {   // a busy server answers every poll at once
            if (pause_ms((uint32_t)((uint64_t)g_min_gap_ms - (t - last_poll)))) break;
        }
        last_poll = plat_ms();
        SeatApiResult r = seatapi_friends_wait(now.base, token, cursor, next, sizeof next, &list);
        if (plat_load(&g_quit)) break;
        if (r.status == 401) {   // lapsed, replaced, or ended by the page's wake: once more, never in a tight loop
            plat_lock(&g_lock);
            if (!strcmp(g_token, token)) g_token[0] = 0;
            plat_unlock(&g_lock);
            cursor[0] = 0;
            // a server that takes the sign-in and refuses its token every time: 5, 10, 20 ... 300 s, never every 5 s
            if (++lapsed > 2) retry_at = seconds_from(plat_ms(), lapsed - 3 < 6 ? 5 << (lapsed - 3) : 300);
            continue;
        }
        if (r.status != 200) {
            cursor[0] = 0;
            retry_at = failed(&r, &fails);
            continue;
        }
        fails = lapsed = g_refused = 0;
        list_apply(&list);
        changed();
        // a server without the long poll answers at once with the cursor it was given (or none): asked every 10 s then
        int held = plat_ms() - last_poll >= 2000;
        int same = !next[0] || !strcmp(next, cursor);
        snprintf(cursor, sizeof cursor, "%s", next);
        if (same && !held && pause_ms((uint32_t)(10 * g_ms_per_s))) break;
    }
    plat_add(&g_threads, -1);
}

// ---- life
void friends_stop(void) {
    plat_lock(&g_life);
    if (plat_load(&g_on)) {
        plat_store(&g_quit, 1);
        plat_event_set(g_wake);
        // The presence ends first: the server answers the poll the thread waits in at once (its answer's cursor
        // counts presences), so the join below does not wait out the 25 s. A server that went away mid-poll is
        // waited for until the request's own timeout.
        seatapi_set_timeout_ms(1500);
        presence_end();
        plat_thread_join(g_thread);
        g_thread = NULL;
        presence_end();   // one the thread signed in to meanwhile
        seatapi_set_timeout_ms(0);
        plat_lock(&g_lock);
        uint32_t rev = g_view.rev;
        memset(&g_view, 0, sizeof g_view);
        g_view.rev = rev + 1;
        memset(&g_id, 0, sizeof g_id);
        memset(&g_job, 0, sizeof g_job);
        g_token[0] = 0, g_note_is_poll = 0;
        plat_unlock(&g_lock);
        plat_store(&g_on, 0);
    }
    plat_unlock(&g_life);
}

// The account the core's state shows changed (another game signed in or out through the shared account store, a
// page): the service looks at the settings again. On the thread that edited, no lock of the core held: cheap.
static void account_watch(void) {
    static PlatLock lock = PLAT_LOCK_INIT;
    static char seen[400];
    OnlineSnapshot s;
    char now[400];
    if (!plat_load(&g_on)) return;
    online_core_snapshot(&s);
    snprintf(now, sizeof now, "%s|%s|%d|%d", s.accounts, s.name, s.has_pin, s.consent);
    plat_lock(&lock);
    int changed = strcmp(seen, now) != 0;
    if (changed) snprintf(seen, sizeof seen, "%s", now);
    plat_unlock(&lock);
    if (changed) friends_wake();
}

int friends_start(void) {
    plat_lock(&g_life);
    int on = plat_load(&g_on);
    online_core_on_change(account_watch);
    if (!on && online_core_running() && online_core_on_stop(friends_stop)) {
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
