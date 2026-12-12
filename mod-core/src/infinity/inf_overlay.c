// The Infinity overlay: see inf_overlay.h. Immediate mode: each frame lays the modal out twice, once to measure its height
// and once to draw it centered; the widgets keep no state but the focus and the text being typed.
#include "inf_overlay.h"

#include <math.h>
#include <stdio.h>
#include <string.h>

// INF_TR(key, English): the mod's catalogs, or the English text.
const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define INF_TR(key, en) npln_tr(key, en)

#define LOAD(p) __atomic_load_n((p), __ATOMIC_ACQUIRE)
#define STORE(p, v) __atomic_store_n((p), (v), __ATOMIC_RELEASE)

// ---- colours (0xRRGGBBAA)
#define C_TINT 0x05060ABAu
#define C_PANEL 0x15171EF5u
#define C_EDGE 0x2B2F3CFFu
#define C_FIELD 0x0C0E13FFu
#define C_TEXT 0xECEEF4FFu
#define C_DIM 0x8C92A3FFu
#define C_ACCENT 0x2ED3EEFFu
#define C_ACCENT2 0xD34BEFFFu
#define C_ON_ACCENT 0x0A0C11FFu
#define C_ERROR 0xF87171FFu
#define C_HOVER 0x232734FFu

enum { SCR_MAIN, SCR_PIN, SCR_ADVANCED };
enum { K_ENTER = 40, K_ESC = 41, K_BACKSPACE = 42, K_TAB = 43, K_RIGHT = 79, K_LEFT = 80, K_DOWN = 81, K_UP = 82,
       K_KP_ENTER = 88 };
enum { MAX_FOCUS = 32 };

static int g_open, g_wants_text;   // any thread
// the drawing thread's
static float g_fade, g_time;
static int g_shown, g_screen;
static char g_name[INF_NAME_MAX + 1], g_pin[INF_PIN_LEN + 1], g_address[256], g_directory[256];
static uint32_t g_focus;           // the widget with the focus (its id); 0 none
static uint32_t g_focus_ids[MAX_FOCUS], g_focus_fields;   // this frame's focusable widgets, in order; bit i: a field
static int g_nfocus;

// this frame's input
static struct {
    float mx, my;
    int click;                     // the left button went down at (cx, cy)
    float cx, cy;
    int enter, back, next, prev;
    char typed[64];                // what was typed, in order; '\b': Backspace
} in;
static float g_mx = -1, g_my = -1;

// the layout of the pass in progress
static struct {
    const InfFrame *f;
    int measure;                   // 1: only advance y
    float x0, x1, y, s, lh, alpha;
    int submit;                    // Enter in a field: the screen's primary button acts
} L;

void inf_overlay_open(void) { STORE(&g_open, 1); }
void inf_overlay_close(void) { STORE(&g_open, 0); }
int inf_overlay_is_open(void) { return LOAD(&g_open) || LOAD(&g_wants_text) == 2; }
int inf_overlay_wants_text(void) { return LOAD(&g_wants_text) == 1; }

// ---- drawing helpers (nothing in the measure pass; every colour faded with the overlay)
static uint32_t faded(uint32_t rgba) {
    uint32_t a = (uint32_t)((float)(rgba & 0xFF) * L.alpha + 0.5f);
    return (rgba & 0xFFFFFF00u) | (a > 255 ? 255 : a);
}
static void rect(float x0, float y0, float x1, float y1, uint32_t rgba, float r) {
    if (!L.measure) L.f->rect(x0, y0, x1, y1, faded(rgba), r);
}
static void text(float x, float y, uint32_t rgba, const char *s) {
    if (!L.measure && s && *s) L.f->text(x, y, faded(rgba), s);
}
static float text_w(const char *s) {
    float w = 0, h = 0;
    if (s && *s) L.f->text_size(s, &w, &h);
    return w;
}
static int inside(float x, float y, float x0, float y0, float x1, float y1) { return x >= x0 && x < x1 && y >= y0 && y < y1; }

static uint32_t id_of(const char *key) {
    uint32_t h = 2166136261u;
    for (; *key; key++) h = (h ^ (unsigned char)*key) * 16777619u;
    return h ? h : 1;
}
static void focusable(uint32_t id, int field) {
    if (L.measure || g_nfocus == MAX_FOCUS) return;
    if (field) g_focus_fields |= 1u << g_nfocus;
    g_focus_ids[g_nfocus++] = id;
}

// ---- widgets
static void gap(float px) { L.y += px * L.s; }

static void label(const char *s, uint32_t rgba) {
    float w = text_w(s);
    text((L.x0 + L.x1 - w) * 0.5f, L.y, rgba, s);
    L.y += L.lh;
}

// Three dots that pulse: busy.
static void dots(float cx, float cy, uint32_t rgba) {
    for (int i = 0; i < 3; i++) {
        float k = 0.5f + 0.5f * sinf(g_time * 6.0f - (float)i * 0.9f), r = (2.5f + 1.5f * k) * L.s;
        float x = cx + ((float)i - 1) * 12 * L.s;
        rect(x - r, cy - r, x + r, cy + r, (rgba & 0xFFFFFF00u) | (uint32_t)(90 + 165 * k), r);
    }
}

enum { BTN_PRIMARY, BTN_SECONDARY, BTN_LINK };
// 1 when the player pressed it this frame.
static int button(const char *key, const char *caption, int style, int busy) {
    uint32_t id = id_of(key);
    float h = style == BTN_LINK ? L.lh + 8 * L.s : L.lh + 22 * L.s, w = text_w(caption);
    float x0 = L.x0, x1 = L.x1;
    if (style == BTN_LINK) x0 = (L.x0 + L.x1 - w) * 0.5f - 8 * L.s, x1 = x0 + w + 16 * L.s;
    float y0 = L.y, y1 = L.y + h;
    L.y = y1;
    if (L.measure) return 0;
    focusable(id, 0);
    int hover = inside(in.mx, in.my, x0, y0, x1, y1), focus = g_focus == id;
    int hit = !busy && ((in.click && inside(in.cx, in.cy, x0, y0, x1, y1)) || (focus && in.enter) ||
                        (style == BTN_PRIMARY && L.submit));
    if (hit && in.click) g_focus = id;
    if (style == BTN_PRIMARY) {
        if (focus) rect(x0 - 3 * L.s, y0 - 3 * L.s, x1 + 3 * L.s, y1 + 3 * L.s, 0xFFFFFF55u, 13 * L.s);
        rect(x0, y0, x1, y1, hover || focus ? 0x5FE1F4FFu : C_ACCENT, 10 * L.s);
        if (busy) dots((x0 + x1) * 0.5f, (y0 + y1) * 0.5f, C_ON_ACCENT);
        else text((x0 + x1 - w) * 0.5f, (y0 + y1 - L.lh) * 0.5f, C_ON_ACCENT, caption);
    } else if (style == BTN_SECONDARY) {
        rect(x0, y0, x1, y1, focus ? C_ACCENT : C_EDGE, 10 * L.s);
        rect(x0 + 1.5f * L.s, y0 + 1.5f * L.s, x1 - 1.5f * L.s, y1 - 1.5f * L.s, hover ? C_HOVER : C_PANEL, 9 * L.s);
        if (busy) dots((x0 + x1) * 0.5f, (y0 + y1) * 0.5f, C_TEXT);
        else text((x0 + x1 - w) * 0.5f, (y0 + y1 - L.lh) * 0.5f, C_TEXT, caption);
    } else {
        if (focus) rect(x0, y0, x1, y1, C_HOVER, 6 * L.s);
        text(x0 + 8 * L.s, y0 + 4 * L.s, hover || focus ? C_TEXT : C_DIM, caption);
    }
    return hit;
}

enum { FIELD_NAME, FIELD_PIN, FIELD_ADDRESS };
static int field_char_ok(int kind, unsigned char c) {
    if (kind == FIELD_PIN) return c >= '0' && c <= '9';
    if (kind == FIELD_NAME) return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_' || c == '-';
    return c > ' ' && c < 0x7F;    // an address: printable ASCII, no spaces
}
static void field(const char *key, char *buf, size_t cap, int kind, const char *placeholder) {
    uint32_t id = id_of(key);
    float h = L.lh + 22 * L.s, x0 = L.x0, x1 = L.x1, y0 = L.y, y1 = L.y + h;
    L.y = y1;
    if (L.measure) return;
    focusable(id, 1);
    if (in.click && inside(in.cx, in.cy, x0, y0, x1, y1)) g_focus = id;
    int focus = g_focus == id;
    if (focus) {
        size_t n = strlen(buf);
        for (const char *p = in.typed; *p; p++) {
            if (*p == '\b') {
                if (n) buf[--n] = 0;
            } else if (n + 1 < cap && field_char_ok(kind, (unsigned char)*p)) {
                buf[n++] = *p, buf[n] = 0;
            }
        }
        if (in.enter) L.submit = 1;
    }
    rect(x0, y0, x1, y1, focus ? C_ACCENT : C_EDGE, 10 * L.s);
    rect(x0 + 1.5f * L.s, y0 + 1.5f * L.s, x1 - 1.5f * L.s, y1 - 1.5f * L.s, C_FIELD, 9 * L.s);
    float tx = x0 + 14 * L.s, ty = (y0 + y1 - L.lh) * 0.5f;
    if (buf[0]) text(tx, ty, C_TEXT, buf);
    else text(tx, ty, 0x5A6070FFu, placeholder);
    if (focus && fmodf(g_time, 1.0f) < 0.6f) {
        float cx = tx + text_w(buf) + 1 * L.s;
        rect(cx, ty + 2 * L.s, cx + 2 * L.s, ty + L.lh - 2 * L.s, C_ACCENT, 0);
    }
}

static void error_line(const InfAccountView *v) {
    if (v->error[0]) {
        label(v->error, C_ERROR);
        gap(6);
    }
}

// ---- the logo: an infinity curve in the network's two colours (triangles; text alone without them)
static void logo(void) {
    float h = 48 * L.s, cy = L.y + h * 0.5f, cx = (L.x0 + L.x1) * 0.5f, a = 60 * L.s, th = 5.5f * L.s;
    L.y += h;
    if (L.measure) return;
    if (!L.f->triangles || !L.f->white_texture) return;
    enum { N = 96 };
    static InfDrawVert vtx[2 * (N + 1)];
    static uint16_t idx[N * 6];
    float px[N + 1], py[N + 1];
    for (int i = 0; i <= N; i++) {
        float t = (float)i / N * 6.2831853f, d = 1 + sinf(t) * sinf(t);
        px[i] = cx + a * cosf(t) / d, py[i] = cy + a * 0.9f * sinf(t) * cosf(t) / d;
    }
    for (int i = 0; i <= N; i++) {
        int p = i ? i - 1 : N - 1, q = i < N ? i + 1 : 1;
        float dx = px[q] - px[p], dy = py[q] - py[p], len = sqrtf(dx * dx + dy * dy);
        float nx = len > 0 ? -dy / len * th : 0, ny = len > 0 ? dx / len * th : 0;
        // the colour runs from cyan to magenta along x, and a light runs around the curve
        float k = (px[i] - (cx - a)) / (2 * a), glow = 0.5f + 0.5f * cosf((float)i / N * 6.2831853f - g_time * 2.2f);
        float r = 0x2E + (0xD3 - 0x2E) * k, g = 0xD3 + (0x4B - 0xD3) * k, b = 0xEE + (0xEF - 0xEE) * k;
        r += (255 - r) * glow * 0.35f, g += (255 - g) * glow * 0.35f, b += (255 - b) * glow * 0.35f;
        uint32_t al = (uint32_t)(255 * L.alpha);
        uint32_t col = (uint32_t)r | (uint32_t)g << 8 | (uint32_t)b << 16 | al << 24;
        vtx[2 * i] = (InfDrawVert){px[i] + nx, py[i] + ny, 0.5f, 0.5f, col};
        vtx[2 * i + 1] = (InfDrawVert){px[i] - nx, py[i] - ny, 0.5f, 0.5f, col};
    }
    for (int i = 0; i < N; i++) {
        uint16_t b0 = (uint16_t)(2 * i);
        uint16_t *o = idx + 6 * i;
        o[0] = b0, o[1] = b0 + 1, o[2] = b0 + 2, o[3] = b0 + 1, o[4] = b0 + 3, o[5] = b0 + 2;
    }
    InfDrawCmd cmd = {{0, 0, L.f->width, L.f->height}, L.f->white_texture, 0, 0, N * 6};
    InfDrawList list = {vtx, idx, &cmd, 2 * (N + 1), N * 6, 1};
    L.f->triangles(&list, 1);
}

static void brand(void) {
    logo();
    gap(6);
    label("INFINITY", C_TEXT);
    gap(18);
}

// ---- the screens: one thing to do in each, and one primary button
static void scr_loading(void) {
    brand();
    if (!L.measure) dots((L.x0 + L.x1) * 0.5f, L.y + 10 * L.s, C_DIM);
    gap(28);
}

static void scr_no_server(const InfAccountActions *a) {
    brand();
    label(INF_TR("inf.no_server", "Choose a server to play online."), C_DIM);
    gap(16);
    if (button("go.adv", INF_TR("inf.choose_server", "Choose a server"), BTN_PRIMARY, 0)) {
        g_screen = SCR_ADVANCED, g_focus = 0;
        if (a->refresh_servers) a->refresh_servers(a->ctx);
    }
}

static void scr_welcome(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    label(INF_TR("inf.pick_name", "Pick a gamertag to play online."), C_DIM);
    gap(14);
    field("f.name", g_name, sizeof g_name, FIELD_NAME, INF_TR("inf.gamertag", "Gamertag"));
    gap(12);
    error_line(v);
    if (button("b.create", INF_TR("inf.create", "Create"), BTN_PRIMARY, v->busy) && g_name[0] && a->create) a->create(a->ctx, g_name);
    gap(8);
    if (button("go.pin", INF_TR("inf.have_pin", "I already have a PIN"), BTN_LINK, 0)) g_screen = SCR_PIN, g_focus = 0;
}

static void scr_pin(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    label(INF_TR("inf.sign_in_with_pin", "Sign in with your gamertag and PIN."), C_DIM);
    gap(14);
    field("f.name", g_name, sizeof g_name, FIELD_NAME, INF_TR("inf.gamertag", "Gamertag"));
    gap(10);
    field("f.pin", g_pin, sizeof g_pin, FIELD_PIN, INF_TR("inf.pin", "PIN"));
    gap(12);
    error_line(v);
    if (button("b.signin", INF_TR("inf.sign_in", "Sign in"), BTN_PRIMARY, v->busy) && g_name[0] && strlen(g_pin) == INF_PIN_LEN && a->sign_in)
        a->sign_in(a->ctx, g_name, g_pin);
    gap(8);
    if (button("go.new", INF_TR("inf.new_gamertag", "Make a new gamertag"), BTN_LINK, 0)) g_screen = SCR_MAIN, g_focus = 0;
}

static void scr_new_pin(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    label(INF_TR("inf.your_pin", "Your PIN"), C_DIM);
    gap(6);
    // the digits apart, in a box: what the player copies
    char spaced[2 * INF_PIN_LEN] = "";
    size_t n = 0;
    for (int i = 0; v->pin[i] && i < INF_PIN_LEN; i++) {
        if (n) spaced[n++] = ' ';
        spaced[n++] = v->pin[i];
    }
    spaced[n] = 0;
    float bw = text_w(spaced) + 48 * L.s, cx = (L.x0 + L.x1) * 0.5f;
    rect(cx - bw * 0.5f, L.y, cx + bw * 0.5f, L.y + L.lh + 24 * L.s, C_FIELD, 10 * L.s);
    gap(12);
    label(spaced, C_ACCENT);
    gap(18);
    label(INF_TR("inf.keep_pin", "Keep it: it signs you in on another PC."), C_DIM);
    gap(16);
    if (button("b.gotit", INF_TR("inf.got_it", "Got it"), BTN_PRIMARY, 0) && a->pin_seen) a->pin_seen(a->ctx);
}

static void scr_discord(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    label(v->name, C_TEXT);
    gap(4);
    label(INF_TR("inf.link_discord_why", "Link your Discord account to start playing."), C_DIM);
    gap(16);
    error_line(v);
    int can = v->can_link_discord && a->link_discord;
    if (can && button("b.discord", INF_TR("inf.link_discord", "Link Discord"), BTN_PRIMARY, 0)) a->link_discord(a->ctx);
    gap(8);
    if (button("b.check", INF_TR("inf.linked_check", "I linked it"), can ? BTN_LINK : BTN_PRIMARY, v->busy) && a->check) a->check(a->ctx);
}

static void scr_privacy(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    label(v->name, C_TEXT);
    gap(4);
    label(INF_TR("inf.privacy_why", "Accept the privacy policy to play online."), C_DIM);
    gap(16);
    error_line(v);
    if (button("b.accept", INF_TR("inf.accept", "Accept"), BTN_PRIMARY, v->busy) && a->accept_privacy) a->accept_privacy(a->ctx);
    if (v->can_read_privacy && a->open_privacy) {
        gap(8);
        if (button("b.read", INF_TR("inf.read_policy", "Read it"), BTN_LINK, 0)) a->open_privacy(a->ctx);
    }
}

static void scr_ready(const InfAccountView *v, const InfAccountActions *a) {
    brand();
    // the player: a round badge with the gamertag's first letter
    float r = 30 * L.s, cx = (L.x0 + L.x1) * 0.5f, cy = L.y + r;
    rect(cx - r - 2 * L.s, cy - r - 2 * L.s, cx + r + 2 * L.s, cy + r + 2 * L.s, C_ACCENT2, r + 2 * L.s);
    rect(cx - r, cy - r, cx + r, cy + r, 0x1E2230FFu, r);
    char first[2] = {v->name[0] >= 'a' && v->name[0] <= 'z' ? (char)(v->name[0] - 32) : v->name[0], 0};
    text(cx - text_w(first) * 0.5f, cy - L.lh * 0.5f, C_TEXT, first);
    gap(60 + 12);
    label(v->name, C_TEXT);
    char where[160];
    snprintf(where, sizeof where, INF_TR("inf.on_server", "Online on %s"), v->server_name);
    label(where, C_DIM);
    gap(18);
    error_line(v);
    if (button("b.play", INF_TR("inf.play", "Play"), BTN_PRIMARY, 0)) {
        if (a->play) a->play(a->ctx);
        inf_overlay_close();
    }
    gap(8);
    if (button("b.signout", INF_TR("inf.sign_out", "Sign out"), BTN_LINK, v->busy) && a->sign_out) a->sign_out(a->ctx);
}

static void scr_advanced(const InfAccountView *v, const InfAccountActions *a) {
    float top = L.y;
    label(INF_TR("inf.connection", "Connection"), C_TEXT);
    // back, at the left of the title
    if (!L.measure) {
        float save = L.y, sx0 = L.x0, sx1 = L.x1;
        L.y = top - 4 * L.s, L.x1 = L.x0 + text_w(INF_TR("inf.back", "Back")) + 16 * L.s + 16 * L.s;
        L.x0 -= 8 * L.s;
        int back = button("adv.back", INF_TR("inf.back", "Back"), BTN_LINK, 0);
        L.y = save, L.x0 = sx0, L.x1 = sx1;
        if (back) g_screen = SCR_MAIN, g_focus = 0;
    }
    gap(14);
    // the servers: one press uses one
    for (int i = 0; i < v->nrows && i < INF_SERVER_ROWS; i++) {
        const InfServerRow *row = &v->rows[i];
        char key[32];
        snprintf(key, sizeof key, "row.%s", row->id);
        uint32_t id = id_of(key);
        float y0 = L.y, y1 = L.y + L.lh + 18 * L.s;
        L.y = y1 + 4 * L.s;
        if (L.measure) continue;
        focusable(id, 0);
        int hover = inside(in.mx, in.my, L.x0, y0, L.x1, y1), focus = g_focus == id;
        if ((in.click && inside(in.cx, in.cy, L.x0, y0, L.x1, y1)) || (focus && in.enter)) {
            g_focus = id;
            if (!row->in_use && a->use_server) a->use_server(a->ctx, row->id);
        }
        rect(L.x0, y0, L.x1, y1, hover || focus ? C_HOVER : 0x1A1D26FFu, 8 * L.s);
        if (row->in_use) rect(L.x0, y0, L.x0 + 4 * L.s, y1, C_ACCENT, 2 * L.s);
        float ty = (y0 + y1 - L.lh) * 0.5f;
        text(L.x0 + 14 * L.s, ty, C_TEXT, row->name);
        text(L.x1 - 12 * L.s - text_w(row->detail), ty, C_DIM, row->detail);
    }
    if (v->list_busy && !L.measure) dots((L.x0 + L.x1) * 0.5f, L.y + 8 * L.s, C_DIM);
    if (v->list_busy) gap(18);
    if (v->list_note[0]) label(v->list_note, C_DIM);
    if (button("adv.refresh", INF_TR("inf.refresh", "Refresh"), BTN_LINK, v->list_busy) && a->refresh_servers) a->refresh_servers(a->ctx);
    gap(14);
    // a server by its address
    field("adv.addr", g_address, sizeof g_address, FIELD_ADDRESS, INF_TR("inf.server_address", "Server address"));
    gap(8);
    int sub = L.submit;
    L.submit = 0;
    if ((button("adv.connect", INF_TR("inf.connect", "Connect"), BTN_SECONDARY, 0) || sub) && g_address[0] && a->use_address)
        a->use_address(a->ctx, g_address);
    gap(14);
    // where the list comes from
    field("adv.dir", g_directory, sizeof g_directory, FIELD_ADDRESS, INF_TR("inf.directory_default", "Server directory (default)"));
    gap(8);
    sub = L.submit;
    L.submit = 0;
    if ((button("adv.dir.save", INF_TR("inf.directory_use", "Use this directory"), BTN_SECONDARY, 0) || sub) && a->set_directory)
        a->set_directory(a->ctx, g_directory);
    gap(6);
    error_line(v);
}

static void screen(const InfAccountView *v, const InfAccountActions *a) {
    if (g_screen == SCR_ADVANCED) scr_advanced(v, a);
    else if (!v->ready) scr_loading();
    else if (!v->has_server) scr_no_server(a);
    else if (v->pin_new) scr_new_pin(v, a);
    else if (!v->signed_in) g_screen == SCR_PIN ? scr_pin(v, a) : scr_welcome(v, a);
    else if (v->discord_required) scr_discord(v, a);
    else if (v->consent_needed) scr_privacy(v, a);
    else scr_ready(v, a);
}

// ---- the frame
static void read_input(const InfFrame *f) {
    memset(&in, 0, sizeof in);
    for (uint32_t i = 0; f->events && i < f->n_events; i++) {
        const InfInputEvent *e = (const InfInputEvent *)((const char *)f->events + (size_t)i * (f->event_size ? f->event_size : sizeof *e));
        if (e->type == INF_EV_MOUSE_POS || e->type == INF_EV_MOUSE_BUTTON) g_mx = e->x, g_my = e->y;
        if (e->type == INF_EV_MOUSE_BUTTON && e->down && e->code == 0) in.click = 1, in.cx = e->x, in.cy = e->y;
        if (e->type == INF_EV_TEXT) {
            size_t n = strlen(in.typed), k = strnlen(e->text, sizeof e->text);
            if (n + k < sizeof in.typed) memcpy(in.typed + n, e->text, k), in.typed[n + k] = 0;
        }
        if (e->type == INF_EV_KEY && e->down) {
            if (e->code == K_ENTER || e->code == K_KP_ENTER) in.enter = 1;
            else if (e->code == K_ESC) in.back = 1;
            else if (e->code == K_BACKSPACE) {
                size_t n = strlen(in.typed);
                if (n + 1 < sizeof in.typed) in.typed[n] = '\b', in.typed[n + 1] = 0;
            }
            else if (e->code == K_TAB) (e->mods & 1) ? in.prev++ : in.next++;
            else if (e->code == K_DOWN) in.next++;
            else if (e->code == K_UP) in.prev++;
        }
    }
    if (f->pad & INF_PAD_DOWN) in.next++;
    if (f->pad & INF_PAD_UP) in.prev++;
    if (f->pad & INF_PAD_OK) in.enter = 1;
    if (f->pad & INF_PAD_BACK) in.back = 1;
    in.mx = g_mx, in.my = g_my;
}

void inf_overlay_draw(const InfFrame *f, const InfAccountView *v, const InfAccountActions *a) {
    int open = LOAD(&g_open);
    float dt = f->dt > 0 && f->dt < 0.25f ? f->dt : 0.016f;
    g_time += dt;
    if (open && !g_shown) {   // opened: from the start, fields empty
        g_shown = 1, g_screen = SCR_MAIN, g_focus = 0;
        g_name[0] = g_pin[0] = g_address[0] = 0;
        snprintf(g_directory, sizeof g_directory, "%s", v->directory);
    }
    g_fade += (open ? dt : -dt) / 0.18f;
    g_fade = g_fade < 0 ? 0 : g_fade > 1 ? 1 : g_fade;
    if (!open && g_fade <= 0) {
        g_shown = 0;
        STORE(&g_wants_text, 0);
        return;
    }
    read_input(f);
    if (!open) memset(&in, 0, sizeof in), in.mx = in.my = -1;   // fading out: nothing acts any more
    float ease = 1 - (1 - g_fade) * (1 - g_fade) * (1 - g_fade);

    memset(&L, 0, sizeof L);
    L.f = f, L.s = f->scale > 0 ? f->scale : 1, L.lh = f->line_height > 0 ? f->line_height : 20 * L.s, L.alpha = ease;
    float w = 460 * L.s, pad = 32 * L.s;
    if (w > f->width - 32 * L.s) w = f->width - 32 * L.s;
    float x0 = (f->width - w) * 0.5f, x1 = x0 + w;

    // measure, then draw centered (sliding up a little as it fades in)
    if (g_screen == SCR_ADVANCED && !v->ready) g_screen = SCR_MAIN;
    L.measure = 1, L.x0 = x0 + pad, L.x1 = x1 - pad, L.y = 0;
    uint32_t keep_focus = g_focus;
    screen(v, a);
    g_focus = keep_focus;
    float h = L.y + 2 * pad, y0 = (f->height - h) * 0.5f + (1 - ease) * 24 * L.s, y1 = y0 + h;

    f->rect(0, 0, f->width, f->height, faded(C_TINT), 0);   // the tint over everything
    L.measure = 0;
    rect(x0 - 1.5f * L.s, y0 - 1.5f * L.s, x1 + 1.5f * L.s, y1 + 1.5f * L.s, C_EDGE, 19 * L.s);
    rect(x0, y0, x1, y1, C_PANEL, 18 * L.s);
    rect(x0 + 40 * L.s, y0, x1 - 40 * L.s, y0 + 2 * L.s, C_ACCENT, 1 * L.s);   // a line of the accent on top

    g_nfocus = 0, g_focus_fields = 0;
    // Advanced: small, in the top right corner
    if (g_screen != SCR_ADVANCED && v->ready) {
        L.x0 = x1 - 16 * L.s - text_w(INF_TR("inf.advanced", "Advanced")) - 16 * L.s, L.x1 = x1 - 12 * L.s, L.y = y0 + 12 * L.s;
        if (button("go.adv.corner", INF_TR("inf.advanced", "Advanced"), BTN_LINK, 0)) {
            g_screen = SCR_ADVANCED, g_focus = 0;
            snprintf(g_directory, sizeof g_directory, "%s", v->directory);
            if (a->refresh_servers) a->refresh_servers(a->ctx);
        }
    }
    L.x0 = x0 + pad, L.x1 = x1 - pad, L.y = y0 + pad;
    int was_screen = g_screen;
    screen(v, a);

    // the focus: moved by Tab, the arrows and the pad; the first widget when it is nowhere (a new screen)
    int at = -1;
    for (int i = 0; i < g_nfocus; i++)
        if (g_focus_ids[i] == g_focus) at = i;
    if (g_nfocus) {
        int first = g_nfocus > 1 && g_focus_ids[0] == id_of("go.adv.corner") ? 1 : 0;   // the corner button is not the first
        if (at < 0 || g_screen != was_screen) at = first;
        else at = ((at + in.next - in.prev) % g_nfocus + g_nfocus) % g_nfocus;
        if (g_screen == was_screen) g_focus = g_focus_ids[at];
        else g_focus = 0;
    }

    // back: Advanced and the PIN screen go back; the main screen closes. A click on the tint closes too.
    if (in.back || (in.click && !inside(in.cx, in.cy, x0, y0, x1, y1))) {
        if (in.back && g_screen != SCR_MAIN) g_screen = SCR_MAIN, g_focus = 0;
        else inf_overlay_close();
    }
    int text_focus = 0;
    for (int i = 0; i < g_nfocus; i++)
        if (g_focus_ids[i] == g_focus && (g_focus_fields >> i & 1)) text_focus = 1;
    STORE(&g_wants_text, LOAD(&g_open) ? text_focus : 2);   // 2: fading out, still shown
}
