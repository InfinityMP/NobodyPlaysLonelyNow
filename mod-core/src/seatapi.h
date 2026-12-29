// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/seatapi.h).
// The seat server's API, called by the mod: a seat and its heartbeat, and the accounts, friends and consent of a server that
// keeps its own or forwards them to an Identity Provider. A mod with the Infinity SDK takes a pass from there (infinity_server_pass)
// and gives it to seatapi_join_token. Blocking calls (plat_http); any thread.
#ifndef NPLN_SEATAPI_H
#define NPLN_SEATAPI_H

#include "product.h"
#include <stddef.h>
#include <stdint.h>

// The product's own server, when it has one (product.h NPLN_DEFAULT_SERVER; "": none, and seatapi_base answers 0
// without a server set).
#define SEATAPI_DEFAULT_SERVER NPLN_DEFAULT_SERVER
// The addresses that server once had (NPLN_RETIRED_SERVER: lowercase, separated by ','; "": none): seatapi_base reads
// each as SEATAPI_DEFAULT_SERVER, and a mod may rewrite the settings that still hold one. The first is the oldest: the
// official server's kept profiles stay under its key (account_server_key).
#define SEATAPI_RETIRED_SERVER NPLN_RETIRED_SERVER
// 1 when a setting names one of the retired official addresses (trimmed, any case, with or without a trailing '/').
int seatapi_retired(const char *setting);
// The first retired address into out ("" when there is none).
void seatapi_retired_first(char *out, size_t cap);

// SEATAPI_SECRET_MAX: the longest secret a profile signs in with where a PIN goes: a PIN, or a device key that a Discord
// sign-in gave this device ("d.<8 hex>.<32 hex>", Identity's docs/identity-provider.md). What keeps one has room for that.
enum { SEATAPI_NAME_MAX = 16, SEATAPI_PIN_LEN = 6, SEATAPI_DEVICE_KEY_LEN = 43, SEATAPI_SECRET_MAX = 47 };

// The answer of a call, and when it failed, why: the server's error code (NAME_REGISTERED, PIN_WRONG, ...) and its
// message, the Retry-After of a 429, or status 0 with what the transport said.
typedef struct {
    int status;
    int retry_after;
    char code[48];
    char message[200];
} SeatApiResult;

// Every call's timeout from now on (default 10 s); the game's exit uses a short one for its goodbyes.
void seatapi_set_timeout_ms(int ms);
// The mod's own version ("2.0.9"), sent as modVersion when it asks for a seat: a server with a minimum
// ([seats] min_mod_version / latest_mod_url) refuses an older mod, and one that says none, with UPDATE_REQUIRED.
// Only [0-9A-Za-z.+-], at most 31 characters; anything else (or NULL) sends none. Call it before the first seat.
void seatapi_set_mod_version(const char *version);
// What a player plays on: the network's numbers. 0: not known.
enum { SEATAPI_PC = 1, SEATAPI_SWITCH = 2, SEATAPI_PS5 = 3 };
// What this build of the mod runs on, one of those, sent as platform when it asks for a seat, so that the lists of who plays can
// show it. Any other number sends none. Call it before the first seat.
void seatapi_set_platform(int platform);

// A player's name by the server's rules: 3-16 of [A-Za-z0-9_-]. 1 when valid.
int seatapi_name_ok(const char *name);
// What signs a profile in where a PIN goes: six digits, or a device key (seatapi_is_device_key).
int seatapi_pin_ok(const char *pin);
// A device key: "d." 8 hex digits "." 32 hex digits, lowercase. It is never shown as a PIN, and never registers.
int seatapi_is_device_key(const char *pin);
// The server's base URL from a setting: trimmed, a missing scheme gets https://, no trailing '/'. 0 when unusable.
int seatapi_base(const char *setting, char *out, size_t cap);

// ---- the accounts address (Identity's docs/identity-provider.md)
// Every server has an identity origin: the Identity Provider it names (its Beholder listing's and its status's
// `identity`), else itself. The account calls below (profiles, presence, privacy, friends, reports) take an accounts
// address: a seat server's base URL (they go to /seat/v1/...), or an Identity Provider's base URL tagged with
// SEATAPI_IDENTITY_TAG (they go to /identity/v1/..., the same routes). The tag is never sent. Seats (join, poll, leave,
// status, ping) always take the game server's own base URL.
#define SEATAPI_IDENTITY_TAG "#identity"
// The accounts address of a server: its Identity Provider's when identity names one (base URL + tag), else the server
// itself (seatapi_base of server). 0 when the one that is used is unusable. A server that names itself is local.
int seatapi_accounts_base(const char *server, const char *identity, char *out, size_t cap);
// 1 when base is an Identity Provider's accounts address.
int seatapi_is_identity(const char *base);
// The address without the tag: what a player reads, and what a token's audience or a key is made of.
void seatapi_untag(const char *base, char *out, size_t cap);
// The URL of path ("/seat/v1/...") at base, as every call here builds it: at an accounts address of an Identity
// Provider, /seat/v1/x is its /identity/v1/x. For a caller with a route of its own (plat_http). 0 when it does not fit.
int seatapi_url(const char *base, const char *path, char *out, size_t cap);

// ---- flat JSON readers for the server's answers (no escapes in its keys; string values are unescaped)
int seatapi_json_str(const char *body, const char *key, char *out, size_t cap);
int seatapi_json_int(const char *body, const char *key, long long *out);
int seatapi_json_bool(const char *body, const char *key, int *out);   // true / false; 0 for anything else
// The value of key when it is an array or object: its first and one-past-last byte (brackets included). 0 if none.
int seatapi_json_span(const char *body, const char *key, const char **begin, const char **end);

// ---- profiles
// POST /seat/v1/profiles {name}: registers name; its PIN (shown once) into pin. 201 on success.
SeatApiResult seatapi_register(const char *base, const char *name, char pin[SEATAPI_PIN_LEN + 1]);
// POST /seat/v1/profiles {name, pin}: the profile again, with the PIN the player already has, after the server purged
// it (unused for 30 days: a call with name and PIN answers 404 PROFILE_NOT_FOUND). 201 restored; 409 NAME_REGISTERED:
// someone else took the name meanwhile.
SeatApiResult seatapi_restore(const char *base, const char *name, const char *pin);
// The same call with the PIN the server registered into got: pin NULL registers (seatapi_register); with a PIN a
// server older than 1.2.0 ignores it and picks its own, which is then the only copy. 201 on success.
SeatApiResult seatapi_register_with(const char *base, const char *name, const char *pin, char got[SEATAPI_PIN_LEN + 1]);
// GET /seat/v1/profiles/{name}: is the name someone's? (Names are public.) 200 on success.
typedef struct {
    int registered;   // a profile has it
    int reserved;     // the server keeps it for someone (it registers with 403 NAME_RESERVED)
} SeatApiProfile;
SeatApiResult seatapi_profile_get(const char *base, const char *name, SeatApiProfile *out);

enum { SEATAPI_PRIVACY_VERSION_MAX = 64 };   // lower-case hex SHA-256 of the policy's text

// ---- status: the lobby the seats lead to
typedef struct {
    char lobby[128];       // NPLN host:port
    int voice_port;        // 0: the server has voice off
    int nat_port;          // UDP port of its NAT check responder; 0: off, or an older server (then the stock 10025)
    // The certificate the lobby's TLS answers with: PEM, malloc'd (free it), NULL when the server has none. The mod
    // itself must make the game trust it before the game's first connection; nothing here does (README.md)
    char *lobby_ca;
    int seats_total, seated, queued;
    int report_kinds;      // SEATAPI_KIND_* bits: the kinds of report the server takes a `kind` for (0: an older server)
    char name[64];         // the server's own name
    // `privacy: {version, enforced}` (servers from 1.3.1; "" and 0 before): the policy's version, and whether seats,
    // friends and reports are refused without the consent to it
    char privacy_version[SEATAPI_PRIVACY_VERSION_MAX + 1];
    int privacy_enforced;
    // The Identity Provider whose accounts the server's players use, as a base URL; "" when its own (local
    // identity). The policy above is then that Identity Provider's.
    char identity[256];
    // An Identity Provider's status: players sign in with Discord there (`discordSignIn`, seatapi_signin_*)
    int discord_sign_in;
} SeatApiStatus;
SeatApiResult seatapi_status(const char *base, SeatApiStatus *out);
// The kinds a status body lists in `reportKinds` (["voice","camera"]), as SEATAPI_KIND_* bits; 0 without the field.
// Pure (tests/test_seatapi.c).
enum { SEATAPI_KIND_VOICE = 1, SEATAPI_KIND_CAMERA = 2 };
int seatapi_report_kinds(const char *status_body);

// ---- sessions (a seat). The view of a session after a join or a poll.
typedef struct {
    char session_id[80], session_key[160];   // the key only after a join
    char state[16];                          // "seated" or "queued"
    int position, seats_total;
    int next_poll_ms;
    char ticket[520], ticket_lobby[128];     // seated
    char room[400];                          // the view's "room" object as the server wrote it; "" for null or none
} SeatApiView;
SeatApiResult seatapi_join(const char *base, const char *name, const char *pin, SeatApiView *out);
SeatApiResult seatapi_poll(const char *base, const char *session_id, const char *session_key, SeatApiView *out);
SeatApiResult seatapi_leave(const char *base, const char *session_id, const char *session_key);

// ---- seats on a server that trusts an Identity Provider
enum { SEATAPI_TOKEN_MAX = 1024 };
// POST /identity/v1/tokens {aud} (bearer: a presence token of accounts, an Identity Provider's accounts address): an
// identity token for the server aud (its base URL), lasting about 10 minutes. 200 on success. 403 PRIVACY_REQUIRED:
// the consent first.
SeatApiResult seatapi_identity_token(const char *accounts, const char *presence_token, const char *aud, char *token,
                                     size_t cap);
// The whole of it with a name and PIN: sign in at accounts, take a token for server, end that sign-in. It names this game
// (NPLN_PRODUCT_GAME) where the Identity Provider has apps. 200 on success; the sign-in's or the token's refusal else.
SeatApiResult seatapi_identity_token_for(const char *accounts, const char *name, const char *pin, const char *server,
                                         char *token, size_t cap);
// POST /seat/v1/sessions {identityToken}: a seat for the token's player. 201 on success; 401 TOKEN_INVALID; 400
// IDENTITY_LOCAL: the server keeps its own accounts (seatapi_join).
SeatApiResult seatapi_join_token(const char *base, const char *identity_token, SeatApiView *out);
// A seat at server for the account at accounts, whichever kind: name and PIN on a server with its own accounts; an
// identity token taken with them on one that trusts an Identity Provider. 201 on success.
SeatApiResult seatapi_join_account(const char *server, const char *accounts, const char *name, const char *pin,
                                   SeatApiView *out);
// PUT /seat/v1/sessions/{id}/identity {identityToken}: a seated session's fresh token; the server reads the player's
// friends with it again (at most once a minute). 204 on success.
SeatApiResult seatapi_session_identity(const char *base, const char *session_id, const char *session_key,
                                       const char *identity_token);
// PUT /identity/v1/presence/activity {game, server, joinable} (bearer: the presence token): what the player plays and
// where, which friends see ("playing"). game NULL: DELETE, back at the menu. 204 on success.
SeatApiResult seatapi_activity(const char *accounts, const char *token, const char *game, const char *server, int joinable);

// ---- presence and friends
// POST /seat/v1/presence {name, pin}: a token for the friends routes. Also how a PIN is checked: 401 PIN_WRONG.
SeatApiResult seatapi_presence(const char *base, const char *name, const char *pin, char *token, size_t cap);
SeatApiResult seatapi_presence_end(const char *base, const char *token);
// The same sign-in with everything its answer says: the name as the server spells it, and what the server holds of
// the player's consent to its privacy policy (privacy_known 0: a server before 1.3.1, which keeps none).
typedef struct {
    char token[160];
    char name[SEATAPI_NAME_MAX + 1];
    int privacy_known, privacy_accepted, privacy_enforced;
    char privacy_version[SEATAPI_PRIVACY_VERSION_MAX + 1];   // the policy's current version
    int apps;                       // an Identity Provider whose games are registered: its tokens name one (below)
    int only_plays;                 // signed in with a play key: it plays, and changes nothing about the account ...
    char only_game[24 + 1];         // ... and plays this game alone ("": every game)
    int keeps_friends;              // it removes no friend (403 KEY_LIMITED): the player does, on the site or in a launcher
} SeatApiPresence;
SeatApiResult seatapi_sign_in(const char *base, const char *name, const char *pin, SeatApiPresence *out);

// ---- apps: an Identity Provider whose games are registered (Identity's docs/identity-provider.md, "Apps")
// An app key as its developer copies it from the network's site: "app_<id>_<24 hex>". It names the game or launcher, and
// is no secret. The id is 3 to 24 of a-z 0-9. 1 when it has that form. Below, NULL is this product's own, NPLN_PRODUCT_APP_KEY.
enum { SEATAPI_APP_KEY_MAX = 4 + 24 + 1 + 24 };
int seatapi_app_key_ok(const char *app_key);
// seatapi_identity_token for whoever signed in as who (seatapi_sign_in): it names the game that the token is for (NULL:
// the one of a play key, else NPLN_PRODUCT_GAME) and says whose copy asks (app_key; none when the product has none either),
// where the Identity Provider has apps. 403 with why: APP_UNKNOWN, APP_KEY_ENDED, APP_PAUSED, APP_TEST_ONLY, SERVER_NOT_REGISTERED, KEY_LIMITED.
// For a game server. What the network serves a launcher is for no game: a launcher asks for that with seatapi_identity_token.
SeatApiResult seatapi_identity_token_as(const char *accounts, const SeatApiPresence *who, const char *game, const char *app_key,
                                        const char *aud, char *token, size_t cap);
// A play key: it signs the player in where a PIN goes, for one game, and can't change their account. POST
// /identity/v1/play-keys {game}: a launcher makes one for each game it starts, and gives the game that instead of what it
// signed in with itself. 201 on success. One signed in with an app's own play key can too, when the app is a launcher: those
// end with that key, and there is one for each game, so a new one ends the one before. 403 KEY_LIMITED: a game's key makes
// none; APP_UNKNOWN: a launcher asks for a game that isn't registered.
typedef struct {
    char id[8 + 1];                        // what seatapi_play_key_end takes
    char key[SEATAPI_DEVICE_KEY_LEN + 1];  // shown once
} SeatApiPlayKey;
SeatApiResult seatapi_play_key(const char *accounts, const char *presence_token, const char *game, SeatApiPlayKey *out);
// DELETE /identity/v1/play-keys/{id}: that key ends, and the sign-ins made with it. 204; 404 KEY_NOT_FOUND: it is over already;
// 403 KEY_LIMITED: signed in with a play key, and it is neither that one nor one it made.
SeatApiResult seatapi_play_key_end(const char *accounts, const char *presence_token, const char *id);

// ---- the privacy policy and the consent to it (servers from 1.3.1)
typedef struct {
    char version[SEATAPI_PRIVACY_VERSION_MAX + 1];   // what a consent names; "" when the server's status has none
    int enforced;
    int truncated;   // the text did not fit: text holds its first cap - 1 bytes
} SeatApiPrivacy;
// GET {base}/privacy: the policy as Markdown into text, then the status's privacy.version and enforced (the version is
// the text's SHA-256 and the answer's ETag; the mod reads neither headers nor hashes, and a policy that changed
// between the two calls is caught by the PUT's 409). 200 on success; 404: a server without a policy of its own.
SeatApiResult seatapi_privacy_get(const char *base, char *text, size_t cap, SeatApiPrivacy *out);
// PUT /seat/v1/privacy (presence bearer) {accepted: true, version} or {accepted: false}: 204 stored. 409
// PRIVACY_VERSION: the policy changed, show it again; 404: the server keeps no consent; 401 PRESENCE_NOT_FOUND.
SeatApiResult seatapi_privacy_put(const char *base, const char *token, int accepted, const char *version);
// GET {base}/ping (servers from 1.4.0: 204, empty, no limit) within timeout_ms: *ms gets the round trip, connection
// included (the latency measure times a second call). 204 on success; 404: the server has none.
SeatApiResult seatapi_ping(const char *base, int timeout_ms, int *ms);

enum { SEATAPI_FRIENDS_MAX = 100, SEATAPI_REQUESTS_MAX = 50, SEATAPI_GAME_MAX = 24, SEATAPI_GAME_NAME_MAX = 48,
       SEATAPI_AVATAR_URL_MAX = 143 };
typedef struct {
    char name[SEATAPI_NAME_MAX + 1];
    char state[12];   // friends: "playing", "online", "offline"; requests: ""
    // What a friend plays, when the server says (an Identity Provider; a server's own accounts and older servers: both
    // "", and the friend plays on this server). The id is the game's NPLN_PRODUCT_GAME. The name is the Identity
    // Provider's, for the player to read: "" when it has none for that game. UTF-8, no control characters.
    char game[SEATAPI_GAME_MAX + 1];
    char game_name[SEATAPI_GAME_NAME_MAX + 1];
    // A friend's Discord avatar (friends only, never requests): a 64-pixel PNG on Discord's CDN, or at an address of the
    // Identity Provider's own (https://<host>/identity/v1/pictures/<32 hex digits>.png), to load from there with
    // plat_http_ex and NO bearer (the account's tokens never go along). "" when the server gives none (not tied to
    // Discord, an older server, a server's own accounts) or gives any other address. It changes when the friend's avatar
    // does, so a picture can be cached by its URL.
    char avatar_url[SEATAPI_AVATAR_URL_MAX + 1];
} SeatApiFriend;
typedef struct {
    int nfriends, nincoming, noutgoing;
    SeatApiFriend friends[SEATAPI_FRIENDS_MAX], incoming[SEATAPI_REQUESTS_MAX], outgoing[SEATAPI_REQUESTS_MAX];
    // The signed-in player's own Discord avatar (`myAvatarUrl`), with the same checks as avatar_url above; "" when the
    // server gives none (not tied, an older server).
    char my_avatar_url[SEATAPI_AVATAR_URL_MAX + 1];
} SeatApiFriends;
SeatApiResult seatapi_friends(const char *base, const char *token, SeatApiFriends *out);
// The long poll: with since (the last answer's cursor) the server answers at the next change or after about 25 s.
// cursor gets this answer's cursor (for the next call). since NULL or "": answers at once.
SeatApiResult seatapi_friends_wait(const char *base, const char *token, const char *since, char *cursor,
                                   size_t cursor_cap, SeatApiFriends *out);
SeatApiResult seatapi_friend_request(const char *base, const char *token, const char *name);   // POST: ask / accept theirs
SeatApiResult seatapi_friend_accept(const char *base, const char *token, const char *name);
SeatApiResult seatapi_friend_remove(const char *base, const char *token, const char *name);  // reject, cancel or end (keeps_friends: not end)

// ---- players' profiles (an Identity Provider, and a server that forwards to one: npln 2026-12-18 on)
enum { SEATAPI_PLAYER_FRIENDS_MAX = 200, SEATAPI_RELATION_MAX = 7, SEATAPI_VISIBILITY_MAX = 8 };
typedef struct {
    char name[SEATAPI_NAME_MAX + 1];              // as registered
    char avatar_url[SEATAPI_AVATAR_URL_MAX + 1];  // checked as SeatApiFriend's; "" for none
    char relation[SEATAPI_RELATION_MAX + 1];      // "owner", "friend", "member"
    // Presence, shown only to the owner and their friends: online -1 when not shown, else 0 or 1. playing 1 with game
    // (an NPLN_PRODUCT_GAME) and game_name (the Identity Provider's name for it, "" if none) when they play.
    int online, playing;
    char game[SEATAPI_GAME_MAX + 1];
    char game_name[SEATAPI_GAME_NAME_MAX + 1];
    char friends_visibility[SEATAPI_VISIBILITY_MAX + 1];   // "everyone", "members", "me"
    // friends_shown 0: the owner keeps the list from this player (friends_visibility "me"). The owner's own list has each
    // friend's state, game and game_name; anyone else's, names and avatars only.
    int friends_shown, nfriends;
    SeatApiFriend friends[SEATAPI_PLAYER_FRIENDS_MAX];
} SeatApiPlayer;
// GET /seat/v1/players/{name} (presence bearer): name NULL or "me" for the signed-in player's own. About 50 KB: keep
// it off small stacks. 200; 404 PROFILE_NOT_FOUND; 401 PRESENCE_NOT_FOUND; 429 RATE_LIMITED (others' profiles: 20 a
// minute); 400 NAME_INVALID before any call.
SeatApiResult seatapi_player(const char *base, const char *token, const char *name, SeatApiPlayer *out);
// PUT /seat/v1/players/me/friends-visibility {friendsVisibility}: who sees the signed-in player's friends list
// ("everyone", "members", "me"). 200; 400 VISIBILITY_INVALID (also before any call, for another value).
SeatApiResult seatapi_friends_visibility(const char *base, const char *token, const char *visibility);

// ---- sign in with Discord (an Identity Provider whose status says discordSignIn; Identity's docs/identity-provider.md)
enum { SEATAPI_SIGNIN_CODE_MAX = 16, SEATAPI_SIGNIN_TOKEN_MAX = 80 };
typedef struct {
    char code[SEATAPI_SIGNIN_CODE_MAX + 1];         // "K7Q2-M9XD": what the game shows
    char url[300];                                  // the page the browser opens (and the QR code holds)
    char poll_token[SEATAPI_SIGNIN_TOKEN_MAX + 1];
    int expires_in, interval;                       // seconds
} SeatApiSignin;
// POST /seat/v1/discord/oauth/begin {device}: a sign-in starts. accounts must be an Identity Provider's accounts address;
// device (what the game calls this device) may be NULL. 200 on success.
SeatApiResult seatapi_signin_begin(const char *accounts, const char *device, SeatApiSignin *out);
// The same as an app: {device, appKey}. Where the Identity Provider has apps, the page is on the network's site (wherever it says
// that is: an https address), which says whose app asks, and DONE brings a play key (only_plays): a game's plays that game, a
// launcher's every one. Elsewhere it is the sign-in above. 403 before any page: APP_UNKNOWN, APP_KEY_ENDED, APP_PAUSED,
// APP_BANNED; 400 APP_KEY_INVALID before any call.
SeatApiResult seatapi_signin_begin_app(const char *accounts, const char *device, const char *app_key, SeatApiSignin *out);
// Link Discord: the same, {"mode":"link", name, pin} - the gamertag (made with a PIN) is tied to the Discord account
// that logs in. 401 PIN_WRONG, 409 GAMERTAG_HAS_DISCORD (tied already) before any page.
SeatApiResult seatapi_signin_begin_link(const char *accounts, const char *device, const char *name, const char *pin, SeatApiSignin *out);
enum {
    SEATAPI_SIGNIN_WAITING = 1,     // the browser has not come back from Discord
    SEATAPI_SIGNIN_CONFIRMING,      // the browser shows the confirmation page
    SEATAPI_SIGNIN_CHOOSE,          // a Discord account with no gamertag: suggested; seatapi_signin_finish
    SEATAPI_SIGNIN_DONE,            // name and secret to keep: the device key, or the PIN of a gamertag made now
    SEATAPI_SIGNIN_FAILED,          // code and message say why (CANCELLED, BANNED, DISCORD_TOO_NEW, NOT_JOINED, ...)
};
typedef struct {
    int state;                                      // SEATAPI_SIGNIN_*
    char suggested[SEATAPI_NAME_MAX + 1];           // CHOOSE
    char discord_name[64];                          // CHOOSE: the Discord account's display name
    char avatar_url[SEATAPI_AVATAR_URL_MAX + 1];    // CHOOSE, DONE: checked as SeatApiFriend's, else ""
    char name[SEATAPI_NAME_MAX + 1];                // DONE
    char secret[SEATAPI_SECRET_MAX + 1];            // DONE: what signs in where a PIN goes: this device's key, or pin
    char pin[SEATAPI_PIN_LEN + 1];                  // DONE after finish: the new gamertag's PIN (keep it unseen); else ""
    int created;                                    // DONE: the gamertag was made now
    int only_plays;                                 // DONE of an app's sign-in: secret is a play key
    int linked;                                     // DONE of a Link Discord: name is tied (no secret: the PIN kept)
    char code[48], message[200];                    // FAILED
    char gamertag[SEATAPI_NAME_MAX + 1];            // FAILED with DISCORD_HAS_GAMERTAG: the one that account has
} SeatApiSigninState;
// POST /seat/v1/discord/oauth/poll {pollToken}: where the sign-in is. 200 with out->state; 404 SIGN_IN_NOT_FOUND: over
// or older than 10 minutes. DONE and FAILED come once.
SeatApiResult seatapi_signin_poll(const char *accounts, const char *poll_token, SeatApiSigninState *out);
// POST /seat/v1/discord/oauth/finish {pollToken, name}: the gamertag of a CHOOSE sign-in. 200 with out->state DONE; a
// refused name (NAME_INVALID, NAME_REGISTERED, NAME_RESERVED, CREATE_WAIT, ...) leaves the sign-in at CHOOSE.
SeatApiResult seatapi_signin_finish(const char *accounts, const char *poll_token, const char *name, SeatApiSigninState *out);
// The answer of a poll or a finish into out. Pure (tests/test_seatapi.c). 0 when it is none of the states.
int seatapi_signin_parse(const char *body, SeatApiSigninState *out);

// ---- the account and voice-chat reports (seat server 1.2.0)
// DELETE /seat/v1/profiles/{name} {pin}: the profile, its PIN, friendships, presences and seats, and the reports it
// filed, gone; the name is free again. 204 deleted; 404 PROFILE_NOT_FOUND is as good (nothing left); 403/401 wrong PIN;
// 409 (403 before December 2026): an Identity Provider that has this done on its site, or a sign-in with a play key.
SeatApiResult seatapi_profile_delete(const char *base, const char *name, const char *pin);

enum { SEATAPI_REPORT_DETAILS_MAX = 500 };
// The reasons the server takes, in the order the page lists them.
#define SEATAPI_REPORT_REASONS "harassment", "hate", "sexual", "threats", "disruption", "other"
typedef struct {
    char reported[SEATAPI_NAME_MAX + 1];
    char reason[16];
    char status[8];   // "open" or "closed"
    char kind[8];     // "voice" or "camera" ("voice" when the server does not say: its default)
    long long created;
} SeatApiReport;
// GET /seat/v1/reports (presence bearer): the caller's open report; *has 0 when none. 200 on success.
SeatApiResult seatapi_report_get(const char *base, const char *token, SeatApiReport *out, int *has);
// POST /seat/v1/reports {name, reason, details, kind?}: 201 filed. 409 REPORT_ACTIVE (one open at a time), 404
// REPORT_UNKNOWN (no such player), 400 REPORT_SELF / REPORT_INVALID, 429 (5 tries a day). details may be "" (cut at 500
// characters).
// kind: "voice" or "camera", sent as the body's optional `kind`; NULL or "": the field is left out, which is what a
// server that does not list the kind in its status must get (seatapi_report_kinds; it files a voice report).
SeatApiResult seatapi_report_file(const char *base, const char *token, const char *name, const char *reason,
                                  const char *details, const char *kind, SeatApiReport *out);
// The body of that call into json. 0 when the name, the reason or the kind is not one the server takes, or it does
// not fit. Pure (tests/test_seatapi.c).
int seatapi_report_body(char *json, size_t cap, const char *name, const char *reason, const char *details, const char *kind);
// DELETE /seat/v1/reports: the open report withdrawn. 204; 404 REPORT_NOT_FOUND.
SeatApiResult seatapi_report_withdraw(const char *base, const char *token);

// ---- what went wrong for the player, as the game saw it (a communication error, say): servers from npln 2026-12-29
// POST /seat/v1/sessions/{id}/diag (bearer: the session key). The seat writes the report to its log as one line, beside
// the lobby's, with the player, their lobby room and whether they host it, and keeps it nowhere else. A report is a flat
// JSON object: "kind" (1-32 of a-z, 0-9, _ and -), up to 30 more fields (a string of up to 256 characters, a number, true,
// false, null, or a list of up to 16 of those) and "log", up to 40 lines of up to 240 characters: SEATAPI_DIAG_MAX bytes in
// all. The server cuts addresses out of it too. One a minute per player.
// 204 taken; 429 a second within the minute, or past 30 a minute from everyone (retry_after: count it in the next one);
// 400 DATA_INVALID (400 HTTP_400 for JSON that does not parse); 404 SESSION_NOT_FOUND (the seat ended: keep it for the next
// seat); 413 too large; 404 HTTP_404 on a server without the route.
enum { SEATAPI_DIAG_MAX = 12 * 1024, SEATAPI_DIAG_FIELDS = 30, SEATAPI_DIAG_LIST = 16, SEATAPI_DIAG_LOG_LINES = 40,
       SEATAPI_DIAG_LINE_MAX = 240, SEATAPI_DIAG_TEXT_MAX = 256 };
typedef struct {
    char json[SEATAPI_DIAG_MAX];
    size_t len;
    int fields, log_lines;   // log_lines: the lines that fit
    int in_log, closed, bad;   // bad: a field refused or something did not fit; seatapi_diag_end then gives NULL
} SeatApiDiag;
// Build one: begin with its kind, then its fields (a key is 1-32 of A-Z, a-z, 0-9 and _, and neither "kind" nor "log"),
// then at most once its log. Text is cut to its limit, control characters dropped and addresses cut out (seatapi_redact);
// a game still cuts out what only it knows (account ids, other players' names). A field refused (a bad key, the 31st, one
// after the log, a NULL list with n > 0) voids the whole report: seatapi_diag_end gives NULL. A SeatApiDiag is 12 KiB and
// each call takes about 6 KiB of stack: keep it static or on the heap, and build it on a worker, not a small game thread.
// Pure (tests/test_seatapi.c).
void seatapi_diag_begin(SeatApiDiag *d, const char *kind);
void seatapi_diag_str(SeatApiDiag *d, const char *key, const char *value);   // NULL: null
void seatapi_diag_int(SeatApiDiag *d, const char *key, long long value);
void seatapi_diag_num(SeatApiDiag *d, const char *key, double value);       // not finite: null
void seatapi_diag_bool(SeatApiDiag *d, const char *key, int value);         // < 0: null
void seatapi_diag_strs(SeatApiDiag *d, const char *key, const char *const *items, int n);
// The log's lines, oldest first: the newest that fit (at most 40) go in, in that order.
void seatapi_diag_log(SeatApiDiag *d, const char *const *lines, int n);
// The body, or NULL when a field was refused or it did not fit.
const char *seatapi_diag_end(SeatApiDiag *d);
SeatApiResult seatapi_diag_send(const char *base, const char *session_id, const char *session_key, const char *json);
// s with every IPv4 and IPv6 address (and its port) as <ip>, the way the server finds them: a run of hex digits, dots,
// colons and brackets with four dot-separated numbers of at most 255, or three or more colons between hex groups (a
// time, 18:52:09, has two). Pure.
void seatapi_redact(const char *s, char *out, size_t cap);

#endif
