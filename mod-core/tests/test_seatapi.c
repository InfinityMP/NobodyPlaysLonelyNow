// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The seat server's client: src/seatapi.c. Never a real server: tests/fake_seat.py listens on 127.0.0.1.
//
//   test_seatapi PORTFILE
//
// Parts:
//   - pure: a name, a PIN, a device key, a server's address, the accounts address, a report's body, the kinds of report;
//   - a server with accounts of its own: its status, a registration, the refusals, a seat from its start to its end, the
//     privacy policy and the consent to it, friends and requests, the profile restored and deleted;
//   - a server that trusts an Identity Provider: a seat with a pass addressed to it;
//   - apps and play keys, and players' profiles;
//   - what goes wrong elsewhere (a ban, a seat held already, a broken answer), an older server, the queue, a seat's fresh pass, what
//     a player plays, a report, and Discord: a gamertag chosen and one tied.
#undef NDEBUG
#include "../src/plat.h"
#include "../src/plat_http.h"
#include "../src/seatapi.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define DEAD "http://127.0.0.1:9"   // nothing listens there: a server that does not answer

static char g_server[64];   // the fake seat server: http://127.0.0.1:port

// A call of the fake's own, or any other; its answer.
static const char *fake(const char *method, const char *path, const char *json) {
    static char out[8192];
    char url[200];
    snprintf(url, sizeof url, "%s%s", g_server, path);
    out[0] = 0;
    PlatHttpResult h = plat_http(method, url, NULL, json, out, sizeof out, 5000);
    assert(h.status == 200 || h.status == 204);
    return out;
}
static int calls_say(const char *what, const char *value) {
    char want[120];
    snprintf(want, sizeof want, "\"%s\": \"%s\"", what, value);
    return strstr(fake("GET", "/test/v1/state", NULL), want) != NULL;
}
static int is(const SeatApiResult *r, int status, const char *code) { return r->status == status && !strcmp(r->code, code); }

static void test_pure(void) {
    char out[200];
    assert(seatapi_name_ok("Rafa") && seatapi_name_ok("a_-") && seatapi_name_ok("0123456789abcdef"));
    assert(!seatapi_name_ok(NULL) && !seatapi_name_ok("ab") && !seatapi_name_ok("0123456789abcdefg") && !seatapi_name_ok("a b c"));
    assert(seatapi_pin_ok("012345") && !seatapi_pin_ok("12345") && !seatapi_pin_ok("1234567") && !seatapi_pin_ok("12345a"));
    const char *key = "d.0123abcd.0123456789abcdef0123456789abcdef";
    assert(strlen(key) == SEATAPI_DEVICE_KEY_LEN && seatapi_is_device_key(key) && seatapi_pin_ok(key));
    assert(!seatapi_is_device_key("012345") && !seatapi_is_device_key("d.0123ABCD.0123456789abcdef0123456789abcdef"));

    assert(seatapi_base(" play.example.net/ ", out, sizeof out) && !strcmp(out, "https://play.example.net"));
    assert(seatapi_base("http://127.0.0.1:7000", out, sizeof out) && !strcmp(out, "http://127.0.0.1:7000"));
    assert(!seatapi_base("", out, sizeof out));   // this product has no server of its own

    assert(seatapi_accounts_base("https://play.example.net", "", out, sizeof out) && !strcmp(out, "https://play.example.net") && !seatapi_is_identity(out));
    assert(seatapi_accounts_base("https://play.example.net", "https://play.example.net/", out, sizeof out) && !seatapi_is_identity(out));   // names itself
    assert(seatapi_accounts_base("https://play.example.net", "https://id.example.net", out, sizeof out) && seatapi_is_identity(out));
    char url[200], plain[200];
    assert(seatapi_url(out, "/seat/v1/friends", url, sizeof url) && !strcmp(url, "https://id.example.net/identity/v1/friends"));
    seatapi_untag(out, plain, sizeof plain);
    assert(!strcmp(plain, "https://id.example.net"));
    assert(seatapi_url("https://play.example.net", "/seat/v1/friends", url, sizeof url) && !strcmp(url, "https://play.example.net/seat/v1/friends"));

    assert(seatapi_report_kinds("{\"reportKinds\":[\"voice\",\"camera\"]}") == (SEATAPI_KIND_VOICE | SEATAPI_KIND_CAMERA));
    assert(seatapi_report_kinds("{\"name\":\"voice\"}") == 0);
    char body[400];
    assert(seatapi_report_body(body, sizeof body, "Luz", "hate", "said \"x\"", NULL) && strstr(body, "said \\\"x\\\"") && !strstr(body, "\"kind\""));
    assert(seatapi_report_body(body, sizeof body, "Luz", "other", "", "camera") && strstr(body, "\"kind\":\"camera\""));
    assert(!seatapi_report_body(body, sizeof body, "Luz", "because", "", NULL) && !seatapi_report_body(body, sizeof body, "a b", "hate", "", NULL));
    printf("pure: names, PINs, keys, addresses, a report's body\n");
}

// What went wrong for the player: the same addresses cut out as the server's diag::redact, and a body it takes.
static void test_diag(void) {
    char r[200];
    seatapi_redact("pia: peer 203.0.113.9:5000 joined", r, sizeof r);
    assert(!strcmp(r, "pia: peer <ip> joined"));
    seatapi_redact("at [2001:db8::1]:443 and ::ffff:10.0.0.1", r, sizeof r);
    assert(!strcmp(r, "at <ip> and <ip>"));
    seatapi_redact("fe80::1ff:fe23:4567:890a%eth0", r, sizeof r);
    assert(!strcmp(r, "<ip>%eth0"));
    seatapi_redact("id1.2.3.4 nat_d203.0.113.9 0xa1.2.3.4, ip=1.2.3.4,", r, sizeof r);   // glued to the word before
    assert(!strcmp(r, "i<ip> nat_<ip> 0x<ip>, ip=<ip>,"));
    seatapi_redact("bad2001:db8::1 up", r, sizeof r);
    assert(!strcmp(r, "<ip> up"));
    const char *kept[] = {"18:52:09.862 race 1.9.0 v2.1.3 0xdeadbeef", "error 0x8001 at main+0x1a2b3c", "999.1.1.1 is no address"};
    for (int i = 0; i < 3; i++) {
        seatapi_redact(kept[i], r, sizeof r);
        assert(!strcmp(r, kept[i]));
    }

    static SeatApiDiag d;
    const char *frames[] = {"main+0x10", "main+0x20"};
    const char *lines[] = {"old line", "pia: peer 203.0.113.9 left", "said \"bye\"\x01"};
    seatapi_diag_begin(&d, "comm_error");
    seatapi_diag_str(&d, "error", "0x2b1");
    seatapi_diag_bool(&d, "isHost", 1);
    seatapi_diag_bool(&d, "nextRequest", -1);
    seatapi_diag_num(&d, "raceSecs", 31.5);
    seatapi_diag_int(&d, "suppressed", 2);
    seatapi_diag_str(&d, "lobby", NULL);
    seatapi_diag_strs(&d, "frames", frames, 2);
    seatapi_diag_log(&d, lines, 3);
    const char *j = seatapi_diag_end(&d);
    assert(j && !strcmp(j, "{\"kind\":\"comm_error\",\"error\":\"0x2b1\",\"isHost\":true,\"nextRequest\":null,\"raceSecs\":31.500,"
                           "\"suppressed\":2,\"lobby\":null,\"frames\":[\"main+0x10\",\"main+0x20\"],"
                           "\"log\":[\"old line\",\"pia: peer <ip> left\",\"said \\\"bye\\\"\"]}"));
    assert(d.log_lines == 3);

    // refused: a bad kind, a bad key, a field after the log, too long a list
    seatapi_diag_begin(&d, "Comm Error");
    assert(!seatapi_diag_end(&d));
    seatapi_diag_begin(&d, "x");
    seatapi_diag_str(&d, "bad key", "v");
    assert(!seatapi_diag_end(&d));
    seatapi_diag_begin(&d, "x");
    seatapi_diag_str(&d, "log", "v");
    assert(!seatapi_diag_end(&d));
    seatapi_diag_begin(&d, "x");
    seatapi_diag_log(&d, lines, 1);
    seatapi_diag_str(&d, "late", "v");
    assert(!seatapi_diag_end(&d));
    seatapi_diag_begin(&d, "x");
    const char *many[SEATAPI_DIAG_LIST + 1] = {0};
    seatapi_diag_strs(&d, "frames", many, SEATAPI_DIAG_LIST + 1);
    assert(!seatapi_diag_end(&d));

    // a long log: the newest 40 at most, each cut to 240 characters, and the whole within SEATAPI_DIAG_MAX
    static char big[100][400];
    const char *bl[100];
    for (int i = 0; i < 100; i++) {
        memset(big[i], 'z', 399);
        big[i][399] = 0;
        memcpy(big[i], "L", 1);
        big[i][1] = (char)('0' + i / 10), big[i][2] = (char)('0' + i % 10), big[i][3] = ' ';
        bl[i] = big[i];
    }
    seatapi_diag_begin(&d, "comm_error");
    seatapi_diag_log(&d, bl, 100);
    j = seatapi_diag_end(&d);
    assert(j && strlen(j) < SEATAPI_DIAG_MAX && d.log_lines == SEATAPI_DIAG_LOG_LINES);
    assert(strstr(j, "\"L60 ") && !strstr(j, "\"L59 ") && strstr(j, "\"L99 "));   // the newest 40, in order
    assert(strstr(j, "\"L60 ") < strstr(j, "\"L99 "));
    char cut[260];
    snprintf(cut, sizeof cut, "\"L99 %.236s\"]}", big[99] + 4);   // 240 characters, then the end
    assert(strstr(j, cut));

    // an address across a line's cut is cut out before it; numbers with a dot, and the 31st field refused
    static char across[300];
    memset(across, 'x', SEATAPI_DIAG_LINE_MAX - 5);
    strcpy(across + SEATAPI_DIAG_LINE_MAX - 5, "203.0.113.9 tail");
    const char *al[] = {across};
    seatapi_diag_begin(&d, "x");
    seatapi_diag_num(&d, "neg", -2.0004);
    seatapi_diag_num(&d, "pos", 0.0625);
    seatapi_diag_log(&d, al, 1);
    j = seatapi_diag_end(&d);
    assert(j && !strstr(j, "203.0") && strstr(j, "\"neg\":-2.000,\"pos\":0.063"));
    seatapi_diag_begin(&d, "x");
    for (int i = 0; i <= SEATAPI_DIAG_FIELDS; i++) {
        char k[8];
        snprintf(k, sizeof k, "f%d", i);
        seatapi_diag_int(&d, k, i);
    }
    assert(!seatapi_diag_end(&d));

    SeatApiResult res = seatapi_diag_send(DEAD, "", "k", "{}");
    assert(res.status == 400);
    printf("diag: addresses cut out, a report's body, its limits\n");
}

static void test_server(void) {
    SeatApiStatus st;
    assert(seatapi_status(g_server, &st).status == 200 && !strcmp(st.name, "fake") && !strcmp(st.lobby, "lobby.example:443"));
    assert(st.seats_total == 24 && !st.identity[0] && strlen(st.privacy_version) == 64 && !st.privacy_enforced);
    // the certificate a mod makes its game trust, and a server without one
    assert(st.lobby_ca && strstr(st.lobby_ca, "MIIBC8r+AQIDBAUG") && strstr(st.lobby_ca, "-----END CERTIFICATE-----"));
    free(st.lobby_ca);
    fake("POST", "/test/v1/config", "{\"lobbyCa\":\"\"}");
    assert(seatapi_status(g_server, &st).status == 200 && !st.lobby_ca);
    int ms = -1;
    assert(seatapi_ping(g_server, 5000, &ms).status == 204 && ms >= 0);
    SeatApiResult r = seatapi_status(DEAD, &st);
    assert(r.status == 0 && r.message[0]);

    // a registration, and what the server refuses
    char pin[SEATAPI_PIN_LEN + 1], other[SEATAPI_PIN_LEN + 1];
    SeatApiProfile who;
    assert(seatapi_profile_get(g_server, "Fox", &who).status == 200 && !who.registered && !who.reserved);
    assert(seatapi_register(g_server, "Fox", pin).status == 201 && strlen(pin) == SEATAPI_PIN_LEN && seatapi_pin_ok(pin));
    assert(seatapi_profile_get(g_server, "Fox", &who).status == 200 && who.registered);
    r = seatapi_register(g_server, "Fox", other);
    assert(is(&r, 409, "NAME_REGISTERED"));
    r = seatapi_register(g_server, "admin", other);
    assert(is(&r, 403, "NAME_RESERVED"));
    r = seatapi_register(g_server, "t_limited", other);
    assert(is(&r, 429, "RATE_LIMITED") && r.retry_after == 120);

    // a seat: joined, polled, left
    SeatApiView v;
    r = seatapi_join(g_server, "Fox", strcmp(pin, "000000") ? "000000" : "000001", &v);
    assert(is(&r, 401, "PIN_WRONG"));
    r = seatapi_join(g_server, "Fox", pin, &v);
    assert(r.status == 201 && !strcmp(v.state, "seated") && v.seats_total == 24 && !strncmp(v.ticket, "t1.fake.", 8) && !strcmp(v.ticket_lobby, "lobby.example:443"));
    char id[sizeof v.session_id], key[sizeof v.session_key];
    snprintf(id, sizeof id, "%s", v.session_id), snprintf(key, sizeof key, "%s", v.session_key);
    assert(id[0] && key[0] && seatapi_poll(g_server, id, key, &v).status == 200 && !strcmp(v.state, "seated") && v.next_poll_ms == 20000);
    r = seatapi_poll(g_server, id, "another", &v);
    assert(is(&r, 404, "SESSION_NOT_FOUND"));
    assert(seatapi_leave(g_server, id, key).status == 204);
    r = seatapi_poll(g_server, id, key, &v);
    assert(is(&r, 404, "SESSION_NOT_FOUND"));

    // the privacy policy: read, refused without it, accepted, changed
    static char text[4096];
    SeatApiPrivacy policy;
    SeatApiPresence me;
    fake("POST", "/test/v1/config", "{\"enforce\":true}");
    assert(seatapi_privacy_get(g_server, text, sizeof text, &policy).status == 200 && strstr(text, "# Privacy") == text && policy.enforced && !policy.truncated);
    r = seatapi_join(g_server, "Fox", pin, &v);
    assert(is(&r, 403, "PRIVACY_REQUIRED"));
    assert(seatapi_sign_in(g_server, "fox", pin, &me).status == 200 && !strcmp(me.name, "Fox") && me.privacy_known && !me.privacy_accepted);
    assert(seatapi_privacy_put(g_server, me.token, 1, policy.version).status == 204);
    assert(seatapi_join(g_server, "Fox", pin, &v).status == 201 && seatapi_leave(g_server, v.session_id, v.session_key).status == 204);
    fake("POST", "/test/v1/config", "{\"text\":\"# New\\n\"}");
    r = seatapi_privacy_put(g_server, me.token, 1, policy.version);
    assert(is(&r, 409, "PRIVACY_VERSION"));
    fake("POST", "/test/v1/config", "{\"enforce\":false}");

    // friends: asked, seen from both sides, accepted, ended
    static SeatApiFriends f;
    SeatApiPresence luz;
    char cursor[80];
    assert(seatapi_sign_in(g_server, "Luz", "333333", &luz).status == 200);
    assert(seatapi_friend_request(g_server, me.token, "Luz").status == 201);
    r = seatapi_friend_request(g_server, me.token, "Nobody");
    assert(is(&r, 404, "FRIEND_UNKNOWN"));
    assert(seatapi_friends(g_server, me.token, &f).status == 200 && f.nfriends == 0 && f.noutgoing == 1 && !strcmp(f.outgoing[0].name, "Luz"));
    assert(seatapi_friends(g_server, luz.token, &f).status == 200 && f.nincoming == 1 && !strcmp(f.incoming[0].name, "Fox"));
    assert(seatapi_friend_accept(g_server, luz.token, "Fox").status == 204);
    assert(seatapi_friends_wait(g_server, me.token, "", cursor, sizeof cursor, &f).status == 200 && cursor[0] && f.nfriends == 1 && !strcmp(f.friends[0].state, "online"));
    assert(seatapi_friend_remove(g_server, me.token, "Luz").status == 204);
    assert(seatapi_friends(g_server, me.token, &f).status == 200 && f.nfriends == 0);
    assert(seatapi_presence_end(g_server, me.token).status == 204 && seatapi_presence_end(g_server, luz.token).status == 204);
    r = seatapi_friends(g_server, me.token, &f);
    assert(is(&r, 401, "PRESENCE_NOT_FOUND"));

    // the profile deleted, and back with the PIN its player has
    assert(seatapi_profile_delete(g_server, "Fox", pin).status == 204);
    r = seatapi_sign_in(g_server, "Fox", pin, &me);
    assert(is(&r, 404, "PROFILE_NOT_FOUND"));
    assert(seatapi_restore(g_server, "Fox", pin).status == 201 && seatapi_sign_in(g_server, "Fox", pin, &me).status == 200);
    seatapi_presence_end(g_server, me.token);
    assert(seatapi_profile_delete(g_server, "Fox", pin).status == 204);
    printf("server: its status, a registration, a seat, the privacy policy, friends, a profile deleted and restored\n");
}

static void test_identity(void) {
    char idp[160], json[200], accounts[200], token[SEATAPI_TOKEN_MAX + 1];
    snprintf(idp, sizeof idp, "http://localhost:%s", strrchr(g_server, ':') + 1);   // another address: another identity origin
    snprintf(json, sizeof json, "{\"identity\":\"%s\"}", idp);
    fake("POST", "/test/v1/config", json);
    SeatApiStatus st;
    assert(seatapi_status(g_server, &st).status == 200 && !strcmp(st.identity, idp));
    free(st.lobby_ca);
    assert(seatapi_accounts_base(g_server, st.identity, accounts, sizeof accounts) && seatapi_is_identity(accounts));
    SeatApiView v;
    SeatApiResult r = seatapi_join_account(g_server, accounts, "Rafa", "222222", &v);
    assert(r.status == 201 && !strcmp(v.state, "seated") && calls_say("aud", g_server));   // a pass for this server alone
    assert(strstr(fake("GET", "/test/v1/state", NULL), "\"presences\": []"));                // and that sign-in ended
    seatapi_leave(g_server, v.session_id, v.session_key);
    r = seatapi_identity_token_for(accounts, "Rafa", "222222", g_server, token, sizeof token);
    assert(r.status == 200 && seatapi_join_token(g_server, token, &v).status == 201);
    seatapi_leave(g_server, v.session_id, v.session_key);
    r = seatapi_join_token(g_server, "nplnid1.none.none", &v);
    assert(is(&r, 401, "TOKEN_INVALID"));
    r = seatapi_join_account(g_server, accounts, "Rafa", "000000", &v);
    assert(is(&r, 401, "PIN_WRONG"));
    fake("POST", "/test/v1/config", "{\"identity\":\"\"}");
    printf("identity: a seat with a pass from the Identity Provider that the server names\n");
}

// ---- apps: a sign-in that ends with a play key, tokens that name their game, a launcher's keys for its games
#define DOCK "app_dock_0123456789abcdef01234567"

static void test_apps(void) {
    char id[180], token[SEATAPI_TOKEN_MAX + 1];
    const char *aud = "https://play.example.net";
    snprintf(id, sizeof id, "http://localhost:%s" SEATAPI_IDENTITY_TAG, strrchr(g_server, ':') + 1);
    SeatApiSignin b;
    SeatApiSigninState st;
    SeatApiPresence dock, game;
    SeatApiPlayKey k;
    SeatApiResult r;

    static const char *const bad[] = {NULL, "", "app_dock", "app__0123456789abcdef01234567", "app_dock_0123456789ABCDEF01234567", "secret_dock_0123456789abcdef01234567",
                                      "app_do\"ck_0123456789abcdef01234567", "app_dock_0123456789abcdef012345678", "app_abcdefghijklmnopqrstuvwxy_0123456789abcdef01234567",
                                      "app_ab_0123456789abcdef01234567", "app_a-1_0123456789abcdef01234567", "app_Dock_0123456789abcdef01234567"};
    for (size_t i = 0; i < sizeof bad / sizeof *bad; i++) {
        assert(!seatapi_app_key_ok(bad[i]));
        r = seatapi_signin_begin_app(id, "PC", bad[i], &b);
        assert(is(&r, 400, "APP_KEY_INVALID"));
    }
    assert(seatapi_app_key_ok(DOCK) && seatapi_app_key_ok("app_abcdefghijklmnopqrstuvwx_0123456789abcdef01234567") && seatapi_app_key_ok("app_ab1_0123456789abcdef01234567"));

    // no apps there: the key is no matter, the page is its own, the key is the device's; tokens name nothing
    fake("POST", "/test/v1/config", "{\"discord\":true}");
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(r.status == 200 && !strncmp(b.url, "http://localhost:", 17));
    fake("POST", "/test/v1/discord", "{\"as\":\"Rafa\"}");
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_DONE && !st.only_plays && seatapi_is_device_key(st.secret));
    r = seatapi_sign_in(id, "Rafa", st.secret, &dock);
    assert(r.status == 200 && !dock.apps && !dock.only_plays && !dock.only_game[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", DOCK, aud, token, sizeof token);
    assert(r.status == 200 && token[0] && calls_say("game", "") && calls_say("appKey", ""));

    // an answer that is too long is none: cut, it would be another key, PIN, name or page
    SeatApiSigninState cut;
    char body[160];
    static const char *const longer[] = {"\"pin\":\"1234567\"", "\"playKey\":\"d.0123abcd.0123456789abcdef0123456789abcdef0\"",
                                         "\"deviceKey\":\"d.0123abcd.0123456789abcdef0123456789abcdef0\""};
    assert(seatapi_signin_parse("{\"state\":\"done\",\"name\":\"Rafa\",\"pin\":\"123456\"}", &cut) && !strcmp(cut.secret, "123456"));
    assert(!seatapi_signin_parse("{\"state\":\"done\",\"name\":\"Rafa567890123456789\",\"pin\":\"123456\"}", &cut));
    for (size_t i = 0; i < sizeof longer / sizeof *longer; i++) {
        snprintf(body, sizeof body, "{\"state\":\"done\",\"name\":\"Rafa\",%s}", longer[i]);
        assert(!seatapi_signin_parse(body, &cut) && !cut.secret[0]);
    }
    char page[400] = "{\"apps\":\"https://play.example.net/";
    memset(page + strlen(page), 'a', 300);
    snprintf(page + strlen(page), 4, "\"}");
    fake("POST", "/test/v1/config", page);
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(is(&r, 0, "BAD_ANSWER") && !b.url[0]);

    // with apps, the page is on the network's site, and nowhere that a browser shouldn't go
    static const char *const nowhere[] = {"file:///C:", "javascript:alert(1)//", "https://a b", "https://", "https:///x", "https://play.example.net@elsewhere.example",
                                          "HTTPS:play.example.net", "https://a<b"};
    for (size_t i = 0; i < sizeof nowhere / sizeof *nowhere; i++) {
        char json[100];
        snprintf(json, sizeof json, "{\"apps\":\"%s\"}", nowhere[i]);
        fake("POST", "/test/v1/config", json);
        r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
        assert(is(&r, 0, "BAD_ANSWER") && !b.url[0]);
    }
    fake("POST", "/test/v1/config", "{\"apps\":\"https://play.example.net\"}");
    r = seatapi_signin_begin_app(id, "Handheld", "app_gone_0123456789abcdef01234567", &b);
    assert(is(&r, 403, "APP_KEY_ENDED"));
    r = seatapi_signin_begin(id, "Handheld", &b);
    assert(r.status == 200 && !strncmp(b.url, "http://localhost:", 17));   // no app's: as ever
    r = seatapi_signin_begin_app(id, "Handheld", NULL, &b);
    assert(is(&r, 400, "APP_KEY_INVALID"));   // this product has no key
    r = seatapi_signin_begin_app(id, "Handheld", DOCK, &b);
    assert(r.status == 200 && !strncmp(b.url, "https://play.example.net/authorize?code=", 40) && strlen(b.code) == 9);
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_WAITING);
    fake("POST", "/test/v1/discord", "{\"as\":\"Rafa\"}");
    r = seatapi_signin_poll(id, b.poll_token, &st);
    assert(r.status == 200 && st.state == SEATAPI_SIGNIN_DONE && st.only_plays && !strcmp(st.name, "Rafa") && !st.pin[0] && !st.created);
    r = seatapi_sign_in(id, st.name, st.secret, &dock);
    assert(r.status == 200 && dock.apps && dock.only_plays && !dock.only_game[0] && !dock.keeps_friends);

    // a token names a game, this one unless told another, and whose copy asks
    r = seatapi_identity_token(id, dock.token, aud, token, sizeof token);
    assert(is(&r, 403, "APP_REQUIRED") && !token[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", DOCK, aud, token, sizeof token);
    assert(r.status == 200 && token[0] && calls_say("game", "somegame") && calls_say("appKey", DOCK));
    r = seatapi_identity_token_as(id, &dock, "some\"game", DOCK, aud, token, sizeof token);
    assert(is(&r, 400, "GAME_INVALID"));
    r = seatapi_identity_token_as(id, &dock, "somegame", "app_gone_0123456789abcdef01234567", aud, token, sizeof token);
    assert(is(&r, 403, "APP_KEY_ENDED") && !token[0]);
    r = seatapi_identity_token_as(id, &dock, "somegame", "dock", aud, token, sizeof token);
    assert(is(&r, 400, "APP_KEY_INVALID"));
    r = seatapi_identity_token_for(id, "Rafa", "222222", aud, token, sizeof token);
    assert(r.status == 200 && calls_say("game", NPLN_PRODUCT_GAME) && calls_say("appKey", ""));

    // the launcher gives a game a key of its own: it plays that game, and makes none itself
    r = seatapi_play_key(id, dock.token, NULL, &k);
    assert(is(&r, 400, "GAME_INVALID"));
    SeatApiPlayKey first, none;
    r = seatapi_play_key(id, dock.token, "nobodys", &none);
    assert(is(&r, 403, "APP_UNKNOWN") && !none.id[0]);
    r = seatapi_play_key(id, dock.token, "somegame", &first);
    assert(r.status == 201);
    r = seatapi_play_key(id, dock.token, "somegame", &k);
    assert(r.status == 201 && seatapi_is_device_key(k.key) && strlen(k.id) == 8 && strcmp(k.key, st.secret));
    r = seatapi_sign_in(id, "Rafa", first.key, &game);
    assert(is(&r, 401, "PIN_WRONG"));   // one for each game: the last
    r = seatapi_sign_in(id, "Rafa", k.key, &game);
    assert(r.status == 200 && game.apps && game.only_plays && !strcmp(game.only_game, "somegame") && game.keeps_friends);
    fake("POST", "/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"friends\"}");
    r = seatapi_friend_remove(id, game.token, "Luz");
    assert(is(&r, 403, "KEY_LIMITED"));       // a game removes no friend ...
    r = seatapi_friend_remove(id, dock.token, "Luz");
    assert(r.status == 204);                  // ... and the launcher does
    fake("POST", "/test/v1/friends", "{\"a\":\"Luz\",\"b\":\"Rafa\",\"kind\":\"request\"}");
    r = seatapi_friend_remove(id, game.token, "Luz");
    assert(r.status == 204);
    r = seatapi_identity_token_as(id, &game, NULL, NULL, aud, token, sizeof token);
    assert(r.status == 200 && calls_say("game", "somegame"));
    r = seatapi_identity_token_as(id, &game, "othergame", NULL, aud, token, sizeof token);
    assert(is(&r, 403, "KEY_LIMITED"));
    r = seatapi_play_key(id, game.token, "somegame", &none);
    assert(is(&r, 403, "KEY_LIMITED") && !none.key[0]);
    char own[9] = "";
    memcpy(own, st.secret + 2, 8);   // the launcher's own
    r = seatapi_play_key_end(id, game.token, own);
    assert(is(&r, 403, "KEY_LIMITED"));
    r = seatapi_play_key_end(id, dock.token, "../../x");
    assert(is(&r, 404, "KEY_NOT_FOUND"));
    r = seatapi_play_key_end(id, dock.token, k.id);
    assert(r.status == 204);
    r = seatapi_play_key_end(id, dock.token, k.id);
    assert(is(&r, 404, "KEY_NOT_FOUND"));
    r = seatapi_sign_in(id, "Rafa", k.key, &game);
    assert(is(&r, 401, "PIN_WRONG"));
    fake("POST", "/test/v1/config", "{\"apps\":\"\",\"discord\":false}");
    printf("apps: a sign-in with a play key, passes that name their game, a launcher's keys for its games\n");
}

// ---- what goes wrong, and the calls that a game makes less often
static void test_rest(void) {
    SeatApiView v;
    SeatApiPresence me;
    char pin[SEATAPI_PIN_LEN + 1], got[SEATAPI_PIN_LEN + 1], token[200];
    SeatApiResult r = seatapi_register(g_server, "t_banned", pin);
    assert(is(&r, 403, "BANNED") && !pin[0]);
    r = seatapi_register(g_server, "t_broken", pin);
    assert(is(&r, 500, "REGISTRY_ERROR"));
    r = seatapi_register(g_server, "t_refused", pin);
    assert(is(&r, 400, "REQUEST_INVALID") && r.message[0]);
    r = seatapi_register(g_server, "t_garbage", pin);   // something else on that address
    assert(r.status != 201 && !pin[0]);
    r = seatapi_join(g_server, "t_inuse", "555555", &v);
    assert(is(&r, 409, "NAME_TAKEN") && !v.session_id[0]);
    r = seatapi_sign_in(g_server, "t_banned", "555555", &me);
    assert(is(&r, 403, "BANNED") && !me.token[0]);
    r = seatapi_restore(g_server, "t_lapsed", "555555");   // somebody took the name meanwhile
    assert(is(&r, 409, "NAME_REGISTERED"));
    r = seatapi_register_with(g_server, "Mia", "12", got);
    assert(is(&r, 400, "NAME_INVALID"));
    assert(seatapi_register_with(g_server, "Mia", "121212", got).status == 201 && !strcmp(got, "121212"));
    r = seatapi_profile_delete(g_server, "Mia", "000000");
    assert(is(&r, 403, "PIN_WRONG"));
    assert(seatapi_profile_delete(g_server, "Mia", "121212").status == 204);
    assert(seatapi_presence(g_server, "Rafa", "222222", token, sizeof token).status == 200 && token[0]);
    seatapi_presence_end(g_server, token);
    assert(!seatapi_retired("https://play.example.net") && !seatapi_retired(NULL));   // this product never moved

    // a server of before the privacy policy: it has none, and takes nobody's consent
    static char text[4096];
    SeatApiPrivacy policy;
    SeatApiStatus st;
    fake("POST", "/test/v1/config", "{\"legacy\":true}");
    assert(seatapi_status(g_server, &st).status == 200 && !st.privacy_version[0] && !st.privacy_enforced);
    free(st.lobby_ca);
    assert(seatapi_privacy_get(g_server, text, sizeof text, &policy).status == 404);
    assert(seatapi_sign_in(g_server, "Rafa", "222222", &me).status == 200 && !me.privacy_known);
    seatapi_presence_end(g_server, me.token);
    fake("POST", "/test/v1/config", "{\"legacy\":false}");

    // in line for a seat; and the mod says its version, when it is one, and what it runs on, when that has a number
    seatapi_set_mod_version("1.2.3-rc.1");
    seatapi_set_platform(SEATAPI_PS5);
    fake("POST", "/test/v1/config", "{\"queue\":3}");
    assert(seatapi_join(g_server, "Rafa", "222222", &v).status == 201 && !strcmp(v.state, "queued") && v.position == 3 && !v.ticket[0] && v.next_poll_ms == 5000);
    assert(calls_say("modVersion", "1.2.3-rc.1") && calls_say("platform", "3"));
    char id[sizeof v.session_id], key[sizeof v.session_key];
    snprintf(id, sizeof id, "%s", v.session_id), snprintf(key, sizeof key, "%s", v.session_key);
    fake("POST", "/test/v1/config", "{\"queue\":0}");
    assert(seatapi_poll(g_server, id, key, &v).status == 200 && !strcmp(v.state, "seated") && v.ticket[0]);
    seatapi_leave(g_server, id, key);
    seatapi_set_mod_version("1.2\"3");
    assert(seatapi_join(g_server, "Rafa", "222222", &v).status == 201 && calls_say("modVersion", "") && calls_say("platform", "3"));
    seatapi_set_platform(9);

    // a fresh pass for the seat, and what the player plays
    char idp[160], pass[SEATAPI_TOKEN_MAX + 1];
    snprintf(idp, sizeof idp, "http://localhost:%s" SEATAPI_IDENTITY_TAG, strrchr(g_server, ':') + 1);
    assert(seatapi_identity_token_for(idp, "Rafa", "222222", g_server, pass, sizeof pass).status == 200);
    assert(seatapi_session_identity(g_server, v.session_id, v.session_key, pass).status == 204);
    r = seatapi_session_identity(g_server, v.session_id, v.session_key, "nplnid1.none.none");
    assert(is(&r, 401, "TOKEN_INVALID"));
    r = seatapi_session_identity(g_server, v.session_id, "another", pass);
    assert(is(&r, 404, "SESSION_NOT_FOUND"));
    seatapi_leave(g_server, v.session_id, v.session_key);
    assert(seatapi_join_token(g_server, pass, &v).status == 201 && calls_say("platform", ""));
    seatapi_leave(g_server, v.session_id, v.session_key);
    seatapi_set_platform(SEATAPI_SWITCH);
    assert(seatapi_join_token(g_server, pass, &v).status == 201 && calls_say("platform", "2"));
    seatapi_leave(g_server, v.session_id, v.session_key);
    seatapi_set_platform(0);
    assert(seatapi_sign_in(idp, "Rafa", "222222", &me).status == 200);
    assert(seatapi_activity(idp, me.token, "somegame", "https://play.example.net", 1).status == 204);
    assert(calls_say("activity", "somegame https://play.example.net True"));
    r = seatapi_activity(idp, me.token, "Some Game", "https://play.example.net", 1);
    assert(is(&r, 400, "ACTIVITY_INVALID"));
    assert(seatapi_activity(idp, me.token, NULL, NULL, 0).status == 204 && calls_say("activity", ""));

    // a report: one at a time, seen, withdrawn
    SeatApiReport report;
    int has = 1;
    assert(seatapi_report_get(g_server, me.token, &report, &has).status == 200 && !has);
    r = seatapi_report_file(g_server, me.token, "Nobody", "hate", "", NULL, &report);
    assert(is(&r, 404, "REPORT_UNKNOWN"));
    assert(seatapi_report_file(g_server, me.token, "Luz", "hate", "said \"x\"", "camera", &report).status == 201);
    assert(!strcmp(report.reported, "Luz") && !strcmp(report.reason, "hate") && !strcmp(report.kind, "camera") && !strcmp(report.status, "open"));
    r = seatapi_report_file(g_server, me.token, "Luz", "other", "", NULL, &report);
    assert(is(&r, 409, "REPORT_ACTIVE"));
    assert(seatapi_report_get(g_server, me.token, &report, &has).status == 200 && has && !strcmp(report.reported, "Luz"));
    assert(seatapi_report_withdraw(g_server, me.token).status == 204);
    r = seatapi_report_withdraw(g_server, me.token);
    assert(is(&r, 404, "REPORT_NOT_FOUND"));
    seatapi_presence_end(idp, me.token);

    // Discord: a new player chooses a gamertag; one made with a PIN is tied, once
    SeatApiSignin b;
    SeatApiSigninState s;
    fake("POST", "/test/v1/config", "{\"discord\":true}");
    assert(seatapi_signin_begin(idp, "PC", &b).status == 200);
    fake("POST", "/test/v1/discord", "{\"username\":\"nova\"}");
    assert(seatapi_signin_poll(idp, b.poll_token, &s).status == 200 && s.state == SEATAPI_SIGNIN_CHOOSE && !strcmp(s.suggested, "nova"));
    r = seatapi_signin_finish(idp, b.poll_token, "Luz", &s);
    assert(is(&r, 409, "NAME_REGISTERED"));   // and it may choose again
    assert(seatapi_signin_finish(idp, b.poll_token, "Nova", &s).status == 200 && s.state == SEATAPI_SIGNIN_DONE && s.created);
    assert(!strcmp(s.name, "Nova") && strlen(s.pin) == SEATAPI_PIN_LEN && !strcmp(s.secret, s.pin));
    snprintf(pin, sizeof pin, "%s", s.pin);
    r = seatapi_signin_begin_link(idp, "PC", "Nova", strcmp(pin, "000000") ? "000000" : "000001", &b);
    assert(is(&r, 401, "PIN_WRONG"));
    assert(seatapi_signin_begin_link(idp, "PC", "Nova", pin, &b).status == 200);
    fake("POST", "/test/v1/discord", "{\"as\":\"Rafa\"}");   // that Discord account has another
    assert(seatapi_signin_poll(idp, b.poll_token, &s).status == 200 && s.state == SEATAPI_SIGNIN_FAILED && !strcmp(s.code, "DISCORD_HAS_GAMERTAG") && !strcmp(s.gamertag, "Rafa"));
    assert(seatapi_signin_begin_link(idp, "PC", "Nova", pin, &b).status == 200);
    fake("POST", "/test/v1/discord", "{\"as\":\"Nova\"}");
    assert(seatapi_signin_poll(idp, b.poll_token, &s).status == 200 && s.state == SEATAPI_SIGNIN_DONE && s.linked && !s.secret[0]);
    r = seatapi_signin_begin_link(idp, "PC", "Nova", pin, &b);
    assert(is(&r, 409, "GAMERTAG_HAS_DISCORD"));
    fake("POST", "/test/v1/config", "{\"discord\":false}");
    assert(seatapi_profile_delete(g_server, "Nova", pin).status == 204);
    printf("the rest: refusals, an older server, the queue, a fresh pass, an activity, a report, Discord\n");
}

// ---- players' profiles
static void test_players(void) {
    static SeatApiPlayer P1;
    SeatApiPresence rafa, luz;
    assert(seatapi_sign_in(g_server, "Rafa", "222222", &rafa).status == 200);
    assert(seatapi_sign_in(g_server, "Luz", "333333", &luz).status == 200);
    fake("POST", "/test/v1/friends", "{\"a\":\"Rafa\",\"b\":\"Luz\",\"kind\":\"friends\"}");
    fake("POST", "/test/v1/avatar", "{\"name\":\"Luz\",\"avatarUrl\":\"https://cdn.discordapp.com/avatars/5/l.png\"}");
    fake("POST", "/test/v1/activity", "{\"name\":\"Luz\",\"activity\":{\"game\":\"starfoxmp\",\"gameName\":\"Star Fox\","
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
    fake("POST", "/test/v1/activity", "{\"name\":\"Luz\",\"activity\":null}");
    seatapi_presence_end(g_server, rafa.token);
    seatapi_presence_end(g_server, luz.token);
    printf("players: your own profile, a friend's, who sees a friends list, the refusals\n");
}

int main(int argc, char **argv) {
    if (argc < 2) return fprintf(stderr, "usage: test_seatapi PORTFILE\n"), 2;
    FILE *f = fopen(argv[1], "r");
    int port = 0;
    if (!f || fscanf(f, "%d", &port) != 1 || port <= 0) return fprintf(stderr, "%s: no port\n", argv[1]), 2;
    fclose(f);
    snprintf(g_server, sizeof g_server, "http://127.0.0.1:%d", port);
    test_pure();
    test_diag();
    test_server();
    test_identity();
    test_apps();
    test_players();
    test_rest();
    printf("test_seatapi: OK\n");
    return 0;
}
