// The Infinity Account page: src/infinity/inf_page.c, built into a recording builder (and an HTML sketch of each
// state, for a look: OUTDIR/page-<state>.html).
//
//   test_page OUTDIR
//
// Each state with the view that leads to it: the three welcome steps (making a gamertag, signing in with a PIN, the
// new PIN, the privacy policy, choosing a server, Discord, ready), the signed-in page and its rows, Advanced, the
// questions, the alerts, and the lock while the game plays online. Which action each element calls.
#undef NDEBUG
#include "../src/infinity/inf_page.h"

#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) {
    (void)key;
    return en;
}

static const char *g_out;

// ---- a builder that records
static struct {
    char log[1 << 15];   // one line per element: "kind id|text"
    char html[1 << 16];
    size_t nh;
    int disabled;
    const char *press;   // the id pressed in this build
    int press_ret;       // what a pressed list item returns (1 the item, 2 its action)
    const char *field_id, *field_value;   // the field the player leaves with this text
    int answer;          // to a question
} B;

static void logf_(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void logf_(const char *fmt, ...) {
    size_t n = strlen(B.log);
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(B.log + n, sizeof B.log - n, fmt, ap);
    va_end(ap);
    n = strlen(B.log);
    if (n + 1 < sizeof B.log) B.log[n] = '\n', B.log[n + 1] = 0;
}
static void html(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void html(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int k = vsnprintf(B.html + B.nh, sizeof B.html - B.nh, fmt, ap);
    va_end(ap);
    if (k > 0 && B.nh + (size_t)k < sizeof B.html) B.nh += (size_t)k;
}
static const char *esc(const char *s) {
    static char out[4][512];
    static int w;
    char *o = out[w++ & 3];
    size_t n = 0;
    for (; s && *s && n < 500; s++) n += (size_t)(*s == '<' ? snprintf(o + n, 6, "&lt;") : *s == '&' ? snprintf(o + n, 6, "&amp;") : (o[n] = *s, 1));
    o[n] = 0;
    return o;
}
static const char *dis(void) { return B.disabled ? " dis" : ""; }
static int pressed(const char *id) { return B.press && !B.disabled && strcmp(B.press, id) == 0; }
static const char *const kTone[] = {"normal", "dim", "info", "ok", "warn", "error"};

static void u_heading(void *c, const char *t) { (void)c, logf_("heading|%s", t), html("<h1>%s</h1>", esc(t)); }
static void u_section(void *c, const char *t) { (void)c, logf_("section|%s", t), html("<h2>%s</h2>", esc(t)); }
static void u_text(void *c, int tone, const char *t) { (void)c, logf_("text %s|%s", kTone[tone], t), html("<p class=%s>%s</p>", kTone[tone], esc(t)); }
static void u_busy(void *c, const char *t) { (void)c, logf_("busy|%s", t), html("<p class=dim>&#x25CC; %s</p>", esc(t)); }
static void u_spacer(void *c, float h) { (void)c, html("<div style='height:%.0fpx'></div>", h); }
static void u_disabled(void *c, int on) {
    (void)c;
    assert(on != B.disabled);   // not nested, and always turned off again
    B.disabled = on;
}
static int u_card(void *c, const char *id, const char *title, const char *text, int tone) {
    (void)c;
    logf_("card %s %s|%s", kTone[tone], id, title);
    html("<div class='card %s'><b>%s</b>%s%s</div>", kTone[tone], esc(title), text && *text ? "<br>" : "", esc(text));
    return pressed(id);
}
static int u_field(void *c, const char *id, const char *label, const char *hint, char *buf, int cap, int kind) {
    (void)c;
    int changed = 0;
    if (B.field_id && !B.disabled && strcmp(B.field_id, id) == 0) snprintf(buf, (size_t)cap, "%s", B.field_value), changed = 1;
    logf_("field %d %s|%s=%s", kind, id, label, buf);
    char shown[300];
    snprintf(shown, sizeof shown, "%s", buf);
    if (kind == 2) memset(shown, '*', strlen(shown));
    html("<div class='row%s'><span>%s</span><span class=%s>%s</span></div>", dis(), esc(label), buf[0] ? "val" : "hint",
         esc(buf[0] ? shown : hint ? hint : ""));
    return changed;
}
static int u_button(void *c, const char *id, const char *label, int style) {
    (void)c;
    logf_("button %d%s %s|%s", style, B.disabled ? " off" : "", id, label);
    html("<button class='b%d%s'>%s</button>", style, dis(), esc(label));
    return pressed(id);
}
static int u_row(void *c, const char *id, const char *label, const char *value) {
    (void)c;
    logf_("row%s %s|%s=%s", B.disabled ? " off" : "", id, label, value ? value : "");
    html("<div class='row act%s'><span>%s</span><span class=val>%s &#x203A;</span></div>", dis(), esc(label), esc(value));
    return pressed(id);
}
static int u_ask(void *c, const char *id, const char *title, const char *text, const char *yes, int style) {
    (void)c;
    logf_("ask %s|%s", id, title);
    html("<div class=ask><div><h1>%s</h1><p>%s</p><button class=b%d>%s</button><button class=b0>Cancel</button></div></div>",
         esc(title), esc(text), style == 2 ? 2 : 1, esc(yes));
    int a = B.answer;
    B.answer = 0;
    return a;
}
static void u_list_begin(void *c, const char *id, const char *empty) {
    (void)c, logf_("list %s|%s", id, empty ? empty : ""), html("<div class=list>");
}
static int u_list_item(void *c, const char *id, const char *title, const char *sub, const char *detail, int tone, const char *action) {
    (void)c;
    logf_("item %s|%s|%s|%s|%s", id, title, sub ? sub : "", detail ? detail : "", action ? action : "");
    html("<div class='item%s'><i class='dot %s'></i><span><b>%s</b>%s%s%s</span><span class=dim>%s</span>%s%s%s</div>", dis(),
         kTone[tone], esc(title), sub ? "<br><small>" : "", sub ? esc(sub) : "", sub ? "</small>" : "", esc(detail),
         action ? "<button class=b0>" : "",
         action ? esc(action) : "", action ? "</button>" : "");
    return pressed(id) ? B.press_ret : 0;
}
static void u_list_end(void *c) { (void)c, html("</div>"); }
static void u_steps(void *c, int step, int total, const char *t) {
    (void)c;
    logf_("steps %d/%d|%s", step, total, t);
    html("<div class=steps>");
    for (int i = 1; i <= total; i++) html("<i class=%s></i>", i <= step ? "on" : "off");
    html("<span>%s</span></div>", esc(t));
}
static void u_image(void *c, uint32_t tex, float w, float h) {
    (void)c, (void)h, logf_("image %u", tex), html("<div class=avatar style='width:%.0fpx;height:%.0fpx'></div>", w, w);
}
static int g_centered;
static void u_centered(void *c, int on) {
    (void)c;
    assert(on != g_centered);
    g_centered = on;
    html(on ? "<div class=center>" : "</div>");
}
static uint32_t u_avatar(void *c, const char *url) { (void)c; return url && *url ? 42 : 0; }
static char g_copied[64];
static int u_copy(void *c, const char *t) { (void)c, snprintf(g_copied, sizeof g_copied, "%s", t); return 1; }
static int g_played;
static void u_play(void *c) { (void)c, g_played++; }
static void u_alerts(const InfUi *ui) { ui->card(ui->ctx, "mod.alert", "Mods with cheats are on", "Online play is off.", INF_TONE_WARN); }
static void u_status(const InfUi *ui) {
    ui->list_item(ui->ctx, "mod.seat", "Seat", "In a room with 6 players", NULL, INF_TONE_OK, NULL);
}
static void u_hero(void *c, const InfHero *h) {
    (void)c;
    logf_("hero %d %s %u|%s|%s%s%s", h->kind, kTone[h->tone], h->avatar, h->title, h->subtitle ? h->subtitle : "",
          h->detail ? "|" : "", h->detail ? h->detail : "");
    html("<div class='hero k%d'><div class=glow></div>", h->kind);
    if (h->kind == INF_HERO_WELCOME) html("<div class=logo>&#x221E;</div>");
    else html("<div class='ring %s'><div class=avatar style='width:64px;height:64px;margin:0'></div></div>", kTone[h->tone]);
    html("<div class=htext><div class=htitle>%s</div><div class=hsub>%s</div></div><div class='hdet %s'>%s</div></div>",
         esc(h->title), esc(h->subtitle), kTone[h->tone], esc(h->detail));
}
static int u_toggle(void *c, const char *id, const char *label, const char *caption, int *on) {
    (void)c;
    logf_("toggle%s %s|%s=%d", B.disabled ? " off" : "", id, label, *on);
    html("<div class='row%s'><span>%s%s%s%s</span><i class='sw%s'></i></div>", dis(), esc(label),
         caption ? "<br><small class=dim>" : "", caption ? esc(caption) : "", caption ? "</small>" : "", *on ? " on" : "");
    if (!pressed(id)) return 0;
    *on = !*on;
    return 1;
}
static void u_document(void *c, const char *id, const char *text, unsigned len, uint32_t rev) {
    (void)c;
    logf_("document %s|%u|%u", id, len, rev);
    html("<pre class=doc>%s</pre>", esc(text));
}
static int g_qr_size;
static void u_qr(void *c, const uint8_t *m, int size, float width) {
    (void)c;
    logf_("qr %d", size);
    g_qr_size = size;
    html("<svg viewBox='-4 -4 %d %d' width=%.0f height=%.0f style='display:block;margin:12px auto;background:#fff'"
         " shape-rendering=crispEdges><path d='", size + 8, size + 8, width, width);
    for (int y = 0; y < size; y++)
        for (int x = 0; x < size; x++)
            if (m[y * size + x]) html("M%d %dh1v1h-1z", x, y);
    html("'/></svg>");
}
static void u_notes(const InfUi *ui) { ui->text(ui->ctx, INF_TONE_NORMAL, "Online play is for adults: you must be 18 or older."); }

static InfUi g_ui = {
    .heading = u_heading, .section = u_section, .text = u_text, .busy = u_busy, .spacer = u_spacer, .disabled = u_disabled,
    .card = u_card, .field = u_field, .button = u_button, .row = u_row, .ask = u_ask, .list_begin = u_list_begin,
    .list_item = u_list_item, .list_end = u_list_end, .steps = u_steps, .image = u_image, .centered = u_centered,
    .avatar = u_avatar, .copy = u_copy, .play = u_play, .play_label = "Go race!", .hero = u_hero, .toggle = u_toggle,
    .document = u_document, .privacy_notes = u_notes, .qr = u_qr,
};

// ---- actions that record
static char g_act[256];
static void act(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void act(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(g_act, sizeof g_act, fmt, ap);
    va_end(ap);
}
static void a_create(void *c, const char *n) { (void)c, act("create %s", n); }
static void a_sign_in(void *c, const char *n, const char *p) { (void)c, act("sign_in %s %s", n, p); }
static void a_pin_seen(void *c) { (void)c, act("pin_seen"); }
static void a_accept(void *c) { (void)c, act("accept"); }
static void a_privacy(void *c) { (void)c, act("privacy"); }
static void a_link(void *c) { (void)c, act("link"); }
static void a_check(void *c) { (void)c, act("%scheck", g_act[0] == 'l' ? "link+" : ""); }
static void a_sign_out(void *c) { (void)c, act("sign_out"); }
static void a_delete(void *c) { (void)c, act("delete"); }
static void a_show_pin(void *c, int on) { (void)c, act("show_pin %d", on); }
static void a_disconnect(void *c) { (void)c, act("disconnect"); }
static void a_refresh(void *c) { (void)c, act("refresh"); }
static void a_use(void *c, const char *id) { (void)c, act("use %s", id); }
static void a_hide(void *c, const char *id) { (void)c, act("hide %s", id); }
static void a_show(void *c, const char *id) { (void)c, act("show %s", id); }
static void a_closest(void *c, int on) { (void)c, act("closest %d", on); }
static void a_withdraw(void *c) { (void)c, act("withdraw"); }
static int g_wanted = -1;
static void a_want(void *c, int again) { (void)c, g_wanted = again; }
static void a_address(void *c, const char *a) { (void)c, act("address %s", a); }
static void a_dir(void *c, const char *a) { (void)c, act("directory %s", a); }
static void a_dsign(void *c) { (void)c, act("discord_sign_in"); }
static void a_dfinish(void *c, const char *n) { (void)c, act("discord_finish %s", n); }
static void a_dreopen(void *c) { (void)c, act("discord_reopen"); }
static void a_dcancel(void *c) { (void)c, act("discord_cancel"); }
static const InfAccountActions kActions = {
    .discord_sign_in = a_dsign, .discord_finish = a_dfinish, .discord_reopen = a_dreopen, .discord_cancel = a_dcancel,
    .create = a_create, .sign_in = a_sign_in, .pin_seen = a_pin_seen, .accept_privacy = a_accept, .open_privacy = a_privacy,
    .link_discord = a_link, .check = a_check, .sign_out = a_sign_out, .delete_profile = a_delete, .show_pin = a_show_pin,
    .disconnect = a_disconnect, .refresh_servers = a_refresh, .use_server = a_use, .use_address = a_address,
    .set_directory = a_dir, .hide_server = a_hide, .show_server = a_show, .set_closest = a_closest,
    .withdraw_privacy = a_withdraw, .want_policy = a_want,
};

// ---- a build, and what it shows
static void build(const InfAccountView *v, int opened) {
    B.log[0] = 0, B.nh = 0, g_act[0] = 0;
    g_ui.opened = opened;
    inf_page_build(&g_ui, v, &kActions);
    assert(!B.disabled && !g_centered);
    B.press = NULL, B.field_id = NULL, B.press_ret = 1;
}
static void press(const InfAccountView *v, const char *id) {
    B.press = id;
    build(v, 0);
}
static void type(const InfAccountView *v, const char *id, const char *text) {
    B.field_id = id, B.field_value = text;
    build(v, 0);
}
static int has(const char *s) { return strstr(B.log, s) != NULL; }
#define SHOWS(s) do { if (!has(s)) { fprintf(stderr, "missing \"%s\" in:\n%s", s, B.log); abort(); } } while (0)
#define LACKS(s) do { if (has(s)) { fprintf(stderr, "unexpected \"%s\" in:\n%s", s, B.log); abort(); } } while (0)
#define DID(s) do { if (strcmp(g_act, s) != 0) { fprintf(stderr, "action \"%s\", expected \"%s\"\n", g_act, s); abort(); } } while (0)

static void save(const char *state) {
    char path[700];
    snprintf(path, sizeof path, "%s/page-%s.html", g_out, state);
    FILE *f = fopen(path, "wb");
    assert(f);
    fputs("<!DOCTYPE html><meta charset=utf-8><style>"
          "body{margin:0;background:#101218;font:20px 'Segoe UI',sans-serif;color:#e8eaf0}"
          ".page{width:900px;margin:40px auto;padding:32px 48px;background:#181b23;border-radius:16px;position:relative}"
          ".center{display:flex;flex-direction:column;align-items:center;text-align:center;max-width:560px;margin:0 auto}"
          "h1{font-size:34px;margin:12px 0}h2{font-size:18px;text-transform:uppercase;letter-spacing:.08em;color:#8a90a0;"
          "border-bottom:1px solid #2a2e3a;padding-bottom:6px;margin:28px 0 8px}"
          "p{margin:8px 0}.dim{color:#8a90a0}.ok{color:#5fd38d}.info{color:#6cb6ff}.warn{color:#f0b450}.error{color:#ff7a7a}"
          ".hero{position:relative;overflow:hidden;display:flex;align-items:center;gap:24px;padding:20px 36px;"
          "margin:0 -48px 24px;background:linear-gradient(120deg,#0b1a3a,#3b1c6e 55%,#0e6b8a);border-radius:16px 16px 0 0}"
          ".page>.hero:first-child{margin-top:-32px}.hero.k0{gap:18px}.glow{position:absolute;inset:-40%;background:"
          "radial-gradient(circle at 70% 30%,#2bd4ee55,transparent 40%),radial-gradient(circle at 20% 80%,#e04bd655,transparent 45%)}"
          ".logo{position:relative;font-size:60px;line-height:1;background:linear-gradient(90deg,#2bd4ee,#e04bd6);"
          "-webkit-background-clip:text;color:transparent}.ring{position:relative;padding:5px;border-radius:50%;background:#5fd38d}"
          ".ring.warn{background:#f0b450}.ring.error{background:#ff7a7a}.ring.dim{background:#555}"
          ".htext{position:relative}.htitle{font-size:30px;font-weight:700}.hsub{font-size:18px;color:#cfe9ff;opacity:.85}"
          ".hdet{position:relative;margin-left:auto;font-size:20px}.hdet.ok{color:#5fd38d}.hdet.warn{color:#f0b450}"
          ".sw{flex:none;width:52px;height:28px;border-radius:14px;background:#3a3f4c;position:relative}.sw::after{content:\"\";"
          "position:absolute;left:3px;top:3px;width:22px;height:22px;border-radius:50%;background:#cfd3dc}.sw.on{background:#2bd4ee}"
          ".sw.on::after{left:27px}.doc{white-space:pre-wrap;background:#11141b;border-radius:10px;padding:16px;font:15px/1.5 "
          "Consolas,monospace;color:#b9bfcc;max-height:220px;overflow:hidden}"
          ".dot{width:12px;height:12px;border-radius:50%;flex:none}.dot.ok{background:#5fd38d}.dot.warn{background:#f0b450}"
          ".dot.error{background:#ff7a7a}.dot.dim{background:#555}.dot.info{background:#6cb6ff}.dot.normal{background:#888}"
          ".b3{background:none;color:#8fd8ff;min-width:0;padding:6px}"
          "button{display:block;min-width:320px;margin:10px auto;padding:12px 24px;border-radius:10px;border:0;font:inherit;"
          "background:#262a35;color:#e8eaf0}.b1{background:#2bd4ee;color:#0b0d12;font-weight:600}.b2{background:#c6474f}.b4{background:#5865f2;color:#fff;font-weight:600}"
          ".dis{opacity:.4}.row{display:flex;justify-content:space-between;padding:14px 16px;border-radius:10px;"
          "background:#1f232d;margin:6px 0;width:100%;box-sizing:border-box}.val{color:#b9bfcc}.hint{color:#5c6272}"
          ".card{padding:14px 18px;border-radius:12px;margin:0 0 16px;background:#1f232d;border-left:5px solid}"
          ".card.error{border-color:#ff7a7a;color:#ffb3b3}.card.warn{border-color:#f0b450}.card.info{border-color:#6cb6ff}"
          ".list{width:100%}.item{display:flex;gap:16px;align-items:center;padding:12px 16px;background:#1f232d;"
          "border-radius:10px;margin:6px 0;text-align:left}.item>span:first-of-type{flex:1}.item button{min-width:0;margin:0}"
          ".steps{display:flex;align-items:center;gap:8px;margin:8px 0 18px;color:#8a90a0}.steps i{width:56px;height:6px;"
          "border-radius:3px}.on{background:#2bd4ee}.off{background:#2a2e3a}.steps span{margin-left:8px}"
          ".avatar{border-radius:50%;background:linear-gradient(135deg,#5865f2,#9b6cff);margin:8px auto}"
          ".ask{position:fixed;inset:0;background:#000a;display:flex;align-items:center;justify-content:center}"
          ".ask>div{background:#20242e;padding:28px 40px;border-radius:16px;width:560px;text-align:center}"
          "</style><div class=page>", f);
    fwrite(B.html, 1, B.nh, f);
    fputs("</div>", f);
    fclose(f);
}

static InfAccountView signed_out(void) {
    InfAccountView v;
    memset(&v, 0, sizeof v);
    v.ready = 1, v.has_server = 1, v.can_link_discord = 1, v.can_read_privacy = 1;
    snprintf(v.server_name, sizeof v.server_name, "INFINITY OFFICIAL");
    snprintf(v.server_detail, sizeof v.server_detail, "42/200  38 ms");
    snprintf(v.policy_host, sizeof v.policy_host, "accounts.infinity.example");
    snprintf(v.policy_url, sizeof v.policy_url, "https://accounts.infinity.example/privacy");
    v.closest = 1;
    v.nrows = 2;
    snprintf(v.rows[0].id, sizeof v.rows[0].id, "s0");
    snprintf(v.rows[0].name, sizeof v.rows[0].name, "INFINITY OFFICIAL");
    snprintf(v.rows[0].detail, sizeof v.rows[0].detail, "42/200  38 ms");
    v.rows[0].in_use = 1;
    snprintf(v.rows[1].id, sizeof v.rows[1].id, "s1");
    snprintf(v.rows[1].name, sizeof v.rows[1].name, "Friends of Infinity");
    snprintf(v.rows[1].detail, sizeof v.rows[1].detail, "3/24  95 ms");
    snprintf(v.rows[1].region, sizeof v.rows[1].region, "Europe");
    v.nhidden = 1;
    snprintf(v.hidden[0].id, sizeof v.hidden[0].id, "key-of-old");
    snprintf(v.hidden[0].name, sizeof v.hidden[0].name, "Old Server");
    return v;
}
static InfAccountView signed_in_as(const char *name) {
    InfAccountView v = signed_out();
    v.signed_in = 1, v.consent_given = 1;
    snprintf(v.name, sizeof v.name, "%s", name);
    return v;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    g_out = argv[1];

    // not read yet: a spinner, nothing else
    InfAccountView v;
    memset(&v, 0, sizeof v);
    build(&v, 1);
    SHOWS("busy|Connecting to Infinity...");
    LACKS("button");

    // ---- step 1: a new gamertag. Create waits for three characters.
    v = signed_out();
    build(&v, 1);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("steps 1/3|Pick a gamertag");
    SHOWS("button 3 inf.have_pin|");   // the ways aside are quiet
    SHOWS("button 3 inf.advanced|");
    SHOWS("button 1 off inf.create|Create");
    LACKS("PIN|PIN=");   // no PIN field on the way to a new gamertag
    press(&v, "inf.create");
    DID("");
    type(&v, "inf.name", "anarqz");
    SHOWS("field 1 inf.name|Gamertag=anarqz");
    SHOWS("button 1 inf.create|Create");
    save("1-gamertag");
    press(&v, "inf.create");
    DID("create anarqz");
    // busy: the button waits
    v.busy = 1;
    build(&v, 0);
    SHOWS("button 1 off inf.create|Create");
    v.busy = 0;

    // taken: the error on top; pressed, it goes to signing in with the PIN, the name kept
    snprintf(v.error, sizeof v.error, "anarqz is taken. If it's yours, sign in with its PIN.");
    v.name_taken = 1;
    build(&v, 0);
    SHOWS("card error inf.error|anarqz is taken.");
    SHOWS("hero 0 error 0|");   // the ring says it too
    press(&v, "inf.error");
    build(&v, 0);
    SHOWS("field 2 inf.pin|PIN=");
    SHOWS("field 1 inf.name|Gamertag=anarqz");
    v.error[0] = 0, v.name_taken = 0;
    build(&v, 0);
    SHOWS("button 1 off inf.sign_in|Sign in");
    type(&v, "inf.pin", "123456");
    save("1-sign-in");
    press(&v, "inf.sign_in");
    DID("sign_in anarqz 123456");
    build(&v, 0);
    SHOWS("field 2 inf.pin|PIN=\n");   // the PIN typed is not kept
    press(&v, "inf.new_gamertag");
    build(&v, 0);
    LACKS("inf.pin|");
    press(&v, "inf.have_pin");
    build(&v, 0);
    SHOWS("inf.pin|");
    press(&v, "inf.new_gamertag");

    // Advanced, before any gamertag: the list, an address, the directory; Back
    press(&v, "inf.advanced");
    build(&v, 0);
    // each server: name, region or "Playing here", players and round trip; pressed it is used, its action hides it
    SHOWS("item inf.srv.s0|INFINITY OFFICIAL|Playing here|42/200  38 ms|\n");
    SHOWS("item inf.srv.s1|Friends of Infinity|Europe|3/24  95 ms|Hide");
    SHOWS("toggle inf.closest|Closest first=1");
    SHOWS("item inf.hid.0|Old Server|||Show again");
    LACKS("inf.delete");   // nothing to delete without a gamertag
    press(&v, "inf.srv.s1");
    DID("use s1");
    press(&v, "inf.srv.s0");
    DID("");   // the one in use already
    B.press_ret = 2;
    press(&v, "inf.srv.s1");
    DID("hide s1");
    press(&v, "inf.closest");
    DID("closest 0");
    press(&v, "inf.hid.0");
    DID("show key-of-old");
    type(&v, "inf.address", "play.example.net:8443");
    press(&v, "inf.connect");
    DID("address play.example.net:8443");
    press(&v, "inf.back");
    build(&v, 0);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|");

    // no server yet: the list instead of the gamertag
    v.has_server = 0;
    build(&v, 0);
    SHOWS("text normal|Choose a server to play online.");
    LACKS("inf.name|");
    save("1-no-server");
    press(&v, "inf.refresh");
    DID("refresh");
    v.has_server = 1;

    // the new PIN, once: shown big, copied, "Got it"
    v = signed_in_as("anarqz");
    v.pin_new = 1;
    snprintf(v.pin, sizeof v.pin, "482913");
    build(&v, 0);
    SHOWS("steps 1/3|");
    SHOWS("heading|482913");
    save("1-new-pin");
    press(&v, "inf.copy");
    assert(strcmp(g_copied, "482913") == 0);
    press(&v, "inf.got_it");
    DID("pin_seen");

    // the privacy policy: accepted in the step, or read on the page's Privacy part first
    v = signed_in_as("anarqz");
    v.consent_needed = 1, v.consent_given = 0;
    build(&v, 0);
    SHOWS("text normal|Accept the privacy policy to play online.");
    press(&v, "inf.accept");
    DID("accept");
    press(&v, "inf.read_policy");
    build(&v, 0);
    SHOWS("section|Your consent");
    SHOWS("item inf.pv.status|Not accepted|accounts.infinity.example||");
    SHOWS("text normal|Online play is for adults");   // the mod's notes
    SHOWS("toggle inf.consent|I'm 18 or older and I accept the privacy policy=0");
    SHOWS("section|Privacy policy");
    assert(g_wanted == 0);   // asked for the policy
    SHOWS("busy|Reading the privacy policy...");
    // read: the document, whose policy it is
    static const char kPolicy[] = "# Privacy\n\nWe keep your gamertag, a hash of your PIN and your friends.\n";
    v.policy_state = INF_POLICY_READY, v.policy_text = kPolicy, v.policy_len = sizeof kPolicy - 1, v.policy_rev = 7;
    v.can_read_privacy = 1;
    build(&v, 0);
    SHOWS("text dim|The policy of accounts.infinity.example");
    SHOWS("document inf.policy|");
    LACKS("inf.policy_open");   // all of it is here
    save("privacy");
    press(&v, "inf.consent");
    DID("accept");
    // cut: the browser has the rest
    v.policy_truncated = 1;
    press(&v, "inf.policy_open");
    DID("privacy");
    v.policy_truncated = 0;
    // a runtime without documents: the browser
    g_ui.document = NULL;
    build(&v, 0);
    SHOWS("text normal|https://accounts.infinity.example/privacy");
    SHOWS("button 0 inf.policy_open|");
    g_ui.document = u_document;
    // unreachable: Try again asks again; none published: said so
    v.policy_state = INF_POLICY_UNREACHABLE;
    press(&v, "inf.policy_retry");
    assert(g_wanted == 1);
    v.policy_state = INF_POLICY_NOT_PUBLISHED;
    build(&v, 0);
    SHOWS("text dim|accounts.infinity.example publishes no privacy policy of its own.");
    // given: withdrawing asks first
    v.consent_needed = 0, v.consent_given = 1;
    build(&v, 0);
    SHOWS("item inf.pv.status|Accepted|");
    press(&v, "inf.consent");
    DID("");
    SHOWS("ask inf.ask.withdraw|Withdraw your consent?");
    B.answer = 1;
    build(&v, 0);
    DID("withdraw");
    // while busy, and without a gamertag, the switch waits
    v.busy = 1;
    build(&v, 0);
    SHOWS("toggle off inf.consent|");
    v.busy = 0;
    press(&v, "inf.back");
    build(&v, 0);
    LACKS("inf.consent");

    // ---- step 2: Discord, after the welcome; skippable when the server doesn't ask for it
    v = signed_in_as("anarqz");
    build(&v, 0);
    SHOWS("hero 0 warn 0|Welcome to Infinity!|anarqz");
    SHOWS("steps 2/3|Link your Discord");
    SHOWS("button 3 inf.skip|Skip for now");
    save("2-discord");
    press(&v, "inf.link_discord");
    DID("link");
    press(&v, "inf.linked_check");
    DID("check");
    // linked: the avatar, and step 3
    v.discord_linked = 1;
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    build(&v, 0);
    SHOWS("hero 1 ok 42|anarqz|You're good to go!");   // the avatar pops in
    SHOWS("steps 3/3|Ready");
    SHOWS("text ok|Online on INFINITY OFFICIAL");
    SHOWS("button 1 inf.play|Go race!");
    SHOWS("button 3 inf.done|");
    save("3-ready");
    press(&v, "inf.play");
    assert(g_played == 1);
    press(&v, "inf.done");
    build(&v, 0);
    LACKS("steps");

    // skipped: straight to ready, and it stays skipped
    inf_page_reset();
    v = signed_out();
    build(&v, 1);
    v = signed_in_as("anarqz");
    build(&v, 0);
    press(&v, "inf.skip");
    build(&v, 0);
    SHOWS("hero 1 ok 0|anarqz|You're good to go!");

    // a server that wants Discord: the step comes back, with no Skip, even outside the welcome
    inf_page_reset();
    v = signed_in_as("anarqz");
    build(&v, 1);
    LACKS("steps");   // signed in already and not asked: the page, not the welcome
    v.discord_required = 1;
    build(&v, 0);
    SHOWS("steps 2/3|Link your Discord");
    SHOWS("text normal|Link your Discord account to start playing.");
    LACKS("inf.skip");

    // ---- signed in: who, where, the details
    inf_page_reset();
    v = signed_in_as("anarqz");
    v.discord_linked = 1;
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    g_ui.status = u_status;
    build(&v, 1);
    SHOWS("hero 2 ok 42|anarqz|Online on INFINITY OFFICIAL|42/200  38 ms");
    SHOWS("item inf.st.server|Server|INFINITY OFFICIAL||\n");   // the numbers are in the banner
    SHOWS("item inf.st.discord|Discord|Linked||\n");
    SHOWS("item inf.st.privacy|Privacy|Accepted||\n");
    SHOWS("item mod.seat|Seat|In a room with 6 players||");
    SHOWS("row inf.row.manage|Manage=");
    LACKS("inf.row.pin");   // the rest waits under Manage
    LACKS("inf.row.sign_out");
    save("signed-in");
    press(&v, "inf.row.manage");
    build(&v, 0);
    SHOWS("row inf.row.pin|PIN=******");
    SHOWS("row inf.row.sign_out|");
    save("signed-in-manage");
    press(&v, "inf.row.pin");
    DID("show_pin 1");
    v.pin_shown = 1;
    snprintf(v.pin, sizeof v.pin, "482913");
    build(&v, 0);
    SHOWS("row inf.row.pin|PIN=482913");
    press(&v, "inf.row.copy");
    assert(strcmp(g_copied, "482913") == 0);
    press(&v, "inf.row.pin");
    DID("show_pin 0");
    press(&v, "inf.row.check");
    DID("check");
    press(&v, "inf.st.privacy");   // the Privacy part, and back
    build(&v, 0);
    SHOWS("toggle inf.consent|");
    press(&v, "inf.back");
    // not linked: a warning dot, and the item links, or its action does
    v.discord_linked = 0, v.avatar_url[0] = 0;
    build(&v, 0);
    SHOWS("item inf.st.discord|Discord|Not linked||Link Discord");
    press(&v, "inf.st.discord");
    DID("link+check");
    B.press_ret = 2;
    press(&v, "inf.st.discord");
    DID("link+check");
    // sign out asks first
    press(&v, "inf.row.sign_out");
    DID("");
    SHOWS("ask inf.ask.sign_out|Sign out on this PC?");
    save("sign-out");
    B.answer = -1;
    build(&v, 0);
    DID("");
    build(&v, 0);
    LACKS("ask");
    press(&v, "inf.row.sign_out");
    B.answer = 1;
    build(&v, 0);
    DID("sign_out");

    // Advanced (from the server's item): delete asks first, with the name
    press(&v, "inf.st.server");
    build(&v, 0);
    SHOWS("button 2 inf.delete|Delete my gamertag");
    press(&v, "inf.delete");
    SHOWS("ask inf.ask.delete|Delete anarqz?");
    B.answer = 1;
    build(&v, 0);
    DID("delete");
    build(&v, 0);
    SHOWS("|anarqz|Online on");   // back on the page
    press(&v, "inf.row.advanced");
    build(&v, 0);
    save("advanced");
    press(&v, "inf.disconnect");
    DID("disconnect");
    type(&v, "inf.directory", "https://dir.example.net");
    press(&v, "inf.directory_use");
    DID("directory https://dir.example.net");
    build(&v, 1);   // opened again: the page, not Advanced, and Manage closed
    SHOWS("|anarqz|Online on");
    LACKS("inf.row.pin");

    // ---- alerts on top, and the lock while the game plays online
    g_ui.alerts = u_alerts;
    v.locked = 1;
    press(&v, "inf.row.manage");   // opening Manage is fine
    build(&v, 0);
    SHOWS("card warn mod.alert|Mods with cheats are on");
    SHOWS("card info inf.locked|You're playing online");
    SHOWS("row off inf.row.sign_out|");
    SHOWS("button 1 inf.play|Go race!");   // playing is still fine
    save("locked");
    press(&v, "inf.row.sign_out");
    DID("");
    press(&v, "inf.st.server");
    build(&v, 0);
    SHOWS("|anarqz|Online on");   // the server can't change now
    inf_page_reset();
    v = signed_out();
    v.locked = 1;
    build(&v, 1);
    SHOWS("button 1 off inf.create|Create");
    type(&v, "inf.name", "someone");
    SHOWS("Gamertag=\n");   // inert

    // ---- a runtime without a hero: a heading, and the avatar as an image
    g_ui.hero = NULL, g_ui.alerts = NULL;
    inf_page_reset();
    v = signed_in_as("anarqz");
    v.discord_linked = 1;
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    build(&v, 1);
    SHOWS("image 42\nheading|anarqz\ntext ok|Online on INFINITY OFFICIAL\ntext dim|42/200  38 ms");
    SHOWS("item inf.st.server|Server|INFINITY OFFICIAL|42/200  38 ms|");   // no banner: the item has them
    // and without a switch: a row that says it
    g_ui.toggle = NULL;
    press(&v, "inf.st.privacy");
    build(&v, 0);
    SHOWS("row inf.consent|I'm 18 or older and I accept the privacy policy=Accepted");
    press(&v, "inf.consent");
    SHOWS("ask inf.ask.withdraw|");
    B.answer = -1;
    build(&v, 0);
    DID("");
    v = signed_out();
    build(&v, 1);
    SHOWS("heading|Welcome to Infinity!");

    // ---- Sign in with Discord: one button first, the gamertag and PIN as "other ways"
    g_ui.hero = u_hero, g_ui.toggle = u_toggle;
    inf_page_reset();
    v = signed_out();
    v.discord_sign_in = 1;
    build(&v, 1);
    SHOWS("steps 1/3|Sign in");
    SHOWS("button 4 inf.discord_sign_in|Sign in with Discord");
    SHOWS("button 3 inf.other_ways|Other ways to sign in");
    LACKS("inf.create");
    save("discord-1-start");
    press(&v, "inf.other_ways");
    build(&v, 0);
    SHOWS("button 1 off inf.create|Create");
    SHOWS("button 3 inf.back_discord|Sign in with Discord");
    press(&v, "inf.back_discord");
    build(&v, 0);
    SHOWS("button 4 inf.discord_sign_in|");
    press(&v, "inf.discord_sign_in");
    DID("discord_sign_in");
    v.signin_state = INF_SIGNIN_STARTING;
    build(&v, 0);
    SHOWS("busy|Getting a code...");
    SHOWS("button 3 inf.cancel|Cancel");
    // the code, the page and its QR code; the browser again
    v.signin_state = INF_SIGNIN_WAITING;
    snprintf(v.signin_code, sizeof v.signin_code, "K7Q2-M9XD");
    snprintf(v.signin_url, sizeof v.signin_url, "https://accounts.infinity.example/link");
    v.signin_seconds = 545;
    build(&v, 0);
    SHOWS("text normal|Finish signing in in your browser.");
    SHOWS("button 0 inf.reopen|Open the browser again");
    SHOWS("text dim|On your phone? Scan this, or open the address below and type the code.");
    SHOWS("qr ");
    assert(g_qr_size >= 21 && g_qr_size <= 57);
    SHOWS("text normal|https://accounts.infinity.example/link\nheading|K7Q2-M9XD\ntext dim|The code works for 10 more min.");
    save("discord-2-code");
    press(&v, "inf.reopen");
    DID("discord_reopen");
    g_ui.qr = NULL;   // a runtime that draws no QR code: the address only
    build(&v, 0);
    SHOWS("text dim|On your phone? Open this address and type the code.");
    LACKS("qr ");
    g_ui.qr = u_qr;
    v.signin_state = INF_SIGNIN_CONFIRMING;
    build(&v, 0);
    SHOWS("busy|Confirm in your browser...");
    LACKS("inf.reopen");
    press(&v, "inf.cancel");
    DID("discord_cancel");
    // a new account: the suggested gamertag, kept or changed
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.signin_suggested, sizeof v.signin_suggested, "nova_star");
    snprintf(v.signin_discord_name, sizeof v.signin_discord_name, "Nova");
    build(&v, 0);
    SHOWS("steps 2/3|Your gamertag");
    SHOWS("text ok|Signed in as Nova on Discord.");
    SHOWS("field 1 inf.name|Gamertag=nova_star");
    SHOWS("button 1 inf.continue|Continue");
    save("discord-3-gamertag");
    press(&v, "inf.continue");
    DID("discord_finish nova_star");
    type(&v, "inf.name", "Nova");
    press(&v, "inf.continue");
    DID("discord_finish Nova");
    snprintf(v.error, sizeof v.error, "That gamertag is taken. Pick another.");
    v.signin_name_error = 1;
    build(&v, 0);
    SHOWS("card error inf.error|That gamertag is taken.");
    SHOWS("field 1 inf.name|Gamertag=Nova");   // what was typed stays
    v.error[0] = 0, v.signin_name_error = 0;
    v.signin_state = INF_SIGNIN_FINISHING;
    build(&v, 0);
    SHOWS("button 1 off inf.continue|");
    SHOWS("busy|Saving your account...");
    // signed in: the privacy policy, then ready, with no Discord step (it is linked)
    v.signin_state = INF_SIGNIN_NONE;
    v.signed_in = 1, v.consent_needed = 1;
    snprintf(v.name, sizeof v.name, "Nova");
    build(&v, 0);
    SHOWS("steps 2/3|Privacy");
    SHOWS("button 1 inf.accept|Accept");
    save("discord-4-privacy");
    v.consent_needed = 0, v.consent_given = 1;
    build(&v, 0);
    SHOWS("steps 3/3|Ready");
    LACKS("inf.link_discord|");
    // a failure: the reason on top, and the button again
    inf_page_reset();
    v = signed_out();
    v.discord_sign_in = 1;
    snprintf(v.error, sizeof v.error, "Your Discord account is too new to play online. Try again in a few days.");
    build(&v, 1);
    SHOWS("card error inf.error|Your Discord account is too new");
    SHOWS("button 4 inf.discord_sign_in|");
    save("discord-failed");
    // another device, signed in with a key: no PIN under Manage; signing out says Discord
    inf_page_reset();
    v = signed_in_as("Nova");
    v.pin_is_key = 1, v.discord_sign_in = 1, v.discord_linked = 1;
    build(&v, 1);
    press(&v, "inf.row.manage");
    build(&v, 0);
    LACKS("inf.row.pin");
    SHOWS("row inf.row.check|");
    press(&v, "inf.row.sign_out");
    build(&v, 0);
    SHOWS("ask inf.ask.sign_out|");
    assert(strstr(B.html, "Sign in again with Discord."));

    puts("test_page: OK");
    return 0;
}
