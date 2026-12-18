// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Sign in with Discord (docs/identity-provider.md, "Sign in with Discord"): the player makes or recovers their gamertag
// with a Discord login in the browser, and types no PIN.
//
//   signin_start      the Identity Provider gives a code and a page; the page opens in the browser (signin_set_opener),
//                     and the Account page shows the code and a QR code of the page, for a phone
//   ...               the player logs in at Discord and confirms; the service asks every 2 s how far they are
//   CHOOSE            a Discord account with no gamertag: signin_finish with the name the player kept or typed
//   then              the account is saved as any sign-in saves it (online/account.h: account_take_signin): the gamertag,
//                     and what signs it in, a device key or (a gamertag made now) its PIN, kept unseen
//
// signin_link: Link Discord for the gamertag signed in with its PIN, the same way (the PIN proves it at the start).
// Done, the gamertag is tied and saved as a Discord one (its PIN a hidden key from then on); refused with
// DISCORD_HAS_GAMERTAG, the view names the gamertag that Discord account has (signin_start signs in as that one).
//
// The requests run on a thread of the service's own (a sign-in waits up to 10 minutes; the core's worker never waits
// for it). The functions below only copy state and wake that thread: any thread, no I/O. It is offered when the
// accounts' Identity Provider says so (OnlineSnapshot.discord_sign_in).
#ifndef NPLN_ONLINE_SIGNIN_H
#define NPLN_ONLINE_SIGNIN_H

#include "../seatapi.h"

#include <stdint.h>

typedef enum SigninState {
    SIGNIN_IDLE,          // none, or the last ended (error says how, when it failed)
    SIGNIN_STARTING,      // asking the Identity Provider for a code
    SIGNIN_WAITING,       // code and url shown: the browser has not come back from Discord
    SIGNIN_CONFIRMING,    // the browser shows the confirmation page
    SIGNIN_CHOOSE,        // a gamertag for a new account: suggested, signin_finish
    SIGNIN_FINISHING,     // that name asked for
    SIGNIN_SAVING,        // done: the account is being saved (the account's action runs)
    SIGNIN_CHECKING,      // CHOOSE still: signin_check asks whether a name is free
} SigninState;

typedef struct SigninView {
    uint32_t rev;                                   // changes with anything below
    int state;                                      // SigninState
    char code[SEATAPI_SIGNIN_CODE_MAX + 1];         // "K7Q2-M9XD"
    char url[300];                                  // the page; the QR code holds it
    int seconds_left;                               // of the code's 10 minutes, while WAITING
    char suggested[SEATAPI_NAME_MAX + 1];           // CHOOSE
    char discord_name[64];                          // CHOOSE: the Discord account's display name
    char checked[SEATAPI_NAME_MAX + 1];             // CHOOSE: the name signin_check found free (or could not ask about)
    char avatar_url[SEATAPI_AVATAR_URL_MAX + 1];    // Discord's CDN, "" when none
    // how the last sign-in failed (IDLE), or why the name was refused (CHOOSE): the server's code ("CANCELLED",
    // "NOT_JOINED", "NAME_REGISTERED", "EXPIRED", "OFFLINE", ...) and its words; "" when nothing
    char error_code[48];
    char error[200];
    int retry_after;                                // seconds, with RATE_LIMITED / CREATE_WAIT
    int linking;                                    // the sign-in running (or the last) is a Link Discord
    char gamertag[SEATAPI_NAME_MAX + 1];            // DISCORD_HAS_GAMERTAG: the gamertag that Discord account has
} SigninView;

// What the device is called in the account's device list ("Windows PC"; NULL or "": the system's guess). Copied.
void signin_set_device(const char *label);
const char *signin_device(void);
// How the mod opens a page in the browser (inf_set_links' open_url); called on the service's thread when a code came.
// NULL: the page is not opened (the player uses the code or the QR code).
void signin_set_opener(void (*open_url)(const char *url));

// A sign-in starts (the one running, if any, is dropped). 1 started; 0 when the core does not run or the account can't
// change now (online_core_setup_locked).
int signin_start(void);
// Link Discord for the gamertag in use, signed in with its PIN (not a device key). 1 started; 0 as signin_start, or
// when there is no such gamertag.
int signin_link(void);
// Whether name is free, before it is asked for (CHOOSE): CHECKING, then CHOOSE again with checked = name, or with
// error_code NAME_REGISTERED / NAME_RESERVED / NAME_INVALID. A server that can't be asked counts as free (the finish
// says it then). A name that is no gamertag: NAME_INVALID at once, 0. 1 asked.
int signin_check(const char *name);
// The gamertag of a CHOOSE sign-in. 1 asked; 0 when not at CHOOSE or the name is no gamertag.
int signin_finish(const char *name);
// The page again, in the browser (WAITING). 1 asked.
int signin_reopen(void);
// The sign-in ends here (the code is forgotten; the server lets it lapse).
void signin_cancel(void);
// The error of the last sign-in is no longer shown.
void signin_clear_error(void);
void signin_view(SigninView *out);

// Stops the service's thread (online_core_on_stop calls it); started again by the next signin_start.
void signin_stop(void);
int signin_threads(void);   // 0 once stopped (tests)
// The pause between two polls from now on, in ms per second the server asked (tests: 10; default 1000).
void signin_set_pace(int ms_per_second);

#endif
