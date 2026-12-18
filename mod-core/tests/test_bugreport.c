// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/tests/test_bugreport.c).
// online/bugreport.c: the redaction, the issue link, the performance log's the runtime's settings file lines (on, off, the file as it
// was), and a whole report of a fake the runtime folder read back with the updater's zip reader: the files, the
// secrets gone (text and dump), the budget. Every file under a temporary folder; the zip goes there too
// (<ENV>_REPORT_DIR), never to the Desktop.
//
//   $zig = "C:\Users\alcmo\tools\zig-x86_64-windows-0.15.2\zig.exe"; $s = "native\probe\src"
//   & $zig cc -target x86_64-windows-gnu -O2 -Wall -Wextra -Werror -o scratch\test_bugreport.exe `
//       native\probe\tests\test_bugreport.c $s\online\bugreport.c $s\zipw.c $s\plat_files_win.c $s\plat_win.c `
//       $s\plat_secret_win.c $s\updater\upd_zip.c -lcrypt32
//   scratch\test_bugreport.exe
#undef NDEBUG   // -O2 defines it: the checks are asserts
#include "../src/product.h"
#include "../src/online/bugreport.h"
#include "../src/plat.h"
#include "../src/plat_files.h"
#include "../src/updater/upd_zip.h"

#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void npln_log(const char *fmt, ...) { (void)fmt; }   // plat_win.c's
// what the mod gives online/bugreport.c in the plugin: its catalogs' text, here the English one
const char *npln_tr(const char *key, const char *en);
const char *npln_tr(const char *key, const char *en) {
    (void)key;
    return en;
}

static char g_root[512];

static int count(const char *s, const char *what) {
    int n = 0;
    for (const char *p = s; (p = strstr(p, what)); p++) n++;
    return n;
}
static const void *find(const void *hay, size_t n, const void *needle, size_t k) {
    for (size_t i = 0; i + k <= n; i++)
        if (!memcmp((const char *)hay + i, needle, k)) return (const char *)hay + i;
    return NULL;
}
#define memmem find

static void put_file(const char *rel, const void *data, size_t n) {
    char path[900], dir[900];
    snprintf(path, sizeof path, "%s/%s", g_root, rel);
    snprintf(dir, sizeof dir, "%s", path);
    char *slash = strrchr(dir, '/');
    *slash = 0;
    plat_mkdirs(dir);
    FILE *f = plat_fopen(path, "wb");
    assert(f && fwrite(data, 1, n, f) == n);
    fclose(f);
}
static void put_text(const char *rel, const char *text) { put_file(rel, text, strlen(text)); }

static char *get_file(const char *rel, size_t *n) {
    char path[900];
    snprintf(path, sizeof path, "%s/%s", g_root, rel);
    FILE *f = plat_fopen(path, "rb");
    if (!f) return NULL;
    static char buf[1 << 16];
    *n = fread(buf, 1, sizeof buf - 1, f);
    buf[*n] = 0;
    fclose(f);
    return buf;
}

int main(void) {
    char tmp[400];
    assert(plat_getenv("TEMP", tmp, sizeof tmp));
    snprintf(g_root, sizeof g_root, "%s/" NPLN_PRODUCT_ID "-test-bugreport-%lu", tmp, plat_process_id());
    plat_mkdirs(g_root);
    // a runtime with logs of its own, older copies, a settings file and the performance log
    static const char *const kRtLogs[] = {"game.log", "launcher.log", "setup.log", "warm.log", NULL};
    static const char *const kRtOld[] = {"game.1.log", "game.2.log", "game.3.log", "game.4.log", NULL};
    static const char *const kRtGame[] = {"game.ini", "setup-state.json", NULL};
    bugreport_set_runtime(&(BugReportRuntime){.log_dir = "logs", .logs = kRtLogs, .old_logs = kRtOld,
                                              .game_files = kRtGame, .settings = "game.ini", .perf_log = 1});

    // ---- the redaction: the PIN anywhere, the value after a secret's name, the account's name in paths
    const char *secrets[4] = {"482913", NULL, NULL, NULL};
    char t[] = "seat: pin=482913 ticket: a1b2c3d4e5 token was refreshed Bearer eyJhbGciOiJIUzI1NiJ9.abc\n"
               "romfs = C:\\Users\\Caio\\Downloads\\game.nup; ping 12 ms; my pin 482913; /home/caio/x; password=\"hunter22\"\n";
    bugreport_redact(t, strlen(t), secrets, 4, "caio");
    assert(!strstr(t, "482913") && !strstr(t, "a1b2c3d4e5") && !strstr(t, "eyJhbGci") && !strstr(t, "hunter22"));
    assert(strstr(t, "token was refreshed"));                       // a word after it is not a value
    assert(strstr(t, "C:\\Users\\****\\Downloads") && strstr(t, "/home/****/x"));
    assert(strstr(t, "ping 12 ms"));                                // "ping" is not "pin"
    printf("redaction: the PIN, values after secret names, the account in paths\n");

    // ---- the link: the bug form with the versions, the platform, the zip
    BugReportIn in = {.mod_dir = NULL, .mod_version = "1.7.3", .recomp_version = "0.1.21", .network = NPLN_FORM_NETWORK,
                      .secrets = {"482913"}, .perf_log = 1};
    char url[2048];
    bugreport_url(&in, NPLN_PRODUCT_ID "-bug-20261202-170000.zip", "2026-12-02 17:00:00", url, sizeof url);
    assert(!strncmp(url, "https://github.com/" NPLN_PRODUCT_REPO "/issues/new?template=bug_report.yml&labels=bug&version=" NPLN_PRODUCT_NAME "%201.7.3%2C%20" NPLN_RUNTIME_NAME "%200.1.21", 120));
    assert(strstr(url, "&platform=Windows%20PC") && strstr(url, "&server=Example%20Network"));
    assert(strstr(url, NPLN_PRODUCT_ID "-bug-20261202-170000.zip") && strstr(url, "with%20the%20performance%20log"));
    printf("link: %.100s...\n", url);

    // ---- the performance log: lines in, lines out, the rest of the runtime's settings file as it was
    const char *ini = "romfs = C:\\game.nup\r\n\r\n[display]\r\nfullscreen = 1\r\n";
    put_text("game.ini", ini);
    assert(perflog_state(g_root) == 0);
    assert(perflog_set(g_root, 1) && perflog_state(g_root) == 1);
    size_t n;
    char *now = get_file("game.ini", &n);
    assert(!strncmp(now, ini, strlen(ini)) && strstr(now, "\r\ntrace = perf\r\n") && strstr(now, "profile_slow = 50\r\n"));
    assert(strstr(now, "\\logs\\perf\\run.prof\r\n"));
    assert(perflog_set(g_root, 1));   // a second "on" keeps one block
    now = get_file("game.ini", &n);
    assert(count(now, "# " NPLN_PRODUCT_ID ": end") == 1 && count(now, "trace =") == 1);
    assert(perflog_set(g_root, 0) && perflog_state(g_root) == 0);
    now = get_file("game.ini", &n);
    assert(n == strlen(ini) && !memcmp(now, ini, n));
    put_text("game.ini", "[diagnostics]\ntrace = perf\n");      // the runtime's own row already sets it
    assert(perflog_set(g_root, 1));
    now = get_file("game.ini", &n);
    assert(strstr(now, "profile = ") && count(now, "trace =") == 1);
    assert(perflog_set(g_root, 0));
    now = get_file("game.ini", &n);
    assert(!strcmp(now, "[diagnostics]\ntrace = perf\n"));
    // a fresh start: the earlier run's dumps go, nothing else
    put_text("logs/perf/run.prof", "old");
    put_text("logs/perf/run.prof.f12", "old");
    put_text("logs/perf/keep.txt", "mine");
    perflog_fresh(g_root);
    assert(!get_file("logs/perf/run.prof", &n) && !get_file("logs/perf/run.prof.f12", &n) && get_file("logs/perf/keep.txt", &n));
    printf("performance log: game.ini lines on and off, the file as it was; a fresh start\n");

    // ---- a whole report of a fake the runtime folder
    put_text("game.ini", "romfs = C:\\Users\\Caio\\game.nup\n");
    put_text("setup-state.json", "{\"romfs\": \"C:\\\\Users\\\\Caio\\\\game.nup\"}\n");   // JSON doubles each '\'
    put_text("logs/game.log", "[host] frametime: 60 s: mean 57.1 fps\n[host] seat pin=482913\n");
    put_text("logs/game.1.log", "older\n");
    put_text("logs/launcher.log", "start screen\n");
    put_text("mods/" NPLN_PRODUCT_ID "/" NPLN_PRODUCT_ID ".log", "plugin: mode native\nnx: token: 0123456789abcdef0123\n");
    put_text(NPLN_PRODUCT_ID "-crash.log", "=== " NPLN_PRODUCT_NAME " CRASH x\n");
    uint8_t dump[4096];
    memset(dump, 0, sizeof dump);
    memcpy(dump + 100, "482913", 6);
    for (int i = 0; i < 6; i++) dump[300 + 2 * i] = (uint8_t)"482913"[i];
    memcpy(dump + 500, "C:\\Users\\Caio\\x", 15);                       // the environment's paths
    for (int i = 0; i < 4; i++) dump[700 + 2 * i] = (uint8_t)"Caio"[i];  // UTF-16
    put_file(NPLN_PRODUCT_ID "-crash-abc.dmp", dump, sizeof dump);
    put_text("logs/perf/run.prof", "prof 1\n");
    // a slow-frame dump too big for the budget once compressed: noise
    size_t big = 30u << 20;
    uint8_t *noise = malloc(big);
    uint32_t seed = 7;
    for (size_t i = 0; i < big; i++) noise[i] = (uint8_t)((seed = seed * 1103515245u + 12345u) >> 16);
    put_file("logs/perf/run.prof.f4939", noise, big);
    free(noise);
    put_text("logs/perf/run.prof.f5000", "stack 1 7ff...\n");
    char out_dir[600];
    snprintf(out_dir, sizeof out_dir, "%s/out", g_root);
    plat_mkdirs(out_dir);
    plat_setenv(NPLN_PRODUCT_ENV "_REPORT_DIR", out_dir);
    plat_setenv("USERNAME", "Caio");   // the account the paths above name
    char mod_dir[600];
    snprintf(mod_dir, sizeof mod_dir, "%s/mods/" NPLN_PRODUCT_ID, g_root);
    in.mod_dir = mod_dir;
    BugReportOut out;
    bugreport_make(&in, g_root, &out);
    assert(out.ok && !out.on_desktop && strstr(out.zip, NPLN_PRODUCT_ID "-bug-") && out.left_out == 1 && out.bytes < BUGREPORT_BUDGET);
    assert(strstr(out.url, ".zip") && strstr(out.url, "template=bug_report.yml"));

    UpdZip z;
    char why[200];
    FILE *f = plat_fopen(out.zip, "rb");
    assert(f && upd_zip_open(&z, f, why, sizeof why));
    static const char *const kWant[] = {"report.txt", "system.txt", NPLN_PRODUCT_ID ".log", NPLN_RUNTIME_NAME "/game.log", NPLN_RUNTIME_NAME "/game.1.log",
                                        NPLN_RUNTIME_NAME "/launcher.log", NPLN_RUNTIME_NAME "/game.ini", NPLN_RUNTIME_NAME "/setup-state.json", "crash/" NPLN_PRODUCT_ID "-crash.log",
                                        "crash/" NPLN_PRODUCT_ID "-crash-abc.dmp", "perf/run.prof", "perf/run.prof.f5000", "index.txt"};
    for (size_t i = 0; i < sizeof kWant / sizeof kWant[0]; i++) {
        const UpdZipEntry *e = upd_zip_find(&z, kWant[i]);
        if (!e) fprintf(stderr, "missing %s\n", kWant[i]);
        assert(e);
        uint8_t *data = upd_zip_read(&z, e, why, sizeof why);
        assert(data);
        assert(!memmem(data, e->usize, "482913", 6));                                  // the PIN, nowhere
        assert(!memmem(data, e->usize, "4\0" "8\0" "2\0" "9\0" "1\0" "3\0", 12));       // nor as UTF-16
        assert(!memmem(data, e->usize, "0123456789abcdef0123", 20) && !memmem(data, e->usize, "Caio", 4));
        assert(!memmem(data, e->usize, "C\0a\0i\0o\0", 8));                         // the account, as UTF-16 too
        if (!strcmp(kWant[i], "index.txt")) assert(memmem(data, e->usize, "run.prof.f4939", 14) && memmem(data, e->usize, "left out", 8));
        free(data);
    }
    assert(!upd_zip_find(&z, "perf/run.prof.f4939"));   // over the budget: listed, left out
    printf("report: %d files, %llu bytes, %d left out; no PIN, token or account name in any of them\n", out.files,
           (unsigned long long)out.bytes, out.left_out);
    upd_zip_close(&z);
    // another runtime: its log, the run before and recomp.ini; the first one's files are not looked for, and there is
    // no performance log to turn on
    static const char *const kLogs2[] = {"recomp_run.log", NULL};
    static const char *const kOld2[] = {"recomp_run_precedent.log", "preparation.log", NULL};
    static const char *const kGame2[] = {"recomp.ini", NULL};
    bugreport_set_runtime(&(BugReportRuntime){.logs = kLogs2, .old_logs = kOld2, .game_files = kGame2, .settings = "recomp.ini"});
    char noise_path[900];
    snprintf(noise_path, sizeof noise_path, "%s/logs/perf/run.prof.f4939", g_root);
    plat_remove(noise_path);
    put_text("recomp_run.log", "[host] seat pin=482913\n");
    put_text("recomp_run_precedent.log", "the run before\n");
    put_text("recomp.ini", "mods = x\n");
    assert(perflog_state(g_root) == -1 && !perflog_set(g_root, 1));
    bugreport_make(&in, g_root, &out);
    assert(out.ok && strstr(out.url, "recomp_run.log") == NULL);
    f = plat_fopen(out.zip, "rb");
    assert(f && upd_zip_open(&z, f, why, sizeof why));
    static const char *const kRuntime[] = {NPLN_RUNTIME_NAME "/recomp_run.log", NPLN_RUNTIME_NAME "/recomp_run_precedent.log",
                                       NPLN_RUNTIME_NAME "/recomp.ini"};
    for (size_t i = 0; i < sizeof kRuntime / sizeof kRuntime[0]; i++) {
        const UpdZipEntry *e = upd_zip_find(&z, kRuntime[i]);
        if (!e) fprintf(stderr, "missing %s\n", kRuntime[i]);
        assert(e);
        uint8_t *data = upd_zip_read(&z, e, why, sizeof why);
        assert(data && !memmem(data, e->usize, "482913", 6));
        free(data);
    }
    assert(!upd_zip_find(&z, NPLN_RUNTIME_NAME "/game.log") && !upd_zip_find(&z, NPLN_RUNTIME_NAME "/game.ini"));
    upd_zip_close(&z);
    bugreport_url(&in, NULL, "2026-12-02 17:00:00", url, sizeof url);
    assert(strstr(url, "recomp_run.log"));
    printf("another runtime: recomp_run.log, the run before and recomp.ini; no performance log\n");
    printf("test_bugreport: OK\n");
    return 0;
}
