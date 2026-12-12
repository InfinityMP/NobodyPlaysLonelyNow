// The Infinity overlay: a dark tint over everything, and one small modal in the middle where the player picks a
// gamertag, links Discord and starts playing. Connection details (the server list, the directory, an address) stay
// behind a small "Advanced" button in the modal's corner.
//
// It draws from an InfAccountView and acts through InfAccountActions (account_view.h), and nothing else: no network, no
// files, no lock, so it runs on the present thread. Each frame the mod's overlay callback fills an InfFrame from its
// runtime (rect, text and triangles of the runtime's overlay; its input events) and calls inf_overlay_draw.
//
// Text goes through the runtime's own text (InfFrame.text): its font, and its shaping for every language. The overlay's
// own triangles draw only shapes (the logo, the spinner); they need one white texture of the mod's (white_texture).
//
// Threads: inf_overlay_open, close, is_open and wants_text from any thread; inf_overlay_draw from the one thread that
// draws the overlay.
#ifndef INF_INF_OVERLAY_H
#define INF_INF_OVERLAY_H

#include "account_view.h"

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// The same layout as the runtimes' overlay draw lists (mkw_plugin.h MkwDrawList, sar_plugin.h SarDrawList): a mod passes
// its runtime's triangles function through a cast.
typedef struct InfDrawVert { float x, y, u, v; uint32_t col; } InfDrawVert;   // col: bytes R, G, B, A in memory
typedef struct InfDrawCmd { float clip[4]; uint32_t texture, vtx_offset, idx_offset, idx_count; } InfDrawCmd;
typedef struct InfDrawList {
    const InfDrawVert *vtx;
    const uint16_t *idx;
    const InfDrawCmd *cmd;
    uint32_t n_vtx, n_idx, n_cmd;
} InfDrawList;

// The same layout as MkwInputEvent / SarInputEvent.
enum { INF_EV_KEY, INF_EV_TEXT, INF_EV_MOUSE_POS, INF_EV_MOUSE_BUTTON, INF_EV_MOUSE_WHEEL, INF_EV_FOCUS };
typedef struct InfInputEvent {
    uint8_t type, down, repeat, mods;
    uint32_t code;               // KEY: the USB HID usage (Enter 40, Esc 41, Backspace 42, Tab 43, arrows 79-82)
    float x, y;
    char text[8];
} InfInputEvent;

// The pad, as the mod reads it: the buttons that went down this frame (edges, not levels).
enum { INF_PAD_UP = 1, INF_PAD_DOWN = 2, INF_PAD_LEFT = 4, INF_PAD_RIGHT = 8, INF_PAD_OK = 16, INF_PAD_BACK = 32 };

typedef struct InfFrame {
    float width, height;         // the picture, in pixels
    float scale;                 // the runtime's UI scale: 1 at 1080 lines
    float line_height;           // of the runtime's text
    float dt;                    // seconds since the last frame
    void (*rect)(float x0, float y0, float x1, float y1, uint32_t rgba, float rounding);   // rgba: 0xRRGGBBAA
    void (*text)(float x, float y, uint32_t rgba, const char *utf8);
    void (*text_size)(const char *utf8, float *w, float *h);
    void (*triangles)(const InfDrawList *lists, int n);   // NULL: the shapes are left out
    uint32_t white_texture;      // a texture of one white texel, for the triangles; 0: shapes left out
    const InfInputEvent *events; // this frame's input while the overlay has it; NULL else
    uint32_t n_events, event_size;
    uint32_t pad;                // INF_PAD_* that went down this frame
} InfFrame;

void inf_overlay_open(void);
void inf_overlay_close(void);    // fades out
int inf_overlay_is_open(void);   // 1 while shown, also while it fades out: the mod keeps it drawn and the input captured
int inf_overlay_wants_text(void);   // a text field has the focus: the mod asks its runtime for typed text

// One frame. a's functions are called from inside this call.
void inf_overlay_draw(const InfFrame *f, const InfAccountView *v, const InfAccountActions *a);

#ifdef __cplusplus
}
#endif

#endif
