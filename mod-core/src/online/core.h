// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/core.h).
// The online core: the mod's online state without a launcher, in
// whichever process shows its pages. One state struct behind a lock, one worker thread that does what must not run
// on the UI thread (settings, later every request to a server), and a call to the host's invalidate whenever the
// state changed, so a page that shows it is built again.
//
// No runtime header here and nothing of the game: the start screen's process has no plugin API, so the
// core knows its host only through OnlineHost (the mod's UI fills it; the tests from fakes). A page's build
// callback reads the state with online_core_snapshot, which copies and never waits on the network.
//
// Life: online_core_start when the host opens the mod's UI, online_core_stop when it closes it (its on_close:
// the start screen ends or the player disabled the mod, the game ends) or the UI faulted. Stop returns with the
// worker gone, so nothing of the core runs afterwards; on Windows the start screen's process stays in memory, with
// this library loaded, for the whole game. It can be started again.
#ifndef NPLN_ONLINE_CORE_H
#define NPLN_ONLINE_CORE_H

#include <stddef.h>
#include <stdint.h>

enum { ONLINE_HOST_START_SCREEN = 1, ONLINE_HOST_GAME = 2 };

// What the core needs of its host. Every entry may be called from the worker thread; each gets ctx back.
typedef struct OnlineHost {
    void *ctx;
    int where;                                        // ONLINE_HOST_*
    void (*log)(void *ctx, const char *line);         // one line into the host's log; may be NULL
    // The mod's settings of the player playing (<id>.ini: the same file in both processes). May be NULL.
    int (*setting_get)(void *ctx, const char *key, char *out, size_t cap);
    int (*setting_set)(void *ctx, const char *key, const char *value);
    void (*invalidate)(void *ctx);                    // the state changed: build the shown page again; may be NULL
} OnlineHost;

// The account's own part of the state (online/account.h writes it: the action that runs, how the last one ended, what
// the server said of the consent). Zero at every start of the core.
typedef struct OnlineAccount {
    int busy;             // ACCOUNT_OP_* queued or running on the worker; 0: none
    int op, result;       // the last action that ended: its ACCOUNT_OP_* and its AccountResult (0 before any)
    int retry_after;      // seconds the server asked to wait (429), else 0
    uint32_t seq;         // counts the actions that ended
    char about[20];       // the name that action was about
    char detail[200];     // the server's own message, for a result the mod has no text of its own for
    int pin_shown;        // the PIN can be read with account_pin (the player asked for it, or it is new)
    int pin_new;          // registered in this run: the PIN is shown until the player says they wrote it down
    int checked;          // the server took the name and its PIN since the start
    // what the last sign-in said of the consent (privacy_known 0: not asked yet, or a server that keeps none)
    int privacy_known, privacy_accepted, privacy_enforced;
    char privacy_version[72];
} OnlineAccount;

// The state a page shows, copied whole. Never a secret: the PIN stays in the settings.
typedef struct OnlineSnapshot {
    uint32_t rev;         // counts the changes since the process started (kept over a stop and a start)
    int running;          // the core is started
    int where;            // ONLINE_HOST_* of the running core, else 0
    // the account in the mod's settings, as the game's own sign-in reads it (backend_plugin.c use_settings)
    int account_read;     // the settings were read at least once since the start
    int consent;          // consent18 = 1
    int has_pin;          // a PIN is stored (or a device key)
    int pin_is_key;       // what is stored is a device key a Discord sign-in gave (seatapi_is_device_key): no PIN to show
    int discord_made;     // the account was made or signed in with Discord (DISCORD_KEY): its PIN, if any, is not shown
    char server[256];     // "" when none
    // The Identity Provider the server names (ONLINE_IDENTITY_KEY), "" when it keeps its own accounts; and the
    // accounts address both make (seatapi_accounts_base): where the account, friends and consent are. "" without a
    // server.
    char identity[256];
    char accounts[300];
    // The Identity Provider's own name (its status's `name`, e.g. "Infinity"), for texts that say where the account
    // lives. "" when the accounts are the server's own, or the name was never read: show the host then. Kept in the
    // settings (ONLINE_IDENTITY_NAME_KEY) with the provider it belongs to, so it shows offline too.
    char identity_name[64];
    // That Identity Provider lets players sign in with Discord (its status's `discordSignIn`, read with its name this
    // run; online/signin.h). 0 until read, and for a server's own accounts.
    int discord_sign_in;
    int identity_read;    // that status was read this run for the Identity Provider in accounts (discord_sign_in holds)
    char name[64];        // pin_name; "" when none
    uint32_t reloads;     // how often the settings were read since the start
    OnlineAccount acct;   // online/account.c
} OnlineSnapshot;

// 1 when the core runs after the call (also when it ran already: host is then ignored), 0 without a worker thread.
// The account is read from the settings on the worker right away.
int online_core_start(const OnlineHost *host);
// Stops the worker and waits for it; what was queued and has not started is dropped. Nothing when it is not running.
void online_core_stop(void);
int online_core_running(void);
// A service with a thread of its own beside the worker (one that waits on a server for long: a sign-in in the
// browser, a poll): fn() is called by every online_core_stop of a running core, before the worker is stopped, on the
// stopping thread; it must return with the service's threads gone (they may still use the core until then). Kept for
// the process's life (a core started again calls it again at its next stop); the same fn twice is one. 1 kept, 0
// when 8 are there already.
int online_core_on_stop(void (*fn)(void));
// An Identity Provider with [discord] required answered DISCORD_REQUIRED: the gamertag must be tied to a Discord
// account first, which the player does in the network's Discord server. fn is called on the thread that got the answer
// (the account's worker, the friends service's, the product's own seat code through online_core_discord_required),
// with no lock of the core held, each time it comes (a refused sign-in is tried again every minute): it must return at
// once, and show its message no more often than it wants. One fn; NULL: nobody is told.
void online_core_on_discord_required(void (*fn)(void));
void online_core_discord_required(void);
// The worker threads alive now: 0 after online_core_stop returned.
int online_core_threads(void);

// The state now. Any thread; waits for nothing but the state's lock (held for a copy).
void online_core_snapshot(OnlineSnapshot *out);
// Changes the state: edit runs under the lock (it must only write *s), rev counts on, and the host is told to build
// again. Any thread.
typedef void (*OnlineEdit)(OnlineSnapshot *s, void *arg);
void online_core_edit(OnlineEdit edit, void *arg);

// Something that follows the state (a mod's home card, say): fn() runs after every
// online_core_edit, on the thread that edited (the worker, a service's thread), with no lock of the core held. It must
// be cheap and must not call online_core_edit. Kept for the process's life; the same fn twice is one. 1 kept, 0 when 4
// are there already.
int online_core_on_change(void (*fn)(void));

// Something the worker does by itself: fn() runs on the worker right after the start's first read of the settings, and
// then whenever the worker had nothing to do for ONLINE_CORE_TICK_MS (the shared account store looks whether another
// game changed it). It must be cheap when there is nothing new. Kept for the process's life; the same fn twice is one.
// 1 kept, 0 when 4 are there already.
enum { ONLINE_CORE_TICK_MS = 5000 };
int online_core_on_tick(void (*fn)(void));

// Runs job(arg) on the worker, after the jobs queued before it. 1 queued; 0 when the core is not running or 32 wait.
// A job dropped by a stop is never called: arg must not be something only the job frees.
typedef void (*OnlineJob)(void *arg);
int online_core_post(OnlineJob job, void *arg);
// Queues a fresh read of the account from the settings (a page changed them, or the player asked). 1 queued.
int online_core_reload(void);
// The Identity Provider in OnlineSnapshot.accounts is asked for its status again (its name, whether it has Discord
// sign-in) while identity_read is 0: for a page that waits for that answer. At most every 5 s; any thread, no I/O. 1 queued.
int online_core_ask_identity(void);

// Online play's setup (the network, the server, the account, the consent) is fixed once the game went online in this
// run: the game signed in with it. Before that it may change in the game too (a console has no start screen: the
// mod's pages in the runtime's overlay set it up, and the player's Online Play takes it; npln_engage_unconfigured).
// online_core_mark_online: the game went online (backend_plugin.c, at the Online Play that took it). Any thread.
void online_core_mark_online(void);
// 1 while the setup cannot change here: in the game's process once it went online. The start screen: never.
int online_core_setup_locked(void);

// The setting that holds the address of the account's server: `server`, unless the mod keeps something else under
// that key (a game whose `server` names its lobby). The core's reload and online/account.c read and write it. key is
// kept, not copied (a string literal); NULL or "": `server` again. Before online_core_start.
void online_core_set_server_key(const char *key);
const char *online_core_server_key(void);
// The setting that holds the chosen server's Identity Provider (its listing's and its status's `identity`), written
// with the server's by online/servers.c; empty or absent: the server keeps its own accounts.
#define ONLINE_IDENTITY_KEY "identity"
// The last Identity Provider name read (OnlineSnapshot.identity_name), as "<provider's base URL> <name>". The core's.
#define ONLINE_IDENTITY_NAME_KEY "identity_name"
// "1": the account in use was made or signed in with Discord (its PIN, a fallback, is not shown). The store keeps it too.
#define DISCORD_KEY "pin_discord"
// The accounts address of the settings now (the server's key and ONLINE_IDENTITY_KEY; seatapi_accounts_base): 1 and
// out, else 0 (no server). The worker's thread, or any thread while the core runs.
int online_core_accounts(char *out, size_t cap);

// The host's settings and log, for the core's jobs and the pages. 0 / nothing when the core is not running.
int online_core_setting_get(const char *key, char *out, size_t cap);
int online_core_setting_set(const char *key, const char *value);
void online_core_log(const char *fmt, ...) __attribute__((format(printf, 1, 2)));

#endif
