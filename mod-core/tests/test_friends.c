// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Friends, a server's privacy policy and the providers' choice: src/online/friends.c, src/online/policy.c. Never a
// real server: tests/fake_seat.py listens on 127.0.0.1.
//
//   test_friends PORTFILE
//
// Parts:
//   - pure: every answer of the friends routes to its note;
//   - the service against the fake: no account, no consent, the list (friends with their state, requests both ways),
//     the game a friend plays, a request sent, one accepted (their request first: friends at once), declined, a friend removed, the refusals,
//     another account in the settings, and the stop (no thread left, the presence ended);
//   - the policy: its text and version, a server without one, a server that does not answer;
//   - players' profiles (seatapi_player): your own, a friend's and anyone's, and who sees a friends list.
#undef NDEBUG
#include "../src/online/core.h"
#include "../src/online/friends.h"
#include "../src/online/policy.h"
#include "../src/plat.h"
#include "../src/plat_http.h"
#include "../src/seatapi.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define DEAD "http://127.0.0.1:9"   // nothing listens there

static char g_server[64];   // the fake seat server: http://127.0.0.1:port

static struct {
    PlatLock lock;
    char key[32][40], value[32][300];
    int n;
} G = {.lock = PLAT_LOCK_INIT};

static int h_get(void *ctx, const char *key, char *out, size_t cap) {
    (void)ctx;
    plat_lock_shared(&G.lock);
    int found = 0;
    for (int i = 0; i < G.n && !found; i++)
        if (!strcmp(G.key[i], key)) snprintf(out, cap, "%s", G.value[i]), found = 1;
    plat_unlock_shared(&G.lock);
    return found;
}
static int h_set(void *ctx, const char *key, const char *value) {
    (void)ctx;
    plat_lock(&G.lock);
    int i = 0;
    while (i < G.n && strcmp(G.key[i], key)) i++;
    assert(i < 32);
    if (i == G.n) G.n++, snprintf(G.key[i], sizeof G.key[i], "%s", key);
    snprintf(G.value[i], sizeof G.value[i], "%s", value ? value : "");
    plat_unlock(&G.lock);
    return 1;
}
static void account(const char *server, const char *name, const char *pin, const char *consent) {
    h_set(NULL, "seat", server);
    h_set(NULL, "pin_name", name);
    h_set(NULL, "pin", pin);
    h_set(NULL, "consent18", consent);
    friends_wake();
}

static void post(const char *path, const char *json) {
    char url[200], out[400];
    snprintf(url, sizeof url, "%s%s", g_server, path);
    PlatHttpResult h = plat_http("POST", url, NULL, json, out, sizeof out, 5000);
    assert(h.status == 204);
}
static int state_has(const char *text) {
    char url[200];
    static char out[4096];
    snprintf(url, sizeof url, "%s/test/v1/state", g_server);
    PlatHttpResult h = plat_http("GET", url, NULL, NULL, out, sizeof out, 5000);
    assert(h.status == 200);
    return strstr(out, text) != NULL;
}

static FriendsView V;
#define WAIT(cond)                                                                         \
    do {                                                                                   \
        uint64_t until_ = plat_ms() + 30000;                                               \
        while (friends_view(&V), !(cond)) {                                                \
            if (plat_ms() > until_) {                                                      \
                fprintf(stderr, "%s:%d: never: %s (state %d note %d)\n", __FILE__, __LINE__, #cond, V.state, V.note); \
                exit(1);                                                                   \
            }                                                                              \
            plat_sleep_ms(5);                                                              \
        }                                                                                  \
    } while (0)

static int friend_at(const char *name) {
    for (int i = 0; i < V.list.nfriends; i++)
        if (!strcmp(V.list.friends[i].name, name)) return i;
    return -1;
}
static int act(int action, const char *name) {
    assert(friends_act(action, name));
    WAIT(!V.busy);
    return V.note;
}

static void test_notes(void) {
    static const struct { int action, status; const char *code; int accepted, note; } k[] = {
        {FRIENDS_ADD, 201, "", 0, FRIENDS_REQUEST_SENT},      {FRIENDS_ADD, 200, "", 1, FRIENDS_NOW},
        {FRIENDS_ACCEPT, 204, "", 0, FRIENDS_NOW},            {FRIENDS_DECLINE, 204, "", 0, FRIENDS_REQUEST_DECLINED},
        {FRIENDS_CANCEL, 204, "", 0, FRIENDS_REQUEST_CANCELLED}, {FRIENDS_REMOVE, 204, "", 0, FRIENDS_REMOVED},
        {FRIENDS_ADD, 404, "FRIEND_UNKNOWN", 0, FRIENDS_E_UNKNOWN}, {FRIENDS_ADD, 400, "FRIEND_SELF", 0, FRIENDS_E_SELF},
        {FRIENDS_ADD, 409, "FRIEND_EXISTS", 0, FRIENDS_E_EXISTS},   {FRIENDS_ADD, 409, "FRIEND_PENDING", 0, FRIENDS_E_PENDING},
        {FRIENDS_ADD, 409, "FRIEND_LIMIT", 0, FRIENDS_E_LIMIT},     {FRIENDS_ACCEPT, 404, "REQUEST_NOT_FOUND", 0, FRIENDS_E_REQUEST_GONE},
        {FRIENDS_ADD, 429, "", 0, FRIENDS_E_RATE_LIMITED},          {FRIENDS_ADD, 403, "PRIVACY_REQUIRED", 0, FRIENDS_E_PRIVACY},
        {0, 401, "PIN_WRONG", 0, FRIENDS_E_PIN_WRONG},              {0, 404, "PROFILE_NOT_FOUND", 0, FRIENDS_E_NOT_REGISTERED},
        {0, 403, "BANNED", 0, FRIENDS_E_BANNED},                    {0, 403, "DISCORD_REQUIRED", 0, FRIENDS_E_DISCORD_REQUIRED},
        {0, 0, "", 0, FRIENDS_E_UNREACHABLE},
        {0, 503, "", 0, FRIENDS_E_UNREACHABLE},                     {FRIENDS_ADD, 400, "REQUEST_INVALID", 0, FRIENDS_E_REFUSED},
        {FRIENDS_ADD, 400, "NAME_INVALID", 0, FRIENDS_E_NAME_INVALID}, {FRIENDS_REMOVE, 403, "KEY_LIMITED", 0, FRIENDS_E_REFUSED},
    };
    for (size_t i = 0; i < sizeof k / sizeof k[0]; i++) {
        SeatApiResult r = {.status = k[i].status};
        snprintf(r.code, sizeof r.code, "%s", k[i].code);
        assert((int)friends_note_of(k[i].action, &r, k[i].accepted) == k[i].note);
    }
    assert(friends_note_failed(FRIENDS_E_UNKNOWN) && !friends_note_failed(FRIENDS_NOW));
    printf("notes: every answer of the friends routes\n");
}

static void test_service(void) {
    OnlineHost host = {.where = ONLINE_HOST_GAME, .setting_get = h_get, .setting_set = h_set};
    online_core_set_server_key("seat");
    assert(!friends_start());                       // no core: no service
    assert(online_core_start(&host));
    friends_set_pace(20, 20);
    assert(friends_start() && friends_start());     // twice is one
    WAIT(V.state == FRIENDS_NO_ACCOUNT);
    assert(!V.loaded && V.list.nfriends == 0);

    // an account without the consent: nothing is asked of the server
    account(g_server, "Rafa", "222222", "0");
    WAIT(V.state == FRIENDS_NO_CONSENT);
    assert(state_has("\"presences\": []") && !strcmp(V.name, "Rafa"));

    // the consent: signed in, the list comes; Luz is a friend (offline), Ana asked, Rafa asked Bia
    post("/test/v1/friends", "{\"a\":\"Rafa\",\"b\":\"Luz\",\"kind\":\"friends\"}");
    account(g_server, "Rafa", "222222", "1");
    WAIT(V.state == FRIENDS_ON && V.loaded && V.list.nfriends == 1);
    assert(!strcmp(V.list.friends[0].name, "Luz") && !strcmp(V.list.friends[0].state, "offline") && V.online == 0);
    assert(!V.list.friends[0].game[0] && !V.list.friends[0].game_name[0]);

    // what a friend plays: a game with a name, another one (the list is another: redrawn), one without a name, names
    // that do not fit or are not plain, the longest address a server may have, and a server that says no game
#define PLAYS(activity) post("/test/v1/activity", "{\"name\":\"Luz\",\"activity\":" activity "}")
#define LUZ V.list.friends[0]
#define X50 "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
    PLAYS("{\"game\":\"starfoxmp\",\"gameName\":\"Star Fox\",\"server\":\"https://play.example.net:8001\",\"joinable\":true}");
    WAIT(!strcmp(LUZ.game, "starfoxmp"));
    assert(!strcmp(LUZ.name, "Luz") && !strcmp(LUZ.state, "playing") && !strcmp(LUZ.game_name, "Star Fox") && V.online == 1);
    uint32_t drawn = V.rev;
    PLAYS("{\"game\":\"mkwmp\",\"gameName\":\"MKW\",\"server\":\"http://" X50 X50 X50 "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}");
    WAIT(!strcmp(LUZ.game, "mkwmp"));
    assert(V.rev != drawn && !strcmp(LUZ.state, "playing") && !strcmp(LUZ.game_name, "MKW"));
    PLAYS("{\"game\":\"forzamp\",\"server\":\"https://play.example.net:8002\"}");
    WAIT(!strcmp(LUZ.game, "forzamp") && !LUZ.game_name[0]);
    // 47 bytes and a character of two: cut before it, never through it; a tab, a C1 control: left out
    PLAYS("{\"game\":\"a\",\"gameName\":\"\\t\xc2\x85xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\xc3\xa7z\"}");
    WAIT(!strcmp(LUZ.game, "a"));
    assert(strlen(LUZ.game_name) == 47 && strspn(LUZ.game_name, "x") == 47);
    PLAYS("{\"game\":\"b\",\"gameName\":\"For\xc3\xa7" "a\"}");
    WAIT(!strcmp(LUZ.game, "b") && !strcmp(LUZ.game_name, "For\xc3\xa7" "a"));
    PLAYS("{\"game\":\"Not An Id\",\"gameName\":\"x\"}");
    WAIT(!LUZ.game[0] && !LUZ.game_name[0] && !strcmp(LUZ.state, "playing"));
    PLAYS("null");
    WAIT(!strcmp(LUZ.state, "offline"));

    // a friend's Discord avatar: Discord's CDN or an Identity Provider's own (kept, the list redrawn when it changes), anything else left out,
    // and a playing friend with the longest address and the longest avatar still fits
#define AVATAR(url) post("/test/v1/avatar", "{\"name\":\"Luz\",\"avatarUrl\":" url "}")
#define CDN "https://cdn.discordapp.com/"
    assert(!LUZ.avatar_url[0]);
    AVATAR("\"" CDN "avatars/175928847299117063/1269e74af4df7417b13759eae50c83dc.png?size=64\"");
    WAIT(LUZ.avatar_url[0]);
    assert(!strcmp(LUZ.avatar_url, CDN "avatars/175928847299117063/1269e74af4df7417b13759eae50c83dc.png?size=64"));
    drawn = V.rev;
    AVATAR("\"https:\\/\\/cdn.discordapp.com\\/embed\\/avatars\\/3.png\"");   // escaped slashes are slashes
    WAIT(!strcmp(LUZ.avatar_url, CDN "embed/avatars/3.png"));
    assert(V.rev != drawn);
#define HEX32 "0123456789abcdef0123456789abcdef"
#define OWN "https://id.example.net:7447/identity/v1/pictures/"
    AVATAR("\"" OWN HEX32 ".png\"");
    WAIT(!strcmp(LUZ.avatar_url, OWN HEX32 ".png"));
    const char *refused[] = {"\"http://id.example.net/identity/v1/pictures/" HEX32 ".png\"", "\"" OWN HEX32 ".png?a=1\"",
                             "\"" OWN HEX32 "0.png\"", "\"" OWN "x/../" HEX32 ".png\"", "\"" OWN HEX32 "\"",
                             "\"https://me@id.example.net/identity/v1/pictures/" HEX32 ".png\"",
                             "\"https:///identity/v1/pictures/" HEX32 ".png\"", "\"https://evil.example/x?/identity/v1/pictures/" HEX32 ".png\"",
                             "\"https://evil.example/a.png\"", "\"http://cdn.discordapp.com/a.png\"",
                             "\"https://cdn.discordapp.com.evil.example/a.png\"", "\"" CDN "\"",
                             "\"" CDN "a/../../x.png\"", "\"" CDN "a b.png\"", "\"" CDN "a\\\"b.png\"", "7"};
    for (size_t i = 0; i < sizeof refused / sizeof *refused; i++) {
        char body[400];
        snprintf(body, sizeof body, "{\"name\":\"Luz\",\"avatarUrl\":%s}", refused[i]);
        post("/test/v1/avatar", body);
        WAIT(!LUZ.avatar_url[0]);
        AVATAR("\"" CDN "embed/avatars/1.png\"");
        WAIT(!strcmp(LUZ.avatar_url, CDN "embed/avatars/1.png"));
    }
#define LONGEST CDN "guilds/1561214669320880210/users/17592884729911706312/avatars/a_1269e74af4df7417b13759eae50c83dc.png?size=64"
    AVATAR("\"" LONGEST "\"");
    PLAYS("{\"game\":\"mkwmp\",\"gameName\":\"MKW\",\"server\":\"http://" X50 X50 X50 "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}");
    WAIT(!strcmp(LUZ.game, "mkwmp") && !strcmp(LUZ.avatar_url, LONGEST));
    // the player's own avatar: its own key (a friend's is never taken for it), the same checks
    assert(!V.list.my_avatar_url[0]);
#define MINE(url) post("/test/v1/avatar", "{\"name\":\"Rafa\",\"avatarUrl\":" url "}")
    MINE("\"" CDN "embed/avatars/2.png\"");
    WAIT(!strcmp(V.list.my_avatar_url, CDN "embed/avatars/2.png"));
    assert(!strcmp(LUZ.avatar_url, LONGEST));
    MINE("\"https://evil.example/me.png\"");
    WAIT(!V.list.my_avatar_url[0]);
    MINE("null");
    AVATAR("\"" LONGEST "xxxxxxxxx\"");   // 144: more than SEATAPI_AVATAR_URL_MAX, cut, so refused
    WAIT(!LUZ.avatar_url[0]);
    AVATAR("null");
    PLAYS("null");
    WAIT(!strcmp(LUZ.state, "offline"));
    char base[256], token[160];
    assert(friends_presence(base, sizeof base, token, sizeof token) && !strcmp(base, g_server) && token[0]);
    int online = -1, requests = -1;
    friends_counts(&online, &requests);
    assert(online == 0 && requests == 0);

    // the actions and their notes
    assert(act(FRIENDS_ADD, "Nobody") == FRIENDS_E_UNKNOWN);
    assert(act(FRIENDS_ADD, "Rafa") == FRIENDS_E_SELF);
    assert(act(FRIENDS_ADD, "Luz") == FRIENDS_E_EXISTS);
    assert(!friends_act(FRIENDS_ADD, "x"));         // no name: said at once, nothing queued
    friends_view(&V);
    assert(V.note == FRIENDS_E_NAME_INVALID && !V.busy);
    friends_note_clear();
    friends_view(&V);
    assert(V.note == FRIENDS_NOTE_NONE);
    // FoxMcCloud registers on the fake through its own route, then asks Rafa
    post("/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"none\"}");
    WAIT(V.list.nfriends == 0);
    post("/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"request\"}");
    WAIT(V.list.nincoming == 1 && !strcmp(V.list.incoming[0].name, "Luz"));
    friends_counts(&online, &requests);
    assert(requests == 1);
    assert(act(FRIENDS_ACCEPT, "Luz") == FRIENDS_NOW && !strcmp(V.note_name, "Luz"));
    WAIT(V.list.nfriends == 1 && V.list.nincoming == 0);
    assert(!V.keeps_friends && act(FRIENDS_REMOVE, "Luz") == FRIENDS_REMOVED);
    WAIT(V.list.nfriends == 0);
    assert(act(FRIENDS_ADD, "Luz") == FRIENDS_REQUEST_SENT);
    WAIT(V.list.noutgoing == 1 && !strcmp(V.list.outgoing[0].name, "Luz"));
    assert(act(FRIENDS_ADD, "Luz") == FRIENDS_E_PENDING);
    assert(act(FRIENDS_CANCEL, "Luz") == FRIENDS_REQUEST_CANCELLED);
    WAIT(V.list.noutgoing == 0);
    post("/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"request\"}");
    WAIT(V.list.nincoming == 1);
    assert(act(FRIENDS_ADD, "Luz") == FRIENDS_NOW);            // they asked first: asking them accepts
    WAIT(V.list.nfriends == 1);
    post("/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"request\"}");
    WAIT(V.list.nincoming == 1 && V.list.nfriends == 0);
    assert(act(FRIENDS_DECLINE, "Luz") == FRIENDS_REQUEST_DECLINED);
    WAIT(V.list.nincoming == 0);
    assert(act(FRIENDS_DECLINE, "Luz") == FRIENDS_E_REQUEST_GONE);

    // another account in the settings: its own list, the first one's presence ended; a friend who is online
    post("/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"friends\"}");
    account(g_server, "Luz", "333333", "1");
    WAIT(V.state == FRIENDS_ON && V.loaded && !strcmp(V.name, "Luz") && V.list.nfriends == 1);
    assert(friend_at("Rafa") == 0 && !strcmp(V.list.friends[0].state, "offline"));
    // a PIN that is not the name's: said, and tried again later
    account(g_server, "Luz", "000000", "1");
    WAIT(V.state == FRIENDS_WAITING && V.note == FRIENDS_E_PIN_WRONG);
    account(DEAD, "Luz", "333333", "1");
    WAIT(V.state == FRIENDS_WAITING && V.note == FRIENDS_E_UNREACHABLE);
    account(g_server, "Luz", "333333", "1");
    WAIT(V.state == FRIENDS_ON && V.loaded && V.note == FRIENDS_NOTE_NONE);
    assert(state_has("\"presences\": [\"Luz\"]"));

    online_core_stop();
    assert(friends_threads() == 0 && online_core_threads() == 0);
    friends_view(&V);
    assert(V.state == FRIENDS_OFF && !V.loaded);
    assert(!friends_act(FRIENDS_ADD, "Rafa"));
    char url[200];
    static char out[4096];
    snprintf(url, sizeof url, "%s/test/v1/state", g_server);
    PlatHttpResult h = plat_http("GET", url, NULL, NULL, out, sizeof out, 5000);
    assert(h.status == 200 && strstr(out, "\"presences\": []") != NULL);   // nobody left signed in
    printf("service: no account, no consent, the list, requests both ways, each action, another account, the stop\n");
}

static PolicyView P;
#define WAIT_POLICY(cond)                                                \
    do {                                                                 \
        uint64_t until_ = plat_ms() + 30000;                             \
        while (policy_view(&P), !(cond)) {                               \
            assert(plat_ms() < until_ && "the policy: " #cond);          \
            plat_sleep_ms(5);                                            \
        }                                                                \
    } while (0)

static void test_policy(void) {
    static char text[POLICY_MAX + 1];
    OnlineHost host = {.where = ONLINE_HOST_GAME, .setting_get = h_get, .setting_set = h_set};
    policy_reset();
    assert(!policy_want(g_server, 0));              // no core
    assert(online_core_start(&host));
    assert(!policy_want("", 0) && policy_text(text, sizeof text) == 0);
    assert(policy_want(g_server, 0));
    WAIT_POLICY(P.state != POLICY_LOADING);
    assert(P.state == POLICY_READY && strlen(P.version) == 64 && !P.enforced && !P.truncated && !strcmp(P.server, g_server));
    assert(policy_text(text, sizeof text) == P.len && strstr(text, "# Privacy") == text);
    uint32_t rev = P.rev;
    assert(policy_want(g_server, 0));               // held: not asked again
    policy_view(&P);
    assert(P.rev == rev && P.state == POLICY_READY);
    post("/test/v1/config", "{\"enforce\":true,\"text\":\"# New\\n\\nAnother text.\\n\"}");
    assert(policy_want(g_server, 1));               // asked again: the new text, another version, enforced
    WAIT_POLICY(P.state != POLICY_LOADING);
    assert(P.state == POLICY_READY && P.enforced && policy_text(text, sizeof text) && strstr(text, "# New") == text);
    post("/test/v1/config", "{\"enforce\":false,\"text\":\"# Privacy\\n\\nThe fake server keeps a name and the hash of a PIN.\\n\"}");
    post("/test/v1/config", "{\"legacy\":true}");   // a server that says nothing of privacy: no policy of its own
    assert(policy_want(g_server, 1));
    WAIT_POLICY(P.state != POLICY_LOADING);
    assert(P.state == POLICY_NOT_PUBLISHED && !P.version[0] && policy_text(text, sizeof text) == 0);
    post("/test/v1/config", "{\"legacy\":false}");
    assert(policy_want(DEAD, 0));
    WAIT_POLICY(P.state != POLICY_LOADING);
    assert(P.state == POLICY_UNREACHABLE && policy_text(text, sizeof text) == 0);
    online_core_stop();
    policy_reset();
    policy_view(&P);
    assert(P.state == POLICY_NONE && !P.server[0]);
    printf("policy: the text and its version, asked again, a server that does not answer\n");
}

static void test_players(void) {
    static SeatApiPlayer P1;
    SeatApiPresence rafa, luz;
    assert(seatapi_sign_in(g_server, "Rafa", "222222", &rafa).status == 200);
    assert(seatapi_sign_in(g_server, "Luz", "333333", &luz).status == 200);
    post("/test/v1/friends", "{\"a\":\"Rafa\",\"b\":\"Luz\",\"kind\":\"friends\"}");
    post("/test/v1/avatar", "{\"name\":\"Luz\",\"avatarUrl\":\"https://cdn.discordapp.com/avatars/5/l.png\"}");
    post("/test/v1/activity", "{\"name\":\"Luz\",\"activity\":{\"game\":\"starfoxmp\",\"gameName\":\"Star Fox\","
                              "\"server\":\"https://play.example.net:8001\",\"joinable\":true}}");

    // A friend's: presence, what they play, their list; the friends' names never taken for theirs.
    assert(seatapi_player(g_server, rafa.token, "luz", &P1).status == 200);
    assert(!strcmp(P1.name, "Luz") && !strcmp(P1.relation, "friend") && P1.online == 1 && P1.playing);
    assert(!strcmp(P1.game, "starfoxmp") && !strcmp(P1.game_name, "Star Fox"));
    assert(!strcmp(P1.avatar_url, "https://cdn.discordapp.com/avatars/5/l.png"));
    assert(!strcmp(P1.friends_visibility, "members") && P1.friends_shown && P1.nfriends == 1);
    assert(!strcmp(P1.friends[0].name, "Rafa") && !P1.friends[0].state[0]);

    // Your own: each friend's state and game.
    assert(seatapi_player(g_server, rafa.token, NULL, &P1).status == 200);
    assert(!strcmp(P1.name, "Rafa") && !strcmp(P1.relation, "owner") && !P1.playing && !P1.avatar_url[0]);
    assert(P1.nfriends == 1 && !strcmp(P1.friends[0].name, "Luz") && !strcmp(P1.friends[0].state, "playing"));
    assert(!strcmp(P1.friends[0].game, "starfoxmp") && !strcmp(P1.friends[0].avatar_url, "https://cdn.discordapp.com/avatars/5/l.png"));

    // Only me: the friend no longer sees the list, the owner does.
    assert(seatapi_friends_visibility(g_server, luz.token, "me").status == 200);
    assert(seatapi_player(g_server, rafa.token, "Luz", &P1).status == 200);
    assert(!strcmp(P1.friends_visibility, "me") && !P1.friends_shown && P1.nfriends == 0 && P1.online == 1);
    assert(seatapi_player(g_server, luz.token, "me", &P1).status == 200 && P1.friends_shown && P1.nfriends == 1);
    assert(seatapi_friends_visibility(g_server, luz.token, "members").status == 200);

    // Refused before any call, and by the server.
    SeatApiResult r = seatapi_friends_visibility(g_server, luz.token, "friends");
    assert(r.status == 400 && !strcmp(r.code, "VISIBILITY_INVALID"));
    r = seatapi_player(g_server, rafa.token, "a b", &P1);
    assert(r.status == 400 && !strcmp(r.code, "NAME_INVALID"));
    r = seatapi_player(g_server, rafa.token, "Nobody", &P1);
    assert(r.status == 404 && !strcmp(r.code, "PROFILE_NOT_FOUND") && P1.online == -1 && !P1.name[0]);
    r = seatapi_player(g_server, "not-a-token", "me", &P1);
    assert(r.status == 401 && !strcmp(r.code, "PRESENCE_NOT_FOUND"));
    post("/test/v1/activity", "{\"name\":\"Luz\",\"activity\":null}");
    seatapi_presence_end(g_server, rafa.token);
    seatapi_presence_end(g_server, luz.token);
    printf("players: your own profile, a friend's, who sees a friends list, the refusals\n");
}

int main(int argc, char **argv) {
    if (argc < 2) return fprintf(stderr, "usage: test_friends PORTFILE\n"), 2;
    FILE *f = fopen(argv[1], "r");
    int port = 0;
    if (!f || fscanf(f, "%d", &port) != 1 || port <= 0) return fprintf(stderr, "%s: no port\n", argv[1]), 2;
    fclose(f);
    snprintf(g_server, sizeof g_server, "http://127.0.0.1:%d", port);
    test_notes();
    test_service();
    test_policy();
    test_players();
    printf("test_friends: OK\n");
    return 0;
}
