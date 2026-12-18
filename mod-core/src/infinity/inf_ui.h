// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The builder the Infinity Account page (inf_page.h) is described with: a neutral version of a runtime's declarative
// page builder (the mod runtimes' MkwUiBuilder, SarUiBuilder). The page says what is on it, top to bottom, in every
// build; the runtime draws it in its own style, in the start screen and in game alike, with its own input (pad,
// keyboard, mouse, touch, its on-screen keyboard). A mod fills one InfUi per build from its runtime's builder, a few
// lines per entry.
//
// Self-contained on purpose (no other include of this project's). Every text is UTF-8, already in the player's
// language. An id names an element for the player's input: unique within a build, stable between builds. Valid for one
// build only, on the thread of that build.
#ifndef INF_INF_UI_H
#define INF_INF_UI_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// tones: the runtime's (MKW_UI_TONE_* has the same values)
enum { INF_TONE_NORMAL, INF_TONE_DIM, INF_TONE_INFO, INF_TONE_OK, INF_TONE_WARN, INF_TONE_ERROR };
// button styles: the runtime's (MKW_UI_BUTTON_NORMAL, PRIMARY, DANGER), and QUIET: a way aside ("Other ways to sign
// in", "Skip for now"), drawn small or as a link; DISCORD: "Sign in with Discord", in Discord's blurple (#5865F2) with
// its logo where the runtime can. A runtime without one draws QUIET as NORMAL and DISCORD as PRIMARY (the mod maps it).
enum { INF_BUTTON_NORMAL, INF_BUTTON_PRIMARY, INF_BUTTON_DANGER, INF_BUTTON_QUIET, INF_BUTTON_DISCORD };
// what a hero stands for
enum {
    INF_HERO_WELCOME,   // no account yet, or one on its way (steps 1 and 2): the network's welcome, the logo first
    INF_HERO_READY,     // the welcome's last step: the player, ready ("You're good to go!")
    INF_HERO_ACCOUNT,   // the signed-in page: the player and where they play
};
// The banner at the top of the page, compact (one row: avatar, then title over subtitle, the detail at the right):
// drawn by the mod in its own style (the network's art, its logo, a glow), with the avatar round and ringed in the
// tone's colour. Its texts are real text.
typedef struct InfHero {
    int kind;               // INF_HERO_*
    uint32_t avatar;        // the player's avatar texture, round; 0: none (yet). It turns non-zero when Discord was
                            // just linked: the mod may pop it in.
    const char *title;      // "Welcome to Infinity!", or the gamertag
    const char *subtitle;   // "Online on Infinity Official", "You're good to go!", the gamertag; NULL: none
    const char *detail;     // at the right, in the tone's colour: the server's players and round trip ("4/50  23 ms");
                            // NULL: none
    int tone;               // the account's state, for the ring: OK online, WARN waits for the player, ERROR the last
                            // action failed, DIM no account yet
} InfHero;
// what a text field takes (the runtime's keyboard offers that, and lets in nothing else)
enum {
    INF_FIELD_NAME = 1,      // a gamertag: 3 to 16 of A-Z a-z 0-9 _ -
    INF_FIELD_PIN = 2,       // six digits, shown as dots
    INF_FIELD_ADDRESS = 3,   // a server's address or URL, up to 255 bytes
};

typedef struct InfUi {
    void *ctx;                  // passed back to every entry
    int opened;                 // 1 in the first build after the page came on screen
    const char *play_label;     // the play button's text ("Go race!"); NULL: the catalog's "Play"

    // -- layout and text: all needed
    void (*heading)(void *ctx, const char *text);                 // a title line
    void (*section)(void *ctx, const char *title);                // a group heading
    void (*text)(void *ctx, int tone, const char *text);          // a paragraph, wrapped
    void (*busy)(void *ctx, const char *text);                    // the runtime's spinner and text
    void (*spacer)(void *ctx, float height);                      // units: 1080 lines = a full screen
    void (*disabled)(void *ctx, int on);                          // what follows is greyed out and inert, until off
    // -- input: all needed
    // A card: an alert at the top of the page ("Choose a server first"). 1 when pressed.
    int (*card)(void *ctx, const char *id, const char *title, const char *text, int tone);
    // A text field: buf (cap bytes) holds the text and gets the player's when they leave the field. 1 then.
    int (*field)(void *ctx, const char *id, const char *label, const char *hint, char *buf, int cap, int kind);
    int (*button)(void *ctx, const char *id, const char *label, int style);          // 1 when pressed
    int (*row)(void *ctx, const char *id, const char *label, const char *value);     // a row that acts; 1 when pressed
    // A question over the page, asked in every build while it stands: 0 while unanswered, 1 for yes, -1 for no (Cancel,
    // Back), each once. One at a time.
    int (*ask)(void *ctx, const char *id, const char *title, const char *text, const char *yes, int style);
    // A list: list_item calls between the two. list_item: 1 when the item was pressed, 2 when its action was.
    void (*list_begin)(void *ctx, const char *id, const char *empty_text);
    int (*list_item)(void *ctx, const char *id, const char *title, const char *subtitle, const char *detail, int tone,
                     const char *action);
    void (*list_end)(void *ctx);

    // -- optional: NULL when the runtime or the mod has none
    // The banner on top (InfHero), full width; NULL: a heading, and the avatar as an image.
    void (*hero)(void *ctx, const InfHero *hero);
    // How far the player is: step of total (1-based) with a short text; NULL: the text alone.
    void (*steps)(void *ctx, int step, int total, const char *text);
    // A switch: *on is flipped when the player flips it, 1 then. caption: a line under it (NULL none). NULL: a row
    // whose value says on or off.
    int (*toggle)(void *ctx, const char *id, const char *label, const char *caption, int *on);
    // A long text in the runtime's document area (Markdown, the privacy policy): text is len bytes, the same while rev
    // is; the mod hands it to its runtime when rev changes. NULL: the page offers the browser instead.
    void (*document)(void *ctx, const char *id, const char *text, unsigned len, uint32_t rev);
    // A panel at the side over the page, while the page asks for it in each build: title, and a Markdown text as
    // document's (text NULL: it is being read; a spinner). Returns 1 in the build the player closed it. NULL: the page
    // shows the text as a part of its own, with Back.
    int (*sidebar)(void *ctx, const char *id, const char *title, const char *text, unsigned len, uint32_t rev);
    // An image: a texture of the mod's (a Discord avatar), width x height units.
    void (*image)(void *ctx, uint32_t texture, float width, float height);
    // Centred: what follows is in a narrower centred column (on 1) until off (0).
    void (*centered)(void *ctx, int on);
    uint32_t (*avatar)(void *ctx, const char *url);   // the texture of a Discord avatar URL; 0 while it loads
    // A QR code (a page to open on a phone): size x size modules, row-major, 1 dark; drawn dark on white with a quiet
    // zone of 4 modules around it, width units wide in all. NULL: the page shows the address as text only.
    void (*qr)(void *ctx, const uint8_t *modules, int size, float width);
    int (*copy)(void *ctx, const char *text);         // to the clipboard; 1 done
    // The play button: shown where the player is ready (the start screen's Play, the game's online menu). The page
    // stays as it is; the mod closes it if it likes.
    void (*play)(void *ctx);
    // The mod's own lines: alerts calls card for each of its alerts (hacks on: online off); status, on the account
    // home under the play button, draws its own lines when it has any - a list of its own (list_begin, list_items such
    // as its seat: "Seat", "In a room with 6 players", tone OK for its dot, list_end), or nothing at all. Called with
    // the InfUi itself.
    void (*alerts)(const struct InfUi *ui);
    void (*status)(const struct InfUi *ui);
    // What the game keeps and why, over the consent (text calls: "Online play is for adults", "Voice is never
    // recorded"): the mod's, in its words.
    void (*privacy_notes)(const struct InfUi *ui);
} InfUi;

#ifdef __cplusplus
}
#endif

#endif
