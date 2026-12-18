// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/online/bugreport.c).
// bugreport.h: the bug report's zip and the performance log's lines in the runtime's settings file.
#include "../product.h"
#include "bugreport.h"
// TR(key, English) is the mod's (its catalogs, or the English text): npln_tr, as in update.c.
const char *npln_tr(const char *key, const char *en) __attribute__((format_arg(2)));
#define TR(key, en) npln_tr(key, en)

#include "../plat.h"
#include "../plat_files.h"
#include "../zipw.h"

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define ISSUE_URL "https://github.com/" NPLN_PRODUCT_REPO "/issues/new"
enum { FILE_MAX = 64 << 20, INI_MAX = 1 << 20, DIR_MAX = 512 };

static const char kPerfStart[] = "# " NPLN_PRODUCT_ID ": performance log (Mods > " NPLN_PRODUCT_NAME " > Options > Support; the mod takes these lines away when it is turned off)";
static const char kPerfEnd[] = "# " NPLN_PRODUCT_ID ": end";

// the runtime's files (bugreport.h, BugReportRuntime): none until the mod names them
static const BugReportRuntime kRuntime = {0};
static BugReportRuntime g_rt_set;
static const BugReportRuntime *g_rt = &kRuntime;

void bugreport_set_runtime(const BugReportRuntime *rt) {
    if (rt) g_rt_set = *rt, g_rt = &g_rt_set;
    else g_rt = &kRuntime;
}

static const char *rt_main_log(void) { return g_rt->logs && g_rt->logs[0] ? g_rt->logs[0] : "the runtime's log"; }

static int rt_absolute(const char *p) {
    return p[0] == '/' || p[0] == '\\' || (((p[0] | 32) >= 'a' && (p[0] | 32) <= 'z') && p[1] == ':');
}

// ---- folders
static void game_folder(const char *given, char *out, size_t cap) {
    if (given && *given) snprintf(out, cap, "%s", given);
    else if (!plat_exe_path(out, cap, "")) out[0] = 0;
    size_t n = strlen(out);
    while (n > 1 && (out[n - 1] == '/' || out[n - 1] == '\\')) out[--n] = 0;
}

static char *read_whole(const char *path, size_t max, size_t *n) {
    *n = 0;
    FILE *f = plat_fopen(path, "rb");
    if (!f) return NULL;
    size_t cap = 1 << 16, len = 0;
    char *buf = malloc(cap + 1);
    while (buf) {
        if (len == cap) {
            if (cap >= max) break;
            cap = cap * 2 > max ? max : cap * 2;
            char *more = realloc(buf, cap + 1);
            if (!more) {
                free(buf);
                buf = NULL;
                break;
            }
            buf = more;
        }
        size_t got = fread(buf + len, 1, cap - len, f);
        if (!got) break;
        len += got;
    }
    fclose(f);
    if (buf) buf[len] = 0, *n = len;
    return buf;
}

static int write_whole(const char *path, const void *data, size_t n) {
    FILE *f = plat_fopen(path, "wb");
    if (!f) return 0;
    int ok = fwrite(data, 1, n, f) == n;
    return fclose(f) == 0 && ok;
}

// ---- redaction
static int word_char(char c) { return isalnum((unsigned char)c) != 0; }
static int value_char(char c) {
    return isalnum((unsigned char)c) || c == '.' || c == '_' || c == '~' || c == '+' || c == '/' || c == '=' || c == '-';
}

static void mask_all(char *t, size_t n, const char *s, int ci) {
    size_t k = s ? strlen(s) : 0;
    if (k < 4) return;
    for (size_t i = 0; i + k <= n; i++) {
        size_t j = 0;
        while (j < k && (ci ? tolower((unsigned char)t[i + j]) == tolower((unsigned char)s[j]) : t[i + j] == s[j])) j++;
        if (j == k) memset(t + i, 'x', k), i += k - 1;
    }
}

void bugreport_redact(char *t, size_t n, const char *const *secrets, int n_secrets, const char *user) {
    for (int s = 0; s < n_secrets; s++) mask_all(t, n, secrets[s], 0);
    // the value after a word that names a secret: "pin=123456", "ticket: ab12...", "Bearer eyJ..."
    static const char *const kWords[] = {"pin", "ticket", "token", "password", "secret", "authorization", "bearer", "cookie"};
    for (size_t w = 0; w < sizeof kWords / sizeof kWords[0]; w++) {
        size_t k = strlen(kWords[w]);
        for (size_t i = 0; i + k < n; i++) {
            if ((i && word_char(t[i - 1])) || isalpha((unsigned char)t[i + k])) continue;
            size_t j = 0;
            while (j < k && tolower((unsigned char)t[i + j]) == kWords[w][j]) j++;
            if (j < k) continue;
            size_t v = i + k, seps = 0;
            while (v < n && seps < 4 && (t[v] == ' ' || t[v] == '\t' || t[v] == ':' || t[v] == '=' || t[v] == '"' || t[v] == '\'' || t[v] == '_'))
                v++, seps++;
            size_t end = v, digits = 0;
            while (end < n && end - v < 512 && value_char(t[end])) digits += isdigit((unsigned char)t[end]) != 0, end++;
            // a word after it ("token was refreshed") stays; a number or anything long is a value
            if (end > v && (digits || end - v >= 16)) memset(t + v, 'x', end - v);
            i = end > i ? end - 1 : i;
        }
    }
    // the account's name in a folder path: C:\Users\<name>\..., /home/<name>/...
    size_t k = user ? strlen(user) : 0;
    if (k < 2) return;
    static const char *const kParents[] = {"users\\", "users\\\\", "users/", "home/"};   // a JSON string doubles '\'
    for (size_t i = 0; i + k <= n; i++) {
        for (size_t p = 0; p < sizeof kParents / sizeof kParents[0]; p++) {
            size_t pl = strlen(kParents[p]);
            if (i < pl) continue;
            size_t j = 0;
            while (j < pl && tolower((unsigned char)t[i - pl + j]) == kParents[p][j]) j++;
            if (j < pl) continue;
            j = 0;
            while (j < k && tolower((unsigned char)t[i + j]) == tolower((unsigned char)user[j])) j++;
            if (j == k && (i + k == n || t[i + k] == '\\' || t[i + k] == '/' || t[i + k] == '"' || isspace((unsigned char)t[i + k])))
                memset(t + i, '*', k);
        }
    }
}

// The secrets in a binary file (a crash dump is a piece of the game's memory): as UTF-8 and as UTF-16, same size.
static void scrub_one(uint8_t *b, size_t n, const char *secret, size_t min) {
    size_t k = secret ? strlen(secret) : 0;
    uint8_t wide[128];
    if (k < min || k * 2 > sizeof wide) return;
    for (size_t i = 0; i < k; i++) wide[2 * i] = (uint8_t)secret[i], wide[2 * i + 1] = 0;
    for (size_t i = 0; i + k <= n; i++)
        if (!memcmp(b + i, secret, k)) memset(b + i, 'x', k);
    for (size_t i = 0; i + 2 * k <= n; i++)
        if (!memcmp(b + i, wide, 2 * k))
            for (size_t j = 0; j < k; j++) b[i + 2 * j] = 'x';
}

// ... and the account's name: the dump holds the game's folder paths and the process's environment
static void scrub(uint8_t *b, size_t n, const char *const *secrets, int n_secrets, const char *user) {
    for (int s = 0; s < n_secrets; s++) scrub_one(b, n, secrets[s], 4);
    scrub_one(b, n, user, 3);
}

// ---- the link
static void url_put(char *out, size_t cap, size_t *at, const char *s) {
    static const char hex[] = "0123456789ABCDEF";
    for (; *s && *at + 4 < cap; s++) {
        unsigned char c = (unsigned char)*s;
        if (isalnum(c) || c == '-' || c == '_' || c == '.' || c == '~') out[(*at)++] = (char)c;
        else out[(*at)++] = '%', out[(*at)++] = hex[c >> 4], out[(*at)++] = hex[c & 15];
    }
    out[*at] = 0;
}
static void url_raw(char *out, size_t cap, size_t *at, const char *s) {
    while (*s && *at + 1 < cap) out[(*at)++] = *s++;
    out[*at] = 0;
}

void bugreport_url(const BugReportIn *in, const char *zip_name, const char *utc_time, char *out, size_t cap) {
    size_t at = 0;
    char text[600];
    url_raw(out, cap, &at, ISSUE_URL "?template=bug_report.yml&labels=bug&version=");
    snprintf(text, sizeof text, NPLN_PRODUCT_NAME " %s, " NPLN_RUNTIME_NAME " %s", in->mod_version && *in->mod_version ? in->mod_version : "?",
             in->recomp_version && *in->recomp_version ? in->recomp_version : "?");
    url_put(out, cap, &at, text);
#ifdef _WIN32
    url_raw(out, cap, &at, "&platform=");
    url_put(out, cap, &at, "Windows PC");
#endif
    if (NPLN_FORM_NETWORK[0] && in->network && !strcmp(in->network, NPLN_FORM_NETWORK)) {
        url_raw(out, cap, &at, "&server=");
        url_put(out, cap, &at, NPLN_FORM_NETWORK);
    }
    url_raw(out, cap, &at, "&time=");
    snprintf(text, sizeof text, "%s UTC (when the report was saved)", utc_time);
    url_put(out, cap, &at, text);
    url_raw(out, cap, &at, "&logs=");
    if (zip_name)
        snprintf(text, sizeof text, "Drag `%s` here (saved by Found a Bug? in Mods > " NPLN_PRODUCT_NAME " > Options > Support%s).", zip_name,
                 in->perf_log ? ", with the performance log" : "");
    else
        snprintf(text, sizeof text, "The mod could not save the zip: attach mods/" NPLN_PRODUCT_ID "/" NPLN_PRODUCT_ID ".log and %s from " NPLN_RUNTIME_NAME "'s folder.",
                 rt_main_log());   // the runtime's log by its name
    url_put(out, cap, &at, text);
}

// ---- the zip
typedef struct {
    ZipW *z;
    char index[16384];
    size_t index_n;
    int files, left_out;
    const BugReportIn *in;
    char user[128];
} Pack;

static void index_line(Pack *p, const char *fmt, const char *name, uint64_t size) {
    if (p->index_n < sizeof p->index - 1)
        p->index_n += (size_t)snprintf(p->index + p->index_n, sizeof p->index - p->index_n, fmt, name, (unsigned long long)size);
}

static int is_text(const char *name) {
    const char *dot = strrchr(name, '.');
    return dot && (!strcmp(dot, ".log") || !strcmp(dot, ".txt") || !strcmp(dot, ".ini") || !strcmp(dot, ".json"));
}

// One file into the zip as name: optional ones are left out past the budget.
static void add_file(Pack *p, const char *path, const char *name, int optional, int64_t mtime) {
    size_t n;
    char *data = read_whole(path, FILE_MAX, &n);
    if (!data) return;
    if (is_text(name)) bugreport_redact(data, n, p->in->secrets, 4, p->user);
    else scrub((uint8_t *)data, n, p->in->secrets, 4, p->user);
    int r = zipw_add(p->z, name, data, n, mtime ? mtime : (int64_t)time(NULL), optional ? BUGREPORT_BUDGET - 64 * 1024 : 0);
    if (r == 1) p->files++, index_line(p, "%s  %llu bytes\n", name, n);
    else if (r == 2) p->left_out++, index_line(p, "%s  %llu bytes: left out (the zip would pass GitHub's 25 MB)\n", name, n);
    free(data);
}

static void add_text(Pack *p, const char *name, const char *text) {
    size_t n = strlen(text);
    if (zipw_add(p->z, name, text, n, (int64_t)time(NULL), 0) == 1) p->files++, index_line(p, "%s  %llu bytes\n", name, n);
}

static int newer_first(const void *a, const void *b) {
    const PlatDirEntry *x = a, *y = b;
    return x->mtime < y->mtime ? 1 : x->mtime > y->mtime ? -1 : strcmp(x->name, y->name);
}

// The files of dir whose names start with prefix, newest first, into the zip under to/ (at most max; all optional
// past the first `needed`).
static void add_dir(Pack *p, const char *dir, const char *prefix, const char *to, int needed, int max) {
    PlatDirEntry *e = malloc(DIR_MAX * sizeof *e);
    int n = e ? plat_list_dir(dir, e, DIR_MAX) : -1;
    if (n > 0) qsort(e, (size_t)n, sizeof *e, newer_first);
    for (int i = 0, taken = 0; i < n && taken < max; i++) {
        if (e[i].dir || strncmp(e[i].name, prefix, strlen(prefix))) continue;
        char path[1200], name[400];
        snprintf(path, sizeof path, "%s/%s", dir, e[i].name);
        snprintf(name, sizeof name, "%s%s", to, e[i].name);
        add_file(p, path, name, taken >= needed, e[i].mtime);
        taken++;
    }
    free(e);
}

static void utc_text(char *out, size_t cap, int file_stamp) {
    time_t now = time(NULL);
    struct tm t;
#ifdef _WIN32
    gmtime_s(&t, &now);
#else
    gmtime_r(&now, &t);
#endif
    strftime(out, cap, file_stamp ? "%Y%m%d-%H%M%S" : "%Y-%m-%d %H:%M:%S", &t);
}

void bugreport_make(const BugReportIn *in, const char *game_dir, BugReportOut *out) {
    memset(out, 0, sizeof *out);
    char game[600], stamp[32], when[32], zip_name[64], os[128] = "?";
    game_folder(game_dir, game, sizeof game);
    utc_text(stamp, sizeof stamp, 1);
    utc_text(when, sizeof when, 0);
    snprintf(zip_name, sizeof zip_name, NPLN_PRODUCT_ID "-bug-%s.zip", stamp);
    plat_os_text(os, sizeof os);

    // where: the Desktop, else the runtime's logs folder (<ENV>_REPORT_DIR: another folder, for the tests)
    char desktop[600];
    FILE *f = NULL;
    if (plat_getenv(NPLN_PRODUCT_ENV "_REPORT_DIR", desktop, sizeof desktop) && desktop[0]) {
        snprintf(out->zip, sizeof out->zip, "%s/%s", desktop, zip_name);
        f = plat_fopen(out->zip, "wb");
    } else if (plat_desktop_dir(desktop, sizeof desktop)) {
        snprintf(out->zip, sizeof out->zip, "%s/%s", desktop, zip_name);
        f = plat_fopen(out->zip, "wb");
        out->on_desktop = f != NULL;
    }
    if (!f && game[0]) {
        snprintf(out->zip, sizeof out->zip, "%s/logs/%s", game, zip_name);
        f = plat_fopen(out->zip, "wb");
    }
#ifdef _WIN32
    for (char *c = out->zip; *c; c++)
        if (*c == '/') *c = '\\';
#endif
    Pack *p = calloc(1, sizeof *p);
    if (!f || !p) {
        if (f) fclose(f);
        free(p);
        snprintf(out->why, sizeof out->why, TR("bugreport.no_folder", "no folder to save the zip in (the Desktop, %s/logs)"),
                 game[0] ? game : NPLN_RUNTIME_NAME "'s");
        bugreport_url(in, NULL, when, out->url, sizeof out->url);
        out->zip[0] = 0;
        return;
    }
    p->in = in;
    p->index_n = (size_t)snprintf(p->index, sizeof p->index,
                                  "The files of this report. In the text files the PIN, tickets, tokens and passwords and the "
                                  "account's name in folder paths are overwritten; in the crash dumps, the PIN and the "
                                  "account's name.\n\n");
    if (!plat_user_name(p->user, sizeof p->user)) p->user[0] = 0;
    p->z = zipw_new(f);

    char text[4096];
    snprintf(text, sizeof text,
             NPLN_PRODUCT_NAME " bug report (Found a Bug? in the mod)\n\n"
             "- " NPLN_PRODUCT_NAME ": %s\n- " NPLN_RUNTIME_NAME ": %s\n- System: %s\n- Network: %s\n- Saved: %s UTC, %s\n- Debug mode: %s\n- Performance log: %s\n\n"
             "What happened, the steps to get there and what you expected go in the GitHub issue; this zip goes with it.\n",
             in->mod_version ? in->mod_version : "?", in->recomp_version ? in->recomp_version : "?", os,
             in->network && *in->network ? in->network : "not set up", when, in->in_game ? "in the game" : "in the start screen",
             in->debug_mode ? "on" : "off", in->perf_log ? "on" : "off");
    bugreport_redact(text, strlen(text), in->secrets, 4, p->user);
    add_text(p, "report.txt", text);
    snprintf(text, sizeof text, NPLN_PRODUCT_ID " %s\nrecomp %s\nos %s\nnetwork %s\nsaved_utc %s\nwhere %s\ndebug_mode %d\nperf_log %d\n",
             in->mod_version ? in->mod_version : "?", in->recomp_version ? in->recomp_version : "?", os,
             in->network && *in->network ? in->network : "-", when, in->in_game ? "game" : "start-screen", in->debug_mode, in->perf_log);
    bugreport_redact(text, strlen(text), in->secrets, 4, p->user);
    add_text(p, "system.txt", text);

    char path[1200];
    if (in->mod_dir && *in->mod_dir) {
        snprintf(path, sizeof path, "%s/" NPLN_PRODUCT_ID ".log", in->mod_dir);
        add_file(p, path, NPLN_PRODUCT_ID ".log", 0, 0);
    }
    char logs[700];
    snprintf(logs, sizeof logs, "%s/logs", game);
    // the runtime's own files as bugreport_set_runtime names them, under the
    // runtime's folder in the zip: its logs, the older ones while they fit, its files in the game's folder
    char rt_logs[700];
    if (!g_rt->log_dir || !*g_rt->log_dir) snprintf(rt_logs, sizeof rt_logs, "%s", game);
    else if (rt_absolute(g_rt->log_dir)) snprintf(rt_logs, sizeof rt_logs, "%s", g_rt->log_dir);
    else snprintf(rt_logs, sizeof rt_logs, "%s/%s", game, g_rt->log_dir);
    for (int pass = 0; pass < 2; pass++) {
        const char *const *names = pass ? g_rt->old_logs : g_rt->logs;
        for (int i = 0; names && names[i]; i++) {
            char to[160];
            snprintf(path, sizeof path, "%s/%s", rt_logs, names[i]);
            snprintf(to, sizeof to, NPLN_RUNTIME_NAME "/%s", names[i]);
            add_file(p, path, to, pass, 0);
        }
    }
    for (int i = 0; g_rt->game_files && g_rt->game_files[i]; i++) {
        char to[160];
        snprintf(path, sizeof path, "%s/%s", game, g_rt->game_files[i]);
        snprintf(to, sizeof to, NPLN_RUNTIME_NAME "/%s", g_rt->game_files[i]);
        add_file(p, path, to, 0, 0);
    }
    // the crash records (crash.c: the game's folder), the newest dumps while they fit
    snprintf(path, sizeof path, "%s/" NPLN_PRODUCT_ID "-crash.log", game);
    add_file(p, path, "crash/" NPLN_PRODUCT_ID "-crash.log", 0, 0);
    add_dir(p, game, NPLN_PRODUCT_ID "-crash-", "crash/", 0, 2);
    // the performance log: the frame-time trace, then the slow frames newest first while they fit
    char perf[700];
    snprintf(perf, sizeof perf, "%s/perf", logs);
    snprintf(path, sizeof path, "%s/run.prof", perf);
    add_file(p, path, "perf/run.prof", 1, 0);
    add_dir(p, perf, "run.prof.f", "perf/", 0, 64);

    add_text(p, "index.txt", p->index);   // last: it lists everything before it
    out->files = p->files, out->left_out = p->left_out;
    out->bytes = zipw_size(p->z);
    out->ok = zipw_close(p->z);
    if (!out->ok) {
        snprintf(out->why, sizeof out->why, TR("bugreport.not_written", "the zip could not be written (%s): is the disk full?"), out->zip);
        plat_remove(out->zip);
    }
    bugreport_url(in, out->ok ? zip_name : NULL, when, out->url, sizeof out->url);
    free(p);
}

// ---- the performance log
static int ini_path(const char *game_dir, char *out, size_t cap) {
    char game[600];
    game_folder(game_dir, game, sizeof game);
    // the runtime's settings file, when it reads the performance log's lines
    if (!g_rt->perf_log || !g_rt->settings || !*g_rt->settings) return 0;
    return game[0] && snprintf(out, cap, "%s/%s", game, g_rt->settings) < (int)cap;
}

// The text without our block: into out (cap at least n + 1); 1 when there was one.
static int strip_block(const char *t, size_t n, char *out, size_t *out_n) {
    const char *s = strstr(t, kPerfStart), *e = s ? strstr(s, kPerfEnd) : NULL;
    if (!s || !e) {
        memcpy(out, t, n), out[n] = 0, *out_n = n;
        return 0;
    }
    e += strlen(kPerfEnd);
    while (*e == '\r' || *e == '\n') e++;
    size_t a = (size_t)(s - t);
    memcpy(out, t, a);
    size_t b = n - (size_t)(e - t);
    memcpy(out + a, e, b);
    *out_n = a + b;
    out[*out_n] = 0;
    return 1;
}

// the runtime's settings file sets trace itself (a line "trace = ...", with or without the runtime's key prefix)
static int sets_trace(const char *t) {
    for (const char *l = t; l && *l; l = strchr(l, '\n'), l = l ? l + 1 : NULL) {
        while (*l == ' ' || *l == '\t') l++;
        const char *k = l;
        size_t pn = sizeof NPLN_RUNTIME_KEY_PREFIX - 1;
        size_t pi = 0;
        while (pi < pn && tolower((unsigned char)k[pi]) == tolower((unsigned char)NPLN_RUNTIME_KEY_PREFIX[pi])) pi++;
        if (pn && pi == pn) k += pn;
        if (strncmp(k, "trace", 5) && strncmp(k, "TRACE", 5)) continue;
        k += 5;
        while (*k == ' ' || *k == '\t') k++;
        if (*k == '=') return 1;
    }
    return 0;
}

int perflog_state(const char *game_dir) {
    char path[700];
    if (!ini_path(game_dir, path, sizeof path)) return -1;
    size_t n;
    char *t = read_whole(path, INI_MAX, &n);
    if (!t) return -1;
    int on = strstr(t, kPerfStart) != NULL;
    free(t);
    return on;
}

int perflog_set(const char *game_dir, int on) {
    char path[700], game[600];
    if (!ini_path(game_dir, path, sizeof path)) return 0;
    game_folder(game_dir, game, sizeof game);
    size_t n;
    char *t = read_whole(path, INI_MAX, &n);
    if (!t) return 0;
    char *rest = malloc(n + 1024 + 2 * sizeof game);
    if (!rest) {
        free(t);
        return 0;
    }
    size_t m;
    strip_block(t, n, rest, &m);
    if (on) {
        const char *nl = strstr(t, "\r\n") ? "\r\n" : "\n";
        if (m && rest[m - 1] != '\n') m += (size_t)sprintf(rest + m, "%s", nl);
        m += (size_t)sprintf(rest + m, "%s%s[" NPLN_PRODUCT_ID "-perf]%s", kPerfStart, nl, nl);
        if (!sets_trace(rest)) m += (size_t)sprintf(rest + m, "trace = perf%s", nl);
        m += (size_t)sprintf(rest + m, "profile = %s%clogs%cperf%crun.prof%sprofile_slow = 50%s%s%s", game,
#ifdef _WIN32
                             '\\', '\\', '\\',
#else
                             '/', '/', '/',
#endif
                             nl, nl, kPerfEnd, nl);
        char perf[700];
        snprintf(perf, sizeof perf, "%s/logs/perf", game);
        plat_mkdirs(perf);
    }
    int ok = write_whole(path, rest, m);
    free(t), free(rest);
    return ok;
}

void perflog_fresh(const char *game_dir) {
    char game[600], perf[700];
    game_folder(game_dir, game, sizeof game);
    snprintf(perf, sizeof perf, "%s/logs/perf", game);
    PlatDirEntry *e = malloc(DIR_MAX * sizeof *e);
    int n = e ? plat_list_dir(perf, e, DIR_MAX) : -1;
    for (int i = 0; i < n; i++) {
        if (e[i].dir || strncmp(e[i].name, "run.prof", 8)) continue;
        char path[1200];
        snprintf(path, sizeof path, "%s/%s", perf, e[i].name);
        plat_remove(path);
    }
    free(e);
}
