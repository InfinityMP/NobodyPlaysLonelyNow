// What changed between two friends lists that the player is told at once: see friendnews.h.
#include "friendnews.h"

#include <stdio.h>
#include <string.h>

static const SeatApiFriend *find(const SeatApiFriend *list, int n, const char *name) {
    for (int i = 0; i < n; i++)
        if (!strcmp(list[i].name, name)) return &list[i];
    return NULL;
}

// 0 offline, 1 online, 2 playing
static int level(const char *state) { return !strcmp(state, "playing") ? 2 : !strcmp(state, "online") ? 1 : 0; }

static int put(FriendNewsItem *out, int cap, int n, int kind, const char *name, int count) {
    if (n >= cap) return n;
    out[n].kind = kind, out[n].count = count;
    snprintf(out[n].name, sizeof out[n].name, "%s", name);
    return n + 1;
}

// 1 when this presence of theirs may be told now (and it is noted as told).
static int may_tell(FriendNews *n, const char *name, int kind, uint64_t now_ms) {
    int at = -1;
    for (int i = 0; i < FRIENDNEWS_TOLD; i++)
        if (n->told[i].kind == kind && !strcmp(n->told[i].name, name)) at = i;
    if (at >= 0 && now_ms - n->told[at].at < FRIENDNEWS_QUIET_MS) return 0;
    if (at < 0) at = n->next, n->next = (n->next + 1) % FRIENDNEWS_TOLD;
    snprintf(n->told[at].name, sizeof n->told[at].name, "%s", name);
    n->told[at].kind = kind, n->told[at].at = now_ms;
    return 1;
}

int friendnews_step(FriendNews *n, const char *account, const SeatApiFriends *now, uint64_t now_ms, FriendNewsItem *out, int cap) {
    int k = 0;
    if (!n->has || strcmp(n->account, account)) {   // the first list of this account
        memset(n, 0, sizeof *n);
        n->has = 1;
        snprintf(n->account, sizeof n->account, "%s", account);
        n->was = *now;
        if (now->nincoming > 0) k = put(out, cap, k, FRIENDNEWS_REQUESTS_WAITING, now->incoming[0].name, now->nincoming);
        return k;
    }
    const SeatApiFriends *was = &n->was;
    for (int i = 0; i < now->nincoming; i++)
        if (!find(was->incoming, was->nincoming, now->incoming[i].name))
            k = put(out, cap, k, FRIENDNEWS_REQUEST, now->incoming[i].name, 1);
    for (int i = 0; i < now->nfriends; i++)
        if (!find(was->friends, was->nfriends, now->friends[i].name) && find(was->outgoing, was->noutgoing, now->friends[i].name))
            k = put(out, cap, k, FRIENDNEWS_ACCEPTED, now->friends[i].name, 1);
    int presences = 0;
    for (int i = 0; i < now->nfriends && presences < FRIENDNEWS_PRESENCE_MAX; i++) {
        const SeatApiFriend *f = &now->friends[i], *before = find(was->friends, was->nfriends, f->name);
        if (!before) continue;   // a new friend: their presence is no change
        int a = level(before->state), b = level(f->state);
        int kind = a == 0 && b > 0 ? FRIENDNEWS_ONLINE : a == 1 && b == 2 ? FRIENDNEWS_PLAYING : 0;
        if (!kind || k >= cap || !may_tell(n, f->name, kind, now_ms)) continue;
        k = put(out, cap, k, kind, f->name, 1);
        presences++;
    }
    n->was = *now;
    return k;
}
