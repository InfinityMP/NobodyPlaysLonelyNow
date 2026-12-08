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

    // Bo comes online, Ana starts playing, Gus asks, Fay accepted (and is online: no presence news of a new friend)
    clear();
    friend_("Ana", "playing"), friend_("Bo", "online"), friend_("Cy", "playing"), friend_("Fay", "online");
    incoming("Dee"), incoming("Eli"), incoming("Gus");
    CHECK(friendnews_step(&n, "Me", &L, t + 1000, out, 8) == 4);
    CHECK(out[0].kind == FRIENDNEWS_REQUEST && !strcmp(out[0].name, "Gus"));
    CHECK(out[1].kind == FRIENDNEWS_ACCEPTED && !strcmp(out[1].name, "Fay"));
    CHECK(out[2].kind == FRIENDNEWS_PLAYING && !strcmp(out[2].name, "Ana"));
    CHECK(out[3].kind == FRIENDNEWS_ONLINE && !strcmp(out[3].name, "Bo"));

    // Bo drops and returns within the quiet time: not told again; after it: told
    L.friends[1].state[0] = 0, snprintf(L.friends[1].state, sizeof L.friends[1].state, "offline");
    CHECK(friendnews_step(&n, "Me", &L, t + 2000, out, 8) == 0);
    snprintf(L.friends[1].state, sizeof L.friends[1].state, "online");
    CHECK(friendnews_step(&n, "Me", &L, t + 3000, out, 8) == 0);
    snprintf(L.friends[1].state, sizeof L.friends[1].state, "offline");
    CHECK(friendnews_step(&n, "Me", &L, t + 4000, out, 8) == 0);
    snprintf(L.friends[1].state, sizeof L.friends[1].state, "playing");   // straight into a game: online
    CHECK(friendnews_step(&n, "Me", &L, t + 4000 + FRIENDNEWS_QUIET_MS, out, 8) == 1);
    CHECK(out[0].kind == FRIENDNEWS_ONLINE && !strcmp(out[0].name, "Bo"));

    // many at once: no more than FRIENDNEWS_PRESENCE_MAX
    clear();
    char name[8];
    for (int i = 0; i < 10; i++) snprintf(name, sizeof name, "P%d", i), friend_(name, "offline");
    static FriendNews m;
    CHECK(friendnews_step(&m, "Me", &L, t, out, 8) == 0);
    for (int i = 0; i < 10; i++) snprintf(L.friends[i].state, sizeof L.friends[i].state, "online");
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
    // the output's room is kept
    clear();
    incoming("A1"), incoming("A2"), incoming("A3");
    CHECK(friendnews_step(&d, "Me", &L, t + 2, out, 2) == 2);

    printf("test_friendnews: OK\n");
    return 0;
}
