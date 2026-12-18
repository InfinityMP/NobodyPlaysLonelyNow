// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The Infinity Account page: see inf_page.h.
#include "inf_page.h"
#include "inf_qr.h"

#include <stdio.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define INF_TR(key, en) npln_tr(key, en)

enum { PART_MAIN, PART_PRIVACY, PART_POLICY };
enum { ASK_NONE, ASK_SIGN_OUT, ASK_DELETE, ASK_WITHDRAW };
enum { FORM_AUTO, FORM_SIGN_IN, FORM_CREATE };

// the building thread's
static struct {
    int part;            // PART_*
    int form;            // FORM_*: the gamertag and PIN, or a new gamertag (an Identity Provider without Discord)
    int asking;          // ASK_*
    int advanced;        // Advanced is open (over the start or the home, whichever the account is now): Back closes it
    int via_discord;     // the account came from a Discord sign-in on this page: it is linked already
    int chose;           // the gamertag field was filled with the suggestion of this CHOOSE
    int rules;           // the new gamertag was chosen: Our rules shows
    int checking;        // Continue asked whether it is free: Our rules once it is
    int sidebar;         // the privacy policy is open at the side
    int consent;         // Our rules was switched on
    int consent_sent;    // and sent (once the account was there)
    int welcome;         // the page opened signed out: the wizard's last step shows until the player goes on
    char qr_for[300];    // the address the QR code below is of
    int qr_size;
    uint8_t qr[INF_QR_MAX * INF_QR_MAX];
    char name[INF_NAME_MAX + 1];
    char pin[INF_PIN_LEN + 1];
    char address[256];
    char directory[256];
    int opened_early;   // the page opened before the account was read
    int address_sent;   // Direct connection: 1 sent, 2 being checked (then emptied once used)
    int adv_was, adv_now;   // Advanced was on screen in the last build, in this one (entered: read the list again)
} g;

void inf_page_reset(void) { memset(&g, 0, sizeof g); }

// greyed out: the builder's disabled is not nested, so the page counts
static int g_off;
static void off(const InfUi *ui, int on) {
    if (on ? g_off++ == 0 : --g_off == 0) ui->disabled(ui->ctx, on);
}

static int needs_gamertag(const InfAccountView *v) { return !v->signed_in || v->pin_new || v->consent_needed; }
// a gamertag the server won't seat until Discord is linked (one signed in with Discord is linked)
// (where Discord sign-in is the way in, Discord is always required: a gamertag made with a PIN is linked before play)
static int discord_step(const InfAccountView *v) {
    return v->signed_in && !v->discord_linked && (v->discord_required || v->discord_idp) && !g.via_discord && !v->pin_is_key;
}
// the Identity Provider has Discord sign-in (and the mod offers it): the only way in then, no PIN anywhere
static int discord_offered(const InfAccountView *v, const InfAccountActions *a) { return v->discord_idp && a->discord_sign_in; }

static void centered(const InfUi *ui, int on) {
    if (ui->centered) ui->centered(ui->ctx, on);
}
static int state_tone(const InfAccountView *v) {
    if (v->error[0]) return INF_TONE_ERROR;
    if (!v->signed_in) return INF_TONE_DIM;
    if (v->pin_new || v->consent_needed || discord_step(v)) return INF_TONE_WARN;
    return INF_TONE_OK;
}
// the banner; without the mod's: a heading, and the avatar as an image
static void hero(const InfUi *ui, const InfAccountView *v, int kind, const char *title, const char *subtitle,
                 const char *detail) {
    const uint32_t tex = ui->avatar && v->avatar_url[0] ? ui->avatar(ui->ctx, v->avatar_url) : 0;
    if (ui->hero) {
        const InfHero h = {.kind = kind, .avatar = tex, .title = title, .subtitle = subtitle, .detail = detail,
                           .tone = state_tone(v)};
        ui->hero(ui->ctx, &h);
        return;
    }
    centered(ui, 1);
    if (tex && ui->image) ui->image(ui->ctx, tex, 96, 96);
    ui->heading(ui->ctx, title);
    if (subtitle) ui->text(ui->ctx, kind == INF_HERO_WELCOME ? INF_TONE_DIM : INF_TONE_OK, subtitle);
    if (detail) ui->text(ui->ctx, INF_TONE_DIM, detail);
    centered(ui, 0);
}
static const char *hello(void) { return INF_TR("inf.welcome", "Welcome to Infinity!"); }
// a switch; without the runtime's, a row whose value says which (yes, no)
static int toggle(const InfUi *ui, const char *id, const char *label, const char *caption, int *on, const char *yes,
                  const char *no) {
    if (ui->toggle) return ui->toggle(ui->ctx, id, label, caption, on);
    const int flipped = ui->row(ui->ctx, id, label, *on ? yes : no);
    if (caption) ui->text(ui->ctx, INF_TONE_DIM, caption);
    if (flipped) *on = !*on;
    return flipped;
}
static int primary(const InfUi *ui, const InfAccountView *v, const char *id, const char *label, int ready) {
    if (!ready || v->busy) off(ui, 1);
    int pressed = ui->button(ui->ctx, id, label, INF_BUTTON_PRIMARY);
    if (!ready || v->busy) off(ui, 0);
    return pressed && ready && !v->busy;
}
static const char *play_label(const InfUi *ui) { return ui->play_label ? ui->play_label : INF_TR("inf.play", "Play"); }
static void play(const InfUi *ui) {
    if (ui->play && ui->button(ui->ctx, "inf.play", play_label(ui), INF_BUTTON_PRIMARY)) ui->play(ui->ctx);
}
// ---- the top: alerts
static void alerts(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (ui->alerts) ui->alerts(ui);
    if (v->locked)
        ui->card(ui->ctx, "inf.locked", INF_TR("inf.locked", "You're playing online"),
                 INF_TR("inf.locked_text", "Account changes wait until you leave online play."), INF_TONE_INFO);
    // "taken: if it's yours, sign in with its PIN" - pressed, it goes there
    if (v->error[0] && ui->card(ui->ctx, "inf.error", v->error, "", INF_TONE_ERROR) && v->name_taken && !v->signed_in &&
        !discord_offered(v, a))
        g.advanced = 0, g.form = FORM_SIGN_IN;
}

// ---- Advanced: the servers that answer now, official ones then community ones (pressed, one is used at once; the one
// in use in green), then other settings: a server by its address, the directory the list comes from. The list is read
// again on entering and every so often (watch_servers); a list kept from before is shown as it is.
static void server_section(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a, int official) {
    ui->section(ui->ctx, official ? INF_TR("inf.official_servers", "Official servers") : INF_TR("inf.community_servers", "Community servers"));
    int n = 0;
    for (int i = 0; i < v->nrows; i++) n += v->rows[i].official == official;
    if (!n) {
        ui->text(ui->ctx, INF_TONE_DIM, official ? INF_TR("inf.no_official", "No official servers right now")
                                                 : INF_TR("inf.no_community", "No community servers right now"));
        return;
    }
    ui->list_begin(ui->ctx, official ? "inf.official" : "inf.community", "");
    for (int i = 0; i < v->nrows; i++) {
        const InfServerRow *r = &v->rows[i];
        if (r->official != official) continue;
        char id[40];
        snprintf(id, sizeof id, "inf.srv.%s", r->id);
        if (ui->list_item(ui->ctx, id, r->name, r->address[0] ? r->address : NULL, r->detail[0] ? r->detail : NULL,
                          r->in_use ? INF_TONE_OK : INF_TONE_DIM, NULL) &&
            !r->in_use && !v->locked)
            a->use_server(a->ctx, r->id);
    }
    ui->list_end(ui->ctx);
}

static void server_lists(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!v->nrows && (v->list_busy || v->list_note[0])) {   // nothing to show yet: one line
        if (v->list_busy) ui->busy(ui->ctx, INF_TR("inf.looking", "Looking for servers..."));
        else ui->text(ui->ctx, INF_TONE_DIM, v->list_note);
        return;
    }
    server_section(ui, v, a, 1);
    server_section(ui, v, a, 0);
}

static void other_settings(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a, int entered) {
    ui->section(ui->ctx, INF_TR("inf.other_settings", "Other settings"));
    // a server by its address: used once it answers as one of the product's (its errors come on top)
    if (g.address_sent && v->address_pending) g.address_sent = 2;   // (being checked, or refused: kept to fix)
    if (g.address_sent == 2 && !v->address_pending) memset(g.address, 0, sizeof g.address), g.address_sent = 0;   // used
    if (ui->field(ui->ctx, "inf.address", INF_TR("inf.direct", "Direct connection"), "host:port", g.address, sizeof g.address,
                  INF_FIELD_ADDRESS) &&
        g.address[0] && !v->locked)
        a->use_address(a->ctx, g.address), g.address_sent = 1;


    // the directory, its address typed in (the default's when none was set); changed, it is used and read
    const char *now = v->directory[0] ? v->directory : v->directory_default;
    if (entered || !g.directory[0]) snprintf(g.directory, sizeof g.directory, "%s", now);
    if (ui->field(ui->ctx, "inf.directory", INF_TR("inf.directory", "Directory listing"), v->directory_default, g.directory,
                  sizeof g.directory, INF_FIELD_ADDRESS) &&
        a->set_directory) {
        const char *want = !g.directory[0] || !strcmp(g.directory, v->directory_default) ? "" : g.directory;
        if (strcmp(want, v->directory) != 0) a->set_directory(a->ctx, want);
        if (!g.directory[0]) snprintf(g.directory, sizeof g.directory, "%s", v->directory_default);
    }
}

// ---- the gamertag and its PIN, a new gamertag: the first screen where the Identity Provider has no Discord sign-in
// (a network of its own may run without Discord). Where it has it, Discord is the only way in: no PIN is asked for or
// shown anywhere (it stays the device's hidden key).
static void pin_block(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!v->has_server) return;
    centered(ui, 1);
    const int create = g.form != FORM_SIGN_IN;   // a new gamertag first
    if (!create) ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.sign_in_with_pin", "Sign in with your gamertag and PIN."));
    ui->field(ui->ctx, "inf.name", INF_TR("inf.gamertag", "Gamertag"), create ? INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -.") : NULL,
              g.name, sizeof g.name, INF_FIELD_NAME);
    const int name_ok = strlen(g.name) >= 3;
    if (create) {
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.pin_explain", "You'll get a 6-digit PIN: it's the key to your gamertag."));
        if (primary(ui, v, "inf.create", INF_TR("inf.create", "Create"), name_ok)) a->create(a->ctx, g.name);
        if (ui->button(ui->ctx, "inf.have_pin", INF_TR("inf.have_pin", "I already have a PIN"), INF_BUTTON_QUIET)) g.form = FORM_SIGN_IN;
    } else {
        ui->field(ui->ctx, "inf.pin", INF_TR("inf.pin", "PIN"), NULL, g.pin, sizeof g.pin, INF_FIELD_PIN);
        if (primary(ui, v, "inf.sign_in", INF_TR("inf.sign_in", "Sign in"), name_ok && strlen(g.pin) == INF_PIN_LEN)) {
            a->sign_in(a->ctx, g.name, g.pin);
            memset(g.pin, 0, sizeof g.pin);
        }
        if (ui->button(ui->ctx, "inf.new_gamertag", INF_TR("inf.new_gamertag", "Make a new gamertag"), INF_BUTTON_QUIET)) g.form = FORM_CREATE;
    }
    centered(ui, 0);
}

// Signed out (the welcome banner first) or in. Back last: to the home, or to the start.
static void advanced(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    const int entered = !g.adv_was || ui->opened;
    g.adv_now = 1;
    if (a->watch_servers) a->watch_servers(a->ctx, entered);
    if (!v->signed_in) hero(ui, v, INF_HERO_WELCOME, hello(), NULL, NULL);

    if (v->locked) off(ui, 1);
    server_lists(ui, v, a);
    other_settings(ui, v, a, entered);
    if (v->locked) off(ui, 0);
    if (ui->button(ui->ctx, "inf.back", INF_TR("inf.back", "Back"), INF_BUTTON_NORMAL)) g.advanced = 0, g.part = PART_MAIN;
}
// ---- the privacy policy at the side (the runtime's sidebar; without one, a part with Back)
static void policy_body(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a);

static void policy_sidebar(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!g.sidebar) return;
    if (!ui->sidebar) {
        g.sidebar = 0, g.part = PART_POLICY;
        return;
    }
    if (v->policy_state == INF_POLICY_NONE && a->want_policy) a->want_policy(a->ctx, 0);
    static char line[300];
    const char *host = v->policy_host[0] ? v->policy_host : v->server_name;
    const char *text = NULL;
    unsigned len = 0;
    uint32_t rev = 0;
    if (v->policy_state == INF_POLICY_READY && v->policy_text) {
        text = v->policy_text, len = v->policy_len, rev = v->policy_rev;
    } else if (v->policy_state == INF_POLICY_NOT_PUBLISHED || v->policy_state == INF_POLICY_UNREACHABLE) {
        snprintf(line, sizeof line, v->policy_state == INF_POLICY_NOT_PUBLISHED
                                        ? INF_TR("inf.policy_none", "%s publishes no privacy policy of its own.")
                                        : INF_TR("inf.policy_unreachable", "The policy of %s can't be read right now."), host);
        text = line, len = (unsigned)strlen(line), rev = 0x80000000u | (uint32_t)v->policy_state;
    }
    if (ui->sidebar(ui->ctx, "inf.policy_side", INF_TR("inf.policy", "Privacy policy"), text, len, rev)) g.sidebar = 0;
}

// ---- signed out, step 1: one button. No server chosen yet: the engine takes one (account_view.h server_picking)
// meanwhile; it waits too until the server (and its Identity Provider) said whether there is Discord sign-in. 0 when
// all is known.
static int no_server(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (v->has_server && !v->discord_asking && !v->server_none) return 0;
    if (v->server_none) {
        ui->text(ui->ctx, INF_TONE_ERROR, INF_TR("inf.no_server_found", "No server answers right now. Check your connection."));
        if (ui->button(ui->ctx, "inf.try_again", INF_TR("inf.try_again", "Try again"), INF_BUTTON_NORMAL)) a->refresh_servers(a->ctx);
    } else {
        ui->busy(ui->ctx, INF_TR("inf.loading", "Connecting to Infinity..."));
    }
    return 1;
}

static void screen_start(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    hero(ui, v, INF_HERO_WELCOME, hello(), NULL, NULL);
    centered(ui, 1);
    if (!no_server(ui, v, a) && discord_offered(v, a)) {
        if (v->busy || v->locked) off(ui, 1);
        if (ui->button(ui->ctx, "inf.discord_sign_in", INF_TR("inf.join_discord", "Join with Discord"), INF_BUTTON_DISCORD) && !v->busy &&
            !v->locked) {
            g.chose = 0, g.rules = 0;
            a->discord_sign_in(a->ctx);
        }
        if (v->busy || v->locked) off(ui, 0);
    } else if (v->has_server && !v->discord_asking && !v->server_none) {
        centered(ui, 0);
        pin_block(ui, v, a);
        centered(ui, 1);
    }
    if (ui->button(ui->ctx, "inf.advanced", INF_TR("inf.advanced", "Advanced"), INF_BUTTON_QUIET)) g.advanced = 1;
    centered(ui, 0);
}

// ---- step 1 still: the code in the browser, and a QR code of its page for a phone
static void qr(const InfUi *ui, const char *url) {
    if (!ui->qr || !url[0]) return;
    if (strcmp(g.qr_for, url) != 0) {
        snprintf(g.qr_for, sizeof g.qr_for, "%s", url);
        g.qr_size = inf_qr(url, g.qr);
    }
    if (g.qr_size) ui->qr(ui->ctx, g.qr, g.qr_size, 300);
}

static void cancel(const InfUi *ui, const InfAccountActions *a) {
    if (a->discord_cancel && ui->button(ui->ctx, "inf.cancel", INF_TR("inf.cancel", "Cancel"), INF_BUTTON_QUIET)) {
        a->discord_cancel(a->ctx);
        g.chose = 0, g.rules = 0;
    }
}

static void screen_browser(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    const int linking = v->signin_linking && v->signed_in;   // Link Discord: the gamertag it ties, not a welcome
    if (linking) hero(ui, v, INF_HERO_ACCOUNT, v->name, NULL, NULL);
    else hero(ui, v, INF_HERO_WELCOME, hello(), NULL, NULL);
    centered(ui, 1);
    if (v->signin_state == INF_SIGNIN_STARTING) {
        ui->busy(ui->ctx, INF_TR("inf.getting_code", "Getting a code..."));
    } else if (v->signin_state == INF_SIGNIN_SAVING) {
        ui->busy(ui->ctx, INF_TR("inf.saving", "Saving your account..."));
        centered(ui, 0);
        return;
    } else {
        if (v->signin_state == INF_SIGNIN_CONFIRMING) ui->busy(ui->ctx, INF_TR("inf.confirm_browser", "Confirm in your browser..."));
        else if (linking) ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.finish_linking", "Finish linking in your browser."));
        else ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.finish_browser", "Finish signing in in your browser."));
        ui->heading(ui->ctx, v->signin_code);
        if (v->signin_state == INF_SIGNIN_WAITING && a->discord_reopen &&
            ui->button(ui->ctx, "inf.reopen", INF_TR("inf.reopen", "Open the browser again"), INF_BUTTON_NORMAL))
            a->discord_reopen(a->ctx);
        ui->spacer(ui->ctx, 16);
        if (ui->qr && v->signin_url[0]) {
            ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.scan", "On your phone? Scan this."));
            qr(ui, v->signin_url);
        } else {   // a runtime that draws no QR code: the address
            ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.on_phone", "On your phone? Open this address and type the code."));
            ui->text(ui->ctx, INF_TONE_NORMAL, v->signin_url);
        }
    }
    cancel(ui, a);
    centered(ui, 0);
}

// ---- step 2 (a new account only): the gamertag, the Discord @handle to start with
static void screen_gamertag(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    hero(ui, v, INF_HERO_WELCOME, INF_TR("inf.choose_gamertag", "Choose a gamertag"), NULL, NULL);
    centered(ui, 1);
    if (!g.chose && v->signin_suggested[0]) {
        snprintf(g.name, sizeof g.name, "%s", v->signin_suggested);
        g.chose = 1;
    }
    ui->field(ui->ctx, "inf.name", INF_TR("inf.gamertag", "Gamertag"), INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -."),
              g.name, sizeof g.name, INF_FIELD_NAME);
    const int checking = v->signin_state == INF_SIGNIN_CHECKING;
    if (primary(ui, v, "inf.continue", INF_TR("inf.continue", "Continue"), strlen(g.name) >= 3 && !checking)) {
        if (g.consent) a->discord_finish(a->ctx, g.name);   // the rules were accepted already: a second try of the name
        else if (a->discord_check) a->discord_check(a->ctx, g.name), g.checking = 1;   // free? then Our rules
        else g.rules = 1;
    }
    cancel(ui, a);
    centered(ui, 0);
}

// ---- step 3: Our rules - the privacy policy (read at the side) and its switch. Switched on, it goes on by itself:
// a new account is made then (fresh), or the consent of one there is sent.
// Our rules is on screen (under the policy's own part too): fresh, a Discord sign-in's new gamertag; else a gamertag
// whose consent the server lacks
static int rules_open(const InfAccountView *v, int *fresh) {
    const int s = v->signin_state;
    *fresh = !v->signed_in;
    if (*fresh) return g.rules && (s == INF_SIGNIN_CHOOSE || s == INF_SIGNIN_CHECKING || s == INF_SIGNIN_FINISHING);
    return s == INF_SIGNIN_NONE && !v->pin_new && v->consent_needed;
}
static int rules_saving(const InfAccountView *v, int fresh) {
    return fresh ? v->signin_state == INF_SIGNIN_FINISHING : g.consent && (v->busy || !g.consent_sent);
}
// the switch; 1 when it was switched on
static int rules_switch(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a, int fresh) {
    int on = 0;
    if (!toggle(ui, "inf.consent", INF_TR("inf.consent_switch", "I'm 18 or older and I accept the privacy policy"), NULL, &on,
                INF_TR("inf.accepted", "Accepted"), INF_TR("inf.not_accepted", "Not accepted")) || !on || v->busy)
        return 0;
    g.consent = 1, g.sidebar = 0;
    if (fresh) g.consent_sent = 0, a->discord_finish(a->ctx, g.name);
    else g.consent_sent = 1, a->accept_privacy(a->ctx);
    return 1;
}
static void screen_rules(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a, int fresh) {
    hero(ui, v, INF_HERO_WELCOME, INF_TR("inf.our_rules", "Our rules"), NULL, NULL);
    centered(ui, 1);
    if (!fresh && g.consent && !g.consent_sent && !v->busy) {   // switched on before the account was there: sent now
        g.consent_sent = 1;
        a->accept_privacy(a->ctx);
    }
    if (rules_saving(v, fresh)) {
        ui->busy(ui->ctx, INF_TR("inf.saving", "Saving your account..."));
    } else {
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.privacy_why", "Accept the privacy policy to play online."));
        if (ui->button(ui->ctx, "inf.read_privacy", INF_TR("inf.read_privacy", "Read the privacy policy"), INF_BUTTON_NORMAL))
            g.sidebar = 1;
        rules_switch(ui, v, a, fresh);
    }
    if (fresh) {
        cancel(ui, a);
    } else if (!v->locked) {   // never a dead end: another server, or another gamertag, without accepting
        if (ui->button(ui->ctx, "inf.advanced", INF_TR("inf.advanced", "Advanced"), INF_BUTTON_QUIET)) g.advanced = 1;
        if (ui->button(ui->ctx, "inf.sign_out", INF_TR("inf.sign_out", "Sign out"), INF_BUTTON_QUIET)) g.asking = ASK_SIGN_OUT;
    }
    centered(ui, 0);
}

// ---- step 4: done
static void screen_ready(const InfUi *ui, const InfAccountView *v) {
    hero(ui, v, INF_HERO_READY, INF_TR("inf.thanks", "Thank you!"), INF_TR("inf.ready_to_play", "You're ready to play!"), NULL);
    centered(ui, 1);
    if (ui->button(ui->ctx, "inf.done", ui->play ? INF_TR("inf.take_me", "Take me to the game") : INF_TR("inf.done", "See my account"),
                   INF_BUTTON_PRIMARY)) {
        g.welcome = 0;
        if (ui->play) ui->play(ui->ctx);
    }
    centered(ui, 0);
}

// ---- Advanced (signed out): a gamertag and its PIN, a new gamertag (the server makes its PIN), the servers
// ---- signed in, before the end of the wizard: the new PIN of a gamertag made under Advanced (once), and Discord where
// the server wants it linked
static void screen_pin(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    hero(ui, v, INF_HERO_WELCOME, v->name, NULL, NULL);
    centered(ui, 1);
    ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.your_pin", "Your PIN"));
    ui->heading(ui->ctx, v->pin);
    ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.keep_pin", "Keep it: it signs you in on another PC."));
    if (ui->copy && ui->button(ui->ctx, "inf.copy", INF_TR("inf.copy", "Copy"), INF_BUTTON_NORMAL)) ui->copy(ui->ctx, v->pin);
    if (primary(ui, v, "inf.got_it", INF_TR("inf.got_it", "Got it"), 1)) a->pin_seen(a->ctx);
    centered(ui, 0);
}

// Link Discord refused: that Discord account has a gamertag already. Signing in as that one (Join with Discord) is the
// way on; this gamertag stays on the server, signed out here once that one is saved. 1 when shown.
static int switch_to(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!v->signin_has_gamertag[0] || !discord_offered(v, a)) return 0;
    char label[80];
    snprintf(label, sizeof label, INF_TR("inf.sign_in_as", "Sign in as %s"), v->signin_has_gamertag);
    if (primary(ui, v, "inf.sign_in_as", label, !v->locked)) {
        g.chose = 0, g.rules = 0;
        a->discord_sign_in(a->ctx);
    }
    return 1;
}

static void screen_link_discord(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    hero(ui, v, INF_HERO_WELCOME, v->name, NULL, NULL);
    centered(ui, 1);
    if (!switch_to(ui, v, a)) {
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.link_discord_why", "Link your Discord account to start playing."));
        if (discord_offered(v, a) && a->discord_link) {   // through the browser, as Join with Discord
            if (v->busy) off(ui, 1);
            if (ui->button(ui->ctx, "inf.link_discord", INF_TR("inf.link_discord", "Link Discord"), INF_BUTTON_DISCORD) && !v->busy)
                a->discord_link(a->ctx);
            if (v->busy) off(ui, 0);
        } else {   // the server's own way (its Discord server's /link with the PIN)
            if (v->can_link_discord && a->link_discord && primary(ui, v, "inf.link_discord", INF_TR("inf.link_discord", "Link Discord"), 1))
                a->link_discord(a->ctx);
            if (!v->busy && ui->button(ui->ctx, "inf.linked_check", INF_TR("inf.linked_check", "I linked it"), INF_BUTTON_NORMAL))
                a->check(a->ctx);
        }
    }
    // never a dead end: another gamertag is a sign-out away
    if (!v->locked && ui->button(ui->ctx, "inf.sign_out", INF_TR("inf.sign_out", "Sign out"), INF_BUTTON_QUIET)) g.asking = ASK_SIGN_OUT;
    centered(ui, 0);
}

static void welcome(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (v->locked) off(ui, 1);
    const int s = v->signin_state;
    if (v->signed_in && s != INF_SIGNIN_NONE) {   // signed in: Link Discord, or Sign in as another (no CHOOSE)
        screen_browser(ui, v, a);
    } else if (!v->signed_in) {
        if (s == INF_SIGNIN_CHOOSE && v->error[0]) g.rules = 0, g.checking = 0;   // the name (or the server) refused it: step 2 again
        if (s == INF_SIGNIN_CHOOSE && g.checking && v->signin_checked[0] && !strcmp(v->signin_checked, g.name))
            g.rules = 1, g.checking = 0;   // free: Our rules
        if (s == INF_SIGNIN_CHOOSE || s == INF_SIGNIN_FINISHING || s == INF_SIGNIN_CHECKING) {
            g.via_discord = 1;
            if (g.rules) screen_rules(ui, v, a, 1);
            else screen_gamertag(ui, v, a);
        } else if (s != INF_SIGNIN_NONE) {
            g.via_discord = 1;   // (forgotten again if it ends without an account: inf_page_build)
            screen_browser(ui, v, a);
        } else {
            screen_start(ui, v, a);
        }
    } else if (v->pin_new) screen_pin(ui, v, a);
    else if (v->consent_needed) screen_rules(ui, v, a, 0);
    else if (discord_step(v)) screen_link_discord(ui, v, a);
    else screen_ready(ui, v);
    if (v->locked) off(ui, 0);
}

// ---- signed in: the account home. Who and where in the banner, play, the mod's own lines; then a few rows (the
// server list, community servers too, only under Advanced).
static void home(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    char line[160];
    snprintf(line, sizeof line, INF_TR("inf.on_server", "Online on %s"), v->server_name);
    hero(ui, v, INF_HERO_ACCOUNT, v->name, line, v->server_detail[0] ? v->server_detail : NULL);
    if (ui->play) {
        centered(ui, 1);
        play(ui);
        centered(ui, 0);
    }
    if (ui->status) ui->status(ui);   // the mod's (its seat), in a list of its own when it has lines
    // a gamertag with a PIN: its Discord while it isn't linked (the server's own way: where Discord sign-in is the way
    // in, an unlinked gamertag never gets here, discord_step), and the PIN (a device signed in with Discord has a key)
    const int can_link = v->can_link_discord && a->link_discord;
    if (!v->pin_is_key && !v->discord_linked && !g.via_discord &&
        ui->row(ui->ctx, "inf.row.discord", INF_TR("inf.discord", "Discord"),
                can_link ? INF_TR("inf.link_discord", "Link Discord") : INF_TR("inf.not_linked", "Not linked"))) {
        if (can_link) a->link_discord(a->ctx);
        a->check(a->ctx);
    }
    const int pin = !v->pin_is_key && !v->discord_idp;   // (where Discord is the way in, the PIN is a hidden key)
    if (pin && ui->row(ui->ctx, "inf.row.pin", INF_TR("inf.pin", "PIN"), v->pin_shown && v->pin[0] ? v->pin : "******"))
        a->show_pin(a->ctx, !v->pin_shown);
    if (pin && v->pin_shown && v->pin[0] && ui->copy && ui->row(ui->ctx, "inf.row.copy", INF_TR("inf.copy_pin", "Copy PIN"), NULL))
        ui->copy(ui->ctx, v->pin);
    if (ui->row(ui->ctx, "inf.row.privacy", INF_TR("inf.privacy", "Privacy"),
                v->consent_given ? INF_TR("inf.accepted", "Accepted") : INF_TR("inf.not_accepted", "Not accepted")))
        g.part = PART_PRIVACY;
    if (v->locked) off(ui, 1);
    if (ui->row(ui->ctx, "inf.row.advanced", INF_TR("inf.advanced", "Advanced"), NULL) && !v->locked) g.advanced = 1;   // the servers
    if (ui->row(ui->ctx, "inf.row.sign_out", INF_TR("inf.sign_out", "Sign out"), NULL) && !v->locked) g.asking = ASK_SIGN_OUT;
    if (v->locked) off(ui, 0);
}

// ---- the policy itself: in the runtime's document area, or in a browser
static void policy_body(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    char line[400];
    const char *host = v->policy_host[0] ? v->policy_host : v->server_name;
    if (!v->has_server) {
        ui->text(ui->ctx, INF_TONE_WARN, INF_TR("inf.policy_no_server", "Choose a server first: the policy is the server's."));
        return;
    }
    if (v->policy_state == INF_POLICY_NONE && a->want_policy) a->want_policy(a->ctx, 0);
    switch (v->policy_state) {
    case INF_POLICY_NOT_PUBLISHED:
        snprintf(line, sizeof line, INF_TR("inf.policy_none", "%s publishes no privacy policy of its own."), host);
        ui->text(ui->ctx, INF_TONE_DIM, line);
        return;
    case INF_POLICY_UNREACHABLE:
        snprintf(line, sizeof line, INF_TR("inf.policy_unreachable", "The policy of %s can't be read right now."), host);
        ui->text(ui->ctx, INF_TONE_ERROR, line);
        if (a->want_policy && ui->button(ui->ctx, "inf.policy_retry", INF_TR("inf.try_again", "Try again"), INF_BUTTON_NORMAL))
            a->want_policy(a->ctx, 1);
        return;
    case INF_POLICY_READY: break;
    default:
        ui->busy(ui->ctx, INF_TR("inf.policy_loading", "Reading the privacy policy..."));
        return;
    }
    snprintf(line, sizeof line, INF_TR("inf.policy_of", "The policy of %s"), host);
    ui->text(ui->ctx, INF_TONE_DIM, line);
    const int browser = v->can_read_privacy && a->open_privacy;
    if (ui->document && v->policy_text) {
        ui->document(ui->ctx, "inf.policy", v->policy_text, v->policy_len, v->policy_rev);
        if (!v->policy_truncated) return;
        ui->text(ui->ctx, INF_TONE_WARN, INF_TR("inf.policy_cut", "The policy is longer than this page can show."));
    } else {
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.policy_browser", "Read it in your browser:"));
        ui->text(ui->ctx, INF_TONE_NORMAL, v->policy_url);
    }
    if (browser && ui->button(ui->ctx, "inf.policy_open", INF_TR("inf.open_browser", "Open in the browser"), INF_BUTTON_NORMAL))
        a->open_privacy(a->ctx);
}

static int back(const InfUi *ui) {
    if (!ui->button(ui->ctx, "inf.back", INF_TR("inf.back", "Back"), INF_BUTTON_NORMAL)) return 0;
    g.part = PART_MAIN;
    return 1;
}

// ---- Privacy (signed in): the consent (what the game keeps, the switch), deleting the gamertag, then the policy
static void privacy(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (back(ui)) return;
    const char *host = v->policy_host[0] ? v->policy_host : v->server_name;
    ui->section(ui->ctx, INF_TR("inf.consent", "Your consent"));
    ui->list_begin(ui->ctx, "inf.pv", "");
    ui->list_item(ui->ctx, "inf.pv.status", v->consent_given ? INF_TR("inf.accepted", "Accepted") : INF_TR("inf.not_accepted", "Not accepted"),
                  v->has_server ? host : NULL, NULL, v->consent_given ? INF_TONE_OK : INF_TONE_WARN, NULL);
    ui->list_end(ui->ctx);
    if (ui->privacy_notes) ui->privacy_notes(ui);
    if (!v->signed_in) ui->text(ui->ctx, INF_TONE_WARN, INF_TR("inf.consent_no_profile", "Pick a gamertag first: the server keeps your consent with it."));
    if (v->busy) ui->busy(ui->ctx, INF_TR("inf.asking", "Asking the server..."));
    // (in a game that went online it can still be given - a new policy, or a seat refused for it, waits for it - but
    // not withdrawn)
    const int inert = v->busy || !v->signed_in || (v->locked && v->consent_given);
    int on = v->consent_given;
    if (inert) off(ui, 1);
    if (toggle(ui, "inf.consent", INF_TR("inf.consent_switch", "I'm 18 or older and I accept the privacy policy"),
               on ? INF_TR("inf.consent_on", "Kept by the server with your gamertag. Turn it off to withdraw: friends, voice and seats then stop until you accept again.")
                  : INF_TR("inf.consent_off", "The server has no consent from you for its current privacy policy. Friends, voice and seats wait for it."),
               &on, INF_TR("inf.accepted", "Accepted"), INF_TR("inf.not_accepted", "Not accepted")) &&
        !inert) {
        if (on) a->accept_privacy(a->ctx);
        else g.asking = ASK_WITHDRAW;
    }
    if (inert) off(ui, 0);
    if (v->signed_in && a->delete_profile) {
        if (v->locked) off(ui, 1);
        ui->section(ui->ctx, INF_TR("inf.danger", "Your gamertag on this server"));
        if (ui->button(ui->ctx, "inf.delete", INF_TR("inf.delete", "Delete my gamertag"), INF_BUTTON_DANGER) && !v->locked)
            g.asking = ASK_DELETE;
        if (v->locked) off(ui, 0);
    }
    ui->section(ui->ctx, INF_TR("inf.policy", "Privacy policy"));
    policy_body(ui, v, a);
}

// ---- the policy alone (Our rules, on a runtime without a sidebar): read, it can be accepted here, under it
static void policy_part(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (back(ui)) return;
    ui->section(ui->ctx, INF_TR("inf.policy", "Privacy policy"));
    policy_body(ui, v, a);
    int fresh;
    if (rules_open(v, &fresh) && !rules_saving(v, fresh) && rules_switch(ui, v, a, fresh))
        g.part = PART_MAIN;   // back to Our rules, which says it is saving
}

static void questions(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (g.asking == ASK_NONE) return;
    if (!v->signed_in || v->locked) {
        g.asking = ASK_NONE;
        return;
    }
    char title[120];
    int answer;
    if (g.asking == ASK_SIGN_OUT && v->discord_idp && !v->discord_linked && !v->pin_is_key) {
        // a gamertag made with a PIN, not linked, where Discord is the only way in: signed out, it is out of reach
        char q[96], text[300];
        snprintf(q, sizeof q, INF_TR("inf.sign_out_of_q", "Sign out of %s?"), v->name);
        snprintf(text, sizeof text,
                 INF_TR("inf.sign_out_unlinked", "%s isn't linked to Discord, so once you sign out you can't sign in to it again. Link Discord first to keep it."),
                 v->name);
        answer = ui->ask(ui->ctx, "inf.ask.sign_out", q, text, INF_TR("inf.sign_out_anyway", "Sign out anyway"), INF_BUTTON_DANGER);
        if (answer > 0) a->sign_out(a->ctx);
    } else if (g.asking == ASK_SIGN_OUT) {
        answer = ui->ask(ui->ctx, "inf.ask.sign_out", INF_TR("inf.sign_out_q", "Sign out on this PC?"),
                         v->discord_idp ? INF_TR("inf.sign_out_discord", "Your gamertag stays on the server. Sign in again with Discord.")
                                            : INF_TR("inf.sign_out_text", "Your gamertag stays on the server. Sign in again with its PIN."),
                         INF_TR("inf.sign_out", "Sign out"), INF_BUTTON_NORMAL);
        if (answer > 0) a->sign_out(a->ctx);
    } else if (g.asking == ASK_WITHDRAW) {
        answer = ui->ask(ui->ctx, "inf.ask.withdraw", INF_TR("inf.withdraw_q", "Withdraw your consent?"),
                         INF_TR("inf.withdraw_text", "Friends, voice chat and seats stop until you accept the privacy policy again. Your gamertag stays."),
                         INF_TR("inf.withdraw", "Withdraw"), INF_BUTTON_DANGER);
        if (answer > 0) a->withdraw_privacy(a->ctx);
    } else {
        snprintf(title, sizeof title, INF_TR("inf.delete_q", "Delete %s?"), v->name);
        answer = ui->ask(ui->ctx, "inf.ask.delete", title,
                         INF_TR("inf.delete_text", "Anyone can take this gamertag afterwards. This can't be undone."),
                         INF_TR("inf.delete_yes", "Delete"), INF_BUTTON_DANGER);
        if (answer > 0) a->delete_profile(a->ctx), g.part = PART_MAIN;
    }
    if (answer != 0) g.asking = ASK_NONE;
}

void inf_page_build(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!ui || !v || !a) return;
    if (!v->ready) {   // (an opening now counts once the account is read)
        if (ui->opened) g.opened_early = 1;
        ui->busy(ui->ctx, INF_TR("inf.loading", "Connecting to Infinity..."));
        return;
    }
    if (ui->opened || g.opened_early) {
        g.opened_early = 0;   // signed in already: the account home; else the wizard, to its last step
        g.part = PART_MAIN, g.asking = ASK_NONE, g.sidebar = 0, g.advanced = 0;
        g.welcome = needs_gamertag(v);
    }
    if (needs_gamertag(v)) g.welcome = 1;
    if (!v->signed_in && v->signin_state == INF_SIGNIN_NONE) g.via_discord = 0, g.chose = 0, g.rules = 0, g.checking = 0;
    if (!v->signed_in && v->signin_state == INF_SIGNIN_NONE) g.consent = g.consent_sent = 0;
    g.adv_was = g.adv_now, g.adv_now = 0;

    alerts(ui, v, a);
    if (g.advanced) advanced(ui, v, a);
    else if (g.part == PART_PRIVACY) privacy(ui, v, a);
    else if (g.part == PART_POLICY) policy_part(ui, v, a);
    else if (needs_gamertag(v) || discord_step(v) || g.welcome || v->signin_state != INF_SIGNIN_NONE) welcome(ui, v, a);
    else home(ui, v, a);
    policy_sidebar(ui, v, a);
    questions(ui, v, a);
}
