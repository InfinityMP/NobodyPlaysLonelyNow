// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/update.c).
// See update.h.
// TR(key, English) is the mod's (its catalogs, or the English text): npln_tr.
#include "../product.h"
const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define TR(key, en) npln_tr(key, en)
#include "update.h"

#include "core.h"
#include "nx_json.h"
#include "../plat.h"
#include "../plat_http.h"
#include "../updater/upd_semver.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <unistd.h>
#endif

#define DEFAULT_API "https://api.github.com"
#define REPO NPLN_PRODUCT_REPO
#ifdef _WIN32
#define UPDATER_FILE NPLN_PRODUCT_ID "-updater.exe"
#define SEP "\\"
#else
#define UPDATER_FILE NPLN_PRODUCT_ID "-updater.sh"
#define SEP "/"
#endif
#define WORK_DIR "." NPLN_PRODUCT_ID "-update"
#define RESULT_FALLBACK "updater-result.txt"   // updater.c: its result in the mod's folder when the game's is unusable
enum { FEED_CAP = 4 << 20, STATUS_CAP = 48 << 10 };

static PlatLock g_lock = PLAT_LOCK_INIT;
static UpdateView S;
static char g_mod_dir[600], g_api[200], g_data_dir[600];
static int g_queued;
static void (*g_quit)(void);
static int (*g_spawn)(const char *exe, const char *args);
static void (*g_changed)(void);
static void (*g_found)(const char *latest);
static int32_t g_once, g_once_pending;
static int32_t g_watching;   // a --live updater's result.txt is watched (watch_live)   // update_check_once: asked in this process; its check has not answered yet

void update_on_found(void (*found)(const char *latest)) { g_found = found; }

void update_set_quit(void (*fn)(void)) { g_quit = fn; }
static int32_t g_restart;   // update_set_restart
void update_set_restart(int on) { plat_store(&g_restart, on != 0); }
void update_set_spawn(int (*fn)(const char *exe, const char *args)) { g_spawn = fn; }
void update_set_api(const char *base) { snprintf(g_api, sizeof g_api, "%s", base ? base : ""); }
void update_set_data_dir(const char *dir) { snprintf(g_data_dir, sizeof g_data_dir, "%s", dir ? dir : ""); }
void update_on_change(void (*fn)(void)) { g_changed = fn; }

static void changed(void) {
    void (*fn)(void) = g_changed;
    if (fn) fn();
}

void update_view(UpdateView *out) {
    plat_lock_shared(&g_lock);
    *out = S;
    plat_unlock_shared(&g_lock);
}

// ---- the kept answer
static int data_path(char *out, size_t cap, const char *name) {
    char dir[700];
    if (g_data_dir[0]) snprintf(dir, sizeof dir, "%s", g_data_dir);
    else if (!plat_getenv(NPLN_PRODUCT_ENV "_DATA_DIR", dir, sizeof dir) || !dir[0]) {
        if (!plat_user_data_dir(dir, sizeof dir, NPLN_PRODUCT_ID)) return 0;
    }
    size_t n = strlen(dir);
    while (n && (dir[n - 1] == '/' || dir[n - 1] == '\\')) dir[--n] = 0;
    if (!n || !plat_mkdirs(dir)) return 0;
    return snprintf(out, cap, "%s" SEP "%s", dir, name) < (int)cap;
}

static int line_value(const char *text, const char *key, char *out, size_t cap) {
    size_t kn = strlen(key);
    for (const char *p = text; p && *p; p = strchr(p, '\n'), p = p ? p + 1 : NULL) {
        if (strncmp(p, key, kn) || p[kn] != '=') continue;
        size_t n = strcspn(p + kn + 1, "\r\n");
        if (n >= cap) n = cap - 1;
        memcpy(out, p + kn + 1, n);
        out[n] = 0;
        return 1;
    }
    out[0] = 0;
    return 0;
}

// One line per value; the notes with their line breaks as "\n". No lock is held: v is a copy.
static void cache_write(const UpdateView *v) {
#define S (*v)
    char path[800], text[UPDATE_NOTES * 2 + 600], notes[UPDATE_NOTES * 2];
    size_t n = 0;
    for (const char *p = S.notes; *p && n + 3 < sizeof notes; p++) {
        if (*p == '\n' || *p == '\\') notes[n++] = '\\', notes[n++] = *p == '\n' ? 'n' : '\\';
        else if (*p != '\r') notes[n++] = *p;
    }
    notes[n] = 0;
    int len = snprintf(text, sizeof text, "checked=%lld\ncurrent=%s\nalpha=%d\nlatest=%s\ntag=%s\npackage=%d\nnotes=%s\n",
                       (long long)S.checked_at, S.current, S.alpha, S.state == UPDATE_AVAILABLE ? S.latest : "",
                       S.state == UPDATE_AVAILABLE ? S.tag : "", S.has_package, notes);
    if (len > 0 && len < (int)sizeof text && data_path(path, sizeof path, "update-check.txt")) plat_write_private(path, text, (size_t)len);
#undef S
}

static int tag_ok(const char *tag) {
    if (!tag[0]) return 0;
    for (; *tag; tag++)
        if (!((*tag >= '0' && *tag <= '9') || (*tag >= 'A' && *tag <= 'Z') || (*tag >= 'a' && *tag <= 'z') || *tag == '.' || *tag == '-' || *tag == '_'))
            return 0;
    return 1;
}

static int updater_present(void) {
    char path[800], byte;
    return g_mod_dir[0] && snprintf(path, sizeof path, "%s" SEP UPDATER_FILE, g_mod_dir) < (int)sizeof path && plat_read_file(path, &byte, 1) >= 0;
}

// The kept answer into S when it is this version's and this channel's. 1 when it was. g_lock held.
static int cache_read(void) {
    char path[800], value[UPDATE_NOTES * 2];
    static char text[UPDATE_NOTES * 2 + 600];
    if (!data_path(path, sizeof path, "update-check.txt")) return 0;
    long n = plat_read_file(path, text, sizeof text - 1);
    if (n <= 0) return 0;
    text[n] = 0;
    if (!line_value(text, "current", value, sizeof value) || strcmp(value, S.current)) return 0;
    line_value(text, "alpha", value, sizeof value);
    if (atoi(value) != S.alpha) return 0;
    line_value(text, "checked", value, sizeof value);
    long long at = strtoll(value, NULL, 10);
    if (at <= 0) return 0;
    S.checked_at = at;
    char tag[64];
    UpdSemVer latest, tagged, current;
    line_value(text, "latest", S.latest, sizeof S.latest);
    line_value(text, "tag", tag, sizeof tag);
    // a file is not trusted more than the list: the same checks again
    if (S.latest[0] && upd_semver_parse(S.latest, &latest) && upd_semver_parse(S.current, &current) && upd_semver_cmp(&latest, &current) > 0 &&
        tag_ok(tag) && upd_tag_version(tag, &tagged, NULL) && !upd_semver_cmp(&tagged, &latest)) {
        snprintf(S.tag, sizeof S.tag, "%s", tag);
        line_value(text, "package", value, sizeof value);
        S.has_package = atoi(value) == 1;
        S.can_install = S.has_package && updater_present();
        line_value(text, "notes", value, sizeof value);
        size_t k = 0;
        for (const char *p = value; *p && k + 1 < sizeof S.notes; p++) {
            if (*p == '\\' && p[1]) S.notes[k++] = *++p == 'n' ? '\n' : *p;
            else S.notes[k++] = *p;
        }
        S.notes[k] = 0;
        S.state = UPDATE_AVAILABLE;
    } else {
        S.latest[0] = S.tag[0] = S.notes[0] = 0;
        S.has_package = S.can_install = 0;
        S.state = UPDATE_CURRENT;
    }
    return 1;
}

// ---- the check
typedef struct {
    UpdSemVer version;
    char text[UPD_SEMVER_TEXT], tag[64], notes[UPDATE_NOTES];
    int package;
} Found;

// The newest release of the list above current that the channel takes. 1 when the text is a release list (found->tag
// is "" when none is newer).
static int newest(const char *body, const UpdSemVer *current, int alpha, Found *found) {
    const char *list = nxj_value(body);
    if (!nxj_is_array(list)) return 0;
    found->tag[0] = 0;
    for (const char *e = nxj_first(list); e; e = nxj_next(e)) {
        char tag[64], text[UPD_SEMVER_TEXT], name[160];
        UpdSemVer v;
        int draft = 0, prerelease = 0;
        if (!nxj_is_object(e)) return 0;
        if (!nxj_str(nxj_get(e, "tag_name"), tag, sizeof tag) || !tag_ok(tag) || !upd_tag_version(tag, &v, text)) continue;
        nxj_bool(nxj_get(e, "draft"), &draft), nxj_bool(nxj_get(e, "prerelease"), &prerelease);
        int stable = !prerelease && tag[0] == 'v' && !v.pre[0];
        if (draft || !(stable || (alpha && upd_semver_is_rc(&v)))) continue;
        if (upd_semver_cmp(&v, current) <= 0 || (found->tag[0] && upd_semver_cmp(&v, &found->version) <= 0)) continue;
        found->version = v;
        snprintf(found->tag, sizeof found->tag, "%s", tag);
        snprintf(found->text, sizeof found->text, "%s", text);
        found->notes[0] = 0;
        nxj_text(nxj_get(e, "body"), found->notes, sizeof found->notes);
        char want[96];
        int zip = 0, sums = 0, sig = 0;
        snprintf(want, sizeof want, NPLN_PRODUCT_ID "-mod-%s.zip", text);
        for (const char *a = nxj_first(nxj_get(e, "assets")); a; a = nxj_next(a)) {
            if (!nxj_str(nxj_get(a, "name"), name, sizeof name)) continue;
            zip |= !strcmp(name, want), sums |= !strcmp(name, "SHA256SUMS"), sig |= !strcmp(name, "SHA256SUMS.sig");
        }
        found->package = zip && sums && (sig || sizeof NPLN_RELEASE_KEY == 1);   // no key: its releases are not signed
    }
    // the notes: this version's section only (up to the first rule), without carriage returns
    char *rule = strstr(found->notes, "\n---");
    if (rule) *rule = 0;
    size_t k = 0;
    for (const char *p = found->notes; *p; p++)
        if (*p != '\r') found->notes[k++] = *p;
    while (k && (found->notes[k - 1] == '\n' || found->notes[k - 1] == ' ')) k--;
    found->notes[k] = 0;
    return 1;
}

static void job_check(void *arg) {
    (void)arg;
    char api[200], url[320], channel[16] = "", version[48];
    UpdSemVer current;
    plat_lock(&g_lock);
    g_queued = 0;
    snprintf(version, sizeof version, "%s", S.current);
    plat_unlock(&g_lock);
    if (!upd_semver_parse(version, &current)) {
        plat_store(&g_once_pending, 0);
        return;
    }
    online_core_setting_get("update_channel", channel, sizeof channel);
    int alpha = !strcmp(channel, "alpha");
    if (g_api[0]) snprintf(api, sizeof api, "%s", g_api);
    else if (!plat_getenv(NPLN_PRODUCT_ENV "_UPDATE_API", api, sizeof api) || !api[0]) snprintf(api, sizeof api, "%s", DEFAULT_API);
    size_t n = strlen(api);
    while (n && api[n - 1] == '/') api[--n] = 0;
    snprintf(url, sizeof url, "%s/repos/" REPO "/releases?per_page=50", api);

    char *body = malloc(FEED_CAP);
    Found *found = calloc(1, sizeof *found);
    char error[160] = "";
    int ok = 0, keep = 0;
    if (!body || !found) {
        snprintf(error, sizeof error, "%s", TR("update.feed_memory", "Not enough memory to read the release list."));
    } else {
        PlatHttpResult r = plat_http("GET", url, NULL, NULL, body, FEED_CAP, 15000);
        if (r.status == 0) snprintf(error, sizeof error, "%s", TR("update.feed_unreachable", "The release list could not be reached. Check the connection and try again."));
        else if (r.status != 200) snprintf(error, sizeof error, TR("update.feed_http", "The release list could not be read (HTTP %d). Try again later."), r.status);
        else if (r.length >= FEED_CAP - 1 || !newest(body, &current, alpha, found)) snprintf(error, sizeof error, "%s", TR("update.feed_bad", "The release list could not be understood."));
        else ok = 1;
    }
    online_core_log("update: check of %s (%s): %s", version, alpha ? "alpha" : "stable",
                    !ok ? error : found->tag[0] ? found->tag : "nothing newer");
    plat_lock(&g_lock);
    S.checking = g_queued;   // another check was asked for while this one ran
    S.alpha = alpha;
    if (S.state != UPDATE_STARTED && S.state != UPDATE_INSTALLED) {
        if (!ok) {
            snprintf(S.error, sizeof S.error, "%s", error);
            if (S.state != UPDATE_AVAILABLE) S.state = UPDATE_FAILED;   // what an earlier answer found still stands
        } else {
            S.error[0] = 0;
            S.checked_at = (int64_t)time(NULL);
            if (found->tag[0]) {
                S.state = UPDATE_AVAILABLE;
                snprintf(S.latest, sizeof S.latest, "%s", found->text);
                snprintf(S.tag, sizeof S.tag, "%s", found->tag);
                snprintf(S.notes, sizeof S.notes, "%s", found->notes);
                S.has_package = found->package;
                S.can_install = found->package && updater_present();
            } else {
                S.state = UPDATE_CURRENT;
                S.latest[0] = S.tag[0] = S.notes[0] = 0;
                S.has_package = S.can_install = 0;
            }
            keep = 1;
        }
    }
    UpdateView copy = S;
    plat_unlock(&g_lock);
    if (keep) cache_write(&copy);
    free(body);
    free(found);
    changed();
    // the game's one check (update_check_once) answered: a newer version is told once
    void (*tell)(const char *latest) = g_found;
    if (plat_xchg(&g_once_pending, 0) && copy.state == UPDATE_AVAILABLE && tell) tell(copy.latest);
}

int update_check_once(void) {
    if (plat_cas(&g_once, 1, 0) != 0) return 0;   // once per process
    plat_lock(&g_lock);
    int can = S.state != UPDATE_DEV && S.state != UPDATE_STARTED && S.state != UPDATE_INSTALLED && S.current[0];
    int queued = g_queued;
    if (can) plat_store(&g_once_pending, 1);
    plat_unlock(&g_lock);
    if (!can) return 0;
    online_core_log("update: Online Play opened: one check for a newer mod in this run");
    if (queued || update_check()) return 1;   // a check queued already answers for this one too
    plat_store(&g_once_pending, 0);
    return 0;
}

int update_check(void) {
    plat_lock(&g_lock);
    int can = S.state != UPDATE_DEV && S.state != UPDATE_STARTED && S.state != UPDATE_INSTALLED && S.current[0] && !g_queued;
    if (can) g_queued = 1, S.checking = 1;
    plat_unlock(&g_lock);
    if (!can) return 0;
    if (!online_core_post(job_check, NULL)) {
        plat_lock(&g_lock);
        g_queued = 0, S.checking = 0;
        plat_unlock(&g_lock);
        return 0;
    }
    changed();
    return 1;
}

void update_start(const char *version, const char *mod_dir, int where) {
    char channel[16] = "", path[800], byte;
    UpdSemVer v;
    online_core_setting_get("update_channel", channel, sizeof channel);
    int release = upd_semver_parse(version, &v) && (!v.pre[0] || upd_semver_is_rc(&v));
    plat_lock(&g_lock);
    char min_version[48], min_server[160];
    snprintf(min_version, sizeof min_version, "%s", S.min_version);
    snprintf(min_server, sizeof min_server, "%s", S.min_server);
    memset(&S, 0, sizeof S);
    snprintf(S.min_version, sizeof S.min_version, "%s", min_version);
    snprintf(S.min_server, sizeof S.min_server, "%s", min_server);
    g_queued = 0;
    snprintf(g_mod_dir, sizeof g_mod_dir, "%s", mod_dir ? mod_dir : "");
    snprintf(S.current, sizeof S.current, "%s", version ? version : "");
    S.alpha = !strcmp(channel, "alpha");
    int fresh = 0;
    if (!upd_semver_parse(S.current, &v)) S.state = UPDATE_DEV;
    else fresh = cache_read() && (int64_t)time(NULL) - S.checked_at < UPDATE_CACHE_SECONDS;
    plat_unlock(&g_lock);
    update_seat_status(NULL, NULL);   // what a server asked for, against this version
    // the start screen of an installed release asks by itself; a development build, a test's empty folder and the
    // game do not
    int installed = g_mod_dir[0] && snprintf(path, sizeof path, "%s" SEP "mod.json", g_mod_dir) < (int)sizeof path && plat_read_file(path, &byte, 1) >= 0;
    if (release && installed && !fresh && where == ONLINE_HOST_START_SCREEN) update_check();
}

void update_set_alpha(int alpha) {
    online_core_setting_set("update_channel", alpha ? "alpha" : "stable");
    plat_lock(&g_lock);
    int was = S.alpha;
    S.alpha = alpha != 0;
    if (was != S.alpha && S.state != UPDATE_DEV && S.state != UPDATE_STARTED && S.state != UPDATE_INSTALLED) {
        S.state = UPDATE_NONE;
        S.latest[0] = S.tag[0] = S.notes[0] = 0;
        S.has_package = S.can_install = 0;
        S.checked_at = 0;
    }
    plat_unlock(&g_lock);
    if (was != (alpha != 0)) update_check();
    changed();
}

// ---- the updater
#ifndef _WIN32
// sh <script> <args>, in a session of its own, a child of this process: *proc is its pid, for plat_proc_ended (its end
// and its exit code while the game runs; a --live updater does not have to outlive the game). args: words without
// blanks inside.
static int spawn_script(const char *script, const char *args, uintptr_t *proc) {
    *proc = 0;
#ifdef NPLN_BUILTIN   // built into a console title: no process to start, a new version is a new title
    (void)script, (void)args;
    return 0;
#else
    char line[600], *argv[24] = {"/bin/sh", (char *)(uintptr_t)script};
    int n = 2;
    if (snprintf(line, sizeof line, "%s", args) >= (int)sizeof line) return 0;
    char *save = NULL;
    for (char *word = strtok_r(line, " ", &save); word && n < 23; word = strtok_r(NULL, " ", &save)) argv[n++] = word;
    argv[n] = NULL;
    pid_t pid = fork();
    if (pid < 0) return 0;
    if (pid == 0) {
        setsid();
        execv(argv[0], argv);
        _exit(127);
    }
    *proc = (uintptr_t)pid;
    return 1;
#endif
}
#endif

// name in the game's folder: two above the mod's (<game>/mods/<mod>), as the updater takes it.
static int game_path(char *out, size_t cap, const char *name) {
    return g_mod_dir[0] && snprintf(out, cap, "%s" SEP ".." SEP ".." SEP "%s", g_mod_dir, name) < (int)cap;
}

// <game>/.<id>-update/result.txt: the updater's outcome (updater.c write_result); RESULT_FALLBACK in the mod's folder
// when it could not use the game's.
static int result_path(char *out, size_t cap) { return game_path(out, cap, WORK_DIR SEP "result.txt"); }
static int fallback_path(char *out, size_t cap) {
    return g_mod_dir[0] && snprintf(out, cap, "%s" SEP RESULT_FALLBACK, g_mod_dir) < (int)cap;
}

// A finished result file (code=, then a whole line): 1, with its code and message.
static int read_result(const char *path, char code[16], char message[400]) {
    char text[700];
    long n = plat_read_file(path, text, sizeof text - 1);
    if (n <= 0) return 0;
    text[n] = 0;
    if (!line_value(text, "code", code, 16) || !strchr(text, '\n')) return 0;
    line_value(text, "message", message, 400);
    return 1;
}
static int read_results(char code[16], char message[400]) {
    char path[800];
    return (result_path(path, sizeof path) && read_result(path, code, message)) ||
           (fallback_path(path, sizeof path) && read_result(path, code, message));
}

// What the player can always do, after the problem: the release's package, imported by hand.
static void append_by_hand(char *out, size_t cap, const char *latest) {
    size_t n = strlen(out);
    if (n + 2 >= cap) return;
    out[n++] = ' ', out[n] = 0;
    snprintf(out + n, cap - n, TR("update.by_hand", "Install it by hand: download " NPLN_PRODUCT_ID "-mod-%s.zip from github.com/" REPO
                                                    "/releases and import it in the Mods page."), latest);
}

static const char *no_game(void) {
    return TR("update.no_game", "The mod is not in the game's mods folder, so it cannot update itself.");
}
static const char *no_write(void) {
    return TR("update.no_write", "The game's folder cannot be written to, so the mod cannot update itself.");
}

// 1 when the mod's folder is one of a folder named mods: the updater takes no other place for an install.
static int in_mods_folder(void) {
    size_t end = strlen(g_mod_dir);
    while (end && (g_mod_dir[end - 1] == '/' || g_mod_dir[end - 1] == '\\')) end--;
    while (end && g_mod_dir[end - 1] != '/' && g_mod_dir[end - 1] != '\\') end--;   // the mod's own name
    while (end && (g_mod_dir[end - 1] == '/' || g_mod_dir[end - 1] == '\\')) end--;
    if (end < 5 || (g_mod_dir[end - 5] != '/' && g_mod_dir[end - 5] != '\\')) return 0;
    for (int i = 0; i < 4; i++) {
        char c = g_mod_dir[end - 4 + (size_t)i];
#ifdef _WIN32
        if (c >= 'A' && c <= 'Z') c = (char)(c + 32);
#endif
        if (c != "mods"[i]) return 0;
    }
    return 1;
}

// Why the updater could not install anything here, asked before it is started: the mod in the game's mods folder, a
// game folder this user can write (the updater keeps its work there). NULL when both hold.
static const char *folder_problem(void) {
    char path[800];
    if (!in_mods_folder()) return no_game();
    if (!game_path(path, sizeof path, WORK_DIR) || !plat_mkdirs(path) || !game_path(path, sizeof path, WORK_DIR SEP "write-test") ||
        !plat_write_private(path, "1", 1) || !plat_remove(path))
        return no_write();
    return NULL;
}

// The updater ended with no result file: why, as far as the mod can tell. Exit 1 and 6 are the updater's own (no game,
// a folder it could not write); one that is gone from the mod's folder, or that ended at once with any other code, was
// most likely stopped by a security program.
static void no_answer(long code, int quick, char *out, size_t cap) {
#ifndef _WIN32
    // no security program to blame here: what 1 and 6 mean, or the code (127: /bin/sh could not run it)
    quick = 0;
    if (!updater_present()) {
        snprintf(out, cap, "%s", TR("update.updater_failed", "The updater could not be started. Install " NPLN_PRODUCT_NAME " again to repair it."));
        return;
    }
#endif
    if (!updater_present() || (quick && code != 1 && code != 6))
        snprintf(out, cap, TR("update.blocked", "The updater stopped without an answer (code %ld): Windows Security or an antivirus may have "
                                                "blocked or removed " NPLN_PRODUCT_ID "-updater.exe."), code);
    else if (code == 1) snprintf(out, cap, "%s", no_game());
    else if (code == 6) snprintf(out, cap, "%s", no_write());
    else snprintf(out, cap, TR("update.no_answer", "The updater ended without an answer (code %ld)."), code);
}

static uintptr_t g_proc;   // the --live updater being watched (plat_spawn_proc; 0 with a spawn hook or none kept)

static void live_failed(const char *error) {
    plat_lock(&g_lock);
    S.state = UPDATE_AVAILABLE;
    snprintf(S.error, sizeof S.error, "%s", error);
    plat_unlock(&g_lock);
}

// The start screen again, with the mod just installed (update_set_restart). 1 when its window was asked to close and the
// updater waits to start it.
#ifdef _WIN32
static BOOL CALLBACK host_window(HWND w, LPARAM out) {
    DWORD pid = 0;
    wchar_t name[32] = L"";
    GetWindowThreadProcessId(w, &pid);
    if (pid != GetCurrentProcessId() || !IsWindowVisible(w) || GetWindow(w, GW_OWNER)) return TRUE;
    if (!GetClassNameW(w, name, 32) || wcscmp(name, L"SDL_app")) return TRUE;   // the runtime's own, not a message box
    *(HWND *)out = w;
    return FALSE;
}
static int restart_host(void) {
    char exe[800], args[120];
    HWND w = NULL;
    if (!plat_load(&g_restart)) return 0;
    EnumWindows(host_window, (LPARAM)&w);
    if (!w || snprintf(exe, sizeof exe, "%s" SEP UPDATER_FILE, g_mod_dir) >= (int)sizeof exe) return 0;
    snprintf(args, sizeof args, "--relaunch --wait-pid %lu --wait-seconds 60 --quiet", plat_process_id());
    int started = g_spawn ? g_spawn(exe, args) : plat_spawn(exe, args);
    online_core_log("update: %s %s: %s", UPDATER_FILE, args, started ? "started, the start screen closes" : "did not start");
    if (!started) return 0;
    AllowSetForegroundWindow(ASFW_ANY);   // the new window comes to the front
    return PostMessageW(w, WM_CLOSE, 0, 0) != 0;
}
#else
static int restart_host(void) { return 0; }
#endif

// A --live updater's end, on a thread of its own: its result, read every half second for up to ten minutes (a download
// of the package; the updater writes it whatever happens, also when another one is at work). An updater that ends
// without one is told at once, with what its end says, not after the ten minutes.
static void watch_live(void *arg) {
    (void)arg;
    char code[16], value[400], latest[48], error[UPDATE_ERROR] = "";
    plat_lock(&g_lock);
    snprintf(latest, sizeof latest, "%s", S.latest);
    plat_unlock(&g_lock);
    int done = 0;
    for (int i = 0; i < 1200 && !done; i++) {
        plat_sleep_ms(500);
        long exit_code = -1;
        int ended = plat_proc_ended(g_proc, &exit_code) == 1;   // asked first: the result is written before the end
        if (read_results(code, value)) {
            done = 1;
            if (!strcmp(code, "0")) {
                // closing: the page keeps "Updating" until the process ends; one that stays says "installed" after all
                if (restart_host()) plat_sleep_ms(10000);
                plat_lock(&g_lock);
                S.state = UPDATE_INSTALLED, S.error[0] = 0;
                plat_unlock(&g_lock);
            } else {
                snprintf(error, sizeof error, "%s", value[0] ? value : TR("update.install_failed", "The update could not be installed."));
                append_by_hand(error, sizeof error, latest);
                live_failed(error);
            }
            online_core_log("update: the updater ended (code %s)%s%s", code, value[0] ? ": " : "", value);
        } else if (ended) {
            done = 1;
            no_answer(exit_code, i < 6, error, sizeof error);
            online_core_log("update: the updater ended after %d ms with code %ld and no result (updater %s): %s", (i + 1) * 500,
                            exit_code, updater_present() ? "still there" : "gone", error);
            append_by_hand(error, sizeof error, latest);
            live_failed(error);
        }
    }
    if (!done) {
        snprintf(error, sizeof error, "%s", TR("update.install_failed", "The update could not be installed."));
        append_by_hand(error, sizeof error, latest);
        live_failed(error);
        online_core_log("update: the updater gave no answer in ten minutes");
    }
    plat_proc_close(g_proc);
    g_proc = 0;
    plat_store(&g_watching, 0);
    changed();
}

int update_install(void) {
    char exe[800], args[400], keep[8] = "", latest[48], tag[64], result[800];
    plat_lock(&g_lock);
    int can = S.state == UPDATE_AVAILABLE && S.can_install && tag_ok(S.tag) && upd_semver_parse(S.latest, NULL);
    snprintf(latest, sizeof latest, "%s", S.latest);
    snprintf(tag, sizeof tag, "%s", S.tag);
    plat_unlock(&g_lock);
    if (!can || snprintf(exe, sizeof exe, "%s" SEP UPDATER_FILE, g_mod_dir) >= (int)sizeof exe) return 0;
    // what would stop the updater before it writes a word: said now, with the way by hand, and nothing is started
    const char *problem = folder_problem();
    if (problem) {
        char error[UPDATE_ERROR];
        snprintf(error, sizeof error, "%s", problem);
        append_by_hand(error, sizeof error, latest);
        online_core_log("update: not started: %s", problem);
        plat_lock(&g_lock);
        snprintf(S.error, sizeof S.error, "%s", error);
        plat_unlock(&g_lock);
        changed();
        return 0;
    }
    // a runtime the player put there themselves (a development build) is not replaced when they say so
    online_core_setting_get("update_keep_runtime", keep, sizeof keep);
    // the start screen cannot quit (no host quit): on Windows the updater installs at once and the next Play loads it.
    // Elsewhere always at once, in the game too, and the game is not closed: a file a running program holds may be
    // renamed away there, so the swap does not wait for the game. An updater that waited for the game to close had to
    // outlive it, and where Steam started the game it was ended with it, without a word to the player.
#ifdef _WIN32
    const int live = !g_quit;
#else
    const int live = 1;
#endif
    if (live && plat_cas(&g_watching, 1, 0) != 0) return 0;   // one at a time
    if (live && result_path(result, sizeof result)) plat_remove(result);   // the last one's outcome is not this one's
    if (live && fallback_path(result, sizeof result)) plat_remove(result);
    if (live)
        snprintf(args, sizeof args, "--version %s --tag %s --live --quiet%s", latest, tag, !strcmp(keep, "1") ? " --keep-runtime" : "");
    else
        snprintf(args, sizeof args, "--version %s --tag %s --wait-pid %lu --restart%s", latest, tag, plat_process_id(),
                 !strcmp(keep, "1") ? " --keep-runtime" : "");
    int started;
    uintptr_t proc = 0;
    if (g_spawn) started = g_spawn(exe, args);
    else {
#ifdef _WIN32
        started = live ? plat_spawn_proc(exe, args, &proc) : plat_spawn(exe, args);
#else
        started = spawn_script(exe, args, &proc);
#endif
    }
    online_core_log("update: %s %s: %s", UPDATER_FILE, args, started ? "started" : "did not start");
    plat_lock(&g_lock);
    if (started) S.state = UPDATE_STARTED, S.error[0] = 0, S.live = live;
    else snprintf(S.error, sizeof S.error, "%s", TR("update.updater_failed", "The updater could not be started. Install " NPLN_PRODUCT_NAME " again to repair it."));
    plat_unlock(&g_lock);
    changed();
    if (live) g_proc = proc;   // (g_watching is held: no other watch reads it meanwhile)
    if (live && (!started || !plat_thread_start(watch_live, NULL))) {
        plat_proc_close(g_proc);
        g_proc = 0;
        plat_store(&g_watching, 0);
        if (started) online_core_log("update: the updater's end cannot be watched: the next start shows the version");
    }
    void (*quit)(void) = live ? NULL : g_quit;   // a --live updater's outcome is shown here: the game stays
    if (started && quit) quit();
    return started;
}

// ---- D6
void update_seat_status(const char *server, const char *status_body) {
    char min[48] = "";
    UpdSemVer want, have;
    if (status_body) nxj_str(nxj_get(nxj_value(status_body), "minModVersion"), min, sizeof min);
    plat_lock(&g_lock);
    if (status_body) {
        if (!upd_semver_parse(min, &want)) min[0] = 0;   // absent, or nothing this mod can compare: asks for none
        snprintf(S.min_version, sizeof S.min_version, "%s", min);
        snprintf(S.min_server, sizeof S.min_server, "%s", min[0] && server ? server : "");
    }
    int was = S.online_blocked;
    S.online_blocked = S.min_version[0] && upd_semver_parse(S.min_version, &want) && upd_semver_parse(S.current, &have) &&
                       upd_semver_cmp(&have, &want) < 0;
    int moved = was != S.online_blocked;
    plat_unlock(&g_lock);
    if (moved || status_body) changed();
}

int update_online_refusal(char *why, size_t cap) {
    plat_lock_shared(&g_lock);
    int blocked = S.online_blocked;
    if (blocked && why && cap)
        snprintf(why, cap, TR("update.server_needs", "This server lets " NPLN_PRODUCT_NAME " %s or newer play online; you have %s. Update in Mods > " NPLN_PRODUCT_NAME " > Options > About. "
                           "You can still play offline."), S.min_version, S.current);
    plat_unlock_shared(&g_lock);
    return blocked;
}

int update_online_gate(const char *base, char *why, size_t cap) {
    char url[400], *body = malloc(STATUS_CAP);
    if (body && base && snprintf(url, sizeof url, "%s/seat/v1/status", base) < (int)sizeof url) {
        PlatHttpResult r = plat_http("GET", url, NULL, NULL, body, STATUS_CAP, 10000);
        if (r.status == 200 && r.length < STATUS_CAP - 1) update_seat_status(base, body);
    }
    free(body);
    return update_online_refusal(why, cap);
}
