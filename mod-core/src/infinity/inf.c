// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The Infinity engine for a mod: see inf.h.
#include "inf.h"

#include "../online/account.h"
#include "../online/core.h"
#include "../online/friends.h"
#include "../online/policy.h"
#include "../online/servers.h"
#include "../online/signin.h"
#include "../plat.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define INF_TR(key, en) npln_tr(key, en)

#define LOAD(p) __atomic_load_n((p), __ATOMIC_ACQUIRE)
#define STORE(p, v) __atomic_store_n((p), (v), __ATOMIC_RELEASE)

// any thread
static PlatLock g_lock = PLAT_LOCK_INIT;   // the links
static char g_discord_url[256], g_privacy_url[256];
static void (*g_open_url)(const char *url);
static int g_discord_told;   // the network said DISCORD_REQUIRED (account or friends): 1 told, 2 seen by inf_view
static uint32_t g_errors_from;   // acct.seq when the page opened: older results are not shown

// the building thread's
static uint32_t g_discord_seq;
static char g_pending_address[256];   // typed: used once servers_check says it is a server of the product
static ServersView g_sv;
static char *g_policy;          // POLICY_MAX + 1 bytes, once a policy was read
static size_t g_policy_len;
static uint32_t g_policy_rev;   // policy_view's rev of the text held (+1; 0 none)
static char g_policy_version[SEATAPI_PRIVACY_VERSION_MAX + 1];   // what the shown policy is, for the consent
static char g_policy_url[300];  // where a browser reads it
enum { PICK_NONE, PICK_ASKING, PICK_LIST, PICK_TAKEN, PICK_FAILED };
static int g_pick;              // pick_server: where it is
static int g_list_asked;        // the pick asked for the list

static void discord_required(void) { STORE(&g_discord_told, 1); }

void inf_start(void) {
    static int hooked;
    if (!__atomic_exchange_n(&hooked, 1, __ATOMIC_ACQ_REL)) online_core_on_discord_required(discord_required);
    servers_load();
}

void inf_set_links(const char *discord_url, const char *privacy_url, void (*open_url)(const char *url)) {
    plat_lock(&g_lock);
    snprintf(g_discord_url, sizeof g_discord_url, "%s", discord_url ? discord_url : "");
    snprintf(g_privacy_url, sizeof g_privacy_url, "%s", privacy_url ? privacy_url : "");
    g_open_url = open_url;
    plat_unlock(&g_lock);
    signin_set_opener(open_url);   // a Discord sign-in opens its page in the browser
}

void inf_set_device_label(const char *label) { signin_set_device(label); }

static void opened(void) {
    OnlineSnapshot s;
    g_pick = PICK_NONE, g_list_asked = 0;   // a server is looked for again
    online_core_snapshot(&s);
    STORE(&g_errors_from, s.acct.seq);
    signin_clear_error();
    servers_load();
    friends_wake();
    // the page has no "closest first" switch and no hiding any more: always nearest first, nothing hidden (read once
    // the settings and files are, so from the second opening on at the latest)
    servers_view(&g_sv, 0);
    if (g_sv.loaded) {
        if (!g_sv.closest) servers_set_closest(1);
        HiddenEntry hidden[8];
        for (int n; (n = servers_hidden_list(hidden, 8)) > 0;)
            for (int i = 0; i < n; i++)
                if (servers_show(hidden[i].id) != SERVERS_OK) return;
    }
}

void inf_page(const InfUi *ui) {
    if (!ui) return;
    if (ui->opened) opened();
    servers_poll();   // the server's numbers stay fresh while the page is on screen
    InfAccountView v;
    inf_view(&v);
    inf_page_build(ui, &v, inf_actions());
}

// ---- the view
static void error_text(const OnlineSnapshot *s, char *out, size_t cap) {
    const OnlineAccount *a = &s->acct;
    out[0] = 0;
    if (!account_failed(a->result) || a->seq == LOAD(&g_errors_from)) return;
    switch (a->result) {
    case ACCOUNT_E_PRIVACY_REQUIRED:
    case ACCOUNT_E_PRIVACY_VERSION:
    case ACCOUNT_E_DISCORD_REQUIRED: return;   // their own screens say it
    case ACCOUNT_E_NAME_INVALID: snprintf(out, cap, "%s", INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -.")); break;
    case ACCOUNT_E_PIN_INVALID: snprintf(out, cap, "%s", INF_TR("inf.e.pin", "A PIN is six digits.")); break;
    case ACCOUNT_E_NO_SERVER: snprintf(out, cap, "%s", INF_TR("inf.e.no_server", "Choose a server first.")); break;
    case ACCOUNT_E_NAME_TAKEN:
    case ACCOUNT_E_NAME_RESERVED:
        snprintf(out, cap, INF_TR("inf.e.taken", "%s is taken. If it's yours, sign in with its PIN."), a->about);
        break;
    case ACCOUNT_E_EXPIRED_TAKEN: snprintf(out, cap, "%s", INF_TR("inf.e.expired", "That gamertag lapsed, and someone else has it now.")); break;
    case ACCOUNT_E_PIN_WRONG: snprintf(out, cap, "%s", INF_TR("inf.e.pin_wrong", "Wrong PIN.")); break;
    case ACCOUNT_E_NOT_REGISTERED: snprintf(out, cap, "%s", INF_TR("inf.e.no_such", "No such gamertag here.")); break;
    case ACCOUNT_E_BANNED: snprintf(out, cap, "%s", INF_TR("inf.e.banned", "This gamertag is banned.")); break;
    case ACCOUNT_E_RATE_LIMITED: snprintf(out, cap, INF_TR("inf.e.wait", "Too many tries. Wait %d s."), a->retry_after); break;
    case ACCOUNT_E_NAME_IN_USE: snprintf(out, cap, "%s", INF_TR("inf.e.in_use", "This gamertag is playing somewhere else right now.")); break;
    case ACCOUNT_E_IN_GAME: snprintf(out, cap, "%s", INF_TR("inf.e.in_game", "Not while you're playing online.")); break;
    case ACCOUNT_E_UNREACHABLE: snprintf(out, cap, "%s", INF_TR("inf.e.offline", "The server doesn't answer. Check your connection.")); break;
    case ACCOUNT_E_REFUSED:
        if (a->detail[0]) {
            snprintf(out, cap, "%s", a->detail);
            break;
        }
        /* fall through */
    default: snprintf(out, cap, "%s", INF_TR("inf.e.server", "Something went wrong. Try again in a moment.")); break;
    }
}

// How a Discord sign-in failed, or why its gamertag was refused (CHOOSE: *name 1), in the player's words.
static void signin_error(const SigninView *sv, char *out, size_t cap, int *name) {
    const char *c = sv->error_code;
    *name = 0;
    out[0] = 0;
    if (!c[0]) return;
    if (!strcmp(c, "NAME_INVALID")) *name = 1, snprintf(out, cap, "%s", INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -."));
    else if (!strcmp(c, "NAME_REGISTERED") || !strcmp(c, "NAME_RESERVED"))
        *name = 1, snprintf(out, cap, "%s", INF_TR("inf.e.name_taken", "That gamertag is taken. Pick another."));
    else if (!strcmp(c, "CREATE_WAIT"))
        snprintf(out, cap, "%s", INF_TR("inf.e.create_wait", "You deleted a gamertag a moment ago. Wait a little before making another."));
    else if (!strcmp(c, "CANCELLED")) snprintf(out, cap, "%s", INF_TR("inf.e.cancelled", "The Discord sign-in was cancelled."));
    else if (!strcmp(c, "EXPIRED")) snprintf(out, cap, "%s", INF_TR("inf.e.expired_code", "The code expired. Try again."));
    else if (!strcmp(c, "BANNED")) snprintf(out, cap, "%s", INF_TR("inf.e.discord_banned", "This Discord account is banned."));
    else if (!strcmp(c, "DISCORD_TOO_NEW"))
        snprintf(out, cap, "%s", INF_TR("inf.e.discord_new", "Your Discord account is too new to play online. Try again in a few days."));
    else if (!strcmp(c, "NOT_JOINED"))
        snprintf(out, cap, "%s", INF_TR("inf.e.not_joined", "You couldn't be added to the Discord server. Try again."));
    else if (!strcmp(c, "DISCORD_UNREACHABLE")) snprintf(out, cap, "%s", INF_TR("inf.e.discord_down", "Discord didn't answer. Try again."));
    else if (!strcmp(c, "OFFLINE")) snprintf(out, cap, "%s", INF_TR("inf.e.offline", "The server doesn't answer. Check your connection."));
    else if (!strcmp(c, "DISCORD_HAS_GAMERTAG") && sv->gamertag[0])
        snprintf(out, cap, INF_TR("inf.e.discord_has", "This Discord account already has a gamertag: %s"), sv->gamertag);
    else if (!strcmp(c, "GAMERTAG_HAS_DISCORD"))
        snprintf(out, cap, "%s", INF_TR("inf.e.has_discord", "This gamertag is linked to a Discord account already."));
    else if (!strcmp(c, "PIN_WRONG")) snprintf(out, cap, "%s", INF_TR("inf.e.pin_wrong", "Wrong PIN."));
    else if (!strcmp(c, "RATE_LIMITED") || sv->retry_after > 0)
        snprintf(out, cap, INF_TR("inf.e.wait", "Too many tries. Wait %d s."), sv->retry_after > 0 ? sv->retry_after : 60);
    else if (sv->error[0]) snprintf(out, cap, "%s", sv->error);   // the Identity Provider's own reason ("This Discord account already has a gamertag: Anarqz")
    else snprintf(out, cap, "%s", INF_TR("inf.e.server", "Something went wrong. Try again in a moment."));
}

static void typed_error(int state, char *out, size_t cap) {
    if (state == SERVERS_TYPED_INVALID) snprintf(out, cap, "%s", INF_TR("inf.e.address", "That isn't a server address."));
    else if (state == SERVERS_TYPED_UNREACHABLE) snprintf(out, cap, "%s", INF_TR("inf.e.address_offline", "No server answers there."));
    else if (state == SERVERS_TYPED_NOT_OURS) snprintf(out, cap, "%s", INF_TR("inf.e.not_ours", "That server isn't one for this game."));
    else if (state == SERVERS_TYPED_TOO_OLD) snprintf(out, cap, "%s", INF_TR("inf.e.too_old", "That server is too old for this version."));
}

// "4/50  23 ms": seated of seats and the round trip, what is known of them
static void numbers(char *out, size_t cap, int seated, int seats, int ms) {
    if (seats > 0 && ms >= 0) snprintf(out, cap, "%d/%d  %d ms", seated, seats, ms);
    else if (seats > 0) snprintf(out, cap, "%d/%d", seated, seats);
    else if (ms >= 0) snprintf(out, cap, "%d ms", ms);
    else out[0] = 0;
}

static void privacy_view(const OnlineSnapshot *s, InfAccountView *v) {
    v->consent_given = s->consent && !(s->acct.privacy_known && s->acct.privacy_enforced && !s->acct.privacy_accepted);
    char at[300];
    seatapi_untag(s->accounts, at, sizeof at);
    g_policy_url[0] = 0;
    if (at[0]) {
        account_server_host(at, v->policy_host, sizeof v->policy_host);
        snprintf(g_policy_url, sizeof g_policy_url, "%s/privacy", at);
    }
    PolicyView pv;
    policy_view(&pv);
    if (!s->accounts[0] || strcmp(pv.server, s->accounts) != 0) {   // another's, or none asked: want_policy asks
        g_policy_version[0] = 0;
        return;
    }
    switch (pv.state) {
    case POLICY_LOADING: v->policy_state = INF_POLICY_LOADING; break;
    case POLICY_NOT_PUBLISHED: v->policy_state = INF_POLICY_NOT_PUBLISHED; break;
    case POLICY_UNREACHABLE: v->policy_state = INF_POLICY_UNREACHABLE; break;
    case POLICY_READY: v->policy_state = INF_POLICY_READY; break;
    default: v->policy_state = INF_POLICY_NONE; break;
    }
    if (v->policy_state != INF_POLICY_READY) return;
    if (g_policy_rev != pv.rev + 1) {
        if (!g_policy) g_policy = malloc(POLICY_MAX + 1);
        if (!g_policy) {
            v->policy_state = INF_POLICY_UNREACHABLE;
            return;
        }
        g_policy_len = policy_text(g_policy, POLICY_MAX + 1);
        g_policy_rev = pv.rev + 1;
    }
    snprintf(g_policy_version, sizeof g_policy_version, "%s", pv.version);
    v->policy_text = g_policy, v->policy_len = (unsigned)g_policy_len, v->policy_rev = g_policy_rev;
    v->policy_truncated = pv.truncated;
}

// ---- no server chosen and nobody signed in: one is taken without asking (choosing one by hand is Advanced's). From
// the Beholder's list once it is read and measured (else the last list kept): the best official server, else the best
// community one (servers_auto). Only with no list at all, the product's own address, asked directly: a bootstrap, not
// an official server. Tried again with refresh_servers, and at every opening.
static void pick_server(InfAccountView *v) {
    if (v->has_server) g_pick = PICK_NONE, g_list_asked = 0;
    if (v->has_server || v->signed_in || !v->ready || v->locked || g_pending_address[0]) return;
    char base[256], id[16];
    if (g_pick == PICK_NONE) {   // (the view read before a question is not its answer: from the next build on)
        g_list_asked = g_sv.state == SERVERS_READY || servers_refresh();
        g_pick = PICK_LIST;
    } else if (g_pick == PICK_LIST && g_sv.state != SERVERS_LOADING && !g_sv.busy) {   // read (or not) and measured
        if (servers_auto(id)) g_pick = servers_use(id) == SERVERS_OK ? PICK_TAKEN : PICK_FAILED;
        else if (servers_base(SEATAPI_DEFAULT_SERVER, base, sizeof base) && base[0] && servers_check(base)) g_pick = PICK_ASKING;
        else g_pick = PICK_FAILED;
    } else if (g_pick == PICK_ASKING) {
        if (g_sv.typed_state == SERVERS_TYPED_OK && servers_same(g_sv.typed, SEATAPI_DEFAULT_SERVER))
            g_pick = servers_use_address(g_sv.typed) == SERVERS_OK ? PICK_TAKEN : PICK_FAILED;
        else if (g_sv.typed_state != SERVERS_TYPED_CHECKING && g_sv.typed_state != SERVERS_TYPED_NONE)
            g_pick = PICK_FAILED;
    }
    v->server_picking = g_pick != PICK_FAILED;
    v->server_none = g_pick == PICK_FAILED;
}

void inf_view(InfAccountView *v) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    servers_view(&g_sv, INF_SERVER_ROWS);
    memset(v, 0, sizeof *v);
    v->rev = s.rev * 2654435761u ^ g_sv.rev;
    v->ready = s.running && s.account_read;
    v->busy = s.acct.busy != 0;
    error_text(&s, v->error, sizeof v->error);
    v->name_taken = v->error[0] && (s.acct.result == ACCOUNT_E_NAME_TAKEN || s.acct.result == ACCOUNT_E_NAME_RESERVED);
    v->locked = online_core_setup_locked();

    v->has_server = s.server[0] != 0;
    if (g_sv.current_name[0]) snprintf(v->server_name, sizeof v->server_name, "%s", g_sv.current_name);
    for (int i = 0; i < g_sv.nrows && !v->server_name[0]; i++)
        if (g_sv.rows[i].in_use) snprintf(v->server_name, sizeof v->server_name, "%s", g_sv.rows[i].name);
    if (!v->server_name[0] && s.server[0]) account_server_host(s.server, v->server_name, sizeof v->server_name);
    for (int i = 0; i < g_sv.nrows && !v->server_detail[0]; i++)
        if (g_sv.rows[i].in_use)
            numbers(v->server_detail, sizeof v->server_detail, g_sv.rows[i].seated, g_sv.rows[i].capacity, g_sv.rows[i].latency_ms);
    if (!v->server_detail[0] && g_sv.current_state == SERVERS_TYPED_OK)   // not listed: what its own status said
        numbers(v->server_detail, sizeof v->server_detail, g_sv.current_seated, g_sv.current_seats, g_sv.current_latency_ms);

    v->signed_in = s.has_pin && s.name[0];
    snprintf(v->name, sizeof v->name, "%s", s.name);
    const int shown = account_pin(v->pin);
    v->pin_new = s.acct.pin_new && shown;
    v->pin_shown = !s.acct.pin_new && shown;
    v->consent_needed = v->signed_in && !s.consent;
    v->pin_is_key = v->signed_in && (s.pin_is_key || s.discord_made);   // with Discord: no PIN shown, linked

    // Sign in with Discord: while the Identity Provider has it (a sign-in that runs goes on to its end)
    SigninView sv;
    signin_view(&sv);
    v->discord_idp = s.discord_sign_in;
    // not known yet whether there is Discord sign-in: its Identity Provider hasn't answered (asked again meanwhile), or
    // the server hasn't said it keeps its own accounts (asked; one that names an Identity Provider is followed)
    if (!v->signed_in && v->has_server && seatapi_is_identity(s.accounts)) {
        v->discord_asking = !s.identity_read;
        if (v->discord_asking) online_core_ask_identity();
    } else if (!v->signed_in && v->has_server) {
        const int st = g_sv.current_state;
        if (st == SERVERS_TYPED_NONE) servers_probe();
        v->discord_asking = st == SERVERS_TYPED_NONE || st == SERVERS_TYPED_CHECKING || (st == SERVERS_TYPED_OK && g_sv.current_identity[0]);
        v->server_none = st == SERVERS_TYPED_UNREACHABLE;   // (Try again asks again)
    }
    switch (sv.state) {
    case SIGNIN_STARTING: v->signin_state = INF_SIGNIN_STARTING; break;
    case SIGNIN_WAITING: v->signin_state = INF_SIGNIN_WAITING; break;
    case SIGNIN_CONFIRMING: v->signin_state = INF_SIGNIN_CONFIRMING; break;
    case SIGNIN_CHOOSE: v->signin_state = INF_SIGNIN_CHOOSE; break;
    case SIGNIN_FINISHING: v->signin_state = INF_SIGNIN_FINISHING; break;
    case SIGNIN_SAVING: v->signin_state = INF_SIGNIN_SAVING; break;
    case SIGNIN_CHECKING: v->signin_state = INF_SIGNIN_CHECKING; break;
    default: v->signin_state = INF_SIGNIN_NONE; break;
    }
    if (v->signin_state != INF_SIGNIN_NONE) v->discord_idp = 1;
    snprintf(v->signin_code, sizeof v->signin_code, "%s", sv.code);
    snprintf(v->signin_url, sizeof v->signin_url, "%s", sv.url);
    v->signin_seconds = sv.seconds_left;
    snprintf(v->signin_suggested, sizeof v->signin_suggested, "%s", sv.suggested);
    snprintf(v->signin_checked, sizeof v->signin_checked, "%s", sv.checked);
    snprintf(v->signin_discord_name, sizeof v->signin_discord_name, "%s", sv.discord_name);
    v->signin_linking = sv.linking;
    if (!strcmp(sv.error_code, "DISCORD_HAS_GAMERTAG")) snprintf(v->signin_has_gamertag, sizeof v->signin_has_gamertag, "%s", sv.gamertag);
    if (!v->avatar_url[0] && sv.avatar_url[0]) snprintf(v->avatar_url, sizeof v->avatar_url, "%s", sv.avatar_url);
    v->rev ^= sv.rev * 40503u;
    char why[200];
    signin_error(&sv, why, sizeof why, &v->signin_name_error);
    if (why[0]) snprintf(v->error, sizeof v->error, "%s", why), v->name_taken = 0;

    // Discord: told by the account or the friends service; it holds until an action of the account's after it worked
    int told = LOAD(&g_discord_told);
    if (told == 1) g_discord_seq = s.acct.seq, STORE(&g_discord_told, 2), told = 2;
    if (told == 2 && (!v->signed_in || (s.acct.seq != g_discord_seq && !account_failed(s.acct.result)))) STORE(&g_discord_told, 0), told = 0;
    v->discord_required = v->signed_in && (told == 2 || s.acct.result == ACCOUNT_E_DISCORD_REQUIRED);
    // linked: the friends service gives the player's own avatar, which only a linked gamertag has
    if (v->signed_in && friends_me(v->avatar_url, sizeof v->avatar_url)) v->discord_linked = v->avatar_url[0] != 0;
    if (v->discord_linked) v->discord_required = 0;
    privacy_view(&s, v);
    plat_lock(&g_lock);
    v->can_link_discord = g_open_url && g_discord_url[0];
    if (g_privacy_url[0]) snprintf(g_policy_url, sizeof g_policy_url, "%s", g_privacy_url);   // the mod's own page wins
    snprintf(v->policy_url, sizeof v->policy_url, "%s", g_policy_url);
    v->can_read_privacy = g_open_url && v->policy_url[0];
    plat_unlock(&g_lock);

    // Advanced: the servers that answer now (not yet measured counts as answering), the official ones first, each
    // nearest first; a list kept from before as it is
    snprintf(v->directory, sizeof v->directory, "%s", g_sv.beholder);
    snprintf(v->directory_default, sizeof v->directory_default, "%s", g_sv.default_beholder);
    v->list_busy = g_sv.busy || g_sv.state == SERVERS_LOADING;
    if (g_sv.state == SERVERS_FAILED) snprintf(v->list_note, sizeof v->list_note, "%s", INF_TR("inf.list_failed", "The server list can't be read right now."));
    for (int official = 1; official >= 0; official--)
        for (int i = 0; i < g_sv.nrows && v->nrows < INF_SERVER_ROWS; i++) {
            const ServerRow *r = &g_sv.rows[i];
            if (r->official != official || r->online == 0) continue;
            InfServerRow *o = &v->rows[v->nrows++];
            snprintf(o->id, sizeof o->id, "%s", r->id);
            snprintf(o->name, sizeof o->name, "%s", r->name[0] ? r->name : r->host);
            snprintf(o->address, sizeof o->address, "%s", r->host);
            numbers(o->detail, sizeof o->detail, r->seated, r->capacity, r->latency_ms);
            o->official = r->official, o->in_use = r->in_use;
        }

    pick_server(v);

    // a typed address: used once it answers as a server of the product
    if (g_pending_address[0]) {
        char base[256];
        if (g_sv.typed_state == SERVERS_TYPED_OK && servers_base(g_pending_address, base, sizeof base) && servers_same(base, g_sv.typed)) {
            servers_use_address(g_sv.typed);
            g_pending_address[0] = 0;
        } else if (g_sv.typed_state != SERVERS_TYPED_CHECKING && g_sv.typed_state != SERVERS_TYPED_NONE &&
                   g_sv.typed_state != SERVERS_TYPED_OK) {
            typed_error(g_sv.typed_state, v->error, sizeof v->error);   // (said while it stands: until another is typed)
        }
        v->list_busy |= g_sv.typed_state == SERVERS_TYPED_CHECKING;
    }
    v->address_pending = g_pending_address[0] != 0;   // (a refused one too: its error stands)
}

// ---- the actions
static void open_link(const char *which) {
    char url[256];
    void (*open)(const char *) = NULL;
    plat_lock(&g_lock);
    snprintf(url, sizeof url, "%s", which);
    open = g_open_url;
    plat_unlock(&g_lock);
    if (open && url[0]) open(url);
}

static void a_create(void *ctx, const char *name) { (void)ctx, account_register(name); }
static void a_sign_in(void *ctx, const char *name, const char *pin) { (void)ctx, account_use_pin(name, pin); }
static void a_pin_seen(void *ctx) { (void)ctx, account_pin_seen(); }
static void a_accept(void *ctx) {
    OnlineSnapshot s;
    (void)ctx;
    online_core_snapshot(&s);
    // the version shown on the page, else the one the server said is in force
    const char *version = g_policy_version[0]                                   ? g_policy_version
                          : s.acct.privacy_known && s.acct.privacy_version[0] ? s.acct.privacy_version
                                                                              : NULL;
    account_set_consent(1, version);
}
static void a_withdraw(void *ctx) { (void)ctx, account_set_consent(0, NULL); }
static void a_want_policy(void *ctx, int again) {
    OnlineSnapshot s;
    (void)ctx;
    online_core_snapshot(&s);
    if (s.accounts[0]) policy_want(s.accounts, again);
}
static void a_open_privacy(void *ctx) { (void)ctx, open_link(g_policy_url); }
static void a_link_discord(void *ctx) { (void)ctx, open_link(g_discord_url); }
static void a_check(void *ctx) { (void)ctx, account_check(), friends_wake(); }
static void a_sign_out(void *ctx) { (void)ctx, account_sign_out(); }
static void (*g_on_delete)(void);
void inf_set_on_delete(void (*fn)(void)) { g_on_delete = fn; }
static void a_delete(void *ctx) {
    (void)ctx;
    const int locked = online_core_setup_locked();   // refused then (a sentence in the view), nothing to forget
    if (account_delete() && !locked && g_on_delete) g_on_delete();
}
static void a_show_pin(void *ctx, int on) { (void)ctx, account_show_pin(on); }
static void a_discord_sign_in(void *ctx) { (void)ctx, signin_start(); }
static void a_discord_link(void *ctx) { (void)ctx, signin_link(); }
static void a_discord_check(void *ctx, const char *name) { (void)ctx, signin_check(name); }
static void a_discord_finish(void *ctx, const char *name) { (void)ctx, signin_finish(name); }
static void a_discord_reopen(void *ctx) { (void)ctx, signin_reopen(); }
static void a_discord_cancel(void *ctx) { (void)ctx, signin_cancel(); }
static void a_refresh(void *ctx) {
    (void)ctx;
    servers_refresh(), servers_probe();
    if (g_pick == PICK_FAILED) g_pick = PICK_NONE;
}
static uint64_t g_watched;   // when watch_servers last read the list (the building thread's)
static void a_watch(void *ctx, int entered) {
    (void)ctx;
    const uint64_t now = plat_ms();
    if (!entered && g_watched && now - g_watched < 30000) return;
    g_watched = now;
    servers_refresh();
}
static void a_use_server(void *ctx, const char *id) { (void)ctx, servers_use(id); }
static void a_use_address(void *ctx, const char *address) {
    (void)ctx;
    snprintf(g_pending_address, sizeof g_pending_address, "%s", address);
    servers_check(address);
}
static void a_set_directory(void *ctx, const char *address) {
    (void)ctx;
    if (servers_set_beholder(address) == SERVERS_OK) servers_refresh();
}

const InfAccountActions *inf_actions(void) {
    static const InfAccountActions actions = {
        .create = a_create, .sign_in = a_sign_in, .pin_seen = a_pin_seen, .accept_privacy = a_accept,
        .withdraw_privacy = a_withdraw, .want_policy = a_want_policy, .open_privacy = a_open_privacy,
        .link_discord = a_link_discord, .check = a_check, .sign_out = a_sign_out, .delete_profile = a_delete,
        .show_pin = a_show_pin, .refresh_servers = a_refresh, .watch_servers = a_watch, .use_server = a_use_server,
        .use_address = a_use_address, .set_directory = a_set_directory,
        .discord_sign_in = a_discord_sign_in, .discord_link = a_discord_link, .discord_check = a_discord_check, .discord_finish = a_discord_finish, .discord_reopen = a_discord_reopen,
        .discord_cancel = a_discord_cancel,
    };
    return &actions;
}
