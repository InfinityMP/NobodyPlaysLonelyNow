// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The Infinity Account page: src/infinity/inf_page.c, built into a recording builder (and an HTML sketch of each
// state, for a look: OUTDIR/page-<state>.html).
//
//   test_page OUTDIR
//
// Each state with the view that leads to it: the wizard signed out (Join via Discord and its browser step, Choose a
// gamertag, Our rules with the policy at the side, Thank you), looking for a server, Advanced (a gamertag and PIN, a
// new gamertag and its PIN, the servers), the account home and its rows, Privacy, the questions, the alerts, and the
// lock while the game plays online. Which action each element calls.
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
    logf_("ask %s|%s|%s|%s|%d", id, title, text, yes, style);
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
    ui->list_begin(ui->ctx, "mod.status", "");
    ui->list_item(ui->ctx, "mod.seat", "Seat", "In a room with 6 players", NULL, INF_TONE_OK, NULL);
    ui->list_end(ui->ctx);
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
static int g_close_sidebar;   // the player closes the sidebar in the next build
static int u_sidebar(void *c, const char *id, const char *title, const char *text, unsigned len, uint32_t rev) {
    (void)c;
    if (text) logf_("sidebar %s|%s|%u|%u", id, title, len, rev);
    else logf_("sidebar %s|%s|loading", id, title);
    html("<div class=side><h2>%s</h2><pre class=doc>%s</pre></div>", esc(title), text ? esc(text) : "...");
    int closed = g_close_sidebar;
    g_close_sidebar = 0;
    return closed;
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
    .document = u_document, .privacy_notes = u_notes, .qr = u_qr, .sidebar = u_sidebar,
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
static void a_refresh(void *c) { (void)c, act("refresh"); }
static int g_watch[2];   // watch_servers calls: [0] in a build, [1] entered
static void a_watch(void *c, int entered) { (void)c, g_watch[0]++, g_watch[1] += entered; }
static void a_use(void *c, const char *id) { (void)c, act("use %s", id); }
static void a_withdraw(void *c) { (void)c, act("withdraw"); }
static int g_wanted = -1;
static void a_want(void *c, int again) { (void)c, g_wanted = again; }
static void a_address(void *c, const char *a) { (void)c, act("address %s", a); }
static void a_dir(void *c, const char *a) { (void)c, act("directory %s", a); }
static void a_dsign(void *c) { (void)c, act("discord_sign_in"); }
static void a_dlink(void *c) { (void)c, act("discord_link"); }
static void a_dfinish(void *c, const char *n) { (void)c, act("discord_finish %s", n); }
static void a_dcheck(void *c, const char *n) { (void)c, act("discord_check %s", n); }
static void a_dreopen(void *c) { (void)c, act("discord_reopen"); }
static void a_dcancel(void *c) { (void)c, act("discord_cancel"); }
static const InfAccountActions kActions = {
    .discord_sign_in = a_dsign, .discord_link = a_dlink, .discord_check = a_dcheck, .discord_finish = a_dfinish, .discord_reopen = a_dreopen, .discord_cancel = a_dcancel,
    .create = a_create, .sign_in = a_sign_in, .pin_seen = a_pin_seen, .accept_privacy = a_accept, .open_privacy = a_privacy,
    .link_discord = a_link, .check = a_check, .sign_out = a_sign_out, .delete_profile = a_delete, .show_pin = a_show_pin,
    .refresh_servers = a_refresh, .watch_servers = a_watch, .use_server = a_use, .use_address = a_address,
    .set_directory = a_dir,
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
          ".side{position:absolute;top:0;right:-380px;width:360px;bottom:0;background:#20242e;padding:16px;border-radius:16px}"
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
    snprintf(v.directory_default, sizeof v.directory_default, "https://beholder.anarqz.dev");
    v.nrows = 3;
    snprintf(v.rows[0].id, sizeof v.rows[0].id, "s0");
    snprintf(v.rows[0].name, sizeof v.rows[0].name, "INFINITY OFFICIAL");
    snprintf(v.rows[0].address, sizeof v.rows[0].address, "216.238.102.237:7000");
    snprintf(v.rows[0].detail, sizeof v.rows[0].detail, "42/200 · 38 ms");
    v.rows[0].official = 1, v.rows[0].in_use = 1;
    snprintf(v.rows[1].id, sizeof v.rows[1].id, "s1");
    snprintf(v.rows[1].name, sizeof v.rows[1].name, "Friends of Infinity");
    snprintf(v.rows[1].address, sizeof v.rows[1].address, "friends.example.net:7000");
    snprintf(v.rows[1].detail, sizeof v.rows[1].detail, "3/24 · 95 ms");
    snprintf(v.rows[2].id, sizeof v.rows[2].id, "s2");
    snprintf(v.rows[2].name, sizeof v.rows[2].name, "Late Night Racers");
    snprintf(v.rows[2].address, sizeof v.rows[2].address, "203.0.113.9:7000");
    snprintf(v.rows[2].detail, sizeof v.rows[2].detail, "12/50 · 140 ms");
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

    // ---- 1. Join via Discord: one button, Advanced aside, nothing else
    v = signed_out();
    v.discord_idp = 1;
    build(&v, 1);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("button 4 inf.discord_sign_in|Join with Discord");
    SHOWS("button 3 inf.advanced|Advanced");
    LACKS("steps");
    LACKS("item ");
    LACKS("inf.refresh");
    LACKS("inf.name|");
    LACKS("text ");
    save("1-start");
    // no server yet: the engine looks for one; a spinner where the button goes
    v.has_server = 0, v.server_picking = 1;
    build(&v, 0);
    SHOWS("busy|Connecting to Infinity...");
    LACKS("inf.discord_sign_in");
    LACKS("item ");
    SHOWS("button 3 inf.advanced|");
    save("1-connecting");
    // a server, whose Identity Provider hasn't said yet whether it has Discord sign-in: the same
    v.has_server = 1, v.server_picking = 0, v.discord_idp = 0, v.discord_asking = 1;
    build(&v, 0);
    SHOWS("busy|Connecting to Infinity...");
    LACKS("inf.create");
    // none answers: said, and Try again
    v.has_server = 0, v.discord_asking = 0, v.server_none = 1;
    build(&v, 0);
    SHOWS("text error|No server answers right now. Check your connection.");
    save("1-no-server");
    press(&v, "inf.try_again");
    DID("refresh");
    v = signed_out();
    v.discord_idp = 1;
    press(&v, "inf.discord_sign_in");
    DID("discord_sign_in");
    v.busy = 1;   // the button waits while the account is busy
    build(&v, 0);
    SHOWS("button 4 off inf.discord_sign_in|");
    v.busy = 0;

    // ---- 1, in the browser: the code, and its page as a QR code for a phone
    v.signin_state = INF_SIGNIN_STARTING;
    build(&v, 0);
    SHOWS("busy|Getting a code...");
    SHOWS("button 3 inf.cancel|Cancel");
    v.signin_state = INF_SIGNIN_WAITING;
    snprintf(v.signin_code, sizeof v.signin_code, "K7Q2-M9XD");
    snprintf(v.signin_url, sizeof v.signin_url, "https://accounts.infinity.example/link");
    v.signin_seconds = 545;
    build(&v, 0);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("text normal|Finish signing in in your browser.\nheading|K7Q2-M9XD\nbutton 0 inf.reopen|Open the browser again");
    SHOWS("text dim|On your phone? Scan this.\nqr ");
    assert(g_qr_size >= 21 && g_qr_size <= 57);
    LACKS("text normal|https://");   // the QR code has it
    LACKS("steps");
    save("1-browser");
    press(&v, "inf.reopen");
    DID("discord_reopen");
    g_ui.qr = NULL;   // a runtime that draws no QR code: the address
    build(&v, 0);
    SHOWS("text dim|On your phone? Open this address and type the code.\ntext normal|https://accounts.infinity.example/link");
    LACKS("qr ");
    g_ui.qr = u_qr;
    v.signin_state = INF_SIGNIN_CONFIRMING;
    build(&v, 0);
    SHOWS("busy|Confirm in your browser...");
    LACKS("inf.reopen");
    press(&v, "inf.cancel");
    DID("discord_cancel");

    // ---- 2. Choose a gamertag (a new account): the @handle to start with; nothing is made yet
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.signin_suggested, sizeof v.signin_suggested, "nova_star");
    snprintf(v.signin_discord_name, sizeof v.signin_discord_name, "Nova");
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    build(&v, 0);
    SHOWS("hero 0 dim 42|Choose a gamertag|\n");
    SHOWS("field 1 inf.name|Gamertag=nova_star");
    SHOWS("button 1 inf.continue|Continue");
    LACKS("toggle");
    LACKS("steps");
    save("2-gamertag");
    type(&v, "inf.name", "no");
    SHOWS("button 1 off inf.continue|");   // three characters at least
    // Continue asks whether it is free first: a taken one stays here, with why
    type(&v, "inf.name", "nova");
    press(&v, "inf.continue");
    DID("discord_check nova");
    v.signin_state = INF_SIGNIN_CHECKING;
    build(&v, 0);
    SHOWS("button 1 off inf.continue|");
    LACKS("toggle");
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.error, sizeof v.error, "That gamertag is taken. Pick another.");
    v.signin_name_error = 1;
    build(&v, 0);
    SHOWS("card error inf.error|That gamertag is taken.");
    SHOWS("|Choose a gamertag|");
    v.error[0] = 0, v.signin_name_error = 0;
    type(&v, "inf.name", "nova_star");
    press(&v, "inf.continue");
    DID("discord_check nova_star");
    v.signin_state = INF_SIGNIN_CHECKING;
    build(&v, 0);
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.signin_checked, sizeof v.signin_checked, "nova_star");   // free

    // ---- 3. Our rules: the policy at the side, and its switch
    build(&v, 0);
    SHOWS("hero 0 dim 42|Our rules|\n");
    SHOWS("text normal|Accept the privacy policy to play online.");
    SHOWS("button 0 inf.read_privacy|Read the privacy policy");
    SHOWS("toggle inf.consent|I'm 18 or older and I accept the privacy policy=0");
    LACKS("sidebar");
    save("3-rules");
    g_wanted = -1;
    press(&v, "inf.read_privacy");
    build(&v, 0);
    SHOWS("sidebar inf.policy_side|Privacy policy|loading");
    assert(g_wanted == 0);   // asked for the policy
    static const char kPolicy[] = "# Privacy\n\nWe keep your gamertag, a hash of your PIN and your friends.\n";
    v.policy_state = INF_POLICY_READY, v.policy_text = kPolicy, v.policy_len = sizeof kPolicy - 1, v.policy_rev = 7;
    snprintf(v.policy_host, sizeof v.policy_host, "accounts.infinity.example");
    build(&v, 0);
    char want[120];
    snprintf(want, sizeof want, "sidebar inf.policy_side|Privacy policy|%u|7", (unsigned)(sizeof kPolicy - 1));
    SHOWS(want);
    save("3-rules-policy");
    g_close_sidebar = 1;
    build(&v, 0);
    build(&v, 0);
    LACKS("sidebar");
    // switched on: it goes on by itself, the account made now
    press(&v, "inf.consent");
    DID("discord_finish nova_star");
    v.signin_state = INF_SIGNIN_FINISHING;
    build(&v, 0);
    SHOWS("busy|Saving your account...");
    LACKS("toggle");
    // the name refused: step 2 again, the reason on top; Continue tries at once (the rules are accepted)
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.error, sizeof v.error, "That gamertag is taken. Pick another.");
    v.signin_name_error = 1;
    build(&v, 0);
    SHOWS("card error inf.error|That gamertag is taken.");
    SHOWS("|Choose a gamertag|");
    SHOWS("field 1 inf.name|Gamertag=nova_star");   // what was typed stays
    type(&v, "inf.name", "Nova");
    press(&v, "inf.continue");
    DID("discord_finish Nova");
    v.error[0] = 0, v.signin_name_error = 0;
    v.signin_state = INF_SIGNIN_SAVING;
    build(&v, 0);
    SHOWS("busy|Saving your account...");
    // saved: the consent is sent, then Thank you
    v.signin_state = INF_SIGNIN_NONE;
    v.signed_in = 1, v.consent_needed = 1, v.pin_is_key = 0, v.discord_linked = 1;
    snprintf(v.name, sizeof v.name, "Nova");
    build(&v, 0);
    DID("accept");
    v.busy = 1;
    build(&v, 0);
    SHOWS("busy|Saving your account...");
    v.busy = 0, v.consent_needed = 0, v.consent_given = 1;

    // ---- 4. Thank you: to the game; the page opened again is the account home
    build(&v, 0);
    SHOWS("hero 1 ok 42|Thank you!|You're ready to play!");
    SHOWS("button 1 inf.done|Take me to the game");
    LACKS("row ");
    save("4-ready");
    g_played = 0;
    press(&v, "inf.done");
    assert(g_played == 1);
    build(&v, 0);
    SHOWS("hero 2 ok 42|Nova|Online on INFINITY OFFICIAL");
    // without a play button of the mod's: to the account home
    inf_page_reset();
    g_ui.play = NULL;
    v.signed_in = 0, v.consent_given = 0;
    build(&v, 1);
    v.signed_in = 1, v.consent_given = 1;
    build(&v, 0);
    SHOWS("button 1 inf.done|See my account");
    press(&v, "inf.done");
    build(&v, 0);
    SHOWS("hero 2 ok 42|Nova|");
    assert(g_played == 1);
    g_ui.play = u_play;

    // a returning player (the account there already): 1, then Thank you; opened again, the home
    inf_page_reset();
    v = signed_out();
    v.discord_idp = 1;
    build(&v, 1);
    v.signin_state = INF_SIGNIN_SAVING;
    build(&v, 0);
    SHOWS("busy|Saving your account...");
    v.signin_state = INF_SIGNIN_NONE, v.signed_in = 1, v.consent_given = 1, v.pin_is_key = 1;
    snprintf(v.name, sizeof v.name, "Nova");
    build(&v, 0);
    SHOWS("|Thank you!|");
    build(&v, 1);
    LACKS("Thank you!");
    SHOWS("|Nova|Online on");
    // a gamertag made with Discord whose first name was free, then a new policy on the same page, read without a
    // sidebar and accepted under it: the consent is sent (the sign-up's Our rules is long done: never a second sign-up)
    inf_page_reset();
    v = signed_out();
    v.discord_idp = 1;
    build(&v, 1);
    v.signin_state = INF_SIGNIN_CHOOSE;
    snprintf(v.signin_suggested, sizeof v.signin_suggested, "nova_star");
    build(&v, 0);
    press(&v, "inf.continue");
    DID("discord_check nova_star");
    snprintf(v.signin_checked, sizeof v.signin_checked, "nova_star");
    build(&v, 0);
    SHOWS("|Our rules|");
    press(&v, "inf.consent");
    DID("discord_finish nova_star");
    v.signin_state = INF_SIGNIN_NONE, v.signed_in = 1, v.consent_given = 1, v.pin_is_key = 1, v.discord_linked = 1;
    snprintf(v.name, sizeof v.name, "nova_star");
    build(&v, 0);
    SHOWS("|Thank you!|");
    g_ui.sidebar = NULL;
    v.consent_given = 0, v.consent_needed = 1;
    build(&v, 0);
    SHOWS("|Our rules|");
    press(&v, "inf.read_privacy");
    build(&v, 0);
    press(&v, "inf.consent");
    DID("accept");
    g_ui.sidebar = u_sidebar;
    v.consent_needed = 0, v.consent_given = 1;
    // one without the consent the server holds: Our rules, switched on: sent
    inf_page_reset();
    v.consent_given = 0, v.consent_needed = 1;
    build(&v, 1);
    SHOWS("|Our rules|");
    press(&v, "inf.consent");
    DID("accept");
    // never a dead end: another server under Advanced (Back: Our rules again), or another gamertag
    inf_page_reset();
    build(&v, 1);
    SHOWS("button 3 inf.advanced|Advanced");
    SHOWS("button 3 inf.sign_out|Sign out");
    LACKS("inf.cancel");
    press(&v, "inf.advanced");
    build(&v, 0);
    SHOWS("button 0 inf.back|Back");
    LACKS("Our rules");
    press(&v, "inf.back");
    build(&v, 0);
    SHOWS("|Our rules|");
    press(&v, "inf.sign_out");
    build(&v, 0);
    SHOWS("ask inf.ask.sign_out|");
    v.locked = 1;   // in online play: neither
    build(&v, 0);
    LACKS("inf.advanced");
    LACKS("inf.sign_out");
    v.locked = 0;
    // a runtime without a sidebar: the policy as a part of its own, with Back; and its switch under it
    inf_page_reset();
    g_ui.sidebar = NULL;
    v.policy_state = INF_POLICY_READY, v.policy_text = kPolicy, v.policy_len = sizeof kPolicy - 1, v.policy_rev = 7;
    build(&v, 1);
    press(&v, "inf.read_privacy");
    build(&v, 0);
    SHOWS("section|Privacy policy");
    SHOWS("document inf.policy|");
    SHOWS("toggle inf.consent|I'm 18 or older and I accept the privacy policy=0");
    press(&v, "inf.back");
    build(&v, 0);
    SHOWS("|Our rules|");
    press(&v, "inf.read_privacy");
    build(&v, 0);
    press(&v, "inf.consent");   // accepted where it was read: sent, and Our rules again
    DID("accept");
    build(&v, 0);
    SHOWS("|Our rules|");
    v.busy = 1;
    build(&v, 0);
    SHOWS("busy|Saving your account...");
    v.busy = 0, v.consent_needed = 0, v.consent_given = 1;
    // the policy read with the consent given already: no switch under it
    inf_page_reset();
    g_ui.sidebar = NULL;
    v.consent_given = 0, v.consent_needed = 1;
    build(&v, 1);
    press(&v, "inf.read_privacy");
    v.consent_needed = 0, v.consent_given = 1;   // (given on another PC meanwhile)
    build(&v, 0);
    SHOWS("document inf.policy|");
    LACKS("toggle");
    g_ui.sidebar = u_sidebar;
    // a failed sign-in: the reason on top, and the button again
    inf_page_reset();
    v = signed_out();
    v.discord_idp = 1;
    snprintf(v.error, sizeof v.error, "Your Discord account is too new to play online. Try again in a few days.");
    build(&v, 1);
    SHOWS("card error inf.error|Your Discord account is too new");
    SHOWS("button 4 inf.discord_sign_in|");
    save("1-failed");

    // ---- Advanced: only the servers that answer, official then community (pressed: used at once), and Other settings
    inf_page_reset();
    v = signed_out();
    v.discord_idp = 1;
    build(&v, 1);
    g_watch[0] = g_watch[1] = 0;
    press(&v, "inf.advanced");
    assert(g_watch[0] == 0);   // (the press itself, on the start screen)
    build(&v, 0);
    assert(g_watch[0] == 1 && g_watch[1] == 1);   // entered: the list is read again
    build(&v, 0);
    assert(g_watch[0] == 2 && g_watch[1] == 1);   // then on the engine's timer
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("section|Official servers\nlist inf.official|\nitem inf.srv.s0|INFINITY OFFICIAL|216.238.102.237:7000|42/200 · 38 ms|\n");
    SHOWS("section|Community servers\nlist inf.community|\nitem inf.srv.s1|Friends of Infinity|friends.example.net:7000|3/24 · 95 ms|\n"
          "item inf.srv.s2|Late Night Racers|203.0.113.9:7000|12/50 · 140 ms|\n");
    SHOWS("section|Other settings\nfield 3 inf.address|Direct connection=\nfield 3 inf.directory|Directory listing=https://beholder.anarqz.dev\n"
          "button 0 inf.back|Back");   // Back last
    LACKS("inf.name|");   // no gamertag and PIN here (INF_ADVANCED_PIN)
    LACKS("inf.new_gamertag");
    LACKS("inf.refresh");
    LACKS("toggle");
    LACKS("Hide");
    LACKS("inf.disconnect");
    LACKS("text dim");   // no note under a list
    save("advanced");
    press(&v, "inf.srv.s1");
    DID("use s1");
    press(&v, "inf.srv.s0");
    DID("");   // the one in use already
    // Direct connection: leaving the field (Enter) connects; emptied once the server is in use (kept while refused)
    type(&v, "inf.address", "play.example.net:8443");
    DID("address play.example.net:8443");
    v.address_pending = 1;
    build(&v, 0);
    SHOWS("field 3 inf.address|Direct connection=play.example.net:8443");
    snprintf(v.error, sizeof v.error, "That address doesn't answer as a server.");
    build(&v, 0);
    SHOWS("field 3 inf.address|Direct connection=play.example.net:8443");   // refused: still there to fix
    v.error[0] = 0, v.address_pending = 0;   // another try, used
    build(&v, 0);
    SHOWS("field 3 inf.address|Direct connection=\n");
    // the directory: the default typed in; changed, it is used (and read); the default again, or cleared: ""
    type(&v, "inf.directory", "https://dir.example.net");
    DID("directory https://dir.example.net");
    snprintf(v.directory, sizeof v.directory, "https://dir.example.net");
    build(&v, 0);
    SHOWS("field 3 inf.directory|Directory listing=https://dir.example.net");
    type(&v, "inf.directory", "https://beholder.anarqz.dev");
    DID("directory ");
    v.directory[0] = 0;
    type(&v, "inf.directory", "");
    DID("");   // the default already
    build(&v, 0);
    SHOWS("field 3 inf.directory|Directory listing=https://beholder.anarqz.dev");   // typed in again
    // empty sections: one dim line each
    InfAccountView few = v;
    few.nrows = 1;
    few.rows[0] = v.rows[1];
    build(&few, 0);
    SHOWS("section|Official servers\ntext dim|No official servers right now\nsection|Community servers\nlist inf.community|");
    few.nrows = 1, few.rows[0] = v.rows[0];
    build(&few, 0);
    SHOWS("section|Community servers\ntext dim|No community servers right now\nsection|Other settings");
    save("advanced-empty");
    // no list yet: one line instead of the sections; while it is read, a spinner
    few.nrows = 0, few.list_busy = 1;
    build(&few, 0);
    SHOWS("busy|Looking for servers...\nsection|Other settings");
    LACKS("Official servers");
    few.list_busy = 0;
    snprintf(few.list_note, sizeof few.list_note, "The server list can't be read right now.");
    build(&few, 0);
    SHOWS("text dim|The server list can't be read right now.\nsection|Other settings");
    // Back: the start again
    press(&v, "inf.back");
    build(&v, 0);
    SHOWS("button 4 inf.discord_sign_in|");
    // ---- an Identity Provider without Discord sign-in (a network of its own): the gamertag and PIN on the first
    // screen, a new gamertag first; Advanced is the servers alone there too
    inf_page_reset();
    v = signed_out();
    build(&v, 1);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("field 1 inf.name|Gamertag=\n");
    SHOWS("button 1 off inf.create|Create");
    SHOWS("button 3 inf.have_pin|I already have a PIN");
    SHOWS("button 3 inf.advanced|Advanced");
    LACKS("section|");
    LACKS("inf.discord_sign_in");
    save("1-start-pin");
    press(&v, "inf.have_pin");
    build(&v, 0);
    SHOWS("text dim|Sign in with your gamertag and PIN.\nfield 1 inf.name|Gamertag=\nfield 2 inf.pin|PIN=");
    SHOWS("button 3 inf.new_gamertag|Make a new gamertag");
    press(&v, "inf.advanced");
    build(&v, 0);
    SHOWS("section|Official servers");
    LACKS("inf.name|");
    LACKS("inf.create");
    press(&v, "inf.back");
    build(&v, 0);
    press(&v, "inf.new_gamertag");
    // not known yet whether the Identity Provider has Discord: neither way shows
    v.discord_asking = 1;
    build(&v, 0);
    SHOWS("busy|Connecting to Infinity...");
    LACKS("inf.name|");
    LACKS("inf.discord_sign_in");
    v.discord_asking = 0;
    type(&v, "inf.name", "anarqz");
    press(&v, "inf.create");
    DID("create anarqz");
    v.busy = 1;   // busy: the button waits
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
    SHOWS("field 1 inf.name|Gamertag=anarqz\nfield 2 inf.pin|PIN=");
    type(&v, "inf.pin", "123456");
    press(&v, "inf.sign_in");
    DID("sign_in anarqz 123456");
    build(&v, 0);
    SHOWS("field 2 inf.pin|PIN=\n");   // the PIN typed is not kept
    v.error[0] = 0, v.name_taken = 0;    // the new PIN, once: shown big, copied, "Got it"; then Our rules
    v = signed_in_as("anarqz");
    v.pin_new = 1, v.consent_needed = 1, v.consent_given = 0;
    snprintf(v.pin, sizeof v.pin, "482913");
    build(&v, 0);
    SHOWS("hero 0 warn 0|anarqz|");
    SHOWS("heading|482913");
    save("advanced-pin");
    press(&v, "inf.copy");
    assert(strcmp(g_copied, "482913") == 0);
    press(&v, "inf.got_it");
    DID("pin_seen");
    v.pin_new = 0, v.pin[0] = 0;
    build(&v, 0);
    SHOWS("|Our rules|");
    press(&v, "inf.consent");
    DID("accept");
    // a server that wants Discord linked: that screen, with no Skip, even outside the wizard
    inf_page_reset();
    v = signed_in_as("anarqz");
    build(&v, 1);
    LACKS("inf.link_discord");   // signed in already and not asked: the home
    v.discord_required = 1;
    build(&v, 0);
    SHOWS("text normal|Link your Discord account to start playing.");
    LACKS("inf.skip");
    SHOWS("button 3 inf.sign_out|Sign out");   // never a dead end
    press(&v, "inf.link_discord");
    DID("link");
    press(&v, "inf.linked_check");
    DID("check");
    press(&v, "inf.sign_out");
    SHOWS("ask inf.ask.sign_out|Sign out on this PC?");
    B.answer = 1;
    build(&v, 0);
    DID("sign_out");
    // where Discord is the way in: Link Discord through the browser, as Join with Discord (never the server's /link)
    v.discord_idp = 1;
    build(&v, 0);
    SHOWS("button 4 inf.link_discord|Link Discord");
    LACKS("inf.linked_check");
    SHOWS("button 3 inf.sign_out|");
    // signing out of a gamertag no Discord account has, where Discord is the only way in, loses it: said so
    press(&v, "inf.sign_out");
    SHOWS("ask inf.ask.sign_out|Sign out of anarqz?|anarqz isn't linked to Discord, so once you sign out you can't sign in to it again. Link Discord first to keep it.|Sign out anyway|2");
    B.answer = -1;   // Cancel
    build(&v, 0);
    DID("");
    build(&v, 0);
    LACKS("ask ");
    save("link-discord");
    press(&v, "inf.link_discord");
    DID("discord_link");
    // it runs: the code and the QR code, signed in as they are
    v.signin_state = INF_SIGNIN_WAITING, v.signin_linking = 1;
    snprintf(v.signin_code, sizeof v.signin_code, "K7Q2-M9XD");
    snprintf(v.signin_url, sizeof v.signin_url, "https://id.example.net/link?code=K7Q2M9XD");
    build(&v, 0);
    SHOWS("|anarqz|\ntext normal|Finish linking");   // the gamertag it links, not a welcome
    SHOWS("text normal|Finish linking in your browser.\nheading|K7Q2-M9XD");
    LACKS("Welcome to Infinity");
    SHOWS("qr ");
    LACKS("inf.link_discord|");
    press(&v, "inf.cancel");
    DID("discord_cancel");
    // refused: that Discord account has a gamertag; the reason on top, and Sign in as that one
    v.signin_state = INF_SIGNIN_NONE, v.signin_code[0] = v.signin_url[0] = 0;
    snprintf(v.error, sizeof v.error, "This Discord account already has a gamertag: Anarqz");
    snprintf(v.signin_has_gamertag, sizeof v.signin_has_gamertag, "Anarqz");
    build(&v, 0);
    SHOWS("card error inf.error|This Discord account already has a gamertag: Anarqz");
    SHOWS("button 1 inf.sign_in_as|Sign in as Anarqz");
    LACKS("inf.link_discord|");
    SHOWS("button 3 inf.sign_out|");
    save("link-discord-has");
    press(&v, "inf.sign_in_as");
    DID("discord_sign_in");
    // where Discord sign-in is the way in, Discord is always required: the server needn't say so, no home before it
    v.discord_required = 0, v.error[0] = 0, v.signin_has_gamertag[0] = 0;
    build(&v, 0);
    SHOWS("button 4 inf.link_discord|Link Discord\nbutton 3 inf.sign_out|");
    LACKS("inf.row.");
    LACKS("inf.play");
    // linked (or a device signed in with Discord): the home, with no Discord or PIN row
    v.discord_linked = 1;
    build(&v, 0);
    SHOWS("row inf.row.privacy|");
    LACKS("inf.row.discord");
    LACKS("inf.row.pin");
    press(&v, "inf.row.sign_out");   // linked: the usual question
    SHOWS("ask inf.ask.sign_out|Sign out on this PC?|Your gamertag stays on the server. Sign in again with Discord.|Sign out|0");
    B.answer = -1;
    build(&v, 0);

    // ---- signed in: the account home. Who and where, play, the mod's lines, a few rows
    inf_page_reset();
    v = signed_in_as("anarqz");
    v.discord_linked = 1;
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    g_ui.status = u_status;
    build(&v, 1);
    SHOWS("hero 2 ok 42|anarqz|Online on INFINITY OFFICIAL|42/200  38 ms");
    SHOWS("button 1 inf.play|Go race!");
    SHOWS("item mod.seat|Seat|In a room with 6 players||");
    SHOWS("row inf.row.pin|PIN=******\nrow inf.row.privacy|Privacy=Accepted\nrow inf.row.advanced|Advanced=\nrow inf.row.sign_out|Sign out=");
    LACKS("inf.row.discord");   // linked
    LACKS("steps");
    save("home");
    press(&v, "inf.play");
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
    v.pin_shown = 0, v.pin[0] = 0;
    // not linked: a row that links
    v.discord_linked = 0, v.avatar_url[0] = 0;
    build(&v, 0);
    SHOWS("row inf.row.discord|Discord=Link Discord");
    press(&v, "inf.row.discord");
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

    // ---- Privacy: the consent, deleting the gamertag, the policy
    press(&v, "inf.row.privacy");
    build(&v, 0);
    SHOWS("section|Your consent");
    SHOWS("item inf.pv.status|Accepted|accounts.infinity.example||");
    SHOWS("text normal|Online play is for adults");   // the mod's notes
    SHOWS("toggle inf.consent|I'm 18 or older and I accept the privacy policy=1");
    SHOWS("button 2 inf.delete|Delete my gamertag");
    SHOWS("section|Privacy policy");
    v.policy_state = INF_POLICY_READY, v.policy_text = kPolicy, v.policy_len = sizeof kPolicy - 1, v.policy_rev = 7;
    build(&v, 0);
    SHOWS("text dim|The policy of accounts.infinity.example");
    SHOWS("document inf.policy|");
    LACKS("inf.policy_open");   // all of it is here
    save("privacy");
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
    // withdrawing asks first
    press(&v, "inf.consent");
    DID("");
    SHOWS("ask inf.ask.withdraw|Withdraw your consent?");
    B.answer = 1;
    build(&v, 0);
    DID("withdraw");
    // not given: the switch gives it
    v.consent_given = 0;
    press(&v, "inf.consent");
    DID("accept");
    v.consent_given = 1;
    // while busy the switch waits
    v.busy = 1;
    build(&v, 0);
    SHOWS("toggle off inf.consent|");
    v.busy = 0;
    // delete asks first, with the name
    press(&v, "inf.delete");
    SHOWS("ask inf.ask.delete|Delete anarqz?");
    B.answer = 1;
    build(&v, 0);
    DID("delete");
    build(&v, 0);
    SHOWS("|anarqz|Online on");   // back on the home

    // ---- where Discord is the way in, no PIN row, even for a gamertag that has one
    v.discord_idp = 1;
    build(&v, 0);
    LACKS("inf.row.pin");
    LACKS("inf.row.copy");
    v.discord_idp = 0;

    // ---- Advanced from the home: the same, without the banner; Back to the home
    press(&v, "inf.row.advanced");
    build(&v, 0);
    SHOWS("section|Official servers\nlist inf.official|");
    LACKS("hero");
    LACKS("inf.disconnect");
    SHOWS("button 0 inf.back|Back");
    save("advanced-signed-in");
    press(&v, "inf.srv.s2");
    DID("use s2");
    press(&v, "inf.back");
    build(&v, 0);
    SHOWS("|anarqz|Online on");
    // a server where the player has no profile, chosen in Advanced: signed out there, still in Advanced; Back goes to
    // the start (not the home it came from), and so does an opening
    InfAccountView home_v = v;
    press(&v, "inf.row.advanced");
    type(&v, "inf.address", "127.0.0.1:7100");
    DID("address 127.0.0.1:7100");
    InfAccountView out = signed_out();
    out.discord_idp = 1;
    build(&out, 0);
    SHOWS("hero 0 dim 0|Welcome to Infinity!|\n");
    SHOWS("section|Official servers");
    press(&out, "inf.back");
    build(&out, 0);
    SHOWS("button 4 inf.discord_sign_in|Join with Discord");
    LACKS("section|");
    press(&out, "inf.advanced");
    build(&out, 1);   // opened again: the start, not Advanced
    SHOWS("button 4 inf.discord_sign_in|");
    LACKS("section|");
    out.discord_idp = 0;   // an old server with its own accounts: the gamertag and PIN
    build(&out, 0);
    SHOWS("button 1 off inf.create|Create");
    v = home_v;
    build(&v, 1);
    press(&v, "inf.row.advanced");
    build(&v, 1);   // opened again: the home, not Advanced
    SHOWS("|anarqz|Online on");
    // the end of a sign-up ("Thank you!"); the page opened again while the account is still being read: the opening
    // counts once it is - the home, not the old ending
    InfAccountView fresh = signed_out();
    build(&fresh, 1);   // signed out at the opening: the wizard runs to its end
    build(&v, 0);
    SHOWS("|Thank you!|");
    InfAccountView loading = v;
    loading.ready = 0;
    build(&loading, 1);
    SHOWS("busy|Connecting to Infinity...");
    build(&v, 0);
    SHOWS("|anarqz|Online on");
    LACKS("Thank you!");
    SHOWS("|anarqz|Online on");

    // ---- alerts on top, and the lock while the game plays online
    g_ui.alerts = u_alerts;
    v.locked = 1;
    build(&v, 0);
    SHOWS("card warn mod.alert|Mods with cheats are on");
    SHOWS("card info inf.locked|You're playing online");
    SHOWS("row off inf.row.sign_out|");
    SHOWS("row off inf.row.advanced|");
    SHOWS("button 1 inf.play|Go race!");   // playing is still fine
    save("locked");
    press(&v, "inf.row.sign_out");
    DID("");
    press(&v, "inf.row.advanced");
    build(&v, 0);
    SHOWS("|anarqz|Online on");   // the server can't change now
    inf_page_reset();
    v = signed_out();
    v.discord_idp = 1, v.locked = 1;
    build(&v, 1);
    SHOWS("button 4 off inf.discord_sign_in|");

    // ---- a runtime without a hero: a heading, and the avatar as an image
    g_ui.hero = NULL, g_ui.alerts = NULL;
    inf_page_reset();
    v = signed_in_as("anarqz");
    v.discord_linked = 1;
    snprintf(v.avatar_url, sizeof v.avatar_url, "https://cdn.discordapp.com/avatars/1/a.png");
    build(&v, 1);
    SHOWS("image 42\nheading|anarqz\ntext ok|Online on INFINITY OFFICIAL\ntext dim|42/200  38 ms");
    // and without a switch: a row that says it
    g_ui.toggle = NULL;
    press(&v, "inf.row.privacy");
    build(&v, 0);
    SHOWS("row inf.consent|I'm 18 or older and I accept the privacy policy=Accepted");
    press(&v, "inf.consent");
    SHOWS("ask inf.ask.withdraw|");
    B.answer = -1;
    build(&v, 0);
    DID("");
    v = signed_out();
    v.discord_idp = 1;
    build(&v, 1);
    SHOWS("heading|Welcome to Infinity!");

    // ---- a device signed in with Discord: no PIN rows; signing out says Discord
    g_ui.hero = u_hero, g_ui.toggle = u_toggle;
    inf_page_reset();
    v = signed_in_as("Nova");
    v.pin_is_key = 1, v.discord_idp = 1, v.discord_linked = 0;
    build(&v, 1);
    LACKS("inf.row.pin");
    LACKS("inf.row.discord");   // signed in with it: linked
    press(&v, "inf.row.sign_out");
    build(&v, 0);
    SHOWS("ask inf.ask.sign_out|");
    assert(strstr(B.html, "Sign in again with Discord."));

    puts("test_page: OK");
    return 0;
}
