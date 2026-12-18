// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// What the Infinity Account page shows, and what it can ask for: the page's whole interface to account logic.
//
// Self-contained on purpose (no other include of this project's): the page (inf_page.h) is built only from an
// InfAccountView and acts only through InfAccountActions, so any client can host it. In a mod the engine (inf.h) fills
// the view from mod-core's account, servers and friends services; another client (a launcher of its own, say) can fill
// the same struct from its own logic.
//
// Strings are UTF-8 and already in the player's language. Every action only queues: it returns at once, and the view
// changes when the work is done (busy while it runs).
#ifndef INF_ACCOUNT_VIEW_H
#define INF_ACCOUNT_VIEW_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum { INF_NAME_MAX = 16, INF_PIN_LEN = 6, INF_SERVER_ROWS = 16 };
// the server's privacy policy, as far as it was read
enum {
    INF_POLICY_NONE,             // not asked (want_policy asks)
    INF_POLICY_LOADING,
    INF_POLICY_READY,            // policy_text holds it
    INF_POLICY_NOT_PUBLISHED,    // the server has none of its own
    INF_POLICY_UNREACHABLE,      // want_policy(ctx, 1) asks again
};

// a Discord sign-in, as far as it went
enum {
    INF_SIGNIN_NONE,             // none (an error of the last one is in error)
    INF_SIGNIN_STARTING,         // asking for a code
    INF_SIGNIN_WAITING,          // the code and the page: the player logs in at Discord, in the browser or on a phone
    INF_SIGNIN_CONFIRMING,       // the browser shows the confirmation page
    INF_SIGNIN_CHOOSE,           // a new account: the player keeps or changes the suggested gamertag
    INF_SIGNIN_FINISHING,        // that gamertag asked for
    INF_SIGNIN_SAVING,           // done: the account is saved
    INF_SIGNIN_CHECKING,         // CHOOSE still: whether the gamertag is free is being asked
};

// A server that answers now (one that didn't is left out), nearest first
typedef struct InfServerRow {
    char id[16];                 // what use_server takes
    char name[97];               // its name, or its host
    char address[96];            // host:port
    char detail[64];             // a short line: players and round trip ("25/50 · 27 ms"); "" when unknown
    int official;                // the directory says it is an official server of the network
    int in_use;
} InfServerRow;

typedef struct InfAccountView {
    uint32_t rev;                // changes whenever anything below does
    int ready;                   // the account was read: before that the page shows a spinner only
    int busy;                    // an action is running: the primary button waits
    char error[200];             // what went wrong with the last action, in a sentence; "" when nothing
    int name_taken;              // error says the gamertag is taken: signing in with its PIN is the way on
    int locked;                  // the game plays online: the account and the server can't change now

    int has_server;              // a server is chosen
    // none chosen and nobody signed in: the engine takes one itself (the product's own, else the first listed)
    int server_picking;          // asking for one
    int server_none;             // none answered: refresh_servers tries again
    char server_name[97];        // its name, or its host
    char server_detail[64];      // its players and round trip, as a row's detail; "" when unknown

    int signed_in;               // a gamertag and its PIN are kept
    char name[INF_NAME_MAX + 1]; // the gamertag ("" when none)
    int pin_new;                 // just made: the PIN is shown until the player says they have it
    int pin_shown;               // the player asked to see it (show_pin)
    char pin[INF_PIN_LEN + 1];   // only while pin_new or pin_shown
    int consent_needed;          // signed in, but the privacy policy is not accepted
    int discord_required;        // the network wants the gamertag linked to Discord before it plays
    int discord_linked;          // the network says the gamertag is linked to a Discord account
    char avatar_url[160];        // its Discord avatar (Discord's CDN only); "" when none or not known yet
    int can_link_discord;        // link_discord opens the way to link (else only "I linked it" is offered)
    int can_read_privacy;        // open_privacy opens the policy in a browser (else that is not offered)
    int pin_is_key;              // signed in with Discord (a key, or a gamertag made with it): no PIN shown, Discord linked

    // The Identity Provider has Sign in with Discord: then it is the only way in (no PIN asked for or shown: it stays
    // the device's hidden key), and Discord is always required: a gamertag made with a PIN is linked before it plays.
    // Without it (a network of its own may run without Discord), the gamertag and its PIN.
    int discord_idp;
    int discord_asking;          // the server's Identity Provider hasn't said yet whether it has it
    int signin_state;            // INF_SIGNIN_*
    char signin_code[17];        // "K7Q2-M9XD", while WAITING or CONFIRMING
    char signin_url[300];        // the page the code is typed at; the QR code holds it
    int signin_seconds;          // left of the code's 10 minutes
    char signin_suggested[INF_NAME_MAX + 1];   // CHOOSE: from the Discord username
    char signin_checked[INF_NAME_MAX + 1];     // CHOOSE: the gamertag discord_check found free
    char signin_discord_name[64];              // CHOOSE: the Discord account's display name
    int signin_name_error;       // CHOOSE: error says why the gamertag was refused (taken, reserved, invalid)
    int signin_linking;          // the sign-in running is a Link Discord of the gamertag signed in
    char signin_has_gamertag[INF_NAME_MAX + 1];   // Link Discord refused: the gamertag that Discord account has

    // Privacy: the policy is the one of whoever keeps the accounts (the server, or the Identity Provider it names)
    int consent_given;           // the player's consent stands for the policy in force
    int policy_state;            // INF_POLICY_*
    char policy_host[200];       // whose policy it is ("accounts.example.net")
    char policy_url[300];        // where a browser reads it
    const char *policy_text;     // Markdown, policy_len bytes, while READY; valid until the next view on this thread
    unsigned policy_len;
    uint32_t policy_rev;         // changes with the text
    int policy_truncated;        // cut: the browser has the rest

    // Advanced
    char directory[256];         // the server directory as the player set it ("" the default)
    char directory_default[256]; // the default one's address (the product's)
    int list_busy;               // the list is being read or measured
    int address_pending;         // an address use_address took is not used yet: being checked, or refused (error says why)
    char list_note[120];         // there is no list at all (the directory doesn't answer and none was kept); "" else
    int nrows;
    InfServerRow rows[INF_SERVER_ROWS];   // the official ones first
} InfAccountView;

typedef struct InfAccountActions {
    void *ctx;                   // passed back to each
    void (*create)(void *ctx, const char *name);                     // a new gamertag (its PIN is made by the server)
    void (*sign_in)(void *ctx, const char *name, const char *pin);   // a gamertag the player has the PIN of
    void (*pin_seen)(void *ctx);                                     // the new PIN was written down
    void (*accept_privacy)(void *ctx);                               // to the policy shown (or the one in force)
    void (*withdraw_privacy)(void *ctx);                             // friends, voice and seats stop until accepted
    void (*want_policy)(void *ctx, int again);                       // read the policy (again: after a failure)
    void (*open_privacy)(void *ctx);                                 // in a browser; NULL: not offered
    void (*link_discord)(void *ctx);                                 // NULL: not offered
    void (*check)(void *ctx);                                        // ask the network again (after linking)
    void (*sign_out)(void *ctx);                                     // on this device: the gamertag stays on the server
    void (*delete_profile)(void *ctx);                               // on the server: anyone may take the name then
    void (*show_pin)(void *ctx, int on);                             // the kept PIN in the view (pin_shown), or not
    void (*refresh_servers)(void *ctx);                              // the list again, now (and a server looked for)
    // Advanced is on screen (each build; entered: its first): the list is read again then, and every so often after
    void (*watch_servers)(void *ctx, int entered);
    void (*use_server)(void *ctx, const char *row_id);
    void (*use_address)(void *ctx, const char *address);             // a server typed by its address
    void (*set_directory)(void *ctx, const char *address);           // "" back to the default
    // Sign in with Discord (NULL: not offered)
    void (*discord_sign_in)(void *ctx);                              // a sign-in starts: the page opens in the browser
    // Link Discord for the gamertag signed in with its PIN, through the browser as a sign-in (where Discord is the way
    // in); refused with signin_has_gamertag, discord_sign_in signs in as that one. NULL: not offered
    void (*discord_link)(void *ctx);
    void (*discord_check)(void *ctx, const char *name);              // CHOOSE: is this gamertag free? (NULL: not asked)
    void (*discord_finish)(void *ctx, const char *name);             // CHOOSE: this gamertag
    void (*discord_reopen)(void *ctx);                               // WAITING: the page again, in the browser
    void (*discord_cancel)(void *ctx);
} InfAccountActions;

#ifdef __cplusplus
}
#endif

#endif
