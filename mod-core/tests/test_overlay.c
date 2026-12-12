// The Infinity overlay: src/infinity/inf_overlay.c, drawn into a recording frame (and an SVG of each screen, for a look).
//
//   test_overlay OUTDIR
//
// Each screen with the view that leads to it, what typing, the mouse, Tab and the pad do there, which action each
// button calls, the Advanced corner, back and closing (Esc, a click on the tint, Play), the fade, and that nothing is
// drawn or done while closed.
#undef NDEBUG
#include "../src/infinity/inf_overlay.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) {
    (void)key;
    return en;
}

static char g_out[600];
enum { W = 1920, H = 1080 };
#define LH 26.0f

// ---- a frame that records what is drawn
static struct {
    char svg[1 << 18];
    size_t n;
    int rects, texts, tris;
    struct { float x, y; char s[128]; } text[128];
    int ntext;
} R;

static void put(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
#include <stdarg.h>
static void put(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int k = vsnprintf(R.svg + R.n, sizeof R.svg - R.n, fmt, ap);
    va_end(ap);
    if (k > 0 && R.n + (size_t)k < sizeof R.svg) R.n += (size_t)k;
}
static void colour(uint32_t rgba, char *out) {
    snprintf(out, 64, "fill=\"#%06x\" fill-opacity=\"%.3f\"", rgba >> 8, (double)(rgba & 0xFF) / 255.0);
}
static void f_rect(float x0, float y0, float x1, float y1, uint32_t rgba, float r) {
    char c[64];
    colour(rgba, c);
    put("<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"%.1f\" rx=\"%.1f\" %s/>\n", x0, y0, x1 - x0, y1 - y0, r, c);
    R.rects++;
}
static void f_text(float x, float y, uint32_t rgba, const char *s) {
    char c[64];
    const char *s0 = s;
    colour(rgba, c);
    put("<text x=\"%.1f\" y=\"%.1f\" font-family=\"Segoe UI, sans-serif\" font-size=\"20\" %s>", x, y + LH * 0.75f, c);
    for (; *s; s++) *s == '<' ? put("&lt;") : *s == '&' ? put("&amp;") : put("%c", *s);
    put("</text>\n");
    if (R.ntext < 128) {
        R.text[R.ntext].x = x, R.text[R.ntext].y = y;
        snprintf(R.text[R.ntext].s, sizeof R.text[R.ntext].s, "%s", s0);
        R.ntext++;
    }
    R.texts++;
}
static void f_text_size(const char *s, float *w, float *h) {
    *w = 10.5f * (float)strlen(s), *h = LH;
}
static void f_triangles(const InfDrawList *lists, int n) {
    for (int l = 0; l < n; l++) {
        const InfDrawList *d = &lists[l];
        assert(d->n_cmd >= 1 && d->cmd[0].texture == 7);
        for (uint32_t c = 0; c < d->n_cmd; c++)
            for (uint32_t i = 0; i + 2 < d->cmd[c].idx_count; i += 3) {
                const InfDrawVert *v[3];
                for (int k = 0; k < 3; k++) {
                    uint32_t ix = d->idx[d->cmd[c].idx_offset + i + k] + d->cmd[c].vtx_offset;
                    assert(ix < d->n_vtx);
                    v[k] = &d->vtx[ix];
                }
                uint32_t col = v[0]->col;
                put("<polygon points=\"%.1f,%.1f %.1f,%.1f %.1f,%.1f\" fill=\"#%02x%02x%02x\" fill-opacity=\"%.3f\"/>\n", v[0]->x, v[0]->y,
                    v[1]->x, v[1]->y, v[2]->x, v[2]->y, col & 0xFF, col >> 8 & 0xFF, col >> 16 & 0xFF, (double)(col >> 24) / 255.0);
            }
        R.tris++;
    }
}

// ---- the view and the actions
static InfAccountView V;
static struct {
    int create, sign_in, pin_seen, accept, privacy, discord, check, sign_out, play, refresh, use, address, directory;
    char arg[256], arg2[16];
} A;
static void a_create(void *c, const char *n) { (void)c, A.create++, snprintf(A.arg, sizeof A.arg, "%s", n); }
static void a_sign_in(void *c, const char *n, const char *p) {
    (void)c, A.sign_in++, snprintf(A.arg, sizeof A.arg, "%s", n), snprintf(A.arg2, sizeof A.arg2, "%s", p);
}
static void a_pin_seen(void *c) { (void)c, A.pin_seen++; }
static void a_accept(void *c) { (void)c, A.accept++; }
static void a_privacy(void *c) { (void)c, A.privacy++; }
static void a_discord(void *c) { (void)c, A.discord++; }
static void a_check(void *c) { (void)c, A.check++; }
static void a_sign_out(void *c) { (void)c, A.sign_out++; }
static void a_play(void *c) { (void)c, A.play++; }
static void a_refresh(void *c) { (void)c, A.refresh++; }
static void a_use(void *c, const char *id) { (void)c, A.use++, snprintf(A.arg, sizeof A.arg, "%s", id); }
static void a_address(void *c, const char *s) { (void)c, A.address++, snprintf(A.arg, sizeof A.arg, "%s", s); }
static void a_directory(void *c, const char *s) { (void)c, A.directory++, snprintf(A.arg, sizeof A.arg, "%s", s); }
static const InfAccountActions ACT = {NULL, a_create, a_sign_in, a_pin_seen, a_accept, a_privacy, a_discord, a_check,
                                      a_sign_out, a_play, a_refresh, a_use, a_address, a_directory};

// ---- frames
static InfInputEvent g_ev[64];
static int g_nev;
static uint32_t g_pad;
static void ev_text(const char *s) {
    for (; *s; s++) g_ev[g_nev++] = (InfInputEvent){.type = INF_EV_TEXT, .text = {*s}};
}
static void ev_key(uint32_t code) { g_ev[g_nev++] = (InfInputEvent){.type = INF_EV_KEY, .down = 1, .code = code}; }
static void ev_click(float x, float y) {
    g_ev[g_nev++] = (InfInputEvent){.type = INF_EV_MOUSE_POS, .x = x, .y = y};
    g_ev[g_nev++] = (InfInputEvent){.type = INF_EV_MOUSE_BUTTON, .down = 1, .code = 0, .x = x, .y = y};
}

static void frame(void) {
    R.n = 0, R.ntext = 0, R.rects = R.texts = R.tris = 0;
    put("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"%d\" height=\"%d\" viewBox=\"0 0 %d %d\">\n"
        "<defs><linearGradient id=\"g\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\"><stop offset=\"0\" stop-color=\"#2b4a6f\"/>"
        "<stop offset=\"1\" stop-color=\"#6b3d2a\"/></linearGradient></defs>\n"
        "<rect width=\"%d\" height=\"%d\" fill=\"url(#g)\"/>\n"   // stands for the game's picture
        "<text x=\"60\" y=\"90\" font-family=\"sans-serif\" font-size=\"48\" fill=\"#fff\" fill-opacity=\"0.6\">the game</text>\n",
        W, H, W, H, W, H);
    InfFrame f = {W, H, 1.0f, LH, 0.05f, f_rect, f_text, f_text_size, f_triangles, 7, g_nev ? g_ev : NULL,
                  (uint32_t)g_nev, sizeof(InfInputEvent), g_pad};
    inf_overlay_draw(&f, &V, &ACT);
    put("</svg>\n");
    g_nev = 0, g_pad = 0;
}
static void settle(void) {   // the fade in done
    for (int i = 0; i < 8; i++) frame();
}
static int find(const char *s, float *x, float *y) {
    for (int i = R.ntext - 1; i >= 0; i--)
        if (!strcmp(R.text[i].s, s)) {
            if (x) *x = R.text[i].x + 4;
            if (y) *y = R.text[i].y + LH * 0.5f;
            return 1;
        }
    return 0;
}
static void click_text(const char *s) {
    float x, y;
    assert(find(s, &x, &y));
    ev_click(x, y);
    frame();
}
static void snapshot(const char *name) {
    char path[700];
    snprintf(path, sizeof path, "%s/overlay-%s.svg", g_out, name);
    FILE *fp = fopen(path, "wb");
    assert(fp);
    fwrite(R.svg, 1, R.n, fp);
    fclose(fp);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    snprintf(g_out, sizeof g_out, "%s", argv[1]);

    // closed: nothing at all
    frame();
    assert(!R.rects && !R.texts && !inf_overlay_is_open());

    // loading: the brand and the dots, the corner button not yet
    inf_overlay_open();
    assert(inf_overlay_is_open());
    settle();
    assert(R.rects > 3 && find("INFINITY", NULL, NULL) && R.tris == 1 && !find("Advanced", NULL, NULL));

    // no server: one button, to the list
    V.ready = 1;
    settle();
    assert(find("Choose a server to play online.", NULL, NULL));
    snapshot("no-server");
    ev_key(40);   // Enter on the focused button
    frame();
    frame();   // a new screen shows from the next frame
    assert(A.refresh == 1 && find("Connection", NULL, NULL));
    ev_key(41);   // Esc: back
    frame();
    frame();
    assert(find("Choose a server", NULL, NULL));

    // welcome: a gamertag typed (only what a gamertag may hold), Enter creates it
    V.has_server = 1;
    snprintf(V.server_name, sizeof V.server_name, "Infinity Official");
    settle();
    assert(find("Pick a gamertag to play online.", NULL, NULL) && find("Advanced", NULL, NULL));
    assert(inf_overlay_wants_text());   // the field has the focus at once
    ev_text("Racer 7!");
    frame();
    assert(find("Racer7", NULL, NULL));
    ev_key(42);
    ev_text("_7");
    frame();
    snapshot("welcome");
    ev_key(40);
    frame();
    assert(A.create == 1 && !strcmp(A.arg, "Racer_7"));
    // busy: the button waits; an error under the field
    V.busy = 1;
    ev_key(40);
    frame();
    assert(A.create == 1);
    V.busy = 0;
    snprintf(V.error, sizeof V.error, "Racer_7 is taken. If it's yours, sign in with its PIN.");
    frame();
    assert(find(V.error, NULL, NULL));
    snapshot("welcome-error");
    V.error[0] = 0;

    // the PIN way, by the mouse; Tab between the fields; the pad's OK on the button
    click_text("I already have a PIN");
    frame();
    assert(find("Sign in with your gamertag and PIN.", NULL, NULL));
    assert(find("Racer_7", NULL, NULL));   // the gamertag typed before stays: "taken? sign in with its PIN"
    for (int i = 0; i < 7; i++) ev_key(42);
    ev_text("Rafa");
    frame();
    ev_key(43);   // Tab
    frame();
    ev_text("22x2222");
    frame();
    assert(find("Rafa", NULL, NULL) && find("222222", NULL, NULL));
    snapshot("pin");
    g_pad = INF_PAD_DOWN;   // to the button
    frame();
    assert(!inf_overlay_wants_text());
    g_pad = INF_PAD_OK;
    frame();
    assert(A.sign_in == 1 && !strcmp(A.arg, "Rafa") && !strcmp(A.arg2, "222222"));

    // a new PIN: shown, until "Got it"
    V.pin_new = 1;
    snprintf(V.pin, sizeof V.pin, "482913");
    snprintf(V.name, sizeof V.name, "Racer_7");
    settle();
    assert(find("4 8 2 9 1 3", NULL, NULL));
    snapshot("new-pin");
    click_text("Got it");
    assert(A.pin_seen == 1);
    V.pin_new = 0, V.pin[0] = 0, V.signed_in = 1;

    // Discord first, then the policy
    V.discord_required = 1, V.can_link_discord = 1;
    settle();
    assert(find("Link your Discord account to start playing.", NULL, NULL));
    snapshot("discord");
    ev_key(40);
    frame();
    assert(A.discord == 1);
    click_text("I linked it");
    assert(A.check == 1);
    V.discord_required = 0, V.consent_needed = 1, V.can_read_privacy = 1;
    settle();
    snapshot("privacy");
    click_text("Read it");
    ev_key(40);
    frame();
    assert(A.privacy == 2 && A.accept == 0);   // the focus stayed on "Read it"
    click_text("Accept");
    assert(A.accept == 1);
    V.consent_needed = 0;

    // ready: one button to play
    settle();
    assert(find("Racer_7", NULL, NULL) && find("Online on Infinity Official", NULL, NULL) && find("R", NULL, NULL));
    snapshot("ready");

    // Advanced, from the corner: the list, a server by its row, an address, the directory
    V.nrows = 3;
    const char *names[] = {"Infinity Official", "Rafa's Garage", "Night Owls EU"};
    for (int i = 0; i < 3; i++) {
        snprintf(V.rows[i].id, sizeof V.rows[i].id, "s.%d", i);
        snprintf(V.rows[i].name, sizeof V.rows[i].name, "%s", names[i]);
        snprintf(V.rows[i].detail, sizeof V.rows[i].detail, "%d/12  %d ms", 3 + i, 20 + 30 * i);
    }
    V.rows[0].in_use = 1;
    int refreshed = A.refresh;
    click_text("Advanced");
    frame();
    assert(A.refresh == refreshed + 1 && find("Night Owls EU", NULL, NULL) && find("Back", NULL, NULL));
    snapshot("advanced");
    click_text("Infinity Official");   // in use: nothing
    assert(A.use == 0);
    click_text("Night Owls EU");
    assert(A.use == 1 && !strcmp(A.arg, "s.2"));
    click_text("Server address");
    ev_text("play.example:8905");
    ev_key(40);
    frame();
    assert(A.address == 1 && !strcmp(A.arg, "play.example:8905"));
    click_text("Back");
    frame();
    assert(find("Play", NULL, NULL));

    // Play closes, after its action; the fade still draws a few frames
    click_text("Play");
    assert(A.play == 1 && inf_overlay_is_open());
    for (int i = 0; i < 10; i++) frame();
    assert(!inf_overlay_is_open() && !R.rects);

    // a click on the tint closes; Esc on the main screen too
    inf_overlay_open();
    settle();
    ev_click(20, 20);
    frame();
    for (int i = 0; i < 10; i++) frame();
    assert(!inf_overlay_is_open());
    inf_overlay_open();
    settle();
    ev_key(41);
    frame();
    for (int i = 0; i < 10; i++) frame();
    assert(!inf_overlay_is_open());

    // closed: input does nothing
    ev_key(40);
    frame();
    assert(A.play == 1 && !R.rects);
    printf("test_overlay: ok (%s/overlay-*.svg)\n", g_out);
    return 0;
}
