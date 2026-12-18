// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/servers.h).
// The server list in the mod: a port of the launcher's
// Beholder.cs, Launcher.Servers.cs and ServerRanking. The beholder's list (the small public directory the product's servers
// announce themselves to: GET /v2/<id>/listings of a directory, else
// /beholder/v1/servers), the last good list kept in a file, each server's latency
// measured to the server itself (median of 3 timed GET /ping after one status request), the ranking (nearest first,
// the first 5 shown, more on request), the servers the player hid, and an address the player typed.
//
// The pure part (parsing, address rules, ranking, the median) has no state and needs no network: tests/test_servers.c
// checks it as the launcher's ServerListTests do. The rest is one module state behind a lock; the network work runs as
// jobs on the online core's worker (core.h), six pings at once on short-lived threads that the job waits for, so a
// stop of the core ends them. A page reads servers_view (a copy, never a wait on the network) and starts work with the
// functions below; every change tells the host to build again.
//
// Stored: the selected server in the mod's settings as `server` (where the game's own sign-in reads it), the announcer's
// address as `beholder` (empty: the release's), "Show closest to me" as `closest_servers` (0 off; on by default).
// Files, in the folder servers_set_dir names: beholder-cache.json (the launcher's format) and hidden-servers.json.
#ifndef NPLN_ONLINE_SERVERS_H
#define NPLN_ONLINE_SERVERS_H

#include <stddef.h>
#include <stdint.h>

#define SERVERS_DEFAULT_BEHOLDER ""   // none: the player (or the release) sets `beholder`

enum {
    SERVERS_MAX_LIST = 500,       // the beholder's bound
    SERVERS_MAX_HIDDEN = 500,
    SERVERS_MAX_BYTES = 64 * 1024,
    SERVERS_SAMPLES = 3,
    SERVERS_PARALLEL = 6,
    SERVERS_PING_TIMEOUT_MS = 3000,
    SERVERS_LIST_TIMEOUT_MS = 5000,
    SERVERS_PAGE_SIZE = 5,        // how many the page shows first, and more with each "Show more"
    SERVERS_MEASURED_AT_MOST = 50,
    SERVERS_REMEASURE_MS = 15000, // while a page that shows the list is built
    SERVERS_MAX_VIEW = 100,       // rows a view holds
};

// One announced server: every field is the server's own words until it answered itself.
typedef struct ServerEntry {
    char key[129];        // publicKey; "" when none
    char name[97];
    char address[256];    // endpoint, as a base URL
    char region[49], version[49];   // "" when none
    int capacity, seated, queued;
    int latency_ms;       // -1 until measured, and when it did not answer
    int online;           // -1 not measured, 0 did not answer as a server of the product, 1 answered
    // The Identity Provider whose accounts its players use (`identity`), as a base URL; "" when the listing names
    // none: the server keeps its own (or a beholder that does not carry it).
    char identity[256];
    // An official server of the network: the Beholder's `official: true` (it decides by the key the server announces
    // with). The first a player is connected to without choosing (servers_auto). Kept in the cache file.
    int official;
} ServerEntry;

typedef struct HiddenEntry {
    char id[129];         // the public key, else the address
    char name[97];
    char address[256];
} HiddenEntry;

// ---- pure rules (no state, no network)
// The address as a base URL: trimmed, bare host:port means http, no trailing '/'. "" for an empty one. 0 when out is
// too small.
int servers_base(const char *address, char *out, size_t cap);
// The same server however it was typed (scheme, trailing slash, letter case).
int servers_same(const char *a, const char *b);
// The beholder's URL when it may be asked (https, or http on this PC or a private network): its base, 1; else 0.
int servers_beholder_base(const char *url, char *out, size_t cap);
// This PC or a private network: loopback, 10/8, 172.16/12, 192.168/16, 169.254/16, ::1, localhost or a .local/.lan/
// .test name.
int servers_is_local(const char *host);
// A listed endpoint the mod would contact: http(s)://host[:port], nothing after it. Writes its base URL; 1 usable.
int servers_endpoint(const char *endpoint, char *out, size_t cap);
// {"items":[...]}: malformed rows dropped, texts made printable and short, one row per endpoint, at most max. Fills
// out with latency -1 and online -1; returns how many, or -1 when it is not that shape.
int servers_parse(const char *json, size_t len, ServerEntry *out, int max);
// The same list as servers_parse reads it (the cache file). Returns the bytes written, 0 when it does not fit.
size_t servers_serialize(const ServerEntry *list, int n, char *out, size_t cap);
// The hidden list's file: {"hidden":[{"id","name","address"}]}. Parse drops rows without an id and repeated ids.
size_t servers_hidden_serialize(const HiddenEntry *h, int n, char *out, size_t cap);
int servers_hidden_parse(const char *json, size_t len, HiddenEntry *out, int max);
// What a hidden server is remembered by.
const char *servers_entry_id(const ServerEntry *e);
// Whether a listed server is this hidden one: the same key, or (hidden by address) the same address.
int servers_hidden_is(const HiddenEntry *h, const ServerEntry *e);
// The servers not hidden, nearest first: the ones that answered by latency, then the ones not measured, then the ones
// that did not answer; ties by name. closest 0: the beholder's order. Fills idx (room for n) with indices into list;
// returns how many.
int servers_rank(const ServerEntry *list, int n, const HiddenEntry *hidden, int nhidden, int closest, int *idx);
// The servers to contact: the first at_most of the list that are not hidden, and every listed one among used (the
// addresses the player has a profile on, and the one in use), wherever it is. Never a hidden one. Fills idx; returns
// how many.
int servers_to_measure(const ServerEntry *list, int n, const HiddenEntry *hidden, int nhidden, const char *const *used,
                       int nused, int at_most, int *idx);
// The median of v (sorted in place); the middle one of an odd count, else the upper middle.
double servers_median(double *v, int n);

// ---- state and work. Any thread unless said otherwise.
// The folder of the two files ("" or NULL: none are read or written). No I/O here.
void servers_set_dir(const char *dir);
// Forgets what is held in memory (the list, the hidden list, what was read from the files, a typed address, what is
// asked); the files stay, and so does the folder. For a core that starts again for another player, and the tests. Not
// while the core's worker may be running the module's job.
void servers_reset(void);
// What the page shows. state: SERVERS_OFF no announcer reachable by the rules (a typed address only), LOADING,
// READY, CACHED (the beholder did not answer: the last good list), FAILED (and no earlier list).
enum { SERVERS_OFF, SERVERS_LOADING, SERVERS_READY, SERVERS_CACHED, SERVERS_FAILED };
enum { SERVERS_NOTE_NONE, SERVERS_NOTE_UNREACHABLE, SERVERS_NOTE_BAD_ANSWER, SERVERS_NOTE_TOO_LARGE, SERVERS_NOTE_SAVE };
enum { SERVERS_TYPED_NONE, SERVERS_TYPED_CHECKING, SERVERS_TYPED_OK, SERVERS_TYPED_INVALID, SERVERS_TYPED_UNREACHABLE,
       SERVERS_TYPED_NOT_OURS, SERVERS_TYPED_TOO_OLD };

typedef struct ServerRow {
    char id[16];          // stable between builds ("s." and eight hex digits of the key or address)
    char name[97], region[49], version[49], host[96];
    int capacity, seated, queued, latency_ms, online;   // as ServerEntry; latency and online -1 when closest is off
    int in_use;           // the server in the mod's settings
    int official;         // ServerEntry.official
    // host[:port] of the Identity Provider it names ("" when its own accounts), and whether the account in use is
    // kept there already: choosing it asks the player for nothing
    char identity_host[96];
    int same_accounts;
} ServerRow;

typedef struct ServersView {
    int state, busy, closest, loaded;
    int total;            // listed and not hidden
    int nhidden;
    int nrows;            // rows copied (at most the limit asked)
    int note;             // SERVERS_NOTE_*: why the list is cached or missing
    char note_detail[120];   // what the transport said ("HTTP 503", "timed out"); "" when nothing
    char beholder[256];   // the setting as typed ("" for the default)
    char default_beholder[256];   // what "" means: the provider's (servers_set_default_beholder), else the release's
    int beholder_ok;      // the address in use may be asked
    char selected[256];   // the server in the mod's settings ("" when none)
    int typed_state;      // SERVERS_TYPED_*
    char typed[256];      // the address checked, as a base URL
    char typed_name[97];  // what the server called itself
    int typed_seats, typed_seated, typed_queued;
    int typed_latency_ms; // the round trip to it (as a row's); -1 when it was not measured
    char typed_version[49];   // the server's version, when its status says one; "" else
    char typed_identity[256]; // the Identity Provider its status names; "" when its own accounts
    // the server in use, as servers_probe last found it (current_state NONE: not asked since it was selected)
    int current_state;    // SERVERS_TYPED_*: NONE, CHECKING, OK, UNREACHABLE, NOT_OURS, TOO_OLD
    char current_name[97], current_version[49];   // the version: the status's, else the listing's; "" when neither
    char current_identity[256];   // the Identity Provider its status names ("" its own accounts), once OK
    int current_seats, current_seated, current_queued, current_latency_ms;   // latency -1: not measured
    uint32_t rev;         // changes whenever the list or the view's state does
    ServerRow rows[SERVERS_MAX_VIEW];
} ServersView;
// Copies the first `limit` rows (at most SERVERS_MAX_VIEW). The rows are nearest first (or the beholder's order).
void servers_view(ServersView *out, int limit);
// The hidden list, in the order it was hidden (newest last). Returns how many were copied.
int servers_hidden_list(HiddenEntry *out, int max);

// Queue work on the core's worker; 1 queued (or already queued), 0 when the core does not run.
int servers_load(void);      // the two files and the settings, once (no network)
int servers_refresh(void);   // load, then read the beholder and measure
int servers_measure(void);   // measure again (the numbers of the servers worth one)
// Called from a build while the list is on screen: queues a measure when SERVERS_REMEASURE_MS have passed since the
// last one. Never waits.
void servers_poll(void);

// ---- what the player does. Each answers at once and does the saving and the network on the worker.
enum { SERVERS_OK, SERVERS_NO_SUCH, SERVERS_IN_USE, SERVERS_LOCKED, SERVERS_BAD_ADDRESS };
// Takes the server of a row into the settings (`server`, and its Identity Provider as ONLINE_IDENTITY_KEY), then asks
// the core to read the account again. A row with id "" is not a row: use servers_use_address.
int servers_use(const char *row_id);
// The server a player is connected to without choosing: the best official one, else the best community one - the
// first as the list shows them (nearest first when closest is on; the directory's order else), never a hidden one nor
// one that did not answer as a server of the product. Its row id, 1; 0 an empty list.
int servers_auto(char out[16]);
// A typed address that servers_check found to be a server of the product.
int servers_use_address(const char *address);
// Clears `server` (offline again); name and PINs stay.
int servers_disconnect(void);
int servers_hide(const char *row_id);        // not the one in use
int servers_show(const char *hidden_id);     // "Show again" by HiddenEntry.id
int servers_set_closest(int on);
// The announcer's address: "" restores the release's. SERVERS_BAD_ADDRESS when it may not be asked.
int servers_set_beholder(const char *address);
// The announcer asked while the setting `beholder` is empty: the one of the provider the player chose
// (online/providers.h). "" or NULL: SERVERS_DEFAULT_BEHOLDER again. The same rules as a typed one (it is not asked
// when servers_beholder_base refuses it). No I/O: the next servers_refresh reads it.
void servers_set_default_beholder(const char *address);
// Asks the server at address who it is: GET /seat/v1/status. The answer is servers_view's typed_*.
int servers_check(const char *address);
// Asks the server in use who it is and how far (its status, then the timed pings): servers_view's current_*. For a
// page about the connection; 1 queued, 0 without a server in use or a running core.
int servers_probe(void);
// Asks the server in use whose accounts it takes, and follows it: a server that names an Identity Provider the settings
// do not have (it adopted one since, or the mod was updated from a version that knew none) gets it, and the account
// kept for the server goes along; one that keeps its own accounts again, the same. Call it once after
// online_core_start (right after is fine), in the start screen and in the game, when the player plays on this network:
// the mod's own choice, nothing calls it here. One request on the worker, at most SERVERS_PING_TIMEOUT_MS; no answer,
// or not a server of the product's: the settings stay. Nothing once the game went online. 1 queued.
int servers_follow(void);
// The addresses of the servers the player has a profile on: they are measured wherever they are in a long list (the
// one in use always is). Copied; at most 16.
void servers_set_used(const char *const *addresses, int n);
// The id of a row for an entry id (a ServerEntry's or a HiddenEntry's): "s." and eight hex digits.
void servers_row_id(const char *entry_id, char out[16]);
// Set by whoever keeps the account per identity origin (online/account.c account_server_selected): called on the
// worker with the server's base URL (or "" for disconnect) and the Identity Provider it names ("" for its own
// accounts) right before `server` and ONLINE_IDENTITY_KEY are written, so the name and PIN follow. Also when the server
// in use is found to name another Identity Provider than the settings have (its status says so; a listing that names
// one). May be NULL.
extern void (*servers_on_selected)(const char *base, const char *identity);

#endif
