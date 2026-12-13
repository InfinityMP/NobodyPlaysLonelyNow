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
// button styles: the runtime's (MKW_UI_BUTTON_NORMAL, PRIMARY, DANGER)
enum { INF_BUTTON_NORMAL, INF_BUTTON_PRIMARY, INF_BUTTON_DANGER };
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
    // How far the player is: step of total (1-based) with a short text; NULL: the text alone.
    void (*steps)(void *ctx, int step, int total, const char *text);
    // An image: a texture of the mod's (a Discord avatar), width x height units.
    void (*image)(void *ctx, uint32_t texture, float width, float height);
    // Centred: what follows is in a narrower centred column (on 1) until off (0).
    void (*centered)(void *ctx, int on);
    uint32_t (*avatar)(void *ctx, const char *url);   // the texture of a Discord avatar URL; 0 while it loads
    int (*copy)(void *ctx, const char *text);         // to the clipboard; 1 done
    // The play button: shown where the player is ready (the start screen's Play, the game's online menu). The page
    // stays as it is; the mod closes it if it likes.
    void (*play)(void *ctx);
    // The mod's own lines: alerts calls card for each of its alerts (hacks on: online off), status adds rows to the
    // signed-in status (its seat: "In a room with 6 players"). Called with the InfUi itself.
    void (*alerts)(const struct InfUi *ui);
    void (*status)(const struct InfUi *ui);
} InfUi;

#ifdef __cplusplus
}
#endif

#endif
