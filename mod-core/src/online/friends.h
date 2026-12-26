// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/friendsvc.h).
// Friends on a server of the product: the presence ("online" for friends), the friends list kept current by the
// server's long poll, and the actions on it (ask, accept, decline, cancel, remove).
//
// Who: the account in the mod's settings (the core's server key, pin_name, pin, consent18), read by the service's own
// thread. Nothing is asked of any server while there is no account or no consent.
//
// Threads: one thread of its own beside the online core's worker, because it waits on the server for up to 25 s at a
// time; an action runs on the core's worker, one at a time. Stopped and joined by the core's stop
// (online_core_on_stop), which ends the presence first: the server then answers the held poll at once. A page's build
// only copies friends_view and queues what the player asked for.
//
// Limits honoured: one sign-in per start and after a 401; a 429's Retry-After (up to 900 s); 60 s after a refusal;
// 5 s doubling to 120 s while the server does not answer; never more than one poll a second.
#ifndef NPLN_ONLINE_FRIENDS_H
#define NPLN_ONLINE_FRIENDS_H

#include "../seatapi.h"

#include <stddef.h>
#include <stdint.h>

enum {
    FRIENDS_OFF = 0,            // the service does not run
    FRIENDS_NO_ACCOUNT,         // no server, name or PIN in the settings
    FRIENDS_NO_CONSENT,         // an account, but the privacy policy is not accepted (consent18)
    FRIENDS_SIGNING_IN,
    FRIENDS_ON,                 // signed in: the list is asked for (loaded says whether one came)
    FRIENDS_WAITING,            // something failed: tried again later (note says what)
};

// What the page says in its one message line: how the last action ended, or why the list does not come.
typedef enum FriendsNote {
    FRIENDS_NOTE_NONE,
    FRIENDS_NOW,                // "You and {name} are friends now."
    FRIENDS_REQUEST_SENT,
    FRIENDS_REQUEST_DECLINED,
    FRIENDS_REQUEST_CANCELLED,
    FRIENDS_REMOVED,

    FRIENDS_E_FIRST = 32,
    FRIENDS_E_UNREACHABLE = FRIENDS_E_FIRST,   // no answer, a server in trouble, or no sign-in yet
    FRIENDS_E_NAME_INVALID,     // not 3-16 of [A-Za-z0-9_-]
    FRIENDS_E_UNKNOWN,          // FRIEND_UNKNOWN: nobody has that name on this server
    FRIENDS_E_SELF,             // FRIEND_SELF
    FRIENDS_E_EXISTS,           // FRIEND_EXISTS: friends already
    FRIENDS_E_PENDING,          // FRIEND_PENDING: asked already
    FRIENDS_E_LIMIT,            // FRIEND_LIMIT: 100 friends, 50 requests waiting
    FRIENDS_E_REQUEST_GONE,     // REQUEST_NOT_FOUND
    FRIENDS_E_RATE_LIMITED,     // 429: note_seconds
    FRIENDS_E_PRIVACY,          // PRIVACY_REQUIRED: the server wants the consent to its policy
    FRIENDS_E_PIN_WRONG,        // the saved PIN is not the name's (sign-in)
    FRIENDS_E_NOT_REGISTERED,   // the name is not on this server (sign-in; a purged profile could not be restored)
    FRIENDS_E_BANNED,
    FRIENDS_E_DISCORD_REQUIRED, // DISCORD_REQUIRED: the gamertag is not tied to a Discord account yet (sign-in)
    FRIENDS_E_REFUSED,          // another refusal: note_detail has the server's own words
} FriendsNote;
static inline int friends_note_failed(int note) { return note >= FRIENDS_E_FIRST; }

enum { FRIENDS_ADD = 1, FRIENDS_ACCEPT, FRIENDS_DECLINE, FRIENDS_CANCEL, FRIENDS_REMOVE };

// The note an answer means. action: FRIENDS_ADD... (0: the sign-in or the list). accepted: FRIENDS_ADD's answer said
// the other one had asked first, so the two are friends now. Pure.
FriendsNote friends_note_of(int action, const SeatApiResult *r, int accepted);

typedef struct FriendsView {
    uint32_t rev;           // counts the changes
    int state;              // FRIENDS_OFF ... FRIENDS_WAITING
    int loaded;             // the first list of this account came
    int busy;               // an action is queued or runs
    int note;               // FriendsNote
    uint32_t acted;         // counts the player's actions that ended: note says how the last one did
    int note_seconds;       // FRIENDS_E_RATE_LIMITED
    char note_name[SEATAPI_NAME_MAX + 1];   // who an action's note is about
    char note_detail[200];  // FRIENDS_E_REFUSED
    int online;             // friends online or playing
    char name[SEATAPI_NAME_MAX + 1];        // the account the list is of ("" when none)
    // Signed in with a key that removes no friend: a page leaves FRIENDS_REMOVE out (it is refused, FRIENDS_E_REFUSED, with
    // the server's words for the player). Asking, accepting, declining and cancelling work.
    int keeps_friends;
    SeatApiFriends list;    // as the server orders it
} FriendsView;

void friends_view(FriendsView *out);                    // any thread; waits for nothing but a copy (some 49 KB: keep it off small stacks)
uint32_t friends_rev(void);
void friends_counts(int *online, int *requests);        // for a badge
// The signed-in player's own Discord avatar (SeatApiFriends.my_avatar_url, "" when none) into avatar; 1 once the
// account's first list came (before that avatar is ""). Cheap: for every build of a page.
int friends_me(char *avatar, size_t cap);
// What the player asks for: 1 queued on the core's worker; 0 when another action runs or the core does not. How it
// ended is the view's note.
int friends_act(int action, const char *name);
// The page says something of its own in the message line's place, or the player moved on: the note goes.
void friends_note_clear(void);
// The account in the settings may have changed (a page opened, the player signed in or out): looked at now, and a
// presence of an account that is no longer the one in use is ended. Returns at once.
void friends_wake(void);
// The sign-in in use, for another caller of the same account's routes (one presence, not two): the accounts address
// (seatapi.h: the server's, or its Identity Provider's, tagged) and the presence token. 1 with both filled; 0 while
// there is no sign-in.
int friends_presence(char *base, size_t base_cap, char *token, size_t token_cap);
// The server answered 401 to that token: forgotten when it is still the one in use, and the service signs in again.
void friends_presence_lapsed(const char *token);

// A seam (set once, before friends_start; called on the service's thread or the worker, no lock held): after every
// change of the view.
void friends_on_changed(void (*fn)(void));

// ---- the service
int friends_start(void);        // on a running online core; 1 when it runs
void friends_stop(void);        // the presence ended (1.5 s at most to say so), the thread joined
int friends_threads(void);      // 0 after the stop
// For tests: the least time between two polls (default 1000 ms), and the waits after a failure in milliseconds per
// second (default 1000).
void friends_set_pace(int min_gap_ms, int ms_per_second);

#endif
