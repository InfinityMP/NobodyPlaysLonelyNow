// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The game of tests/test_updater.py: a program that stands where the runtime's runtime does (<game>/recomp/
// build/full/) and does with the mod's update what the plugin does through
// online/update.c itself: the release list over HTTP from <ENV>_UPDATE_API, then Install, which starts the updater in
// the mod's folder and asks the host to quit.
//
//   update-game <mod dir> <report file> [anything]   one run, a line or more appended to the report
//   update-game <mod dir> <report file> --stay N     a game that just runs for N seconds
//   update-game <mod dir> <report file> --live       the start screen: nothing to quit, so the updater installs at once
//                                                    (Windows) and its outcome is reported. Elsewhere every run's
//                                                    Update is so (online/update.c), in the game too
//   update-game --version ...                        stands in for an updater that is stopped at once: exit 77, no word
//
// Its version is the one in <mod dir>/mod.json, as a plugin's is the one it was built with: started again after an
// update, it is the new version and finds nothing newer.
#include "../src/online/core.h"
#include "../src/online/update.h"
#include "../src/plat.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// what the mod gives online/update.c in the plugin
const char *npln_tr(const char *key, const char *en);
const char *npln_tr(const char *key, const char *en) {
    (void)key;
    return en;
}

static int32_t g_quit;
static void on_quit(void) { plat_store(&g_quit, 1); }

static void host_log(void *ctx, const char *line) {
    (void)ctx;
    fprintf(stderr, "update-game: %s\n", line);
}

static int mod_version(const char *mod, char *out, size_t cap) {
    char path[900], text[2000];
    snprintf(path, sizeof path, "%s/mod.json", mod);
    long n = plat_read_file(path, text, sizeof text - 1);
    if (n <= 0) return 0;
    text[n] = 0;
    const char *p = strstr(text, "\"version\"");
    if (!p || !(p = strchr(p + 9, ':')) || !(p = strchr(p, '"'))) return 0;
    const char *end = strchr(++p, '"');
    if (!end || (size_t)(end - p) >= cap) return 0;
    memcpy(out, p, (size_t)(end - p));
    out[end - p] = 0;
    return 1;
}

int main(int argc, char **argv) {
    static const char *const kStates[] = {"none", "dev", "current", "available", "failed", "started", "installed"};
    static UpdateView v;
    char version[48] = "";
    if (argc < 3) return 2;
    if (!strcmp(argv[1], "--version")) return 77;
    const int start_screen = argc == 4 && !strcmp(argv[3], "--live");
#ifdef _WIN32
    const int live = start_screen;
#else
    const int live = 1;   // online/update.c: elsewhere every Update installs at once (--live), in the game too
#endif
    if (argc == 5 && !strcmp(argv[3], "--stay")) {
        plat_sleep_ms((uint32_t)atoi(argv[4]) * 1000);
        return 0;
    }
    FILE *report = fopen(argv[2], "ab");
    if (!report || !mod_version(argv[1], version, sizeof version)) return 3;
    setvbuf(report, NULL, _IONBF, 0);

    OnlineHost host = {.where = ONLINE_HOST_GAME, .log = host_log};
    if (!online_core_start(&host)) return 4;
    if (!start_screen) update_set_quit(on_quit);
    update_start(version, argv[1], ONLINE_HOST_GAME);
    update_check();
    for (int i = 0; i < 600; i++) {
        plat_sleep_ms(50);
        update_view(&v);
        if (!v.checking && v.state != UPDATE_NONE) break;
    }
    fprintf(report, "run version=%s state=%s latest=%s can_install=%d error=%s args=", version,
            v.state >= 0 && v.state < 7 ? kStates[v.state] : "?", v.latest, v.can_install, v.error);
    for (int i = 3; i < argc; i++) fprintf(report, "[%s]", argv[i]);
    fprintf(report, "\n");
    if (live && v.state == UPDATE_AVAILABLE && v.can_install) {
        int started = update_install();
        uint64_t from = plat_ms();
        do {
            plat_sleep_ms(50);
            update_view(&v);
        } while (v.state == UPDATE_STARTED && plat_ms() - from < 60000);
        fprintf(report, "live started=%d state=%s quick=%d error=%s\n", started, kStates[v.state], plat_ms() - from < 10000, v.error);
        if (plat_load(&g_quit)) fprintf(report, "quit asked\n");   // a --live update never closes the game
    } else if (v.state == UPDATE_AVAILABLE && v.can_install) {
        int started = update_install();
        update_view(&v);
        fprintf(report, "install started=%d quit=%d state=%s\n", started, (int)plat_load(&g_quit), kStates[v.state]);
        // a game takes a moment to close: the updater must not have touched a file by then
        plat_sleep_ms(1500);
        mod_version(argv[1], version, sizeof version);
        fprintf(report, "closing version=%s\n", version);
    }
    fclose(report);
    online_core_stop();
    return 0;
}
