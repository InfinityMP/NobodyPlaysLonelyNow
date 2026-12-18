// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// What changed between two friends lists that is worth telling the player at once (a toast): a friend started
// playing or moved to another game, someone asked to be a friend, someone accepted the player's request. Coming online
// is no news of its own: a mod's players are online because they play, and one who waits in a server's queue is told
// of once seated.
//
// Pure: the caller keeps a FriendNews and gives every list the friends service loads (online/friends.h's view), with
// the account it is of and the time. The first list of an account tells no presence (everyone who plays then
// would be news): only how many requests wait. After that a friend's starting to play a game is told once per
// FRIENDNEWS_QUIET_MS and game (a connection that drops and returns is not news each time), and no more than
// FRIENDNEWS_PRESENCE_MAX presences per list.
#ifndef NPLN_ONLINE_FRIENDNEWS_H
#define NPLN_ONLINE_FRIENDNEWS_H

#include "../seatapi.h"

#include <stdint.h>

enum {
    FRIENDNEWS_PLAYING = 1,       // name: was offline or online, or in another game, plays now (game, game_name)
    FRIENDNEWS_REQUEST,           // name asks to be a friend
    FRIENDNEWS_ACCEPTED,          // name accepted the request the player sent
    FRIENDNEWS_REQUESTS_WAITING,  // the first list of an account: count requests wait (name: the first one's)
};
enum { FRIENDNEWS_QUIET_MS = 300000, FRIENDNEWS_PRESENCE_MAX = 3, FRIENDNEWS_TOLD = 32 };

typedef struct FriendNewsItem {
    int kind, count;
    char name[SEATAPI_NAME_MAX + 1];
    char game[SEATAPI_GAME_MAX + 1], game_name[SEATAPI_GAME_NAME_MAX + 1];   // FRIENDNEWS_PLAYING: as SeatApiFriend's
} FriendNewsItem;

typedef struct FriendNews {
    int has;                                  // a list of this account was seen
    char account[SEATAPI_NAME_MAX + 1];
    SeatApiFriends was;
    struct {
        char name[SEATAPI_NAME_MAX + 1];
        char game[SEATAPI_GAME_MAX + 1];
        uint64_t at;                          // when their playing that game was last told
    } told[FRIENDNEWS_TOLD];
    int next;                                 // the slot the next one takes
} FriendNews;

// The news of `now` against the list before it; at most cap items in out, their count returned. account: whose list
// (another one than the last: a first list again).
int friendnews_step(FriendNews *n, const char *account, const SeatApiFriends *now, uint64_t now_ms, FriendNewsItem *out, int cap);

#endif
