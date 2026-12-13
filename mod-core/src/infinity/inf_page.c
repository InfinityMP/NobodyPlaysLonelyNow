// The Infinity Account page: see inf_page.h.
#include "inf_page.h"
#include "inf_qr.h"

#include <stdio.h>
#include <string.h>

const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define INF_TR(key, en) npln_tr(key, en)

enum { PART_MAIN, PART_ADVANCED, PART_PRIVACY };
enum { ASK_NONE, ASK_SIGN_OUT, ASK_DELETE, ASK_WITHDRAW };

// the building thread's
static struct {
    int part;            // PART_*
    int have_pin;        // step 1 signs in with a PIN instead of making a gamertag
    int welcome;         // the player came through the welcome: its last step shows until they go on
    int skip_discord;    // "Skip for now" in step 2
    int asking;          // ASK_*
    int manage;          // the signed-in page's "Manage" group is open
    int other_ways;      // step 1 shows the gamertag and PIN instead of Sign in with Discord
    int via_discord;     // the account came from a Discord sign-in in this welcome: it is linked already
    int chose;           // the gamertag field was filled with the suggestion of this CHOOSE
    char qr_for[300];    // the address the QR code below is of
    int qr_size;
    uint8_t qr[INF_QR_MAX * INF_QR_MAX];
    char name[INF_NAME_MAX + 1];
    char pin[INF_PIN_LEN + 1];
    char address[256];
    char directory[256];
} g;

void inf_page_reset(void) { memset(&g, 0, sizeof g); }

// greyed out: the builder's disabled is not nested, so the page counts
static int g_off;
static void off(const InfUi *ui, int on) {
    if (on ? g_off++ == 0 : --g_off == 0) ui->disabled(ui->ctx, on);
}

static int needs_gamertag(const InfAccountView *v) { return !v->signed_in || v->pin_new || v->consent_needed; }
static int discord_step(const InfAccountView *v) {
    if (g.via_discord || v->pin_is_key) return 0;   // signed in with Discord: linked
    return v->signed_in && !v->discord_linked && (v->discord_required || (g.welcome && !g.skip_discord && v->can_link_discord));
}
static int discord_way(const InfAccountView *v, const InfAccountActions *a) {
    return v->discord_sign_in && a->discord_sign_in && !g.other_ways;
}

static void steps(const InfUi *ui, int step, const char *text) {
    if (ui->steps) ui->steps(ui->ctx, step, 3, text);
    else ui->section(ui->ctx, text);
}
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
static void play(const InfUi *ui) {
    const char *label = ui->play_label ? ui->play_label : INF_TR("inf.play", "Play");
    if (ui->play && ui->button(ui->ctx, "inf.play", label, INF_BUTTON_PRIMARY)) ui->play(ui->ctx);
}

// ---- the top: alerts
static void alerts(const InfUi *ui, const InfAccountView *v) {
    if (ui->alerts) ui->alerts(ui);
    if (v->locked)
        ui->card(ui->ctx, "inf.locked", INF_TR("inf.locked", "You're playing online"),
                 INF_TR("inf.locked_text", "Account changes wait until you leave online play."), INF_TONE_INFO);
    if (v->error[0] && ui->card(ui->ctx, "inf.error", v->error, "", INF_TONE_ERROR) && v->name_taken && !v->signed_in)
        g.have_pin = 1;   // "taken: if it's yours, sign in with its PIN" - pressed, it goes there
}

// ---- the servers, where the player picks one (step 1 without a server, Advanced). Each: its name, its region (or "Playing here", with a green dot), its players and round trip. Pressed, it is used;
// its action hides it.
static void server_list(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    ui->list_begin(ui->ctx, "inf.servers", v->list_busy ? INF_TR("inf.looking", "Looking for servers...") : v->list_note);
    for (int i = 0; i < v->nrows; i++) {
        const InfServerRow *r = &v->rows[i];
        char id[40];
        snprintf(id, sizeof id, "inf.srv.%s", r->id);
        const char *sub = r->in_use ? INF_TR("inf.in_use", "Playing here") : r->region[0] ? r->region : NULL;
        const int got = ui->list_item(ui->ctx, id, r->name, sub, r->detail, r->in_use ? INF_TONE_OK : INF_TONE_DIM,
                                      r->in_use || !a->hide_server ? NULL : INF_TR("inf.hide", "Hide"));
        if (got == 1 && !r->in_use) a->use_server(a->ctx, r->id);
        if (got == 2 && !r->in_use && a->hide_server) a->hide_server(a->ctx, r->id);
    }
    ui->list_end(ui->ctx);
    if (v->list_note[0] && v->nrows) ui->text(ui->ctx, INF_TONE_DIM, v->list_note);
    if (!v->list_busy && ui->button(ui->ctx, "inf.refresh", INF_TR("inf.refresh", "Refresh"), INF_BUTTON_NORMAL))
        a->refresh_servers(a->ctx);
    int closest = v->closest;
    if (a->set_closest && toggle(ui, "inf.closest", INF_TR("inf.closest", "Closest first"), NULL, &closest,
                                 INF_TR("inf.on", "On"), INF_TR("inf.off", "Off")))
        a->set_closest(a->ctx, closest);
    if (v->nhidden && a->show_server) {
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.hidden", "Hidden servers"));
        ui->list_begin(ui->ctx, "inf.hidden", "");
        for (int i = 0; i < v->nhidden; i++) {
            char id[40];
            snprintf(id, sizeof id, "inf.hid.%d", i);
            if (ui->list_item(ui->ctx, id, v->hidden[i].name, NULL, NULL, INF_TONE_DIM, INF_TR("inf.show_again", "Show again")))
                a->show_server(a->ctx, v->hidden[i].id);
        }
        ui->list_end(ui->ctx);
    }
}

// ---- step 1 with Discord: one button; then the code (and a QR code of its page, for a phone); then, for a new
// account, the gamertag
static void qr(const InfUi *ui, const char *url) {
    if (!ui->qr || !url[0]) return;
    if (strcmp(g.qr_for, url) != 0) {
        snprintf(g.qr_for, sizeof g.qr_for, "%s", url);
        g.qr_size = inf_qr(url, g.qr);
    }
    if (g.qr_size) ui->qr(ui->ctx, g.qr, g.qr_size, 300);
}

static void signin_running(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    char line[200];
    if (v->signin_state == INF_SIGNIN_CHOOSE || v->signin_state == INF_SIGNIN_FINISHING) {
        steps(ui, 2, INF_TR("inf.step_your_gamertag", "Your gamertag"));
        if (!g.chose && v->signin_suggested[0]) {
            snprintf(g.name, sizeof g.name, "%s", v->signin_suggested);
            g.chose = 1;
        }
        if (v->signin_discord_name[0]) {
            snprintf(line, sizeof line, INF_TR("inf.signed_in_as", "Signed in as %s on Discord."), v->signin_discord_name);
            ui->text(ui->ctx, INF_TONE_OK, line);
        }
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.keep_or_pick", "This is your gamertag. Keep it, or make it your own."));
        ui->field(ui->ctx, "inf.name", INF_TR("inf.gamertag", "Gamertag"), INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -."),
                  g.name, sizeof g.name, INF_FIELD_NAME);
        const int busy = v->signin_state == INF_SIGNIN_FINISHING;
        if (busy) ui->busy(ui->ctx, INF_TR("inf.saving", "Saving your account..."));
        if (primary(ui, v, "inf.continue", INF_TR("inf.continue", "Continue"), strlen(g.name) >= 3 && !busy))
            a->discord_finish(a->ctx, g.name);
    } else {
        steps(ui, 1, INF_TR("inf.sign_in", "Sign in"));
        if (v->signin_state == INF_SIGNIN_STARTING) {
            ui->busy(ui->ctx, INF_TR("inf.getting_code", "Getting a code..."));
        } else if (v->signin_state == INF_SIGNIN_SAVING) {
            ui->busy(ui->ctx, INF_TR("inf.saving", "Saving your account..."));
            return;
        } else {
            if (v->signin_state == INF_SIGNIN_CONFIRMING)
                ui->busy(ui->ctx, INF_TR("inf.confirm_browser", "Confirm in your browser..."));
            else ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.finish_browser", "Finish signing in in your browser."));
            if (v->signin_state == INF_SIGNIN_WAITING && a->discord_reopen &&
                ui->button(ui->ctx, "inf.reopen", INF_TR("inf.reopen", "Open the browser again"), INF_BUTTON_NORMAL))
                a->discord_reopen(a->ctx);
            ui->spacer(ui->ctx, 16);
            ui->text(ui->ctx, INF_TONE_DIM, ui->qr ? INF_TR("inf.on_phone_qr", "On your phone? Scan this, or open the address below and type the code.")
                                                   : INF_TR("inf.on_phone", "On your phone? Open this address and type the code."));
            qr(ui, v->signin_url);
            ui->text(ui->ctx, INF_TONE_NORMAL, v->signin_url);
            ui->heading(ui->ctx, v->signin_code);
            if (v->signin_seconds > 0) {
                snprintf(line, sizeof line, INF_TR("inf.code_minutes", "The code works for %d more min."), (v->signin_seconds + 59) / 60);
                ui->text(ui->ctx, INF_TONE_DIM, line);
            }
        }
    }
    if (a->discord_cancel && ui->button(ui->ctx, "inf.cancel", INF_TR("inf.cancel", "Cancel"), INF_BUTTON_QUIET)) {
        a->discord_cancel(a->ctx);
        g.chose = 0;
    }
}

static void signin_start(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    steps(ui, 1, INF_TR("inf.sign_in", "Sign in"));
    ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.discord_sign_in_why", "Sign in with your Discord account. No PIN to remember."));
    if (v->busy) off(ui, 1);
    if (ui->button(ui->ctx, "inf.discord_sign_in", INF_TR("inf.discord_sign_in", "Sign in with Discord"), INF_BUTTON_DISCORD) && !v->busy) {
        g.chose = 0;
        a->discord_sign_in(a->ctx);
    }
    if (v->busy) off(ui, 0);
    if (ui->button(ui->ctx, "inf.other_ways", INF_TR("inf.other_ways", "Other ways to sign in"), INF_BUTTON_QUIET)) g.other_ways = 1;
}

// ---- step 1: a gamertag (and its PIN, and the privacy policy)
static void step_gamertag(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (!v->signed_in && v->has_server && v->signin_state != INF_SIGNIN_NONE) {
        g.via_discord = 1;   // (forgotten again if it ends without an account: welcome)
        signin_running(ui, v, a);
        return;
    }
    if (!v->signed_in && v->has_server && discord_way(v, a)) {
        signin_start(ui, v, a);
        return;
    }
    steps(ui, v->signed_in && g.via_discord ? 2 : 1, g.via_discord ? INF_TR("inf.privacy", "Privacy") : INF_TR("inf.step_gamertag", "Pick a gamertag"));
    if (v->pin_new) {   // made: the PIN, once
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.your_pin", "Your PIN"));
        ui->heading(ui->ctx, v->pin);
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.keep_pin", "Keep it: it signs you in on another PC."));
        if (ui->copy && ui->button(ui->ctx, "inf.copy", INF_TR("inf.copy", "Copy"), INF_BUTTON_NORMAL)) ui->copy(ui->ctx, v->pin);
        if (primary(ui, v, "inf.got_it", INF_TR("inf.got_it", "Got it"), 1)) a->pin_seen(a->ctx);
        return;
    }
    if (v->consent_needed) {
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.privacy_why", "Accept the privacy policy to play online."));
        if (primary(ui, v, "inf.accept", INF_TR("inf.accept", "Accept"), 1)) a->accept_privacy(a->ctx);
        if (ui->button(ui->ctx, "inf.read_policy", INF_TR("inf.read_policy", "Read it"), INF_BUTTON_QUIET))
            g.part = PART_PRIVACY;
        return;
    }
    if (!v->has_server) {
        ui->text(ui->ctx, INF_TONE_NORMAL, INF_TR("inf.no_server", "Choose a server to play online."));
        server_list(ui, v, a);
        return;
    }
    if (!g.have_pin) {
        ui->field(ui->ctx, "inf.name", INF_TR("inf.gamertag", "Gamertag"), INF_TR("inf.e.name", "3 to 16 letters, digits, _ or -."),
                  g.name, sizeof g.name, INF_FIELD_NAME);
        const int name_ok = strlen(g.name) >= 3;
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.pin_explain", "You'll get a 6-digit PIN: it's the key to your gamertag."));
        if (primary(ui, v, "inf.create", INF_TR("inf.create", "Create"), name_ok)) a->create(a->ctx, g.name);
        if (ui->button(ui->ctx, "inf.have_pin", INF_TR("inf.have_pin", "I already have a PIN"), INF_BUTTON_QUIET)) g.have_pin = 1;
    } else {
        ui->text(ui->ctx, INF_TONE_DIM, INF_TR("inf.sign_in_with_pin", "Sign in with your gamertag and PIN."));
        ui->field(ui->ctx, "inf.name", INF_TR("inf.gamertag", "Gamertag"), NULL, g.name, sizeof g.name, INF_FIELD_NAME);
        ui->field(ui->ctx, "inf.pin", INF_TR("inf.pin", "PIN"), NULL, g.pin, sizeof g.pin, INF_FIELD_PIN);
        const int name_ok = strlen(g.name) >= 3;
        if (primary(ui, v, "inf.sign_in", INF_TR("inf.sign_in", "Sign in"), name_ok && strlen(g.pin) == INF_PIN_LEN)) {
            a->sign_in(a->ctx, g.name, g.pin);
            memset(g.pin, 0, sizeof g.pin);
        }
        if (ui->button(ui->ctx, "inf.new_gamertag", INF_TR("inf.new_gamertag", "Make a new gamertag"), INF_BUTTON_QUIET)) g.have_pin = 0;
    }
    if (v->discord_sign_in && a->discord_sign_in &&
        ui->button(ui->ctx, "inf.back_discord", INF_TR("inf.discord_sign_in", "Sign in with Discord"), INF_BUTTON_QUIET))
        g.other_ways = 0;
}

// ---- step 2: Discord
static void step_discord(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    steps(ui, 2, INF_TR("inf.step_discord", "Link your Discord"));
    ui->text(ui->ctx, INF_TONE_NORMAL, v->discord_required
                 ? INF_TR("inf.link_discord_why", "Link your Discord account to start playing.")
                 : INF_TR("inf.discord_why", "Show your Discord avatar to your friends, and find them faster."));
    if (v->can_link_discord && a->link_discord && primary(ui, v, "inf.link_discord", INF_TR("inf.link_discord", "Link Discord"), 1))
        a->link_discord(a->ctx);
    if (!v->busy && ui->button(ui->ctx, "inf.linked_check", INF_TR("inf.linked_check", "I linked it"), INF_BUTTON_NORMAL))
        a->check(a->ctx);
    if (!v->discord_required && ui->button(ui->ctx, "inf.skip", INF_TR("inf.skip", "Skip for now"), INF_BUTTON_QUIET))
        g.skip_discord = 1;
}

// ---- step 3: done
static void step_ready(const InfUi *ui, const InfAccountView *v) {
    steps(ui, 3, INF_TR("inf.step_ready", "Ready"));
    char line[160];
    snprintf(line, sizeof line, INF_TR("inf.on_server", "Online on %s"), v->server_name);
    ui->text(ui->ctx, INF_TONE_OK, line);
    play(ui);
    if (ui->button(ui->ctx, "inf.done", INF_TR("inf.done", "See my account"), ui->play ? INF_BUTTON_QUIET : INF_BUTTON_PRIMARY))
        g.welcome = 0;
}

static void welcome(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    const char *hello = INF_TR("inf.welcome", "Welcome to Infinity!");
    if (needs_gamertag(v)) hero(ui, v, INF_HERO_WELCOME, hello, NULL, NULL);
    else if (discord_step(v)) hero(ui, v, INF_HERO_WELCOME, hello, v->name, NULL);
    else hero(ui, v, INF_HERO_READY, v->name, INF_TR("inf.good_to_go", "You're good to go!"), NULL);
    centered(ui, 1);
    if (v->locked) off(ui, 1);
    if (needs_gamertag(v)) {
        step_gamertag(ui, v, a);
        if (!v->signed_in && !v->locked)   // the server list, an address, the directory: before a gamertag too
            if (ui->button(ui->ctx, "inf.advanced", INF_TR("inf.advanced", "Advanced"), INF_BUTTON_QUIET)) g.part = PART_ADVANCED;
    } else if (discord_step(v)) step_discord(ui, v, a);
    else step_ready(ui, v);
    if (v->locked) off(ui, 0);
    centered(ui, 0);
}

// ---- signed in: who and where in the banner, the status with its dots, the rest under "Manage"
static void signed_in(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    char line[160];
    snprintf(line, sizeof line, INF_TR("inf.on_server", "Online on %s"), v->server_name);
    const char *numbers = v->server_detail[0] ? v->server_detail : NULL;
    hero(ui, v, INF_HERO_ACCOUNT, v->name, line, numbers);
    if (ui->play) {
        centered(ui, 1);
        play(ui);
        centered(ui, 0);
    }

    ui->list_begin(ui->ctx, "inf.status", "");
    // (the banner shows the server's numbers: the item only where there is no banner)
    if (ui->list_item(ui->ctx, "inf.st.server", INF_TR("inf.server", "Server"), v->server_name, ui->hero ? NULL : numbers,
                      INF_TONE_OK, NULL) && !v->locked)
        g.part = PART_ADVANCED;
    const int can_link = v->can_link_discord && a->link_discord;
    if (ui->list_item(ui->ctx, "inf.st.discord", INF_TR("inf.discord", "Discord"),
                      v->discord_linked ? INF_TR("inf.linked", "Linked") : INF_TR("inf.not_linked", "Not linked"), NULL,
                      v->discord_linked ? INF_TONE_OK : INF_TONE_WARN,
                      !v->discord_linked && can_link ? INF_TR("inf.link_discord", "Link Discord") : NULL) &&
        !v->discord_linked) {
        if (can_link) a->link_discord(a->ctx);
        a->check(a->ctx);
    }
    if (ui->list_item(ui->ctx, "inf.st.privacy", INF_TR("inf.privacy", "Privacy"),
                      v->consent_given ? INF_TR("inf.accepted", "Accepted") : INF_TR("inf.not_accepted", "Not accepted"), NULL,
                      v->consent_given ? INF_TONE_OK : INF_TONE_WARN, NULL))
        g.part = PART_PRIVACY;
    if (ui->status) ui->status(ui);
    ui->list_end(ui->ctx);

    if (ui->row(ui->ctx, "inf.row.manage", INF_TR("inf.manage", "Manage"), NULL)) g.manage = !g.manage;
    if (!g.manage) return;
    // (a device signed in with Discord holds a key of its own, no PIN)
    if (!v->pin_is_key && ui->row(ui->ctx, "inf.row.pin", INF_TR("inf.pin", "PIN"), v->pin_shown && v->pin[0] ? v->pin : "******"))
        a->show_pin(a->ctx, !v->pin_shown);
    if (!v->pin_is_key && v->pin_shown && v->pin[0] && ui->copy && ui->row(ui->ctx, "inf.row.copy", INF_TR("inf.copy_pin", "Copy PIN"), NULL))
        ui->copy(ui->ctx, v->pin);
    if (v->locked) off(ui, 1);
    if (ui->row(ui->ctx, "inf.row.check", INF_TR("inf.check", "Check my sign-in"), v->busy ? "..." : NULL) && !v->busy)
        a->check(a->ctx);
    if (ui->row(ui->ctx, "inf.row.advanced", INF_TR("inf.advanced", "Advanced"), NULL)) g.part = PART_ADVANCED;
    if (ui->row(ui->ctx, "inf.row.sign_out", INF_TR("inf.sign_out", "Sign out"), NULL)) g.asking = ASK_SIGN_OUT;
    if (v->locked) off(ui, 0);
}

// ---- Advanced: the server, the directory, the gamertag on the server
static void advanced(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (ui->button(ui->ctx, "inf.back", INF_TR("inf.back", "Back"), INF_BUTTON_NORMAL)) {
        g.part = PART_MAIN;
        return;
    }
    if (v->locked) off(ui, 1);
    ui->section(ui->ctx, INF_TR("inf.connection", "Connection"));
    server_list(ui, v, a);
    ui->field(ui->ctx, "inf.address", INF_TR("inf.server_address", "Server address"), "host:port", g.address, sizeof g.address,
              INF_FIELD_ADDRESS);
    if (g.address[0] && ui->button(ui->ctx, "inf.connect", INF_TR("inf.connect", "Connect"), INF_BUTTON_NORMAL))
        a->use_address(a->ctx, g.address);
    if (v->has_server && a->disconnect &&
        ui->button(ui->ctx, "inf.disconnect", INF_TR("inf.disconnect", "Disconnect"), INF_BUTTON_NORMAL))
        a->disconnect(a->ctx);
    if (ui->opened || (!g.directory[0] && v->directory[0])) snprintf(g.directory, sizeof g.directory, "%s", v->directory);
    ui->field(ui->ctx, "inf.directory", INF_TR("inf.directory_default", "Server directory (default)"), NULL, g.directory,
              sizeof g.directory, INF_FIELD_ADDRESS);
    if (strcmp(g.directory, v->directory) != 0 &&
        ui->button(ui->ctx, "inf.directory_use", INF_TR("inf.directory_use", "Use this directory"), INF_BUTTON_NORMAL))
        a->set_directory(a->ctx, g.directory);
    if (v->signed_in && a->delete_profile) {
        ui->section(ui->ctx, INF_TR("inf.danger", "Your gamertag on this server"));
        if (ui->button(ui->ctx, "inf.delete", INF_TR("inf.delete", "Delete my gamertag"), INF_BUTTON_DANGER)) g.asking = ASK_DELETE;
    }
    if (v->locked) off(ui, 0);
}

// ---- Privacy: the consent (what the game keeps, the switch), then the policy itself
static void privacy(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (ui->button(ui->ctx, "inf.back", INF_TR("inf.back", "Back"), INF_BUTTON_NORMAL)) {
        g.part = PART_MAIN;
        return;
    }
    char line[400];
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

    ui->section(ui->ctx, INF_TR("inf.policy", "Privacy policy"));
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

static void questions(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a) {
    if (g.asking == ASK_NONE) return;
    if (!v->signed_in || v->locked) {
        g.asking = ASK_NONE;
        return;
    }
    char title[120];
    int answer;
    if (g.asking == ASK_SIGN_OUT) {
        answer = ui->ask(ui->ctx, "inf.ask.sign_out", INF_TR("inf.sign_out_q", "Sign out on this PC?"),
                         v->discord_sign_in ? INF_TR("inf.sign_out_discord", "Your gamertag stays on the server. Sign in again with Discord.")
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
    if (!v->ready) {
        ui->busy(ui->ctx, INF_TR("inf.loading", "Connecting to Infinity..."));
        return;
    }
    if (ui->opened) {
        g.part = PART_MAIN, g.asking = ASK_NONE, g.manage = 0;
        g.welcome = needs_gamertag(v);
    }
    if (needs_gamertag(v)) g.welcome = 1;
    if (!v->signed_in) g.skip_discord = 0;
    if (!v->signed_in && v->signin_state == INF_SIGNIN_NONE) g.via_discord = 0, g.chose = 0;

    alerts(ui, v);
    if (g.part == PART_ADVANCED) advanced(ui, v, a);
    else if (g.part == PART_PRIVACY) privacy(ui, v, a);
    else if (needs_gamertag(v) || discord_step(v) || g.welcome) welcome(ui, v, a);
    else signed_in(ui, v, a);
    questions(ui, v, a);
}
