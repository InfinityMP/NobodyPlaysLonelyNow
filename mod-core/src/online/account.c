// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 33f39f3 (native/probe/src/online/account.c).
// The player's account: see account.h. Everything that asks a server or the settings runs in run(), on the
// core's worker; the functions the pages call only claim the one action slot (OnlineSnapshot.acct.busy, under the
// core's lock), leave their arguments in g_req and queue run(). The arguments are static and not the job's own
// memory: a job a stop drops is never called (core.h), and the claim it leaves goes with the next start, which zeroes
// the snapshot's account part.
#include "account.h"

#include "core.h"
#include "servers.h"
#include "store.h"
#include "../plat.h"

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct Request {
    int op, accepted;
    char name[SEATAPI_NAME_MAX + 4], pin[SEATAPI_SECRET_MAX + 2], server[256], identity[256], version[SEATAPI_PRIVACY_VERSION_MAX + 1];
} Request;

static PlatLock g_alock = PLAT_LOCK_INIT;   // g_req and g_shown
static Request g_req;                       // the queued action's arguments
static char g_shown[SEATAPI_PIN_LEN + 1];   // the PIN while OnlineSnapshot.acct.pin_shown

// ---- pure parts
AccountResult account_result_of(AccountOp op, const SeatApiResult *r) {
    const char *c = r->code;
    if (!r->status) return !strcmp(c, "OFFLINE") ? ACCOUNT_E_UNREACHABLE : ACCOUNT_E_BAD_ANSWER;
    if (!strcmp(c, "NAME_INVALID")) return ACCOUNT_E_NAME_INVALID;
    // someone has the name: at a registration that may be the player (ask for the PIN); after PROFILE_NOT_FOUND it is
    // someone who took it since
    if (!strcmp(c, "NAME_REGISTERED")) return op == ACCOUNT_OP_REGISTER ? ACCOUNT_E_NAME_TAKEN : ACCOUNT_E_EXPIRED_TAKEN;
    if (!strcmp(c, "NAME_RESERVED")) return ACCOUNT_E_NAME_RESERVED;
    if (!strcmp(c, "PIN_WRONG")) return ACCOUNT_E_PIN_WRONG;
    if (!strcmp(c, "PROFILE_NOT_FOUND")) return ACCOUNT_E_NOT_REGISTERED;
    if (!strcmp(c, "BANNED")) return ACCOUNT_E_BANNED;
    if (!strcmp(c, "RATE_LIMITED") || r->status == 429) return ACCOUNT_E_RATE_LIMITED;
    if (!strcmp(c, "NAME_TAKEN")) return ACCOUNT_E_NAME_IN_USE;
    if (!strcmp(c, "PRIVACY_REQUIRED")) return ACCOUNT_E_PRIVACY_REQUIRED;
    if (!strcmp(c, "PRIVACY_VERSION")) return ACCOUNT_E_PRIVACY_VERSION;
    if (!strcmp(c, "DISCORD_REQUIRED")) return ACCOUNT_E_DISCORD_REQUIRED;
    if (!strcmp(c, "PRESENCE_NOT_FOUND")) return ACCOUNT_E_SIGNED_OUT;
    if (!strcmp(c, "QUEUE_FULL") || !strcmp(c, "REGISTRY_ERROR") || r->status >= 500) return ACCOUNT_E_SERVER;
    // a gateway in front of the server that answers 401 / 403 to a delete without the server's code: the PIN
    if (op == ACCOUNT_OP_DELETE && (r->status == 401 || r->status == 403)) return ACCOUNT_E_PIN_WRONG;
    if (r->status >= 400) return ACCOUNT_E_REFUSED;
    return ACCOUNT_E_BAD_ANSWER;   // a redirect, or a 2xx that is not the one the call ends with
}

int account_server_key(const char *server, char out[17]) {
    char base[300];
    out[0] = 0;
    if (!server || !*server || !seatapi_base(server, base, sizeof base)) return 0;
    // the official server keeps the key of its first retired address, so the gamertags and PINs kept for it stay found
    // (seatapi_base already reads every retired address as the official one)
    char official[300];
    if (seatapi_base(SEATAPI_DEFAULT_SERVER, official, sizeof official) && !strcmp(base, official))
        seatapi_retired_first(base, sizeof base);
    uint64_t h = 1469598103934665603ull;   // FNV-1a
    for (const char *p = base; *p; p++) h = (h ^ (uint64_t)(unsigned char)tolower((unsigned char)*p)) * 1099511628211ull;
    snprintf(out, 17, "%016llx", (unsigned long long)h);
    return 1;
}

void account_server_host(const char *server, char *out, size_t cap) {
    char base[300];
    if (!cap) return;
    out[0] = 0;
    if (!seatapi_base(server, base, sizeof base)) return;
    const char *at = strstr(base, "://");
    snprintf(out, cap, "%s", at ? at + 3 : base);
}

static int same_name(const char *a, const char *b) {
    for (; *a && *b; a++, b++)
        if (tolower((unsigned char)*a) != tolower((unsigned char)*b)) return 0;
    return *a == *b;
}

// ---- the settings (the worker's thread)
static void get(const char *key, char *out, size_t cap) {
    if (!online_core_setting_get(key, out, cap)) out[0] = 0;
}
static int put(const char *key, const char *value) { return online_core_setting_set(key, value && *value ? value : NULL); }

// The key a profile is kept under: its identity origin's (accounts: an accounts address, seatapi.h), so every server
// naming the same Identity Provider finds the same profile, and a server with its own accounts the one it always had.
// An account without a server in the settings is on the default one, as the game's own sign-in reads it.
static int slot_of(const char *accounts, char key[17]) {
    char origin[300];
    seatapi_untag(accounts ? accounts : "", origin, sizeof origin);
    return account_server_key(origin[0] ? origin : SEATAPI_DEFAULT_SERVER, key);
}

// The accounts address of a server and the Identity Provider it names ("" for its own accounts).
static void accounts_of(const char *server, const char *identity, char *out, size_t cap) {
    if (!seatapi_accounts_base(server && *server ? server : SEATAPI_DEFAULT_SERVER, identity, out, cap)) out[0] = 0;
}
static void slot_key(const char *slot, const char *field, char *out, size_t cap) {
    snprintf(out, cap, "acct.%s.%s", slot, field);
}
static void slot_get(const char *slot, const char *field, char *out, size_t cap) {
    char key[48];
    slot_key(slot, field, key, sizeof key);
    get(key, out, cap);
}
static void slot_put(const char *slot, const char *field, const char *value) {
    char key[48];
    slot_key(slot, field, key, sizeof key);
    put(key, value);
}

// The settings cannot be listed, so the keys of the kept profiles are: acct.list = "key,key,...", at most
// ACCOUNT_SERVERS_MAX (a profile past that is still kept, only not listed).
static void list_set(const char *slot, int on) {
    char list[ACCOUNT_SERVERS_MAX * 17 + 1], next[sizeof list] = "";
    size_t n = 0;
    int count = 0;
    get("acct.list", list, sizeof list);
    for (char *t = list, *end; t && *t; t = end) {
        end = strchr(t, ',');
        if (end) *end++ = 0;
        if (strlen(t) != 16 || !strcmp(t, slot) || count == ACCOUNT_SERVERS_MAX) continue;
        n += (size_t)snprintf(next + n, sizeof next - n, "%s%s", n ? "," : "", t);
        count++;
    }
    if (on && count < ACCOUNT_SERVERS_MAX) snprintf(next + n, sizeof next - n, "%s%s", n ? "," : "", slot);
    put("acct.list", next);
}

// The official server moved to SEATAPI_DEFAULT_SERVER: the settings that still name one of SEATAPI_RETIRED_SERVER (the
// player's server, and each kept profile's) are rewritten once. Their keys stay (account_server_key). The worker's.
static void migrate_retired(void *arg) {
    (void)arg;
    char v[256];
    int moved = 0;
    get(online_core_server_key(), v, sizeof v);
    if (seatapi_retired(v)) put(online_core_server_key(), SEATAPI_DEFAULT_SERVER), moved++;
    char list[ACCOUNT_SERVERS_MAX * 17 + 1];
    get("acct.list", list, sizeof list);
    for (char *t = list, *end; t && *t; t = end) {
        end = strchr(t, ',');
        if (end) *end++ = 0;
        if (strlen(t) != 16) continue;
        slot_get(t, "server", v, sizeof v);
        if (seatapi_retired(v)) slot_put(t, "server", SEATAPI_DEFAULT_SERVER), moved++;
    }
    if (moved)
        online_core_log("account: the official server moved: %d setting(s) changed from an old address to %s", moved,
                        SEATAPI_DEFAULT_SERVER);
}

int account_migrate_retired(void) { return online_core_post(migrate_retired, NULL); }

int account_servers(char (*out)[256], int max) {
    char list[ACCOUNT_SERVERS_MAX * 17 + 1];
    int n = 0;
    get("acct.list", list, sizeof list);
    for (char *t = list, *end; t && *t && n < max; t = end) {
        end = strchr(t, ',');
        if (end) *end++ = 0;
        if (strlen(t) != 16) continue;
        slot_get(t, "server", out[n], sizeof out[n]);
        if (out[n][0]) n++;
    }
    return n;
}

// The servers page measures the servers the player has a profile on wherever they are in a long list (an Identity
// Provider's profile is no server of the list).
static void tell_servers(void) {
    static char list[ACCOUNT_SERVERS_MAX][256];   // the worker's thread only
    const char *addresses[ACCOUNT_SERVERS_MAX];
    int n = account_servers(list, ACCOUNT_SERVERS_MAX), m = 0;
    for (int i = 0; i < n; i++)
        if (!seatapi_is_identity(list[i])) addresses[m++] = list[i];
    servers_set_used(addresses, m);
}

// ---- the shared account store (store.h): what is kept for an origin here goes there too, and comes from there.
// The settings stay the copy the rest of the mod reads (the game's own sign-in, the seat, the friends service); the
// store is the copy every game shares. Each change of a kept profile is written there at once (store_put does nothing
// when the store holds it already). The worker's thread only.
typedef struct Local { char name[64], pin[SEATAPI_SECRET_MAX + 1], consent[8], privacy[SEATAPI_PRIVACY_VERSION_MAX + 1], discord[8]; } Local;
static void local_read(const char *slot, Local *l) {
    slot_get(slot, "name", l->name, sizeof l->name);
    slot_get(slot, "pin", l->pin, sizeof l->pin);
    slot_get(slot, "consent", l->consent, sizeof l->consent);
    slot_get(slot, "privacy", l->privacy, sizeof l->privacy);
    slot_get(slot, "discord", l->discord, sizeof l->discord);
}
static int local_has(const Local *l) { return seatapi_name_ok(l->name) && seatapi_pin_ok(l->pin); }
static void local_to_store(const Local *l, StoreAccount *s) {
    memset(s, 0, sizeof *s);
    snprintf(s->name, sizeof s->name, "%s", l->name);
    snprintf(s->pin, sizeof s->pin, "%s", l->pin);
    s->consent = !strcmp(l->consent, "1");
    snprintf(s->privacy, sizeof s->privacy, "%s", l->privacy);
    s->discord = !strcmp(l->discord, "1");
}

// What is kept here for the origin of accounts goes to the store.
static void push(const char *accounts) {
    char slot[17];
    Local l = {0};
    if (!accounts || !accounts[0] || !slot_of(accounts, slot)) return;
    local_read(slot, &l);
    StoreAccount s;
    local_to_store(&l, &s);
    if (local_has(&l) && !store_put(accounts, &s)) online_core_log("account: the shared account store could not be written");
    memset(&l, 0, sizeof l), memset(&s, 0, sizeof s);
}

// The account name leaves the store at the origin of accounts: signed out (or deleted) in every game.
static void drop(const char *accounts, const char *name) {
    if (accounts && accounts[0] && seatapi_name_ok(name) && !store_remove(accounts, name))
        online_core_log("account: the shared account store could not be written (sign-out)");
}

// The profile kept for an identity origin (its accounts address) from now on.
static void remember(const char *accounts, const char *name, const char *pin, int consent) {
    char slot[17];
    if (!accounts || !accounts[0] || !slot_of(accounts, slot)) return;
    list_set(slot, 1);
    slot_put(slot, "server", accounts);
    slot_put(slot, "name", name);
    slot_put(slot, "pin", pin);
    slot_put(slot, "consent", consent ? "1" : "0");
    char in_use[64], discord[8];   // made with Discord: the account in use says so (DISCORD_KEY)
    get("pin_name", in_use, sizeof in_use);
    get(DISCORD_KEY, discord, sizeof discord);
    slot_put(slot, "discord", same_name(in_use, name) && !strcmp(discord, "1") ? "1" : NULL);
    push(accounts);
}

// Nothing is kept for an identity origin any more: here, and (store) in the shared store too, so every game signs out.
static void forget_slot_ex(const char *accounts, int store) {
    static const char *const fields[] = {"server", "name", "pin", "consent", "privacy", "discord"};
    char slot[17], name[64] = "";
    if (!slot_of(accounts, slot)) return;
    slot_get(slot, "name", name, sizeof name);
    if (store) drop(accounts, name);
    for (size_t i = 0; i < sizeof fields / sizeof fields[0]; i++) slot_put(slot, fields[i], NULL);
    list_set(slot, 0);
}
static void forget_slot(const char *accounts) { forget_slot_ex(accounts, 1); }

typedef struct Saved {
    char server[256], identity[256], name[64], pin[SEATAPI_SECRET_MAX + 1];
    char base[300];   // the accounts address: where the profile, the sign-in and the consent are
    int consent;
    int has;   // a name and a PIN the server could take
    int is_key;   // the PIN is a device key (a Discord sign-in's)
    int discord;  // the account was made or signed in with Discord (DISCORD_KEY)
} Saved;

static void saved_read(Saved *a) {
    char consent[8];
    memset(a, 0, sizeof *a);
    get(online_core_server_key(), a->server, sizeof a->server);
    get(ONLINE_IDENTITY_KEY, a->identity, sizeof a->identity);
    get("pin_name", a->name, sizeof a->name);
    get("pin", a->pin, sizeof a->pin);
    get("consent18", consent, sizeof consent);
    a->consent = !strcmp(consent, "1");
    a->has = seatapi_name_ok(a->name) && seatapi_pin_ok(a->pin);
    a->is_key = seatapi_is_device_key(a->pin);
    char discord[8];
    get(DISCORD_KEY, discord, sizeof discord);
    a->discord = !strcmp(discord, "1");
    accounts_of(a->server, a->identity, a->base, sizeof a->base);
}

// ---- how an action ends: one change of the snapshot
typedef struct Finish {
    int op, result, retry_after;
    char about[20], detail[200];
    Saved now;            // the settings after the action
    int quiet;            // not an action of the account's own: its slot, its result and its count stay
    int reset;            // the account is another one (or none): what was known of it goes
    int checked;          // -1: as it was
    int pin_shown, pin_new;   // -1: as they were
    int privacy;          // 1: the four below are the sign-in's
    int privacy_known, privacy_accepted, privacy_enforced;
    char privacy_version[SEATAPI_PRIVACY_VERSION_MAX + 1];
} Finish;

static void account_part(OnlineSnapshot *s, const Saved *a) {
    s->account_read = 1;
    s->consent = a->consent, s->has_pin = a->pin[0] != 0, s->pin_is_key = a->is_key, s->discord_made = a->discord;
    snprintf(s->server, sizeof s->server, "%s", a->server);
    snprintf(s->name, sizeof s->name, "%s", a->name);
}

static void finish_apply(OnlineSnapshot *s, void *arg) {
    const Finish *f = arg;
    OnlineAccount *a = &s->acct;
    account_part(s, &f->now);
    if (!f->quiet) {
        a->busy = 0;
        a->op = f->op, a->result = f->result, a->retry_after = f->retry_after;
        a->seq++;
        snprintf(a->about, sizeof a->about, "%s", f->about);
        snprintf(a->detail, sizeof a->detail, "%s", f->detail);
    }
    if (f->reset) {
        a->checked = a->pin_shown = a->pin_new = 0;
        a->privacy_known = a->privacy_accepted = a->privacy_enforced = 0;
        a->privacy_version[0] = 0;
    }
    if (f->checked >= 0) a->checked = f->checked;
    if (f->pin_shown >= 0) a->pin_shown = f->pin_shown;
    if (f->pin_new >= 0) a->pin_new = f->pin_new;
    if (f->privacy) {
        a->privacy_known = f->privacy_known, a->privacy_accepted = f->privacy_accepted;
        a->privacy_enforced = f->privacy_enforced;
        snprintf(a->privacy_version, sizeof a->privacy_version, "%s", f->privacy_version);
    }
}

static void fail(Finish *f, const SeatApiResult *r) {
    f->result = account_result_of((AccountOp)f->op, r);
    f->retry_after = r->retry_after;
    snprintf(f->detail, sizeof f->detail, "%s", r->message);
}

static int transient(const SeatApiResult *r) { return !r->status || r->status == 429 || r->status >= 500; }

static void shown_set(const char *pin) {
    plat_lock(&g_alock);
    snprintf(g_shown, sizeof g_shown, "%s", pin ? pin : "");
    plat_unlock(&g_alock);
}

// What a sign-in said of the consent: the settings follow what the server holds; a server that holds nothing leaves
// them alone.
static void consent_from(const char *server, const SeatApiPresence *p, Finish *f) {
    f->privacy = 1;
    f->privacy_known = p->privacy_known, f->privacy_accepted = p->privacy_accepted;
    f->privacy_enforced = p->privacy_enforced;
    snprintf(f->privacy_version, sizeof f->privacy_version, "%s", p->privacy_version);
    if (!p->privacy_known) return;
    char slot[17];
    put("consent18", p->privacy_accepted ? "1" : "0");
    if (slot_of(server, slot)) {
        slot_put(slot, "consent", p->privacy_accepted ? "1" : "0");
        if (!p->privacy_accepted) slot_put(slot, "privacy", NULL);
        push(server);
    }
}

// name and pin are the account in use from now on. The consent is the profile's: with another name it starts
// without (fresh: so does a profile registered just now), until a sign-in says what the server holds. 1 when both
// were written.
static int adopt(const char *server, const char *name, const char *pin, int fresh) {
    char was[64], consent[8];
    get("pin_name", was, sizeof was);
    get("consent18", consent, sizeof consent);
    int keep = !fresh && same_name(was, name) && !strcmp(consent, "1");
    if (fresh || !same_name(was, name)) put(DISCORD_KEY, NULL);
    int ok = put("pin_name", name) && put("pin", pin);
    if (!keep) put("consent18", "0");
    remember(server, name, pin, keep);
    return ok;
}

// The account is no longer in this player's settings, nor what is kept of it for its server.
static void forget(const char *server) {
    put("pin_name", NULL);
    put("pin", NULL);
    put("consent18", "0");
    put(DISCORD_KEY, NULL);
    forget_slot(server);
    shown_set(NULL);
}

// ---- from the shared store to the settings (the worker's thread)
#define STORE_MIGRATED_KEY "infinity.store"   // "1": this player's settings went to the store once (the migration)

// What the store holds for the origin of accounts, into the profile kept here (in_use: and into the account in use,
// the keys the rest of the mod reads). A store that has no account there while this one is kept: the store's sign-out
// (another game signed out or deleted it) signs out here too; else the store is missing it (made anew, or older than
// this profile) and gets it. 1 when the settings changed.
static int pull_origin(const char *accounts, int in_use) {
    char slot[17];
    StoreAccount s;
    if (!accounts || !accounts[0] || !slot_of(accounts, slot)) return 0;
    int got = store_get(accounts, &s);
    if (got < 0) return 0;   // unreadable: what is here holds
    Local l = {0};
    local_read(slot, &l);
    int changed = 0;
    if (got == 1) {
        int consent = s.consent;
        if (strcmp(l.name, s.name) || strcmp(l.pin, s.pin) || strcmp(l.consent, consent ? "1" : "0") || strcmp(l.privacy, s.privacy) ||
            strcmp(l.discord, s.discord ? "1" : "")) {
            list_set(slot, 1);
            slot_put(slot, "server", accounts);
            slot_put(slot, "name", s.name);
            slot_put(slot, "pin", s.pin);
            slot_put(slot, "consent", consent ? "1" : "0");
            slot_put(slot, "privacy", s.privacy);
            slot_put(slot, "discord", s.discord ? "1" : NULL);
            changed = 1;
        }
        if (in_use) {
            char name[64], pin[SEATAPI_SECRET_MAX + 1], c18[8], discord[8];
            get("pin_name", name, sizeof name);
            get("pin", pin, sizeof pin);
            get("consent18", c18, sizeof c18);
            get(DISCORD_KEY, discord, sizeof discord);
            if (strcmp(name, s.name) || strcmp(pin, s.pin) || strcmp(c18, consent ? "1" : "0") || strcmp(discord, s.discord ? "1" : "")) {
                put("pin_name", s.name), put("pin", s.pin), put("consent18", consent ? "1" : "0");
                put(DISCORD_KEY, s.discord ? "1" : NULL);
                shown_set(NULL);
                changed = 1;
            }
        }
        if (changed) online_core_log("account: the shared account store has another sign-in for %s: taken", s.name);
    } else if (local_has(&l)) {
        if (s.out && same_name(s.out_name, l.name)) {
            forget_slot_ex(accounts, 0);
            if (in_use) {
                put("pin_name", NULL), put("pin", NULL), put("consent18", "0"), put(DISCORD_KEY, NULL);
                shown_set(NULL);
            }
            changed = 1;
            online_core_log("account: %s was signed out in another game: signed out here too", l.name);
        } else {
            push(accounts);
        }
    }
    memset(&s, 0, sizeof s), memset(&l, 0, sizeof l);
    return changed;
}

// The PIN that holds for name at accounts, of two: 1 the first, 2 the second, 0 neither said (no answer).
static int pin_that_holds(const char *accounts, const char *name, const char *first, const char *second) {
    const char *pins[2] = {first, second};
    for (int i = 0; i < 2; i++) {
        SeatApiPresence p;
        SeatApiResult r = seatapi_sign_in(accounts, name, pins[i], &p);
        if (r.status == 200 || r.status == 201) {
            seatapi_presence_end(accounts, p.token);
            return i + 1;
        }
        if (transient(&r)) return 0;
    }
    return 0;
}

// Once per player's settings: the profiles kept here go to the store, which keeps one account per origin. An origin the
// store has no account for gets this one (unless the store says this very gamertag was signed out); the same gamertag
// with another PIN keeps the PIN the server takes; another gamertag: the store's stays (the other game came first),
// and pull_origin then brings it here. 1 done; 0 the store cannot be read now (tried again at the next look).
static int migrate(void) {
    char accounts[ACCOUNT_SERVERS_MAX][256];
    int moved = 0;
    Saved a;
    saved_read(&a);
    // settings written by hand have no profile for the account in use: it gets one (only here: not to the store yet)
    if (a.has && a.base[0]) {
        char slot[17];
        if (slot_of(a.base, slot)) {
            list_set(slot, 1);
            slot_put(slot, "server", a.base), slot_put(slot, "name", a.name), slot_put(slot, "pin", a.pin);
            slot_put(slot, "consent", a.consent ? "1" : "0");
        }
    }
    int n = account_servers(accounts, ACCOUNT_SERVERS_MAX);
    for (int i = 0; i < n; i++) {
        char slot[17];
        Local l = {0};
        StoreAccount s, mine;
        if (!slot_of(accounts[i], slot)) continue;
        local_read(slot, &l);
        if (!local_has(&l)) continue;
        int got = store_get(accounts[i], &s);
        if (got < 0) return 0;
        local_to_store(&l, &mine);
        if (got == 0 && !(s.out && same_name(s.out_name, l.name))) {
            moved += store_put(accounts[i], &mine);
        } else if (got == 1 && same_name(s.name, l.name) && strcmp(s.pin, l.pin)) {
            if (pin_that_holds(accounts[i], l.name, s.pin, l.pin) == 2) moved += store_put(accounts[i], &mine);
        } else if (got == 1 && !same_name(s.name, l.name)) {
            online_core_log("account: the shared account store has another gamertag for this server: that one is used");
        }
        memset(&l, 0, sizeof l), memset(&s, 0, sizeof s), memset(&mine, 0, sizeof mine);
    }
    memset(&a, 0, sizeof a);
    put(STORE_MIGRATED_KEY, "1");
    online_core_log("account: moved to the shared account store (%d profile(s) added)", moved);
    return 1;
}

// The store into the settings: the migration first when it has not run. 1 when the account changed.
static int store_pull(void) {
    char done[8];
    get(STORE_MIGRATED_KEY, done, sizeof done);
    if (strcmp(done, "1") && !migrate()) return 0;
    char accounts[ACCOUNT_SERVERS_MAX][256];
    Saved a;
    saved_read(&a);
    char in_use[17] = "";
    if (a.base[0]) slot_of(a.base, in_use);
    int changed = 0, seen_in_use = 0;
    int n = account_servers(accounts, ACCOUNT_SERVERS_MAX);
    for (int i = 0; i < n; i++) {
        char slot[17];
        int mine = slot_of(accounts[i], slot) && in_use[0] && !strcmp(slot, in_use);
        seen_in_use |= mine;
        changed |= pull_origin(accounts[i], mine);
    }
    if (a.base[0] && !seen_in_use) changed |= pull_origin(a.base, 1);   // a profile made in another game
    memset(&a, 0, sizeof a);
    return changed;
}

static void tell_store_change(void) {
    Finish f = {.quiet = 1, .reset = 1, .checked = -1, .pin_shown = -1, .pin_new = -1};
    saved_read(&f.now);
    memset(f.now.pin + 1, 0, sizeof f.now.pin - 1);
    tell_servers();
    online_core_edit(finish_apply, &f);
    online_core_reload();
}

// The core's tick (core.h online_core_on_tick): at the start, and when the worker is idle, whether another game wrote
// the store. Not while the game went online with the account: it stays as it is for this run.
static void store_tick(void) {
    if (!store_changed() || online_core_setup_locked()) return;
    if (store_pull()) tell_store_change();
}

__attribute__((constructor)) static void store_hook(void) { online_core_on_tick(store_tick); }

// ---- the actions (the worker's thread)
static void run_register(const Request *q, Finish *f) {
    Saved a;
    saved_read(&a);
    if (!seatapi_name_ok(q->name)) {
        f->result = ACCOUNT_E_NAME_INVALID;
        return;
    }
    if (!a.server[0] || !a.base[0]) {   // never a server the player did not choose
        f->result = ACCOUNT_E_NO_SERVER;
        return;
    }
    char pin[SEATAPI_PIN_LEN + 1];
    SeatApiResult r = seatapi_register(a.base, q->name, pin);
    if (r.status != 201) {
        fail(f, &r);
        return;
    }
    // saved before anything else: the server shows this PIN once, and keeps only its hash
    forget_slot_ex(a.base, 0);   // the new account replaces it in the store at once (remember, below)
    int saved = adopt(a.base, q->name, pin, 1);
    shown_set(pin);
    f->reset = 1, f->checked = 1, f->pin_shown = 1, f->pin_new = 1;
    f->result = saved ? ACCOUNT_REGISTERED : ACCOUNT_E_NOT_SAVED;
    online_core_log("account: registered %s on %s%s", q->name, a.base, saved ? "" : " (the settings could not be written)");
    // what the server keeps of the consent, for the page that asks for it next; not being told changes nothing
    SeatApiPresence p;
    if (online_core_running()) {   // (a host that is closing does not wait for it)
        r = seatapi_sign_in(a.base, q->name, pin, &p);
        if (r.status == 200 || r.status == 201) {
            consent_from(a.base, &p, f);
            seatapi_presence_end(a.base, p.token);
        }
    }
    memset(pin, 0, sizeof pin);
}

// A sign-in with name and pin: the PIN the player typed (typed: saved when the server takes it or cannot be asked) or
// the saved one (a check). A profile the server purged is registered again with the PIN first.
static void run_sign_in(const Request *q, Finish *f, int typed) {
    Saved a;
    saved_read(&a);
    const char *name = typed ? q->name : a.name;
    char pin[SEATAPI_SECRET_MAX + 2];
    snprintf(pin, sizeof pin, "%s", typed ? q->pin : a.pin);
    snprintf(f->about, sizeof f->about, "%s", name);
    if (!typed && !a.has) {
        f->result = ACCOUNT_E_NO_ACCOUNT;
        return;
    }
    if (!seatapi_name_ok(name) || !seatapi_pin_ok(pin)) {
        f->result = seatapi_name_ok(name) ? ACCOUNT_E_PIN_INVALID : ACCOUNT_E_NAME_INVALID;
        return;
    }
    if ((typed && !a.server[0]) || !a.base[0]) {
        f->result = ACCOUNT_E_NO_SERVER;
        return;
    }
    SeatApiPresence p;
    SeatApiResult r = seatapi_sign_in(a.base, name, pin, &p);
    int restored = 0, new_pin = 0;
    // (a device key never registers again: only a PIN brings a lapsed profile back)
    if (r.status == 404 && !strcmp(r.code, "PROFILE_NOT_FOUND") && online_core_running() && !seatapi_is_device_key(pin)) {
        char got[SEATAPI_PIN_LEN + 1];
        SeatApiResult g = seatapi_register_with(a.base, name, pin, got);
        if (g.status != 201) {
            if (g.status == 404) g = r;   // a server without the route: the sign-in's own answer says it
            fail(f, &g);
            return;
        }
        restored = 1;
        new_pin = strcmp(got, pin) != 0;   // a server before 1.2.0 picked its own: that one, or nobody has it
        snprintf(pin, sizeof pin, "%s", got);
        online_core_log("account: %s had lapsed on %s: registered again%s", name, a.base, new_pin ? " (new PIN)" : " with the PIN");
        r = seatapi_sign_in(a.base, name, pin, &p);
    }
    int in = r.status == 200 || r.status == 201;
    if (in || restored) {
        const char *as = in && p.name[0] ? p.name : name;   // the server's spelling
        int other = !same_name(a.name, as) || strcmp(a.pin, pin);
        int saved = !other || adopt(a.base, as, pin, 0);
        if (!other) remember(a.base, as, pin, a.consent);
        if (in) {
            consent_from(a.base, &p, f);
            seatapi_presence_end(a.base, p.token);
        }
        f->reset = other, f->checked = 1;
        if (new_pin) {
            shown_set(pin);
            f->pin_shown = f->pin_new = 1;
        }
        f->result = !saved ? ACCOUNT_E_NOT_SAVED : restored ? ACCOUNT_RESTORED : ACCOUNT_SIGNED_IN;
        snprintf(f->about, sizeof f->about, "%s", as);
        online_core_log("account: signed in as %s on %s%s", as, a.base, restored ? " (restored)" : "");
    } else if (typed && transient(&r)) {
        // the server cannot say now: the PIN stays, to be tried at the next sign-in
        int saved = adopt(a.base, name, pin, 0);
        f->reset = 1, f->checked = 0;
        f->result = saved ? ACCOUNT_PIN_KEPT : ACCOUNT_E_NOT_SAVED;
        f->retry_after = r.retry_after;
        snprintf(f->detail, sizeof f->detail, "%s", r.message);
        online_core_log("account: the PIN of %s could not be tried now (%d %s): kept", name, r.status, r.code);
    } else {
        fail(f, &r);
        if (!typed && !transient(&r)) f->checked = 0;
    }
    memset(pin, 0, sizeof pin);
}

// A Discord sign-in's account (account_take_signin): saved first, then a sign-in for the consent the server holds.
static void run_discord(const Request *q, Finish *f) {
    Saved a;
    saved_read(&a);
    snprintf(f->about, sizeof f->about, "%s", q->name);
    if (!seatapi_name_ok(q->name) || !seatapi_pin_ok(q->pin)) {
        f->result = ACCOUNT_E_BAD_ANSWER;
        return;
    }
    if (!a.base[0]) {
        f->result = ACCOUNT_E_NO_SERVER;
        return;
    }
    const int other = !same_name(a.name, q->name) || strcmp(a.pin, q->pin);
    if (other) forget_slot_ex(a.base, 0);   // the store gets this one at once (adopt)
    int saved = adopt(a.base, q->name, q->pin, 0);
    put(DISCORD_KEY, "1");   // its PIN (a gamertag made now) is a fallback: not shown
    char c18[8];
    get("consent18", c18, sizeof c18);
    remember(a.base, q->name, q->pin, !strcmp(c18, "1"));   // (the profile kept, and the store, get the flag)
    shown_set(NULL);
    f->reset = other, f->checked = 1, f->pin_shown = 0, f->pin_new = 0;
    f->result = saved ? ACCOUNT_SIGNED_IN : ACCOUNT_E_NOT_SAVED;
    online_core_log("account: signed in with Discord as %s on %s%s", q->name, a.base, saved ? "" : " (the settings could not be written)");
    SeatApiPresence p;
    if (online_core_running()) {
        SeatApiResult r = seatapi_sign_in(a.base, q->name, q->pin, &p);
        if (r.status == 200 || r.status == 201) {
            consent_from(a.base, &p, f);
            seatapi_presence_end(a.base, p.token);
        }
    }
}

static void run_delete(Finish *f) {
    Saved a;
    saved_read(&a);
    snprintf(f->about, sizeof f->about, "%s", a.name);
    if (!a.has) {
        f->result = ACCOUNT_E_NO_ACCOUNT;
        return;
    }
    if (!a.base[0]) {
        f->result = ACCOUNT_E_NO_SERVER;
        return;
    }
    SeatApiResult r = seatapi_profile_delete(a.base, a.name, a.pin);
    int absent = r.status == 404;   // the server has no such profile: as good as deleted
    if (r.status != 204 && !absent) {
        fail(f, &r);
        return;
    }
    forget(a.base);
    f->reset = 1;
    f->result = ACCOUNT_DELETED;
    if (absent) online_core_log("account: %s has no profile %s: forgotten", a.base, a.name);
    else online_core_log("account: deleted the profile %s on %s", a.name, a.base);
}

static void run_sign_out(Finish *f) {
    Saved a;
    saved_read(&a);
    snprintf(f->about, sizeof f->about, "%s", a.name);
    forget(a.base);
    f->reset = 1;
    f->result = ACCOUNT_SIGNED_OUT;
    online_core_log("account: signed out on this device");
}

// A server that kept its own accounts names an Identity Provider now, and nothing is kept for that one yet: the profile
// the server kept goes with it (its registry seeded the Identity Provider: the same name and PIN hold there).
static void carry_over(const char *server, const char *accounts) {
    char own[300], from[17], to[17], name[64] = "", pin[SEATAPI_SECRET_MAX + 1] = "", consent[8] = "", have[64] = "";
    if (!seatapi_is_identity(accounts) || !seatapi_base(server, own, sizeof own) || !slot_of(own, from) || !slot_of(accounts, to))
        return;
    slot_get(to, "name", have, sizeof have);
    slot_get(from, "name", name, sizeof name);
    slot_get(from, "pin", pin, sizeof pin);
    slot_get(from, "consent", consent, sizeof consent);
    if (have[0] || !seatapi_name_ok(name) || !seatapi_pin_ok(pin)) return;
    remember(accounts, name, pin, !strcmp(consent, "1"));
    online_core_log("account: the server's accounts moved to its Identity Provider: the profile kept for it goes along");
}

// A PIN belongs to one name at one identity origin (a server with its own accounts, or an Identity Provider), and so
// does the consent: servers naming the same Identity Provider share them.
static void run_server(const char *to, const char *identity, Finish *f) {
    Saved a;
    saved_read(&a);
    snprintf(f->about, sizeof f->about, "%s", a.name);
    char server[256], base[300], accounts[300] = "", was[17] = "", now[17] = "";
    const char *s = to ? to : "";
    while (*s == ' ' || *s == '\t') s++;
    snprintf(server, sizeof server, "%s", s);
    for (size_t n = strlen(server); n && (server[n - 1] == ' ' || server[n - 1] == '\t'); n--) server[n - 1] = 0;
    if (server[0] && !seatapi_base(server, base, sizeof base)) {
        f->result = ACCOUNT_E_NO_SERVER;
        return;
    }
    if (a.has) remember(a.base, a.name, a.pin, a.consent);   // (settings written by hand have no such entry)
    if (a.server[0] || a.has) slot_of(a.base, was);
    if (server[0]) {
        accounts_of(server, identity, accounts, sizeof accounts);
        carry_over(server, accounts);
        pull_origin(accounts, 0);   // an account made at that origin in another game
        slot_of(accounts, now);
    }
    put(online_core_server_key(), server);
    put(ONLINE_IDENTITY_KEY, server[0] && identity ? identity : NULL);
    f->result = ACCOUNT_SERVER_SET;
    if (!strcmp(was, now)) return;   // the same identity origin: the same server spelt another way, or one more server of it
    char name[64] = "", pin[SEATAPI_SECRET_MAX + 1] = "", consent[8] = "";
    if (now[0]) {
        slot_get(now, "name", name, sizeof name);
        slot_get(now, "pin", pin, sizeof pin);
        slot_get(now, "consent", consent, sizeof consent);
    }
    int kept = seatapi_name_ok(name) && seatapi_pin_ok(pin) && (!a.name[0] || same_name(a.name, name));
    if (kept && !a.name[0]) put("pin_name", name);
    char discord[8] = "";
    if (now[0]) slot_get(now, "discord", discord, sizeof discord);
    put(DISCORD_KEY, kept && !strcmp(discord, "1") ? "1" : NULL);
    put("pin", kept ? pin : NULL);
    put("consent18", kept && !strcmp(consent, "1") ? "1" : "0");
    shown_set(NULL);
    f->reset = 1;
    online_core_log("account: server %s%s", server[0] ? server : "none", kept ? ": the profile kept for it is back" : "");
}

// The consent, on the server first when it keeps one.
static void run_consent(const Request *q, Finish *f, int enforced_before) {
    Saved a;
    saved_read(&a);
    snprintf(f->about, sizeof f->about, "%s", a.name);
    int stored = 0;
    char version[SEATAPI_PRIVACY_VERSION_MAX + 1] = "";
    if (a.has && a.base[0]) {
        SeatApiPresence p;
        SeatApiResult r = seatapi_sign_in(a.base, a.name, a.pin, &p);
        int in = r.status == 200 || r.status == 201;
        int enforced = in ? p.privacy_enforced : enforced_before;
        if (in && p.privacy_known) {
            snprintf(version, sizeof version, "%s", q->version[0] ? q->version : p.privacy_version);
            r = seatapi_privacy_put(a.base, p.token, q->accepted, version);
            stored = r.status == 204;
        }
        if (in) seatapi_presence_end(a.base, p.token);
        if (in && !p.privacy_known) {
            online_core_log("account: this server keeps no consent: kept here");
        } else if (!stored) {
            // A server that only records the consent does not get to block it: kept here, stored there at a later
            // try. One that enforces it, or whose policy changed under the player, leaves everything as it was.
            int changed = !strcmp(r.code, "PRIVACY_VERSION");
            online_core_log("account: consent: %d %s %s", r.status, r.code, r.message);
            if (!q->accepted || enforced || changed) {
                fail(f, &r);
                if (transient(&r)) f->result = ACCOUNT_E_CONSENT_NOT_STORED;
                return;
            }
        }
        if (in) {
            f->privacy = 1;
            f->privacy_known = p.privacy_known, f->privacy_enforced = p.privacy_enforced;
            f->privacy_accepted = stored ? q->accepted : p.privacy_accepted;
            snprintf(f->privacy_version, sizeof f->privacy_version, "%s", p.privacy_version);
        }
    }
    int saved = put("consent18", q->accepted ? "1" : "0");
    char slot[17];
    if (a.has && slot_of(a.base, slot)) {
        slot_put(slot, "consent", q->accepted ? "1" : "0");
        slot_put(slot, "privacy", q->accepted && stored ? version : NULL);
        push(a.base);
    }
    f->result = !saved ? ACCOUNT_E_NOT_SAVED
                : !q->accepted ? ACCOUNT_CONSENT_WITHDRAWN
                : stored ? ACCOUNT_CONSENT_STORED : ACCOUNT_CONSENT_HERE;
    if (saved) online_core_log("account: consent %s%s", q->accepted ? "given" : "withdrawn", stored ? ", stored on the server" : "");
}

// The consent here against the policy of today (account_consent_sync). arg: not NULL after a refusal.
static void run_consent_sync(void *arg) {
    Saved a;
    saved_read(&a);
    if (!a.has || !a.base[0] || !a.consent) return;   // nothing to ask about, or the pages ask already
    char slot[17], had[SEATAPI_PRIVACY_VERSION_MAX + 1] = "";
    if (!slot_of(a.base, slot)) return;
    slot_get(slot, "privacy", had, sizeof had);
    if (!arg) {
        SeatApiStatus st;
        SeatApiResult r = seatapi_status(a.base, &st);
        if (r.status != 200) return;
        free(st.lobby_ca);
        if (!st.privacy_version[0] || !strcmp(st.privacy_version, had)) return;
    }
    SeatApiPresence p;
    SeatApiResult r = seatapi_sign_in(a.base, a.name, a.pin, &p);
    memset(a.pin, 0, sizeof a.pin);
    if (r.status != 200 && r.status != 201) return;
    Finish f = {.quiet = 1, .checked = -1, .pin_shown = -1, .pin_new = -1};
    consent_from(a.base, &p, &f);
    seatapi_presence_end(a.base, p.token);
    if (p.privacy_known && p.privacy_accepted) slot_put(slot, "privacy", p.privacy_version), push(a.base);   // no sign-in at the next start
    else if (p.privacy_known) online_core_log("account: the privacy policy is a new one: it has to be accepted again");
    saved_read(&f.now);
    memset(f.now.pin + 1, 0, sizeof f.now.pin - 1);
    online_core_edit(finish_apply, &f);
    online_core_reload();
}
int account_consent_sync(int refused) { return online_core_post(run_consent_sync, refused ? &g_alock : NULL); }

static void run(void *arg) {
    (void)arg;
    Request q;
    plat_lock(&g_alock);
    q = g_req;
    memset(&g_req, 0, sizeof g_req);
    plat_unlock(&g_alock);
    OnlineSnapshot s;
    online_core_snapshot(&s);
    Finish f = {.op = q.op, .checked = -1, .pin_shown = -1, .pin_new = -1};
    snprintf(f.about, sizeof f.about, "%s", q.name);
    switch (q.op) {
    case ACCOUNT_OP_REGISTER: run_register(&q, &f); break;
    case ACCOUNT_OP_USE_PIN: run_sign_in(&q, &f, 1); break;
    case ACCOUNT_OP_CHECK: run_sign_in(&q, &f, 0); break;
    case ACCOUNT_OP_DELETE: run_delete(&f); break;
    case ACCOUNT_OP_SIGN_OUT: run_sign_out(&f); break;
    case ACCOUNT_OP_SERVER: run_server(q.server, q.identity, &f); break;
    case ACCOUNT_OP_CONSENT: run_consent(&q, &f, s.acct.privacy_enforced); break;
    case ACCOUNT_OP_DISCORD: run_discord(&q, &f); break;
    default: break;
    }
    memset(&q, 0, sizeof q);
    if (f.result == ACCOUNT_E_DISCORD_REQUIRED) online_core_discord_required();
    if (account_failed(f.result))
        online_core_log("account: action %d ended with %d (%s)", f.op, f.result, f.detail[0] ? f.detail : "-");
    saved_read(&f.now);
    memset(f.now.pin + 1, 0, sizeof f.now.pin - 1);   // only whether there is one leaves this thread
    tell_servers();
    online_core_edit(finish_apply, &f);
    online_core_reload();   // the rest of the account the settings now say: the identity, the accounts address and its name
}

// online/servers.c's seam (servers_on_selected): the servers page is about to write `server` and the Identity Provider
// it names. On the worker, inside its job, so before any account action that follows.
void account_server_selected(const char *base, const char *identity) {
    Finish f = {.op = ACCOUNT_OP_SERVER, .quiet = 1, .checked = -1, .pin_shown = -1, .pin_new = -1};
    run_server(base, identity, &f);
    saved_read(&f.now);
    memset(f.now.pin + 1, 0, sizeof f.now.pin - 1);
    tell_servers();
    online_core_edit(finish_apply, &f);
    online_core_reload();   // the rest of the account the settings now say: the identity, the accounts address and its name
}

static void run_sync(void *arg) {
    (void)arg;
    tell_servers();
}
int account_sync(void) { return online_core_post(run_sync, NULL); }

// ---- the calls of the pages (any thread)
typedef struct Claim { int op, got; } Claim;
static void claim_apply(OnlineSnapshot *s, void *arg) {
    Claim *c = arg;
    if (!s->acct.busy) s->acct.busy = c->op, c->got = 1;
}
static void unclaim_apply(OnlineSnapshot *s, void *arg) {
    (void)arg;
    s->acct.busy = 0;
}

typedef struct Refusal { int op, result; const char *about; } Refusal;
static void refusal_apply(OnlineSnapshot *s, void *arg) {
    const Refusal *r = arg;
    OnlineAccount *a = &s->acct;
    if (a->busy) return;
    a->op = r->op, a->result = r->result, a->retry_after = 0, a->detail[0] = 0;
    a->seq++;
    snprintf(a->about, sizeof a->about, "%s", r->about ? r->about : "");
}

// in_game: 1 when the action is one the game's process may run too, even once it went online.
static int begin(const Request *q, int in_game) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    if (!s.running) return 0;
    if (online_core_setup_locked() && !in_game) {   // the game went online with the account (core.h): fixed this run
        Refusal r = {q->op, ACCOUNT_E_IN_GAME, q->name};
        if (s.acct.busy) return 0;
        online_core_edit(refusal_apply, &r);
        return 1;
    }
    Claim c = {.op = q->op};
    online_core_edit(claim_apply, &c);
    if (!c.got) return 0;
    plat_lock(&g_alock);
    g_req = *q;
    plat_unlock(&g_alock);
    if (online_core_post(run, NULL)) return 1;
    plat_lock(&g_alock);
    memset(&g_req, 0, sizeof g_req);
    plat_unlock(&g_alock);
    online_core_edit(unclaim_apply, NULL);   // 32 jobs wait, or the core stopped meanwhile
    return 0;
}

int account_register(const char *name) {
    Request q = {.op = ACCOUNT_OP_REGISTER};
    snprintf(q.name, sizeof q.name, "%s", name ? name : "");
    return begin(&q, 0);
}

int account_use_pin(const char *name, const char *pin) {
    Request q = {.op = ACCOUNT_OP_USE_PIN};
    snprintf(q.name, sizeof q.name, "%s", name ? name : "");
    snprintf(q.pin, sizeof q.pin, "%s", pin ? pin : "");
    int queued = begin(&q, 0);
    memset(&q, 0, sizeof q);
    return queued;
}

int account_take_signin(const char *name, const char *secret) {
    Request q = {.op = ACCOUNT_OP_DISCORD};
    snprintf(q.name, sizeof q.name, "%s", name ? name : "");
    snprintf(q.pin, sizeof q.pin, "%s", secret ? secret : "");
    int queued = begin(&q, 0);
    memset(&q, 0, sizeof q);
    return queued;
}

int account_check(void) { return begin(&(Request){.op = ACCOUNT_OP_CHECK}, 1); }
int account_delete(void) { return begin(&(Request){.op = ACCOUNT_OP_DELETE}, 0); }
int account_sign_out(void) { return begin(&(Request){.op = ACCOUNT_OP_SIGN_OUT}, 0); }

int account_set_server(const char *server, const char *identity) {
    Request q = {.op = ACCOUNT_OP_SERVER};
    if ((server && strlen(server) >= sizeof q.server) || (identity && strlen(identity) >= sizeof q.identity)) return 0;
    snprintf(q.server, sizeof q.server, "%s", server ? server : "");
    snprintf(q.identity, sizeof q.identity, "%s", identity ? identity : "");
    return begin(&q, 0);
}

int account_set_consent(int accepted, const char *version) {
    Request q = {.op = ACCOUNT_OP_CONSENT, .accepted = accepted != 0};
    if (version && strlen(version) >= sizeof q.version) return 0;
    snprintf(q.version, sizeof q.version, "%s", version ? version : "");
    return begin(&q, 1);
}

// ---- the PIN on screen
static void pin_flags(OnlineSnapshot *s, void *arg) {
    int on = *(const int *)arg;
    s->acct.pin_shown = on && s->has_pin;
    if (!on) s->acct.pin_new = 0;
}

static void run_show_pin(void *arg) {
    (void)arg;
    char pin[SEATAPI_SECRET_MAX + 1];
    get("pin", pin, sizeof pin);
    int on = seatapi_pin_ok(pin) && !seatapi_is_device_key(pin);   // a device key is no PIN to show
    shown_set(on ? pin : NULL);
    memset(pin, 0, sizeof pin);
    online_core_edit(pin_flags, &on);
}

int account_show_pin(int on) {
    if (on) return online_core_post(run_show_pin, NULL);
    account_pin_seen();
    return 1;
}

void account_pin_seen(void) {
    int off = 0;
    shown_set(NULL);
    online_core_edit(pin_flags, &off);
}

int account_pin(char out[SEATAPI_PIN_LEN + 1]) {
    OnlineSnapshot s;
    online_core_snapshot(&s);
    out[0] = 0;
    if (!s.running || !s.acct.pin_shown) return 0;
    plat_lock_shared(&g_alock);
    snprintf(out, SEATAPI_PIN_LEN + 1, "%s", g_shown);
    plat_unlock_shared(&g_alock);
    return out[0] != 0;
}
