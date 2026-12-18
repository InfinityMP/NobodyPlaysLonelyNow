// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// online/friendnews.c: what two friends lists tell the player.
#include "../src/online/friendnews.h"

#include <stdio.h>
#include <string.h>

#include <stdlib.h>
#define CHECK(c) do { if (!(c)) { printf("test_friendnews: line %d: %s\n", __LINE__, #c); exit(1); } } while (0)

static SeatApiFriends L;
static void clear(void) { memset(&L, 0, sizeof L); }
static void friend_(const char *name, const char *state) {
    snprintf(L.friends[L.nfriends].name, sizeof L.friends[0].name, "%s", name);
    snprintf(L.friends[L.nfriends++].state, sizeof L.friends[0].state, "%s", state);
}
static void set(int i, const char *state) { snprintf(L.friends[i].state, sizeof L.friends[0].state, "%s", state); }
static void game(int i, const char *id, const char *name) {
    snprintf(L.friends[i].game, sizeof L.friends[0].game, "%s", id);
    snprintf(L.friends[i].game_name, sizeof L.friends[0].game_name, "%s", name);
}
static void incoming(const char *name) { snprintf(L.incoming[L.nincoming++].name, sizeof L.incoming[0].name, "%s", name); }
static void outgoing(const char *name) { snprintf(L.outgoing[L.noutgoing++].name, sizeof L.outgoing[0].name, "%s", name); }

int main(void) {
    static FriendNews n;
    FriendNewsItem out[8];
    uint64_t t = 1000000;

    // the first list: nobody's presence is news; the requests that wait are counted
    clear();
    friend_("Ana", "online"), friend_("Bo", "offline"), friend_("Cy", "playing");
    incoming("Dee"), incoming("Eli");
    outgoing("Fay");
    CHECK(friendnews_step(&n, "Me", &L, t, out, 8) == 1);
    CHECK(out[0].kind == FRIENDNEWS_REQUESTS_WAITING && out[0].count == 2 && !strcmp(out[0].name, "Dee"));
    // the same list again: nothing
    CHECK(friendnews_step(&n, "Me", &L, t + 10, out, 8) == 0);

    // Bo comes online (no news), Ana starts playing, Gus asks, Fay accepted (and is online: no presence news of a new friend)
    clear();
    friend_("Ana", "playing"), friend_("Bo", "online"), friend_("Cy", "playing"), friend_("Fay", "online");
    incoming("Dee"), incoming("Eli"), incoming("Gus");
    CHECK(friendnews_step(&n, "Me", &L, t + 1000, out, 8) == 3);
    CHECK(out[0].kind == FRIENDNEWS_REQUEST && !strcmp(out[0].name, "Gus"));
    CHECK(out[1].kind == FRIENDNEWS_ACCEPTED && !strcmp(out[1].name, "Fay"));
    CHECK(out[2].kind == FRIENDNEWS_PLAYING && !strcmp(out[2].name, "Ana"));

    // Bo leaves, then plays straight from offline: told once
    set(1, "offline");
    CHECK(friendnews_step(&n, "Me", &L, t + 2000, out, 8) == 0);
    set(1, "playing");
    CHECK(friendnews_step(&n, "Me", &L, t + 3000, out, 8) == 1);
    CHECK(out[0].kind == FRIENDNEWS_PLAYING && !strcmp(out[0].name, "Bo"));
    // Bo drops and returns within the quiet time: not told again; after it: told
    set(1, "offline");
    CHECK(friendnews_step(&n, "Me", &L, t + 4000, out, 8) == 0);
    set(1, "playing");
    CHECK(friendnews_step(&n, "Me", &L, t + 5000, out, 8) == 0);
    set(1, "online");
    CHECK(friendnews_step(&n, "Me", &L, t + 6000, out, 8) == 0);
    set(1, "playing");
    CHECK(friendnews_step(&n, "Me", &L, t + 3000 + FRIENDNEWS_QUIET_MS, out, 8) == 1);
    CHECK(out[0].kind == FRIENDNEWS_PLAYING && !strcmp(out[0].name, "Bo"));

    // many at once: no more than FRIENDNEWS_PRESENCE_MAX
    clear();
    char name[8];
    for (int i = 0; i < 10; i++) snprintf(name, sizeof name, "P%d", i), friend_(name, "offline");
    static FriendNews m;
    CHECK(friendnews_step(&m, "Me", &L, t, out, 8) == 0);
    for (int i = 0; i < 10; i++) set(i, "playing");
    CHECK(friendnews_step(&m, "Me", &L, t + 1, out, 8) == FRIENDNEWS_PRESENCE_MAX);

    // another account: a first list again
    CHECK(friendnews_step(&m, "Other", &L, t + 2, out, 8) == 0);
    // a declined request (outgoing gone, no friend) and a removed friend: nothing
    clear();
    outgoing("Zed"), friend_("Ana", "online");
    static FriendNews d;
    friendnews_step(&d, "Me", &L, t, out, 8);
    clear();
    CHECK(friendnews_step(&d, "Me", &L, t + 1, out, 8) == 0);
    // a friend's game: told with it; another game is news at once, the same one again only after the quiet time
    clear();
    friend_("Ana", "online");
    static FriendNews g;
    CHECK(friendnews_step(&g, "Me", &L, t, out, 8) == 0);
    set(0, "playing"), game(0, "starfoxmp", "Star Fox");
    CHECK(friendnews_step(&g, "Me", &L, t + 1, out, 8) == 1);
    CHECK(out[0].kind == FRIENDNEWS_PLAYING && !strcmp(out[0].game, "starfoxmp") && !strcmp(out[0].game_name, "Star Fox"));
    game(0, "mkwmp", "MKW");   // straight from one to the other
    CHECK(friendnews_step(&g, "Me", &L, t + 2, out, 8) == 1);
    CHECK(!strcmp(out[0].name, "Ana") && !strcmp(out[0].game, "mkwmp") && !strcmp(out[0].game_name, "MKW"));
    CHECK(friendnews_step(&g, "Me", &L, t + 3, out, 8) == 0);
    game(0, "starfoxmp", "Star Fox");       // and back: told a moment ago
    CHECK(friendnews_step(&g, "Me", &L, t + 4, out, 8) == 0);
    set(0, "offline"), game(0, "", "");     // a game closed and a third one opened
    CHECK(friendnews_step(&g, "Me", &L, t + 5, out, 8) == 0);
    set(0, "playing"), game(0, "forzamp", "");
    CHECK(friendnews_step(&g, "Me", &L, t + 6, out, 8) == 1 && !strcmp(out[0].game, "forzamp") && !out[0].game_name[0]);
    game(0, "", "");                        // a server that stops saying the game: no news
    CHECK(friendnews_step(&g, "Me", &L, t + 7, out, 8) == 0);
    set(0, "online");
    CHECK(friendnews_step(&g, "Me", &L, t + 8, out, 8) == 0);
    set(0, "playing"), game(0, "starfoxmp", "Star Fox");
    CHECK(friendnews_step(&g, "Me", &L, t + 1 + FRIENDNEWS_QUIET_MS, out, 8) == 1 && !strcmp(out[0].game, "starfoxmp"));
    // the output's room is kept
    clear();
    incoming("A1"), incoming("A2"), incoming("A3");
    CHECK(friendnews_step(&d, "Me", &L, t + 2, out, 2) == 2);

    printf("test_friendnews: OK\n");
    return 0;
}
