// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 33f39f3 (native/probe/src/online/account.h).
// The player's account on a server of the product: a name (3-16 of [A-Za-z0-9_-]) and the 6-digit PIN the server gave
// for it, on one seat server; the profile kept for each server the player signed in on; and the consent to a server's
// privacy policy.
//
// Where it is kept: the mod's settings of the player playing (through the core's host), plain text:
//   <server>, identity, pin_name, pin, consent18
//                                        the account in use: the keys the game's own sign-in reads. <server> is
//                                        online_core_server_key(): `server` unless the mod names another; `identity`
//                                        (ONLINE_IDENTITY_KEY) the Identity Provider the server names, if any
//   acct.<key>.server/name/pin/consent/privacy
//                                        the profile kept for each identity origin the player signed in at (<key>:
//                                        account_server_key of the origin; `server` holds its accounts address): the
//                                        server itself when it keeps its own accounts, else its Identity Provider. A
//                                        PIN belongs to one name at one origin and comes back when the player returns
//                                        there, or picks another server of the same Identity Provider; `privacy` is
//                                        the policy version accepted
//   infinity.store=1                     the profiles went to the shared account store once (below)
//
// The shared account store (store.h): one file of the user's that every game built on this core shares, one account per
// origin. The settings above are this game's copy of it. A profile written here goes there at once; what another game
// wrote there comes here at the start and while the game runs (the core's tick: the file's time, every 5 s when idle),
// not after the game went online with the account. Signing out or deleting signs out in every game. The first start
// with the store moves the profiles of the settings into it: an origin it has no account for gets this one; the same
// gamertag with another PIN keeps the PIN the server takes; another gamertag there wins (that game came first).
//
// The account's calls (register, sign in, delete, consent) go to the accounts address (seatapi_accounts_base): the
// Identity Provider of the chosen server, or the server. The player never picks an Identity Provider: it comes from
// the server.
//
// Every action below only queues: the request runs on the core's worker (online_core_post), one action at a time, and
// ends with one change of the core's snapshot (OnlineSnapshot.acct, and its server / name / has_pin / consent), which
// tells the host to build the page again. Any thread; none waits. Once the game went online with the account
// (online_core_setup_locked) it cannot be changed in that run: those actions end with ACCOUNT_E_IN_GAME at once.
//
// The PIN is never logged and never part of the snapshot: a page reads it with account_pin, and only while it is shown.
#ifndef NPLN_ONLINE_ACCOUNT_H
#define NPLN_ONLINE_ACCOUNT_H

#include "../seatapi.h"

#include <stddef.h>

typedef enum AccountOp {
    ACCOUNT_OP_NONE,
    ACCOUNT_OP_REGISTER,
    ACCOUNT_OP_USE_PIN,
    ACCOUNT_OP_CHECK,
    ACCOUNT_OP_DELETE,
    ACCOUNT_OP_SIGN_OUT,
    ACCOUNT_OP_SERVER,
    ACCOUNT_OP_CONSENT,
    ACCOUNT_OP_DISCORD,
} AccountOp;

// How an action ended (OnlineSnapshot.acct.result). Below ACCOUNT_E_FIRST it worked.
typedef enum AccountResult {
    ACCOUNT_NONE,
    ACCOUNT_REGISTERED,         // the name is the player's now; its PIN is shown (acct.pin_new)
    ACCOUNT_SIGNED_IN,          // the server took the name and its PIN
    ACCOUNT_RESTORED,           // the server had purged the profile (30 days unused): registered again with the PIN
    ACCOUNT_PIN_KEPT,           // the server could not be asked now: the PIN is kept and tried at the next sign-in
    ACCOUNT_DELETED,            // gone from the server (or it had none), and forgotten here
    ACCOUNT_SIGNED_OUT,         // forgotten here; the profile stays on the server
    ACCOUNT_SERVER_SET,         // another server (or none) is in use, with the profile kept for it
    ACCOUNT_CONSENT_STORED,     // the consent is on the server and here
    ACCOUNT_CONSENT_HERE,       // kept here only: no profile yet, a server that keeps none, or one that only records it
                                // and could not be reached
    ACCOUNT_CONSENT_WITHDRAWN,

    ACCOUNT_E_FIRST = 32,
    ACCOUNT_E_NAME_INVALID = ACCOUNT_E_FIRST,   // not 3-16 of [A-Za-z0-9_-] (also the server's NAME_INVALID)
    ACCOUNT_E_PIN_INVALID,      // not six digits
    ACCOUNT_E_NO_SERVER,        // no server chosen yet
    ACCOUNT_E_NO_ACCOUNT,       // no name and PIN saved: nothing to check, delete or accept for
    ACCOUNT_E_IN_GAME,          // not while the game runs
    ACCOUNT_E_BUSY,             // another action runs (never an action's result: account_* returned 0)
    ACCOUNT_E_NAME_TAKEN,       // NAME_REGISTERED at a registration: someone's, perhaps the player's: ask for its PIN
    ACCOUNT_E_NAME_RESERVED,    // NAME_RESERVED: kept by the server for someone: ask for its PIN the same way
    ACCOUNT_E_EXPIRED_TAKEN,    // NAME_REGISTERED at a restore: the profile lapsed and someone else has the name
    ACCOUNT_E_PIN_WRONG,        // PIN_WRONG
    ACCOUNT_E_NOT_REGISTERED,   // PROFILE_NOT_FOUND
    ACCOUNT_E_BANNED,           // BANNED
    ACCOUNT_E_RATE_LIMITED,     // RATE_LIMITED / 429: acct.retry_after seconds
    ACCOUNT_E_NAME_IN_USE,      // NAME_TAKEN: the name is online from somewhere else
    ACCOUNT_E_PRIVACY_REQUIRED, // PRIVACY_REQUIRED: the server wants the consent to its policy first
    ACCOUNT_E_PRIVACY_VERSION,  // PRIVACY_VERSION: the policy changed since it was shown
    ACCOUNT_E_DISCORD_REQUIRED, // DISCORD_REQUIRED: the Identity Provider wants the gamertag tied to a Discord account
                                // first (done in its Discord server); online_core_on_discord_required is told
    ACCOUNT_E_SIGNED_OUT,       // PRESENCE_NOT_FOUND: the sign-in lapsed
    ACCOUNT_E_UNREACHABLE,      // no answer (offline, DNS, TLS, timeout)
    ACCOUNT_E_BAD_ANSWER,       // an answer that is not a seat server's
    ACCOUNT_E_SERVER,           // the server is in trouble (5xx, REGISTRY_ERROR, QUEUE_FULL)
    ACCOUNT_E_REFUSED,          // another 4xx: acct.detail has the server's own words
    ACCOUNT_E_NOT_SAVED,        // the settings could not be written
    ACCOUNT_E_CONSENT_NOT_STORED,   // the server that enforces the consent could not store it
} AccountResult;
static inline int account_failed(int result) { return result >= ACCOUNT_E_FIRST; }

// The result a server's answer means for an action (r->status outside 200-299). Pure: every error code of the
// seat server has its line here, and tests/test_account.c has each.
AccountResult account_result_of(AccountOp op, const SeatApiResult *r);

// The key a server's profile is kept under: 16 hex digits of the address as seatapi_base reads it, letter case
// ignored ("play.example", "https://PLAY.example/" and "https://play.example" are one server). 0 when server is no
// address (also ""). Pure.
int account_server_key(const char *server, char out[17]);
// The address without its scheme and trailing '/', for a line of text ("play.example:8905"). Pure.
void account_server_host(const char *server, char *out, size_t cap);

// ---- actions. 1: queued (acct.busy says which until it ends); 0: the core does not run or another action runs.
// Asks the server for name. ACCOUNT_REGISTERED saves name and PIN (and shows the PIN); anything else leaves the saved
// account as it was (ACCOUNT_E_NAME_TAKEN: the page asks for the name's PIN).
int account_register(const char *name);
// The name is on the server already and the player has its PIN: checked by a sign-in. Saved when the server takes it
// (ACCOUNT_SIGNED_IN, or ACCOUNT_RESTORED after a purge) and when the server cannot be asked now (ACCOUNT_PIN_KEPT);
// a wrong PIN saves nothing.
int account_use_pin(const char *name, const char *pin);
// A Discord sign-in ended (online/signin.h): name, and what signs it in (secret: this device's key, or the PIN of a
// gamertag made now), are the account from now on, kept like a PIN the player typed and never shown. A sign-in with
// them then tells what the server holds of the consent. ACCOUNT_SIGNED_IN; ACCOUNT_E_NO_SERVER without a server.
int account_take_signin(const char *name, const char *secret);
// Signs in with the saved name and PIN, to know they still hold and what the server has of the consent; restores a
// purged profile. The sign-in is ended again: holding a presence is the friends service's.
int account_check(void);
// Deletes the profile from the server (its PIN, friends, reports) and forgets it here. A
// server that has no such profile is as good. A wrong PIN or server trouble keeps everything.
int account_delete(void);
// Forgets name, PIN and consent in this player's settings, and what is kept for this server. Nothing is asked of the
// server: the profile stays there, and its PIN is the only way back to it.
int account_sign_out(void);
// Another server from now on ("" or NULL: none), and the Identity Provider it names (its listing's or its status's
// `identity`; "" or NULL: its own accounts). The name stays; the PIN and the consent become the ones kept for that
// name at the server's identity origin, or none: a PIN never goes to an origin it was not given by, and a server
// naming the same Identity Provider as the last asks for nothing. A server that kept its own accounts and names an
// Identity Provider now brings the profile kept for it along. A servers page calls this instead of writing the
// settings alone.
int account_set_server(const char *server, const char *identity);
// The same change done at once, for online/servers.c's seam (servers_on_selected, which the mod sets to this):
// the worker's thread only, from the job that then writes `server`. It is no action: acct.busy, result
// and seq stay as they are; the snapshot's account does change.
void account_server_selected(const char *base, const char *identity);

// The identity origins the player has a profile kept at, as accounts addresses (seatapi.h: a server's base, or an
// Identity Provider's, tagged). The servers among them go to the server list (which measures them wherever they are
// in it: servers_set_used, told after every action and by account_sync). The worker's thread: it reads the settings.
enum { ACCOUNT_SERVERS_MAX = 16 };
int account_servers(char (*out)[256], int max);
// Queues the one-time rewrite of the settings that name one of the official server's retired addresses (seatapi.h
// SEATAPI_RETIRED_SERVER) to its address now. 1 queued. Nothing is rewritten when no setting names it.
int account_migrate_retired(void);
int account_sync(void);   // queues the telling; 1 queued
// Gives (accepted, with the policy version that was shown; NULL: the server's current one is asked for) or withdraws
// the consent to the server's privacy policy: stored on the server first when there is a profile and the server keeps
// consent, then here (consent18).
int account_set_consent(int accepted, const char *version);
// Asks whether the consent given here still holds: a new privacy policy has to be accepted again. Called at each start
// (refused 0: no sign-in while the policy is the one accepted on this device) and when a server refused a seat for it
// (refused 1: what the server holds is asked for whatever is kept here). When the server has no consent to its policy
// of today, consent18 goes to 0, as after account_check, and the pages ask again. It is no action of the player's:
// acct.busy, result and seq stay. A server that cannot be asked changes nothing. 1 queued. Any thread.
int account_consent_sync(int refused);

// ---- the PIN on screen. It is never part of the snapshot: the page reads it here, and only while it is shown.
// on: reads the saved PIN on the worker and sets acct.pin_shown; off: forgets it at once. 1 done or queued.
int account_show_pin(int on);
// The PIN while acct.pin_shown (else "" and 0). Any thread; no I/O.
int account_pin(char out[SEATAPI_PIN_LEN + 1]);
// "I wrote it down": acct.pin_new and acct.pin_shown off.
void account_pin_seen(void);

#endif
