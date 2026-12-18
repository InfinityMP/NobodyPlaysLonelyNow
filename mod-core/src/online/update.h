// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/update.h).
// Updates of the mod.
//
// Detection: the project's release list, read as GitHub serves it:
// GET {api}/repos/<repo>/releases?per_page=50, api https://api.github.com unless <ENV>_UPDATE_API
// names a test server; the tags "v<version>" and "alpha-v<version>-rc.N"; never a draft; on the stable channel never
// a pre-release, on the alpha channel (setting update_channel = alpha) release candidates too; the highest version
// above the running one by the semver order. The answer is kept for six hours in the mod's data folder
// (update-check.txt): the start screen asks on its own at most that often, the game once per run when the player opens
// Online Play (update_check_once: a toast when a newer version is out), "Check now" always asks. Nothing in the list is
// trusted: it only says a version exists.
//
// Installing: the mod does not touch its own files. update_install starts the updater that ships in the mod's folder
// (<id>-updater.exe, <id>-updater.sh: src/updater/) with the version and the tag. In the game it asks the host to
// quit; the updater downloads, VERIFIES the release (its hashes, and its signature when the product has a key), waits until the game is gone, swaps and
// starts the game again. In the runtime's start screen nothing can end the process (the "ui" extension has no quit, and
// on Windows that process waits for every game it starts), so on Windows the updater runs there with --live --quiet:
// it verifies and swaps the mod's files at once, the next Play (a new process) loads them, and the mod watches its
// .<id>-update/result.txt (or updater-result.txt in the mod's folder, when the updater cannot use the game's) and the
// updater's own end to say how it went (UPDATE_INSTALLED, or the problem). What would stop the updater before it could
// say anything (no game two folders above the mod, a folder that cannot be written) is asked first, and it is not
// started then. Every such problem ends with the way to install by hand. The player does nothing but press Update. A release is offered for that only when it carries <id>-mod-<version>.zip with SHA256SUMS and, for a
// product whose releases are signed (NPLN_RELEASE_KEY, product.h), SHA256SUMS.sig.
//
// Required for online play (D6): a seat server may say the oldest mod it lets online, "minModVersion" in
// GET /seat/v1/status. A mod older than that refuses Online Play on that server and says why; offline play is never
// affected, and a server without the field asks for nothing.
//
// No runtime header here (the online core's rule): the host is reached through online/core.h and the hooks below.
// The file the check keeps is per install, not per player: it is in <ENV>_DATA_DIR or the user's data folder
// ("<id>"), not in the "ui" extension's data_dir, which is one player profile's.
#ifndef NPLN_ONLINE_UPDATE_H
#define NPLN_ONLINE_UPDATE_H

#include <stddef.h>
#include <stdint.h>

typedef enum {
    UPDATE_NONE,        // not asked yet
    UPDATE_DEV,         // the running version is no release's ("dev"): nothing to compare
    UPDATE_CURRENT,     // no release is newer
    UPDATE_AVAILABLE,   // `latest` is newer
    UPDATE_FAILED,      // the list could not be read (`error`)
    UPDATE_STARTED,     // the updater runs (in the game: and waits for the game to close)
    UPDATE_INSTALLED,   // --live: `latest` is installed; the next Play runs it
} UpdateState;

enum { UPDATE_NOTES = 1500, UPDATE_ERROR = 1000, UPDATE_CACHE_SECONDS = 6 * 3600 };

typedef struct UpdateView {
    int state;                  // UPDATE_*
    int checking;               // a check is queued or runs
    int alpha;                  // the channel takes release candidates
    char current[48];           // the running version
    char latest[48], tag[64];   // AVAILABLE, STARTED
    char notes[UPDATE_NOTES];   // the release's own notes (its first section), cut
    int has_package;            // the release carries the mod's package and its list (signed, for a product with a release key)
    int can_install;            // ... and the updater is in the mod's folder
    int live;                   // STARTED, INSTALLED: installed while the start screen runs (no restart)
    char error[UPDATE_ERROR];   // FAILED, or why the updater did not start or ended without installing, and the way by hand
    int64_t checked_at;         // seconds since 1970 of the last answer; 0: never
    // D6
    char min_version[48];       // the oldest mod the server lets online; "" when it asks for none
    char min_server[160];       // the server that said so
    int online_blocked;         // the running version is older than min_version
} UpdateView;

// Called when the mod's UI starts in a host (ui/page_about.c): version the mod's, mod_dir its folder, where
// ONLINE_HOST_*. Reads the kept answer. In the start screen, for a release's version in an installed mod (mod.json
// in mod_dir) whose kept answer is older than six hours, it also queues a check.
void update_start(const char *version, const char *mod_dir, int where);
void update_view(UpdateView *out);
// Queues a check on the core's worker; 1 queued. Nothing for a development build.
int update_check(void);
// 1: release candidates too. Stored in the setting update_channel; the kept answer is dropped and a check queued.
void update_set_alpha(int alpha);
// Starts the updater for `latest` and asks the host to quit. 1 when the updater started; 0 with `error` otherwise.
int update_install(void);
// Called (any thread) after the state changed: the page builds again, the home card comes or goes.
void update_on_change(void (*fn)(void));
// The game's one check: the player opened Online Play (npln.c's "online requested"; backend_plugin.c wires it in native
// mode). The first call of the process queues a check on the core's worker (never waits; the kept answer's age does not
// matter), every later one does nothing. When that check ends with a newer version (or a failed check leaves the one
// the kept answer named), found(latest) is called once, on the worker: the page's toast. 1 when this call queued it.
int update_check_once(void);
void update_on_found(void (*found)(const char *latest));

// ---- D6
// What a server's status body says: remembers its minModVersion (none: forgets the one of that server).
void update_seat_status(const char *server, const char *status_body);
// 1 when the running mod is too old for the server last told, with the words for the player in why.
int update_online_refusal(char *why, size_t cap);
// The one call for the game's sign-in, before it takes a seat: asks base (the seat server's address) for its status,
// then answers as update_online_refusal. Blocks for the request (at most 10 s); a server that does not answer
// refuses nothing here.
int update_online_gate(const char *base, char *why, size_t cap);

// ---- the host and the tests
void update_set_quit(void (*fn)(void));   // how the host is asked to quit (the game: its plugin API's quit); NULL: it is not
// 1: an update installed in the runtime's start screen (Windows, --live) ends with that start screen started again, so
// that it shows and runs the new version: its window is closed as its X does, and the updater (--relaunch) waits for
// the process and starts it. No window any more (Play, or the player closed it): nothing is started. 0 (as it begins):
// the start screen stays, with the old version loaded until it is closed. Only for a host that is the start screen.
void update_set_restart(int on);
void update_set_spawn(int (*fn)(const char *exe, const char *args));   // NULL: a detached process
void update_set_api(const char *base);        // NULL: <ENV>_UPDATE_API, else https://api.github.com
void update_set_data_dir(const char *dir);    // NULL: <ENV>_DATA_DIR, else the user's data folder

#endif
