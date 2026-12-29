// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/seatapi.c).
// The seat server's API called directly (seatapi.h).
#include "seatapi.h"

#include "plat.h"   // the clocks only (inline)
#include "plat_http.h"

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static volatile int g_timeout_ms = 10000;

void seatapi_set_timeout_ms(int ms) { g_timeout_ms = ms > 0 ? ms : 10000; }

static char g_mod_version[32];

void seatapi_set_mod_version(const char *version) {
    size_t n = version ? strlen(version) : 0;
    g_mod_version[0] = 0;
    if (!n || n >= sizeof g_mod_version) return;
    for (size_t i = 0; i < n; i++)
        if (!isalnum((unsigned char)version[i]) && !strchr(".+-", version[i])) return;
    memcpy(g_mod_version, version, n + 1);
}

static int g_platform;

// What a player plays on, or 0 for a number that is none of them.
static int platform_of(long long said) { return said >= SEATAPI_PC && said <= SEATAPI_PS5 ? (int)said : 0; }

void seatapi_set_platform(int platform) { g_platform = platform_of(platform); }

// ,"modVersion":"...","platform":3 for a join's body, each only when it was set.
static const char *mod_fields(char *out, size_t cap) {
    char on[24] = "";
    if (g_platform) snprintf(on, sizeof on, ",\"platform\":%d", g_platform);
    snprintf(out, cap, "%s%s%s%s", g_mod_version[0] ? ",\"modVersion\":\"" : "", g_mod_version, g_mod_version[0] ? "\"" : "", on);
    return out;
}

int seatapi_name_ok(const char *name) {
    size_t n = name ? strlen(name) : 0;
    if (n < 3 || n > SEATAPI_NAME_MAX) return 0;
    for (size_t i = 0; i < n; i++)
        if (!isalnum((unsigned char)name[i]) && name[i] != '_' && name[i] != '-') return 0;
    return 1;
}

static int six_digits(const char *pin) {
    if (!pin || strlen(pin) != SEATAPI_PIN_LEN) return 0;
    for (int i = 0; i < SEATAPI_PIN_LEN; i++)
        if (!isdigit((unsigned char)pin[i])) return 0;
    return 1;
}

static int lower_hex(const char *s, int n) {
    for (int i = 0; i < n; i++)
        if (!isdigit((unsigned char)s[i]) && !(s[i] >= 'a' && s[i] <= 'f')) return 0;
    return 1;
}

int seatapi_is_device_key(const char *pin) {
    return pin && strlen(pin) == SEATAPI_DEVICE_KEY_LEN && pin[0] == 'd' && pin[1] == '.' && pin[10] == '.' &&
           lower_hex(pin + 2, 8) && lower_hex(pin + 11, 32);
}

int seatapi_pin_ok(const char *pin) { return six_digits(pin) || seatapi_is_device_key(pin); }

int seatapi_retired(const char *setting) {
    if (!setting || !SEATAPI_RETIRED_SERVER[0]) return 0;
    const char *s = setting;
    while (*s == ' ' || *s == '\t') s++;
    size_t n = strlen(s);
    while (n && (s[n - 1] == ' ' || s[n - 1] == '\t' || s[n - 1] == '/')) n--;
    if (!n) return 0;
    for (const char *r = SEATAPI_RETIRED_SERVER; *r; r += *r == ',') {
        size_t m = strcspn(r, ","), i = 0;
        if (m == n)
            while (i < n && tolower((unsigned char)s[i]) == r[i]) i++;
        if (m == n && i == n) return 1;
        r += m;
    }
    return 0;
}

void seatapi_retired_first(char *out, size_t cap) {
    if (cap) snprintf(out, cap, "%.*s", (int)strcspn(SEATAPI_RETIRED_SERVER, ","), SEATAPI_RETIRED_SERVER);
}

int seatapi_base(const char *setting, char *out, size_t cap) {
    const char *s = setting && *setting && !seatapi_retired(setting) ? setting : SEATAPI_DEFAULT_SERVER;
    while (*s == ' ' || *s == '\t') s++;
    size_t n = strlen(s);
    while (n && (s[n - 1] == ' ' || s[n - 1] == '\t' || s[n - 1] == '/')) n--;
    if (!n) return 0;
    for (size_t i = 0; i < n; i++)
        if ((unsigned char)s[i] <= ' ' || s[i] == '"' || s[i] == '\\') return 0;
    int has_scheme = (n > 7 && !strncmp(s, "http://", 7)) || (n > 8 && !strncmp(s, "https://", 8));
    int w = snprintf(out, cap, "%s%.*s", has_scheme ? "" : "https://", (int)n, s);
    return w > 0 && (size_t)w < cap;
}

// ---- the accounts address
static const char *tag_of(const char *base) {
    size_t n = base ? strlen(base) : 0, t = sizeof SEATAPI_IDENTITY_TAG - 1;
    return n > t && !strcmp(base + n - t, SEATAPI_IDENTITY_TAG) ? base + n - t : NULL;
}

int seatapi_is_identity(const char *base) { return tag_of(base) != NULL; }

void seatapi_untag(const char *base, char *out, size_t cap) {
    if (!cap) return;
    const char *t = tag_of(base);
    snprintf(out, cap, "%.*s", (int)(t ? (size_t)(t - base) : base ? strlen(base) : 0), base ? base : "");
}

int seatapi_accounts_base(const char *server, const char *identity, char *out, size_t cap) {
    char own[300], id[300];
    if (!cap) return 0;
    out[0] = 0;
    if (!seatapi_base(server, own, sizeof own)) return 0;
    // An Identity Provider is never the default server: an empty identity is the server's own accounts.
    int remote = identity && *identity && seatapi_base(identity, id, sizeof id) && strcmp(id, own);
    int w = remote ? snprintf(out, cap, "%s%s", id, SEATAPI_IDENTITY_TAG) : snprintf(out, cap, "%s", own);
    if (w <= 0 || (size_t)w >= cap) return out[0] = 0, 0;
    return 1;
}

// ---- JSON
// The byte after "key": and its spaces, or NULL.
static const char *value_of(const char *body, const char *key) {
    if (!body) return NULL;
    char pat[64];
    snprintf(pat, sizeof pat, "\"%s\"", key);
    for (const char *p = strstr(body, pat); p; p = strstr(p + 1, pat)) {
        const char *q = p + strlen(pat);
        while (*q == ' ' || *q == '\n' || *q == '\r' || *q == '\t') q++;
        if (*q != ':') continue;   // the same text as a value, not a key
        q++;
        while (*q == ' ' || *q == '\n' || *q == '\r' || *q == '\t') q++;
        return q;
    }
    return NULL;
}

int seatapi_json_str(const char *body, const char *key, char *out, size_t cap) {
    const char *p = value_of(body, key);
    if (!p || *p != '"' || !cap) return 0;
    size_t k = 0;
    for (p++; *p && *p != '"'; p++) {
        char c = *p;
        if (c == '\\' && p[1]) {
            c = *++p;
            if (c == 'n') c = '\n';
            else if (c == 'r') c = '\r';
            else if (c == 't') c = '\t';
            else if (c == 'u' && isxdigit((unsigned char)p[1]) && isxdigit((unsigned char)p[2]) &&
                     isxdigit((unsigned char)p[3]) && isxdigit((unsigned char)p[4])) {
                char hex[5] = {p[1], p[2], p[3], p[4], 0};
                long v = strtol(hex, NULL, 16);
                c = v < 0x80 ? (char)v : '?';   // the server's values are ASCII
                p += 4;
            }
        }
        if (k + 1 < cap) out[k++] = c;
    }
    out[k] = 0;
    return *p == '"';
}

// What held a PIN or a key, zeroed before it goes. (A plain memset of what nobody reads again, a compiler may leave out.)
static void wipe(void *p, size_t n) {
    for (volatile unsigned char *b = p; n--; b++) *b = 0;
}

// The string of key when all of it fits, else "" and 0: a key, a name or an address that lost its end is another one.
static int whole(const char *body, const char *key, char *out, size_t cap) {
    char t[512];
    int ok = cap < sizeof t && seatapi_json_str(body, key, t, cap + 1) && strlen(t) < cap;
    size_t n = ok ? strlen(t) : 0;
    memcpy(out, t, n);
    out[n] = 0;
    wipe(t, sizeof t);
    return ok;
}

int seatapi_json_int(const char *body, const char *key, long long *out) {
    const char *p = value_of(body, key);
    if (!p || !(*p == '-' || isdigit((unsigned char)*p))) return 0;
    *out = strtoll(p, NULL, 10);
    return 1;
}

int seatapi_json_bool(const char *body, const char *key, int *out) {
    const char *p = value_of(body, key);
    if (!p) return 0;
    if (!strncmp(p, "true", 4)) *out = 1;
    else if (!strncmp(p, "false", 5)) *out = 0;
    else return 0;
    return 1;
}

int seatapi_json_span(const char *body, const char *key, const char **begin, const char **end) {
    const char *p = value_of(body, key);
    if (!p || (*p != '[' && *p != '{')) return 0;
    int depth = 0, in_str = 0;
    for (const char *q = p; *q; q++) {
        if (in_str) {
            if (*q == '\\' && q[1]) q++;
            else if (*q == '"') in_str = 0;
        } else if (*q == '"') {
            in_str = 1;
        } else if (*q == '[' || *q == '{') {
            depth++;
        } else if ((*q == ']' || *q == '}') && --depth == 0) {
            *begin = p;
            *end = q + 1;
            return 1;
        }
    }
    return 0;
}

// ---- calls
int seatapi_url(const char *base, const char *path, char *out, size_t cap) {
    if (!cap) return 0;
    const char *tag = tag_of(base);
    int w;
    if (tag && !strncmp(path, "/seat/v1/", 9))   // an Identity Provider: the same account routes under its prefix
        w = snprintf(out, cap, "%.*s/identity/v1/%s", (int)(tag - base), base, path + 9);
    else w = snprintf(out, cap, "%.*s%s", (int)(tag ? (size_t)(tag - base) : strlen(base)), base, path);
    if (w <= 0 || (size_t)w >= cap) return out[0] = 0, 0;
    return 1;
}

static SeatApiResult call_t(const char *method, const char *base, const char *path, const char *bearer,
                            const char *json, char *out, size_t cap, int timeout_ms) {
    char url[600];
    seatapi_url(base, path, url, sizeof url);
    PlatHttpResult h = plat_http(method, url, bearer, json, out, cap, timeout_ms);
    SeatApiResult r = {0};
    r.status = h.status;
    r.retry_after = h.retry_after;
    if (!h.status) {
        snprintf(r.code, sizeof r.code, "OFFLINE");
        snprintf(r.message, sizeof r.message, "%s", plat_http_error()[0] ? plat_http_error() : "no answer");
    } else if (h.status >= 400) {
        const char *b, *e;
        char err[400] = "";
        if (seatapi_json_span(out, "error", &b, &e) && (size_t)(e - b) < sizeof err) memcpy(err, b, (size_t)(e - b));
        if (!seatapi_json_str(err, "code", r.code, sizeof r.code)) snprintf(r.code, sizeof r.code, "HTTP_%d", h.status);
        if (!seatapi_json_str(err, "message", r.message, sizeof r.message))
            snprintf(r.message, sizeof r.message, "HTTP %d", h.status);
    }
    return r;
}

static SeatApiResult call(const char *method, const char *base, const char *path, const char *bearer,
                          const char *json, char *out, size_t cap) {
    return call_t(method, base, path, bearer, json, out, cap, g_timeout_ms);
}

SeatApiResult seatapi_register_with(const char *base, const char *name, const char *pin, char got[SEATAPI_PIN_LEN + 1]) {
    char json[96], out[1024];
    got[0] = 0;
    if (!seatapi_name_ok(name) || (pin && !six_digits(pin))) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _"};
        if (pin) snprintf(r.message, sizeof r.message, "3-16 letters, digits, - or _, and a 6-digit PIN");
        return r;
    }
    if (pin) snprintf(json, sizeof json, "{\"name\":\"%s\",\"pin\":\"%s\"}", name, pin);
    else snprintf(json, sizeof json, "{\"name\":\"%s\"}", name);
    SeatApiResult r = call("POST", base, "/seat/v1/profiles", NULL, json, out, sizeof out);
    int pin_ok = r.status == 201 && whole(out, "pin", got, SEATAPI_PIN_LEN + 1) && six_digits(got);
    wipe(json, sizeof json), wipe(out, sizeof out);
    if (r.status == 201 && !pin_ok) {
        got[0] = 0;
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the server's answer has no PIN");
    }
    return r;
}

SeatApiResult seatapi_register(const char *base, const char *name, char pin[SEATAPI_PIN_LEN + 1]) {
    return seatapi_register_with(base, name, NULL, pin);
}

SeatApiResult seatapi_profile_get(const char *base, const char *name, SeatApiProfile *p) {
    char path[96], out[512];
    memset(p, 0, sizeof *p);
    if (!seatapi_name_ok(name)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _"};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/profiles/%s", name);
    SeatApiResult r = call("GET", base, path, NULL, NULL, out, sizeof out);
    if (r.status != 200) return r;
    if (!seatapi_json_bool(out, "registered", &p->registered)) {
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the server's answer does not say whether the name is registered");
    }
    seatapi_json_bool(out, "reserved", &p->reserved);
    return r;
}

SeatApiResult seatapi_restore(const char *base, const char *name, const char *pin) {
    char json[96], out[1024];
    if (!seatapi_name_ok(name) || !six_digits(pin)) {   // a device key never registers: it is no PIN
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _, and a 6-digit PIN"};
        return r;
    }
    snprintf(json, sizeof json, "{\"name\":\"%s\",\"pin\":\"%s\"}", name, pin);
    SeatApiResult r = call("POST", base, "/seat/v1/profiles", NULL, json, out, sizeof out);   // (seatd.c: the answer's PIN is not read)
    wipe(json, sizeof json), wipe(out, sizeof out);
    return r;
}

// A policy version as the server makes it (hex), short enough for the struct: it goes back into a JSON body.
static int version_ok(const char *v) {
    size_t n = v ? strlen(v) : 0;
    if (!n || n > SEATAPI_PRIVACY_VERSION_MAX) return 0;
    for (size_t i = 0; i < n; i++)
        if (!isxdigit((unsigned char)v[i])) return 0;
    return 1;
}

SeatApiResult seatapi_status(const char *base, SeatApiStatus *s) {
    enum { CAP = 24576 };   // lobbyCa is at most 16 KiB of PEM
    memset(s, 0, sizeof *s);
    char *out = malloc(CAP);
    if (!out) {
        SeatApiResult r = {0, 0, "NO_MEMORY", "out of memory"};
        return r;
    }
    SeatApiResult r = call("GET", base, "/seat/v1/status", NULL, NULL, out, CAP);
    if (r.status != 200) {
        free(out);
        return r;
    }
    long long v;
    seatapi_json_str(out, "lobbyEndpoint", s->lobby, sizeof s->lobby);
    if (seatapi_json_int(out, "voicePort", &v)) s->voice_port = (int)v;
    if (seatapi_json_int(out, "natPort", &v) && v > 0 && v <= 65535) s->nat_port = (int)v;
    if (seatapi_json_int(out, "seatsTotal", &v)) s->seats_total = (int)v;
    if (seatapi_json_int(out, "seated", &v)) s->seated = (int)v;
    if (seatapi_json_int(out, "queued", &v)) s->queued = (int)v;
    s->report_kinds = seatapi_report_kinds(out);
    seatapi_json_str(out, "name", s->name, sizeof s->name);
    const char *b, *e;
    char privacy[200];
    if (seatapi_json_span(out, "privacy", &b, &e) && *b == '{' && (size_t)(e - b) < sizeof privacy) {
        memcpy(privacy, b, (size_t)(e - b));
        privacy[e - b] = 0;
        seatapi_json_str(privacy, "version", s->privacy_version, sizeof s->privacy_version);
        seatapi_json_bool(privacy, "enforced", &s->privacy_enforced);
        if (!version_ok(s->privacy_version)) s->privacy_version[0] = 0;
    }
    char identity[256];
    if (seatapi_json_str(out, "identity", identity, sizeof identity) && identity[0] &&
        !seatapi_base(identity, s->identity, sizeof s->identity))
        s->identity[0] = 0;
    seatapi_json_bool(out, "discordSignIn", &s->discord_sign_in);
    char *ca = malloc(16384 + 1);
    if (ca && seatapi_json_str(out, "lobbyCa", ca, 16384 + 1) && strstr(ca, "-----BEGIN CERTIFICATE-----")) s->lobby_ca = ca;
    else free(ca);
    free(out);
    return r;
}

int seatapi_report_kinds(const char *status_body) {
    const char *b, *e;
    if (!status_body || !seatapi_json_span(status_body, "reportKinds", &b, &e) || *b != '[') return 0;
    int kinds = 0;
    for (const char *p = b; p < e; p++) {
        if ((size_t)(e - p) >= 7 && !memcmp(p, "\"voice\"", 7)) kinds |= SEATAPI_KIND_VOICE;
        if ((size_t)(e - p) >= 8 && !memcmp(p, "\"camera\"", 8)) kinds |= SEATAPI_KIND_CAMERA;
    }
    return kinds;
}

static void parse_view(const char *out, SeatApiView *v) {
    long long n;
    seatapi_json_str(out, "sessionId", v->session_id, sizeof v->session_id);
    seatapi_json_str(out, "sessionKey", v->session_key, sizeof v->session_key);
    seatapi_json_str(out, "state", v->state, sizeof v->state);
    if (seatapi_json_int(out, "position", &n)) v->position = (int)n;
    if (seatapi_json_int(out, "seatsTotal", &n)) v->seats_total = (int)n;
    if (seatapi_json_int(out, "nextPollMs", &n)) v->next_poll_ms = (int)n;
    const char *b, *e;
    char ticket[900] = "";
    if (seatapi_json_span(out, "ticket", &b, &e) && (size_t)(e - b) < sizeof ticket) {
        memcpy(ticket, b, (size_t)(e - b));
        seatapi_json_str(ticket, "token", v->ticket, sizeof v->ticket);
        seatapi_json_str(ticket, "lobby", v->ticket_lobby, sizeof v->ticket_lobby);
    }
    // {lobby, ussid, ussids, at}: passed on whole to seat.c, which reads it for the crash record
    if (seatapi_json_span(out, "room", &b, &e) && *b == '{' && (size_t)(e - b) < sizeof v->room) {
        memcpy(v->room, b, (size_t)(e - b));
        v->room[e - b] = 0;
    }
}

SeatApiResult seatapi_join(const char *base, const char *name, const char *pin, SeatApiView *v) {
    char json[SEATAPI_NAME_MAX + SEATAPI_SECRET_MAX + 160], out[2048], mod[96];
    memset(v, 0, sizeof *v);
    if (!seatapi_name_ok(name) || !seatapi_pin_ok(pin)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "the name or the PIN is not valid"};
        return r;
    }
    snprintf(json, sizeof json, "{\"name\":\"%s\",\"pin\":\"%s\"%s}", name, pin, mod_fields(mod, sizeof mod));
    SeatApiResult r = call("POST", base, "/seat/v1/sessions", NULL, json, out, sizeof out);
    wipe(json, sizeof json);
    if (r.status == 201 || r.status == 200) parse_view(out, v);
    return r;
}

SeatApiResult seatapi_poll(const char *base, const char *session_id, const char *session_key, SeatApiView *v) {
    char path[160], out[2048];
    memset(v, 0, sizeof *v);
    snprintf(path, sizeof path, "/seat/v1/sessions/%s", session_id);
    SeatApiResult r = call("GET", base, path, session_key, NULL, out, sizeof out);
    if (r.status == 200) parse_view(out, v);
    return r;
}

SeatApiResult seatapi_leave(const char *base, const char *session_id, const char *session_key) {
    char path[160], out[256];
    snprintf(path, sizeof path, "/seat/v1/sessions/%s", session_id);
    return call("DELETE", base, path, session_key, NULL, out, sizeof out);
}

// ---- seats on a server that trusts an Identity Provider
// A token as it may go into a JSON body: the base64url alphabet and its dots, nothing else.
static int token_ok(const char *t) {
    size_t n = t ? strlen(t) : 0;
    if (!n || n > SEATAPI_TOKEN_MAX) return 0;
    for (size_t i = 0; i < n; i++)
        if (!isalnum((unsigned char)t[i]) && t[i] != '-' && t[i] != '_' && t[i] != '.') return 0;
    return 1;
}

static int game_ok(const char *game);

static SeatApiResult app_key_invalid(void) {
    SeatApiResult r = {400, 0, "APP_KEY_INVALID", "an app key looks like app_<id>_<24 hex digits>"};
    return r;
}

int seatapi_app_key_ok(const char *k) {
    size_t n = k ? strlen(k) : 0;
    if (n < 4 + 3 + 1 + 24 || n > SEATAPI_APP_KEY_MAX || strncmp(k, "app_", 4) || k[n - 25] != '_' || !lower_hex(k + n - 24, 24)) return 0;
    for (size_t i = 4; i < n - 25; i++)
        if (!(k[i] >= 'a' && k[i] <= 'z') && !(k[i] >= '0' && k[i] <= '9')) return 0;
    return 1;
}

// game, app_key: named when not NULL.
static SeatApiResult identity_token(const char *accounts, const char *presence_token, const char *aud, const char *game,
                                    const char *app_key, char *token, size_t cap) {
    char json[520], out[2048], server[300];
    if (cap) token[0] = 0;
    seatapi_untag(aud, server, sizeof server);
    if (!seatapi_is_identity(accounts) || !server[0] || strchr(server, '"') || strchr(server, '\\')) {
        SeatApiResult r = {400, 0, "AUDIENCE_INVALID", "an Identity Provider and a server's address"};
        return r;
    }
    if (game && !game_ok(game)) {
        SeatApiResult r = {400, 0, "GAME_INVALID", "a game's id"};
        return r;
    }
    if (app_key && !seatapi_app_key_ok(app_key)) return app_key_invalid();
    snprintf(json, sizeof json, "{\"aud\":\"%s\"%s%s%s%s%s%s}", server, game ? ",\"game\":\"" : "", game ? game : "", game ? "\"" : "",
             app_key ? ",\"appKey\":\"" : "", app_key ? app_key : "", app_key ? "\"" : "");
    SeatApiResult r = call("POST", accounts, "/seat/v1/tokens", presence_token, json, out, sizeof out);
    if (r.status == 200 && !(seatapi_json_str(out, "token", token, cap) && token_ok(token))) {
        if (cap) token[0] = 0;
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the Identity Provider's answer has no token");
    }
    return r;
}

SeatApiResult seatapi_identity_token(const char *accounts, const char *presence_token, const char *aud, char *token,
                                     size_t cap) {
    return identity_token(accounts, presence_token, aud, NULL, NULL, token, cap);
}

// (An Identity Provider without apps may be older than the two words, and refuses a call that has them.)
SeatApiResult seatapi_identity_token_as(const char *accounts, const SeatApiPresence *who, const char *game, const char *app_key,
                                        const char *aud, char *token, size_t cap) {
    if (!who->apps) return identity_token(accounts, who->token, aud, NULL, NULL, token, cap);
    if (!game) game = who->only_game[0] ? who->only_game : NPLN_PRODUCT_GAME;
    if (!app_key && NPLN_PRODUCT_APP_KEY[0]) app_key = NPLN_PRODUCT_APP_KEY;
    return identity_token(accounts, who->token, aud, game, app_key, token, cap);
}

SeatApiResult seatapi_play_key(const char *accounts, const char *presence_token, const char *game, SeatApiPlayKey *k) {
    char json[64], out[512];
    memset(k, 0, sizeof *k);
    if (!seatapi_is_identity(accounts) || !game || !game_ok(game)) {
        SeatApiResult r = {400, 0, "GAME_INVALID", "an Identity Provider, and a game's id"};
        return r;
    }
    snprintf(json, sizeof json, "{\"game\":\"%s\"}", game);
    SeatApiResult r = call("POST", accounts, "/seat/v1/play-keys", presence_token, json, out, sizeof out);
    if (r.status != 201) return r;
    if (!(whole(out, "key", k->key, sizeof k->key) && seatapi_is_device_key(k->key) && whole(out, "id", k->id, sizeof k->id) &&
          strlen(k->id) == 8 && lower_hex(k->id, 8))) {
        wipe(k, sizeof *k);
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the Identity Provider's answer has no key");
    }
    wipe(out, sizeof out);
    return r;
}

SeatApiResult seatapi_play_key_end(const char *accounts, const char *presence_token, const char *id) {
    char path[48], out[512];
    if (!seatapi_is_identity(accounts) || !id || strlen(id) != 8 || !lower_hex(id, 8)) {
        SeatApiResult r = {404, 0, "KEY_NOT_FOUND", "no such key"};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/play-keys/%s", id);
    return call("DELETE", accounts, path, presence_token, NULL, out, sizeof out);
}

SeatApiResult seatapi_identity_token_for(const char *accounts, const char *name, const char *pin, const char *server,
                                         char *token, size_t cap) {
    SeatApiPresence p;
    if (cap) token[0] = 0;
    SeatApiResult r = seatapi_sign_in(accounts, name, pin, &p);
    if (r.status != 200 && r.status != 201) return r;
    r = seatapi_identity_token_as(accounts, &p, NULL, NULL, server, token, cap);
    seatapi_presence_end(accounts, p.token);   // the launcher's own sign-in is the friends service's
    wipe(&p, sizeof p);
    return r;
}

SeatApiResult seatapi_join_token(const char *base, const char *identity_token, SeatApiView *v) {
    char json[SEATAPI_TOKEN_MAX + 128], out[2048], mod[96];
    memset(v, 0, sizeof *v);
    if (!token_ok(identity_token)) {
        SeatApiResult r = {401, 0, "TOKEN_INVALID", "no identity token"};
        return r;
    }
    snprintf(json, sizeof json, "{\"identityToken\":\"%s\"%s}", identity_token, mod_fields(mod, sizeof mod));
    SeatApiResult r = call("POST", base, "/seat/v1/sessions", NULL, json, out, sizeof out);
    if (r.status == 201 || r.status == 200) parse_view(out, v);
    return r;
}

SeatApiResult seatapi_join_account(const char *server, const char *accounts, const char *name, const char *pin,
                                   SeatApiView *v) {
    if (!seatapi_is_identity(accounts)) return seatapi_join(server, name, pin, v);
    char token[SEATAPI_TOKEN_MAX + 1];
    memset(v, 0, sizeof *v);
    SeatApiResult r = seatapi_identity_token_for(accounts, name, pin, server, token, sizeof token);
    if (r.status == 200) r = seatapi_join_token(server, token, v);
    wipe(token, sizeof token);
    return r;
}

SeatApiResult seatapi_session_identity(const char *base, const char *session_id, const char *session_key,
                                       const char *identity_token) {
    char path[160], json[SEATAPI_TOKEN_MAX + 32], out[512];
    if (!token_ok(identity_token)) {
        SeatApiResult r = {401, 0, "TOKEN_INVALID", "no identity token"};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/sessions/%s/identity", session_id);
    snprintf(json, sizeof json, "{\"identityToken\":\"%s\"}", identity_token);
    return call("PUT", base, path, session_key, json, out, sizeof out);
}

static int game_ok(const char *game) {
    size_t n = strlen(game);
    for (const char *c = game; *c; c++)
        if (!((*c >= 'a' && *c <= 'z') || (*c >= '0' && *c <= '9') || *c == '-')) return 0;
    return n >= 1 && n <= SEATAPI_GAME_MAX;
}

SeatApiResult seatapi_activity(const char *accounts, const char *token, const char *game, const char *server, int joinable) {
    char json[400], out[512], where[300];
    if (!game) return call("DELETE", accounts, "/seat/v1/presence/activity", token, NULL, out, sizeof out);
    seatapi_untag(server, where, sizeof where);
    if (!game_ok(game) || !where[0] || strchr(where, '"') || strchr(where, '\\')) {
        SeatApiResult r = {400, 0, "ACTIVITY_INVALID", "a game id and a server's address"};
        return r;
    }
    snprintf(json, sizeof json, "{\"game\":\"%s\",\"server\":\"%s\",\"joinable\":%s}", game, where, joinable ? "true" : "false");
    return call("PUT", accounts, "/seat/v1/presence/activity", token, json, out, sizeof out);
}

SeatApiResult seatapi_sign_in(const char *base, const char *name, const char *pin, SeatApiPresence *p) {
    char json[SEATAPI_NAME_MAX + SEATAPI_SECRET_MAX + 96], out[1024];
    memset(p, 0, sizeof *p);
    if (!seatapi_name_ok(name) || !seatapi_pin_ok(pin)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "the name or the PIN is not valid"};
        return r;
    }
    snprintf(json, sizeof json, "{\"name\":\"%s\",\"pin\":\"%s\"}", name, pin);
    SeatApiResult r = call("POST", base, "/seat/v1/presence", NULL, json, out, sizeof out);
    wipe(json, sizeof json);
    if (r.status != 200 && r.status != 201) return r;
    whole(out, "token", p->token, sizeof p->token);
    if (!whole(out, "name", p->name, sizeof p->name) || !seatapi_name_ok(p->name)) p->name[0] = 0;
    p->privacy_known = seatapi_json_bool(out, "privacyAccepted", &p->privacy_accepted);
    seatapi_json_bool(out, "privacyEnforced", &p->privacy_enforced);
    seatapi_json_str(out, "privacyVersion", p->privacy_version, sizeof p->privacy_version);
    if (!version_ok(p->privacy_version)) p->privacy_version[0] = 0;
    seatapi_json_bool(out, "apps", &p->apps);
    seatapi_json_bool(out, "onlyPlays", &p->only_plays);
    seatapi_json_bool(out, "keepsFriends", &p->keeps_friends);
    if (whole(out, "onlyGame", p->only_game, sizeof p->only_game) && !game_ok(p->only_game)) p->only_game[0] = 0;
    wipe(out, sizeof out);
    return r;
}

SeatApiResult seatapi_presence(const char *base, const char *name, const char *pin, char *token, size_t cap) {
    SeatApiPresence p;
    if (cap) token[0] = 0;
    SeatApiResult r = seatapi_sign_in(base, name, pin, &p);
    if (cap) snprintf(token, cap, "%s", p.token);
    return r;
}

// ---- the privacy policy, the consent, the latency
SeatApiResult seatapi_privacy_get(const char *base, char *text, size_t cap, SeatApiPrivacy *out) {
    memset(out, 0, sizeof *out);
    if (cap) text[0] = 0;
    SeatApiResult r = call("GET", base, "/privacy", NULL, NULL, text, cap);
    if (r.status != 200) {
        if (cap) text[0] = 0;   // an error's body is not a policy
        return r;
    }
    out->truncated = cap && strlen(text) + 1 >= cap;
    SeatApiStatus s;
    SeatApiResult q = seatapi_status(base, &s);
    if (q.status != 200) return q;
    free(s.lobby_ca);
    snprintf(out->version, sizeof out->version, "%s", s.privacy_version);
    out->enforced = s.privacy_enforced;
    return r;
}

SeatApiResult seatapi_privacy_put(const char *base, const char *token, int accepted, const char *version) {
    char json[SEATAPI_PRIVACY_VERSION_MAX + 48], out[512];
    if (accepted && !version_ok(version)) {
        SeatApiResult r = {400, 0, "REQUEST_INVALID", "version is required to accept"};
        return r;
    }
    if (accepted) snprintf(json, sizeof json, "{\"accepted\":true,\"version\":\"%s\"}", version);
    else snprintf(json, sizeof json, "{\"accepted\":false}");
    return call("PUT", base, "/seat/v1/privacy", token, json, out, sizeof out);
}

SeatApiResult seatapi_ping(const char *base, int timeout_ms, int *ms) {
    char out[256];
    int64_t t0[2], t1[2];
    if (ms) *ms = 0;
    plat_monotonic(t0);
    SeatApiResult r = call_t("GET", base, "/ping", NULL, NULL, out, sizeof out, timeout_ms > 0 ? timeout_ms : g_timeout_ms);
    plat_monotonic(t1);
    int64_t us = (t1[0] - t0[0]) * 1000000 + (t1[1] - t0[1]) / 1000;
    if (ms && r.status) *ms = us < 0 ? 0 : us > 600000000 ? 600000 : (int)((us + 500) / 1000);
    return r;
}

SeatApiResult seatapi_presence_end(const char *base, const char *token) {
    char out[256];
    return call("DELETE", base, "/seat/v1/presence", token, NULL, out, sizeof out);
}

// s into out: what fits, never half a UTF-8 character; control characters and bytes that are no UTF-8 left out.
static void plain_text(const char *s, char *out, size_t cap) {
    size_t k = 0;
    while (*s) {
        unsigned char c = (unsigned char)*s;
        size_t n = c < 0x80 ? 1 : (c & 0xe0) == 0xc0 ? 2 : (c & 0xf0) == 0xe0 ? 3 : (c & 0xf8) == 0xf0 ? 4 : 0;
        for (size_t j = 1; j < n; j++)
            if (((unsigned char)s[j] & 0xc0) != 0x80) n = 0;   // (the NUL too: never read past it)
        if (!n) {
            s++;
            continue;
        }
        int control = c < 0x20 || c == 0x7f || (c == 0xc2 && (unsigned char)s[1] < 0xa0);
        if (!control) {
            if (k + n >= cap) break;
            memcpy(out + k, s, n);
            k += n;
        }
        s += n;
    }
    out[k] = 0;
}

// A player's picture, kept only when it is on Discord's CDN, in plain URL characters, or is an Identity Provider's own:
// https://<host>/identity/v1/pictures/<32 hex digits>.png and nothing else (a server can't make the mod fetch anything
// else). Pure.
static int avatar_url_ok(const char *u) {
    static const char cdn[] = "https://cdn.discordapp.com/", own[] = "/identity/v1/pictures/";
    if (strncmp(u, cdn, sizeof cdn - 1)) {
        if (strncmp(u, "https://", 8)) return 0;
        size_t host = strspn(u + 8, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-:");
        const char *q = u + 8 + host;
        if (!host || strncmp(q, own, sizeof own - 1)) return 0;
        q += sizeof own - 1;
        return strspn(q, "0123456789abcdef") == 32 && !strcmp(q + 32, ".png");
    }
    if (!u[sizeof cdn - 1]) return 0;
    for (const char *q = u; *q; q++)
        if (!((*q >= '0' && *q <= '9') || (*q >= 'a' && *q <= 'z') || (*q >= 'A' && *q <= 'Z') || strchr("/:._-?=&", *q)))
            return 0;
    return !strstr(u, "..");
}

// The objects of an array span, each with a "name": into list (state from key state_key, and the game, when given).
static int read_list(const char *b, const char *e, const char *state_key, SeatApiFriend *list, int max) {
    int n = 0;
    for (const char *p = b; p && p < e && n < max;) {
        const char *o = strchr(p, '{');
        if (!o || o >= e) break;
        const char *c = strchr(o, '}');
        if (!c || c > e) break;
        char obj[800];   // a friend who plays: the server's address may have 200 characters, the avatar's 135
        size_t len = (size_t)(c - o + 1);
        if (len < sizeof obj) {
            memcpy(obj, o, len);
            obj[len] = 0;
            SeatApiFriend f;
            memset(&f, 0, sizeof f);   // lists are compared with memcmp
            if (seatapi_json_str(obj, "name", f.name, sizeof f.name) && seatapi_name_ok(f.name)) {
                char game[SEATAPI_GAME_MAX + 2], text[256];
                if (state_key) seatapi_json_str(obj, state_key, f.state, sizeof f.state);
                if (state_key && seatapi_json_str(obj, "game", game, sizeof game) && game_ok(game)) {
                    memcpy(f.game, game, strlen(game));
                    if (seatapi_json_str(obj, "gameName", text, sizeof text)) plain_text(text, f.game_name, sizeof f.game_name);
                }
                char url[SEATAPI_AVATAR_URL_MAX + 2];   // one more: a longer one is cut, and then refused
                if (state_key && seatapi_json_str(obj, "avatarUrl", url, sizeof url) && strlen(url) <= SEATAPI_AVATAR_URL_MAX &&
                    avatar_url_ok(url))
                    memcpy(f.avatar_url, url, strlen(url));
                list[n++] = f;
            }
        }
        p = c + 1;
    }
    return n;
}

SeatApiResult seatapi_friends(const char *base, const char *token, SeatApiFriends *f) {
    return seatapi_friends_wait(base, token, NULL, NULL, 0, f);
}

SeatApiResult seatapi_friends_wait(const char *base, const char *token, const char *since, char *cursor,
                                   size_t cursor_cap, SeatApiFriends *f) {
    enum { CAP = 98304 };   // 100 friends who play (up to some 600 bytes each, avatar included) and 100 requests
    char path[160];
    memset(f, 0, sizeof *f);
    char *out = malloc(CAP);
    if (!out) {
        SeatApiResult r = {0, 0, "NO_MEMORY", "out of memory"};
        return r;
    }
    int wait = since && *since;
    if (wait) snprintf(path, sizeof path, "/seat/v1/friends?since=%s", since);
    else snprintf(path, sizeof path, "/seat/v1/friends");
    // the server holds a request with since up to 25 s
    SeatApiResult r = call_t("GET", base, path, token, NULL, out, CAP, wait ? 35000 : g_timeout_ms);
    if (r.status != 200) {
        free(out);
        return r;
    }
    if (cursor && cursor_cap) {
        long long c;
        if (!seatapi_json_str(out, "cursor", cursor, cursor_cap)) {
            if (seatapi_json_int(out, "cursor", &c)) snprintf(cursor, cursor_cap, "%lld", c);
            else cursor[0] = 0;
        }
        for (char *q = cursor; *q; q++)   // goes into a URL: only what a cursor can hold
            if (!((*q >= '0' && *q <= '9') || (*q >= 'a' && *q <= 'z') || (*q >= 'A' && *q <= 'Z') || *q == '-' ||
                  *q == '_' || *q == '.'))
                *q = '_';
    }
    const char *b, *e;
    if (seatapi_json_span(out, "friends", &b, &e)) f->nfriends = read_list(b, e, "state", f->friends, SEATAPI_FRIENDS_MAX);
    if (seatapi_json_span(out, "incoming", &b, &e)) f->nincoming = read_list(b, e, NULL, f->incoming, SEATAPI_REQUESTS_MAX);
    if (seatapi_json_span(out, "outgoing", &b, &e)) f->noutgoing = read_list(b, e, NULL, f->outgoing, SEATAPI_REQUESTS_MAX);
    char url[SEATAPI_AVATAR_URL_MAX + 2];   // its own key, so a friend's avatarUrl is never taken for it
    if (seatapi_json_str(out, "myAvatarUrl", url, sizeof url) && strlen(url) <= SEATAPI_AVATAR_URL_MAX && avatar_url_ok(url))
        memcpy(f->my_avatar_url, url, strlen(url));
    free(out);
    return r;
}

// A span's bytes blanked: the keys inside it are no longer found by the flat readers (the answer's own keys are).
static void blank(char *b, const char *e) {
    memset(b, ' ', (size_t)(e - b));
}

static int visibility_ok(const char *v) {
    return v && (!strcmp(v, "everyone") || !strcmp(v, "members") || !strcmp(v, "me"));
}

SeatApiResult seatapi_player(const char *base, const char *token, const char *name, SeatApiPlayer *p) {
    enum { CAP = 131072 };   // 200 friends who play, avatars included
    char path[96];
    memset(p, 0, sizeof *p);
    p->online = -1;
    int mine = !name || !*name || !strcmp(name, "me");
    if (!mine && !seatapi_name_ok(name)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _"};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/players/%s", mine ? "me" : name);
    char *out = malloc(CAP);
    if (!out) {
        SeatApiResult r = {0, 0, "NO_MEMORY", "out of memory"};
        return r;
    }
    SeatApiResult r = call("GET", base, path, token, NULL, out, CAP);
    if (r.status != 200) {
        free(out);
        return r;
    }
    // The lists first, then blanked: their "name", "game" and "avatarUrl" are not the profile's.
    const char *b, *e;
    if (seatapi_json_span(out, "friends", &b, &e) && *b == '[') {
        p->friends_shown = 1;
        p->nfriends = read_list(b, e, "state", p->friends, SEATAPI_PLAYER_FRIENDS_MAX);
        blank(out + (b - out), e);
    }
    if (seatapi_json_span(out, "playing", &b, &e) && *b == '{') {
        char obj[512], game[SEATAPI_GAME_MAX + 2], text[256];
        size_t len = (size_t)(e - b);
        if (len < sizeof obj) {
            memcpy(obj, b, len);
            obj[len] = 0;
            if (seatapi_json_str(obj, "game", game, sizeof game) && game_ok(game)) {
                p->playing = 1;
                memcpy(p->game, game, strlen(game));
                if (seatapi_json_str(obj, "title", text, sizeof text)) plain_text(text, p->game_name, sizeof p->game_name);
            }
        }
        blank(out + (b - out), e);
    }
    char s[SEATAPI_AVATAR_URL_MAX + 2];
    if (seatapi_json_str(out, "name", s, sizeof s) && seatapi_name_ok(s)) memcpy(p->name, s, strlen(s));
    if (seatapi_json_str(out, "avatarUrl", s, sizeof s) && strlen(s) <= SEATAPI_AVATAR_URL_MAX && avatar_url_ok(s))
        memcpy(p->avatar_url, s, strlen(s));
    if (seatapi_json_str(out, "relation", s, sizeof s) &&
        (!strcmp(s, "owner") || !strcmp(s, "friend") || !strcmp(s, "member")))
        memcpy(p->relation, s, strlen(s));
    if (seatapi_json_str(out, "friendsVisibility", s, sizeof s) && visibility_ok(s)) memcpy(p->friends_visibility, s, strlen(s));
    int online;
    if (seatapi_json_bool(out, "online", &online)) p->online = online;
    free(out);
    return r;
}

SeatApiResult seatapi_friends_visibility(const char *base, const char *token, const char *visibility) {
    char json[64], out[512];
    if (!visibility_ok(visibility)) {
        SeatApiResult r = {400, 0, "VISIBILITY_INVALID", "everyone, members or me"};
        return r;
    }
    snprintf(json, sizeof json, "{\"friendsVisibility\":\"%s\"}", visibility);
    return call("PUT", base, "/seat/v1/players/me/friends-visibility", token, json, out, sizeof out);
}

SeatApiResult seatapi_friend_request(const char *base, const char *token, const char *name) {
    char json[64], out[512];
    if (!seatapi_name_ok(name)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _"};
        return r;
    }
    snprintf(json, sizeof json, "{\"name\":\"%s\"}", name);
    return call("POST", base, "/seat/v1/friends", token, json, out, sizeof out);
}

SeatApiResult seatapi_friend_accept(const char *base, const char *token, const char *name) {
    char path[96], out[512];
    if (!seatapi_name_ok(name)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", ""};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/friends/%s/accept", name);
    return call("POST", base, path, token, NULL, out, sizeof out);
}

SeatApiResult seatapi_friend_remove(const char *base, const char *token, const char *name) {
    char path[96], out[512];
    if (!seatapi_name_ok(name)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", ""};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/friends/%s", name);
    return call("DELETE", base, path, token, NULL, out, sizeof out);
}

// ---- the account and voice-chat reports
SeatApiResult seatapi_profile_delete(const char *base, const char *name, const char *pin) {
    char path[96], json[SEATAPI_SECRET_MAX + 64], out[512];
    if (!seatapi_name_ok(name) || !seatapi_pin_ok(pin)) {
        SeatApiResult r = {400, 0, "NAME_INVALID", ""};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/profiles/%s", name);
    snprintf(json, sizeof json, "{\"pin\":\"%s\"}", pin);
    SeatApiResult r = call("DELETE", base, path, NULL, json, out, sizeof out);
    wipe(json, sizeof json);
    return r;
}

static void parse_report(const char *body, SeatApiReport *r) {
    memset(r, 0, sizeof *r);
    seatapi_json_str(body, "reported", r->reported, sizeof r->reported);
    seatapi_json_str(body, "reason", r->reason, sizeof r->reason);
    seatapi_json_str(body, "status", r->status, sizeof r->status);
    if (!seatapi_json_str(body, "kind", r->kind, sizeof r->kind) || !r->kind[0]) snprintf(r->kind, sizeof r->kind, "voice");
    seatapi_json_int(body, "created", &r->created);
}

// The report object of an answer {report: Report|null}: 1 and *r filled, 0 for null.
static int report_of(const char *out, SeatApiReport *r) {
    const char *b, *e;
    memset(r, 0, sizeof *r);
    if (!seatapi_json_span(out, "report", &b, &e) || *b != '{') return 0;
    char obj[2048];
    size_t n = (size_t)(e - b) < sizeof obj - 1 ? (size_t)(e - b) : sizeof obj - 1;
    memcpy(obj, b, n);
    obj[n] = 0;
    parse_report(obj, r);
    return r->reported[0] != 0;
}

SeatApiResult seatapi_report_get(const char *base, const char *token, SeatApiReport *out, int *has) {
    char body[2048];
    *has = 0;
    SeatApiResult r = call("GET", base, "/seat/v1/reports", token, NULL, body, sizeof body);
    if (r.status == 200) *has = report_of(body, out);
    return r;
}

// s as the inside of a JSON string: quotes and backslashes escaped, control characters dropped (the server drops
// them too), at most max characters of s (UTF-8: never half of one; it ends at bytes that are not one).
static void json_escape(const char *s, size_t max, char *out, size_t cap) {
    size_t k = 0, chars = 0;
    for (size_t i = 0; s[i] && chars < max;) {
        unsigned char c = (unsigned char)s[i];
        size_t n = c < 0x80 ? 1 : (c & 0xe0) == 0xc0 ? 2 : (c & 0xf0) == 0xe0 ? 3 : (c & 0xf8) == 0xf0 ? 4 : 0;
        for (size_t j = 1; j < n; j++)
            if (((unsigned char)s[i + j] & 0xc0) != 0x80) n = 0;
        if (!n || k + n + 2 > cap) break;
        i += n;
        if (c < 0x20 || c == 0x7f) continue;
        chars++;
        if (c == '"' || c == '\\') out[k++] = '\\';
        memcpy(out + k, s + i - n, n);
        k += n;
    }
    out[k] = 0;
}

int seatapi_report_body(char *json, size_t cap, const char *name, const char *reason, const char *details, const char *kind) {
    static const char *const reasons[] = {SEATAPI_REPORT_REASONS};
    int known = 0;
    for (size_t i = 0; i < sizeof reasons / sizeof *reasons; i++) known |= reason && !strcmp(reason, reasons[i]);
    if (kind && !kind[0]) kind = NULL;
    if (!json || !seatapi_name_ok(name) || !known || (kind && strcmp(kind, "voice") && strcmp(kind, "camera"))) return 0;
    char esc[4 * SEATAPI_REPORT_DETAILS_MAX + 2];
    json_escape(details ? details : "", SEATAPI_REPORT_DETAILS_MAX, esc, sizeof esc);
    int n = snprintf(json, cap, "{\"name\":\"%s\",\"reason\":\"%s\",\"details\":\"%s\"%s%s%s}", name, reason, esc,
                     kind ? ",\"kind\":\"" : "", kind ? kind : "", kind ? "\"" : "");
    return n > 0 && (size_t)n < cap;
}

SeatApiResult seatapi_report_file(const char *base, const char *token, const char *name, const char *reason,
                                  const char *details, const char *kind, SeatApiReport *out) {
    char json[4 * SEATAPI_REPORT_DETAILS_MAX + 160], body[2048];
    if (!seatapi_report_body(json, sizeof json, name, reason, details, kind)) {
        SeatApiResult r = {400, 0, "REPORT_INVALID", "a player's name and one of the reasons"};
        return r;
    }
    SeatApiResult r = call("POST", base, "/seat/v1/reports", token, json, body, sizeof body);
    if (r.status == 201 && out) report_of(body, out);
    return r;
}

SeatApiResult seatapi_report_withdraw(const char *base, const char *token) {
    char out[512];
    return call("DELETE", base, "/seat/v1/reports", token, NULL, out, sizeof out);
}

// ---- what went wrong for the player (POST /seat/v1/sessions/{id}/diag)
// ASCII only, whatever the locale.
static int dig(char c) { return c >= '0' && c <= '9'; }
static int hexd(char c) { return dig(c) || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F'); }
static int addr_char(char c) { return hexd(c) || c == '.' || c == ':' || c == '[' || c == ']'; }
static int addr_sep(char c) { return c == ':' || c == '[' || c == ']'; }

// As the seat's diag::is_addr.
static int is_addr(const char *r, size_t n) {
    while (n && strchr("[].:", *r)) r++, n--;
    while (n && strchr("[].:", r[n - 1])) n--;
    if (!n) return 0;
    // four dot-separated numbers of at most 255 wherever digits start (d203.0.113.9 too)
    for (size_t i = 0; i < n; i++) {
        if (!dig(r[i]) || (i && dig(r[i - 1]))) continue;
        size_t j = i;
        for (int group = 1; group <= 4; group++) {
            size_t s = j;
            int v = 0;
            while (j < n && dig(r[j]) && j - s < 4) v = v * 10 + (r[j++] - '0');
            if (j == s || j - s > 3 || v > 255) break;
            if (group == 4) return 1;
            if (j >= n || r[j] != '.') break;
            j++;
        }
    }
    // IPv6: the first group may carry hex letters of the word before it (id2001:db8::1), so only its last four count
    size_t colons = 0, group = 0, first = 0;
    while (first < n && !addr_sep(r[first])) first++;
    size_t q = first > 4 ? first - 4 : 0;
    int hex = 0;
    for (; q < n; q++) {
        if (addr_sep(r[q])) {
            colons += r[q] == ':';
            group = 0;
        } else if (hexd(r[q])) {
            hex = 1;
            if (++group > 4) return 0;
        } else return 0;
    }
    return colons >= 3 && hex;
}

void seatapi_redact(const char *s, char *out, size_t cap) {
    size_t k = 0;
    if (!cap) return;
    for (size_t i = 0; s && s[i];) {
        if (addr_char(s[i])) {
            size_t j = i;
            while (s[j] && addr_char(s[j])) j++;
            int addr = is_addr(s + i, j - i);
            size_t n = addr ? 4 : j - i;
            if (k + n >= cap) break;
            memcpy(out + k, addr ? "<ip>" : s + i, n);
            k += n;
            i = j;
        } else {
            if (k + 1 >= cap) break;
            out[k++] = s[i++];
        }
    }
    out[k] = 0;
}

static void diag_put(SeatApiDiag *d, const char *s) {
    size_t n = strlen(s);
    if (d->bad) return;
    if (d->len + n + 2 > sizeof d->json) {   // room for the closing } and the NUL
        d->bad = 1;
        return;
    }
    memcpy(d->json + d->len, s, n);
    d->len += n;
    d->json[d->len] = 0;
}

// s as a JSON string: addresses cut out, at most max characters, control characters dropped.
static void diag_escape(const char *s, size_t max, char *esc, size_t cap) {
    char cut[2048], red[2048];   // a line past 2047 bytes is cut before the addresses are looked for: max is far below
    snprintf(cut, sizeof cut, "%s", s ? s : "");
    seatapi_redact(cut, red, sizeof red);
    json_escape(red, max, esc, cap);
}

static void diag_text(SeatApiDiag *d, const char *s, size_t max) {
    char esc[2 * 4 * SEATAPI_DIAG_TEXT_MAX + 3];
    diag_escape(s, max, esc, sizeof esc);
    diag_put(d, "\"");
    diag_put(d, esc);
    diag_put(d, "\"");
}

static int diag_word(const char *s, int field) {
    size_t n = s ? strlen(s) : 0;
    if (!n || n > 32) return 0;
    for (size_t i = 0; i < n; i++) {
        unsigned char c = (unsigned char)s[i];
        int lower = c >= 'a' && c <= 'z', upper = c >= 'A' && c <= 'Z', digit = c >= '0' && c <= '9';
        if (field ? !(lower || upper || digit || c == '_') : !(lower || digit || c == '_' || c == '-')) return 0;
    }
    return !field || (strcmp(s, "kind") && strcmp(s, "log"));
}

static int diag_field(SeatApiDiag *d, const char *key) {
    if (d->closed || d->in_log || !diag_word(key, 1) || d->fields >= SEATAPI_DIAG_FIELDS) d->bad = 1;
    if (d->bad) return 0;
    diag_put(d, ",\"");
    diag_put(d, key);
    diag_put(d, "\":");
    d->fields++;
    return !d->bad;
}

void seatapi_diag_begin(SeatApiDiag *d, const char *kind) {
    memset(d, 0, sizeof *d);
    if (!diag_word(kind, 0)) {
        d->bad = 1;
        return;
    }
    diag_put(d, "{\"kind\":\"");
    diag_put(d, kind);
    diag_put(d, "\"");
}

void seatapi_diag_str(SeatApiDiag *d, const char *key, const char *value) {
    if (!diag_field(d, key)) return;
    if (value) diag_text(d, value, SEATAPI_DIAG_TEXT_MAX);
    else diag_put(d, "null");
}

void seatapi_diag_int(SeatApiDiag *d, const char *key, long long value) {
    char n[32];
    if (!diag_field(d, key)) return;
    snprintf(n, sizeof n, "%lld", value);
    diag_put(d, n);
}

void seatapi_diag_num(SeatApiDiag *d, const char *key, double value) {
    char n[48];
    if (!diag_field(d, key)) return;
    if (value != value || value > 1e15 || value < -1e15) snprintf(n, sizeof n, "null");   // NaN, infinities
    else {   // three decimals with a dot, whatever the locale's decimal sign
        long long m = (long long)(value < 0 ? value * 1000 - 0.5 : value * 1000 + 0.5);
        unsigned long long a = m < 0 ? 0ULL - (unsigned long long)m : (unsigned long long)m;
        snprintf(n, sizeof n, "%s%llu.%03llu", m < 0 ? "-" : "", a / 1000, a % 1000);
    }
    diag_put(d, n);
}

void seatapi_diag_bool(SeatApiDiag *d, const char *key, int value) {
    if (!diag_field(d, key)) return;
    diag_put(d, value < 0 ? "null" : value ? "true" : "false");
}

void seatapi_diag_strs(SeatApiDiag *d, const char *key, const char *const *items, int n) {
    if (n < 0 || n > SEATAPI_DIAG_LIST || (n && !items)) d->bad = 1;
    if (!diag_field(d, key)) return;
    diag_put(d, "[");
    for (int i = 0; i < n; i++) {
        if (i) diag_put(d, ",");
        if (items[i]) diag_text(d, items[i], SEATAPI_DIAG_TEXT_MAX);
        else diag_put(d, "null");
    }
    diag_put(d, "]");
}

void seatapi_diag_log(SeatApiDiag *d, const char *const *lines, int n) {
    if (d->closed || d->in_log || n < 0 || (n && !lines)) d->bad = 1;
    if (d->bad) return;
    d->in_log = 1;
    int first = n > SEATAPI_DIAG_LOG_LINES ? n - SEATAPI_DIAG_LOG_LINES : 0, start = n;
    size_t room = d->len + 16 < sizeof d->json ? sizeof d->json - d->len - 16 : 0, used = 0;   // 16: ,"log":[ ] } and the NUL
    char esc[2 * 4 * SEATAPI_DIAG_LINE_MAX + 3];
    for (int i = n - 1; i >= first; i--) {   // the newest that fit
        diag_escape(lines[i], SEATAPI_DIAG_LINE_MAX, esc, sizeof esc);
        size_t sz = strlen(esc) + 3;
        if (used + sz > room) break;
        used += sz;
        start = i;
    }
    diag_put(d, ",\"log\":[");
    for (int i = start; i < n; i++) {
        if (i > start) diag_put(d, ",");
        diag_escape(lines[i], SEATAPI_DIAG_LINE_MAX, esc, sizeof esc);
        diag_put(d, "\"");
        diag_put(d, esc);
        diag_put(d, "\"");
        d->log_lines++;
    }
    diag_put(d, "]");
}

const char *seatapi_diag_end(SeatApiDiag *d) {
    if (d->closed) return d->bad ? NULL : d->json;
    diag_put(d, "}");
    d->closed = 1;
    return d->bad ? NULL : d->json;
}

SeatApiResult seatapi_diag_send(const char *base, const char *session_id, const char *session_key, const char *json) {
    char path[160], out[512];
    if (!json || !session_id || !session_id[0] || strlen(session_id) > 100) {
        SeatApiResult r = {400, 0, "DATA_INVALID", "no report, or no session"};
        return r;
    }
    snprintf(path, sizeof path, "/seat/v1/sessions/%s/diag", session_id);
    return call("POST", base, path, session_key, json, out, sizeof out);
}

// ---- sign in with Discord
static int signin_token_ok(const char *t) {
    size_t n = t ? strlen(t) : 0;
    return n && n <= SEATAPI_SIGNIN_TOKEN_MAX && lower_hex(t, (int)n);
}

// Whether a sign-in's page may be opened: one of the Identity Provider's own. An app's (site) is on the network's site, and
// where that is only the Identity Provider can say: any https page then (http too when the Identity Provider itself is on
// http, a test at home), but nothing else that a browser or a QR reader would open.
static int page_ok(const char *accounts, const char *url, int site) {
    char base[300];
    seatapi_untag(accounts, base, sizeof base);
    size_t n = strlen(base);
    for (const char *c = url; *c; c++)
        if (*c <= ' ' || *c >= 0x7f || strchr("\"\\<>", *c)) return 0;
    if (n && !strncmp(url, base, n) && url[n] == '/') return 1;
    const char *host = !strncmp(url, "https://", 8) ? url + 8 : !strncmp(base, "http://", 7) && !strncmp(url, "http://", 7) ? url + 7 : NULL;
    return site && host && isalnum((unsigned char)*host) && !memchr(host, '@', strcspn(host, "/?#"));
}

static SeatApiResult signin_begin(const char *accounts, const char *device, const char *name, const char *pin, const char *app_key,
                                  SeatApiSignin *s) {
    char json[300], label[100], out[1024];
    memset(s, 0, sizeof *s);
    if (!seatapi_is_identity(accounts)) {
        SeatApiResult r = {400, 0, "IDENTITY_LOCAL", "only an Identity Provider signs in with Discord"};
        return r;
    }
    json_escape(device ? device : "", 40, label, sizeof label);
    if (name) {   // (a gamertag and six digits: nothing to escape)
        if (!seatapi_name_ok(name) || !pin || !six_digits(pin)) {
            SeatApiResult r = {400, 0, "PIN_INVALID", "Link Discord needs the gamertag's PIN"};
            return r;
        }
        snprintf(json, sizeof json, "{\"device\":\"%s\",\"mode\":\"link\",\"name\":\"%s\",\"pin\":\"%s\"}", label, name, pin);
    } else if (app_key) {
        if (!seatapi_app_key_ok(app_key)) return app_key_invalid();
        snprintf(json, sizeof json, "{\"device\":\"%s\",\"appKey\":\"%s\"}", label, app_key);
    } else {
        snprintf(json, sizeof json, "{\"device\":\"%s\"}", label);
    }
    SeatApiResult r = call("POST", accounts, "/seat/v1/discord/oauth/begin", NULL, json, out, sizeof out);
    wipe(json, sizeof json);
    if (r.status != 200) return r;
    long long v;
    const char *app, *app_end;   // an Identity Provider that has apps says which one asks; the page of any other is its own
    int site = app_key && seatapi_json_span(out, "app", &app, &app_end);
    seatapi_json_str(out, "shownCode", s->code, sizeof s->code);
    whole(out, "url", s->url, sizeof s->url);
    whole(out, "pollToken", s->poll_token, sizeof s->poll_token);
    s->expires_in = seatapi_json_int(out, "expiresIn", &v) && v > 0 && v <= 3600 ? (int)v : 600;
    s->interval = seatapi_json_int(out, "interval", &v) && v >= 1 && v <= 30 ? (int)v : 2;
    if (!s->code[0] || !s->url[0] || !page_ok(accounts, s->url, site) || !signin_token_ok(s->poll_token)) {
        memset(s, 0, sizeof *s);
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the Identity Provider's answer is not a sign-in");
    }
    return r;
}

SeatApiResult seatapi_signin_begin(const char *accounts, const char *device, SeatApiSignin *s) {
    return signin_begin(accounts, device, NULL, NULL, NULL, s);
}

SeatApiResult seatapi_signin_begin_app(const char *accounts, const char *device, const char *app_key, SeatApiSignin *s) {
    return signin_begin(accounts, device, NULL, NULL, app_key ? app_key : NPLN_PRODUCT_APP_KEY, s);
}

SeatApiResult seatapi_signin_begin_link(const char *accounts, const char *device, const char *name, const char *pin, SeatApiSignin *s) {
    return signin_begin(accounts, device, name ? name : "", pin, NULL, s);
}

int seatapi_signin_parse(const char *body, SeatApiSigninState *o) {
    char state[16] = "", url[SEATAPI_AVATAR_URL_MAX + 1] = "", shown[200] = "";
    memset(o, 0, sizeof *o);
    if (!seatapi_json_str(body, "state", state, sizeof state)) return 0;
    if (seatapi_json_str(body, "avatarUrl", url, sizeof url) && avatar_url_ok(url)) memcpy(o->avatar_url, url, sizeof url);
    if (!strcmp(state, "waiting")) o->state = SEATAPI_SIGNIN_WAITING;
    else if (!strcmp(state, "confirming")) o->state = SEATAPI_SIGNIN_CONFIRMING;
    else if (!strcmp(state, "choose")) {
        o->state = SEATAPI_SIGNIN_CHOOSE;
        if (!whole(body, "suggested", o->suggested, sizeof o->suggested) || !seatapi_name_ok(o->suggested))
            o->suggested[0] = 0;
        if (seatapi_json_str(body, "discordName", shown, sizeof shown)) plain_text(shown, o->discord_name, sizeof o->discord_name);
    } else if (!strcmp(state, "done")) {
        o->state = SEATAPI_SIGNIN_DONE;
        seatapi_json_bool(body, "created", &o->created);
        seatapi_json_bool(body, "linked", &o->linked);
        if (o->linked) {   // Link Discord: the gamertag tied; the game keeps the PIN it has
            if (!whole(body, "name", o->name, sizeof o->name) || !seatapi_name_ok(o->name)) return memset(o, 0, sizeof *o), 0;
            return 1;
        }
        // an app's: a key that only plays; a gamertag the Discord account had: this device's key; one made now: its PIN
        o->only_plays = whole(body, "playKey", o->secret, sizeof o->secret) && seatapi_is_device_key(o->secret);
        if (!o->only_plays && (!whole(body, "deviceKey", o->secret, sizeof o->secret) || !seatapi_is_device_key(o->secret))) {
            o->secret[0] = 0;
            if (whole(body, "pin", o->pin, sizeof o->pin) && six_digits(o->pin)) memcpy(o->secret, o->pin, sizeof o->pin);
            else o->pin[0] = 0;
        }
        if (!whole(body, "name", o->name, sizeof o->name) || !seatapi_name_ok(o->name) || !o->secret[0])
            return wipe(o, sizeof *o), 0;
    } else if (!strcmp(state, "failed")) {
        o->state = SEATAPI_SIGNIN_FAILED;
        if (!seatapi_json_str(body, "code", o->code, sizeof o->code)) snprintf(o->code, sizeof o->code, "FAILED");
        if (seatapi_json_str(body, "message", shown, sizeof shown)) plain_text(shown, o->message, sizeof o->message);
        if (!whole(body, "gamertag", o->gamertag, sizeof o->gamertag) || !seatapi_name_ok(o->gamertag)) o->gamertag[0] = 0;
    } else return 0;
    return 1;
}

static SeatApiResult signin_call(const char *accounts, const char *path, const char *json, SeatApiSigninState *o) {
    char out[2048];
    memset(o, 0, sizeof *o);
    SeatApiResult r = call("POST", accounts, path, NULL, json, out, sizeof out);
    if (r.status == 200 && !seatapi_signin_parse(out, o)) {
        r.status = 0;
        snprintf(r.code, sizeof r.code, "BAD_ANSWER");
        snprintf(r.message, sizeof r.message, "the Identity Provider's answer is not a sign-in's");
    }
    wipe(out, sizeof out);   // it held the key
    return r;
}

SeatApiResult seatapi_signin_poll(const char *accounts, const char *poll_token, SeatApiSigninState *o) {
    char json[SEATAPI_SIGNIN_TOKEN_MAX + 32];
    if (!signin_token_ok(poll_token)) {
        memset(o, 0, sizeof *o);
        SeatApiResult r = {404, 0, "SIGN_IN_NOT_FOUND", "no sign-in"};
        return r;
    }
    snprintf(json, sizeof json, "{\"pollToken\":\"%s\"}", poll_token);
    return signin_call(accounts, "/seat/v1/discord/oauth/poll", json, o);
}

SeatApiResult seatapi_signin_finish(const char *accounts, const char *poll_token, const char *name, SeatApiSigninState *o) {
    char json[SEATAPI_SIGNIN_TOKEN_MAX + 64];
    if (!signin_token_ok(poll_token) || !seatapi_name_ok(name)) {
        memset(o, 0, sizeof *o);
        SeatApiResult r = {400, 0, "NAME_INVALID", "3-16 letters, digits, - or _"};
        return r;
    }
    snprintf(json, sizeof json, "{\"pollToken\":\"%s\",\"name\":\"%s\"}", poll_token, name);
    return signin_call(accounts, "/seat/v1/discord/oauth/finish", json, o);
}
