// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_files_posix.c).
// plat_files.h on Linux (and other POSIX systems).
#define _GNU_SOURCE
#include "plat_files.h"

#include <dirent.h>
#include <spawn.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

FILE *plat_fopen(const char *path, const char *mode) { return path && mode ? fopen(path, mode) : NULL; }

int plat_list_dir(const char *dir, PlatDirEntry *out, int cap) {
    DIR *d = opendir(dir);
    if (!d) return -1;
    int n = 0;
    struct dirent *de;
    while (n < cap && (de = readdir(d))) {
        if (!strcmp(de->d_name, ".") || !strcmp(de->d_name, "..") || strlen(de->d_name) >= sizeof out->name) continue;
        char path[4096];
        snprintf(path, sizeof path, "%s/%s", dir, de->d_name);
        struct stat st;
        if (stat(path, &st)) continue;
        PlatDirEntry *e = &out[n++];
        snprintf(e->name, sizeof e->name, "%s", de->d_name);
        e->dir = S_ISDIR(st.st_mode);
        e->size = e->dir ? 0 : (uint64_t)st.st_size;
        e->mtime = (int64_t)st.st_mtime;
    }
    closedir(d);
    return n;
}

static int is_dir(const char *p) {
    struct stat st;
    return !stat(p, &st) && S_ISDIR(st.st_mode);
}

int plat_desktop_dir(char *out, size_t cap) {
    const char *xdg = getenv("XDG_DESKTOP_DIR"), *home = getenv("HOME");
    if (xdg && *xdg && is_dir(xdg)) return snprintf(out, cap, "%s", xdg) < (int)cap;
    if (!home || !*home) return 0;
    snprintf(out, cap, "%s/Desktop", home);
    return is_dir(out);
}

int plat_show_file(const char *path) {
    char dir[4096];
    snprintf(dir, sizeof dir, "%s", path);
    char *slash = strrchr(dir, '/');
    if (!slash) return 0;
    *slash = 0;
    char *argv[] = {"xdg-open", dir, NULL};
    pid_t pid;
    return posix_spawnp(&pid, "xdg-open", NULL, NULL, argv, environ) == 0;
}

int plat_user_name(char *out, size_t cap) {
    const char *u = getenv("USER");
    return u && *u && snprintf(out, cap, "%s", u) < (int)cap;
}

int plat_os_text(char *out, size_t cap) {
    struct utsname u;
    if (uname(&u)) return 0;
    snprintf(out, cap, "%s %s %s", u.sysname, u.release, u.machine);
    return 1;
}
