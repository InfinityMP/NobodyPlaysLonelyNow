// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_secret_posix.c).
// plat.h's last section on Linux (and other POSIX systems): random bytes (getrandom, else /dev/urandom), private files
// replaced in one step (mode 0600, rename), a secret as such a file (no keyring: nothing is asked of a desktop that
// may not be there, as in Steam's Game Mode), and the browser through xdg-open. The plugin build only.
#define _GNU_SOURCE
#include "plat.h"

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PATH_CAP = 1024 };

int plat_random(void *out, size_t n) {
    unsigned char *p = out;
    size_t at = 0;
#ifdef SYS_getrandom
    while (at < n) {
        long k = syscall(SYS_getrandom, p + at, n - at, 0);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) break;   // an old kernel: the device below
        at += (size_t)k;
    }
#endif
    if (at < n) {
        unsigned char *tmp = malloc(n);   // out stays untouched unless every byte came
        int fd = tmp ? open("/dev/urandom", O_RDONLY | O_CLOEXEC) : -1;
        size_t got = 0;
        while (fd >= 0 && got < n) {
            ssize_t k = read(fd, tmp + got, n - got);
            if (k < 0 && errno == EINTR) continue;
            if (k <= 0) break;
            got += (size_t)k;
        }
        if (fd >= 0) close(fd);
        if (got == n) memcpy(p, tmp, n), at = n;
        free(tmp);
    }
    return at == n;
}

int plat_mkdirs(const char *dir) {
    char path[PATH_CAP];
    if (!dir || !dir[0] || snprintf(path, sizeof path, "%s", dir) >= (int)sizeof path) return 0;
    for (char *p = path + 1; *p; p++) {
        if (*p != '/') continue;
        *p = 0;
        mkdir(path, 0700);
        *p = '/';
    }
    mkdir(path, 0700);
    struct stat st;
    return !stat(path, &st) && S_ISDIR(st.st_mode);
}

int plat_write_private(const char *path, const void *data, size_t n) {
    char tmp[PATH_CAP + 8];
    if (!path || snprintf(tmp, sizeof tmp, "%s.tmp", path) >= (int)sizeof tmp) return 0;
    unlink(tmp);   // a leftover of another mode is not reused
    int fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) return 0;
    int ok = !fchmod(fd, 0600);   // whatever the umask says
    for (size_t at = 0; ok && at < n;) {
        ssize_t k = write(fd, (const char *)data + at, n - at);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) ok = 0;
        else at += (size_t)k;
    }
    ok = ok && !fsync(fd);   // on the disk before it takes the old file's place
    ok = !close(fd) && ok;
    ok = ok && !rename(tmp, path);
    if (!ok) unlink(tmp);
    return ok;
}

int plat_remove(const char *path) { return path && (!unlink(path) || errno == ENOENT); }

int plat_secret_set(const char *path, const char *purpose, const void *data, size_t n) {
    (void)purpose;
    return n > 0 && plat_write_private(path, data, n);
}

long plat_secret_get(const char *path, const char *purpose, void *out, size_t cap) {
    (void)purpose;
    struct stat st;
    // only a file of this user that nobody else can read: one that was opened up is not a secret any more
    if (!path || stat(path, &st) || !S_ISREG(st.st_mode) || st.st_uid != geteuid() || (st.st_mode & 077)) return -1;
    if ((size_t)st.st_size > cap) return -1;
    long got = plat_read_file(path, out, cap);
    return got > 0 ? got : -1;
}

void plat_secret_clear(const char *path) {
    char tmp[PATH_CAP + 8];
    plat_remove(path);
    if (path && snprintf(tmp, sizeof tmp, "%s.tmp", path) < (int)sizeof tmp) plat_remove(tmp);
}

// 1 when PATH has an executable of this name.
static int on_path(const char *name) {
    const char *path = getenv("PATH");
    char full[PATH_CAP];
    for (const char *p = path ? path : ""; *p;) {
        const char *end = strchr(p, ':');
        size_t n = end ? (size_t)(end - p) : strlen(p);
        if (n && snprintf(full, sizeof full, "%.*s/%s", (int)n, p, name) < (int)sizeof full && !access(full, X_OK)) return 1;
        p += n + (end ? 1 : 0);
    }
    return 0;
}

int plat_open_url(const char *url) {
    if (!url || (strncmp(url, "https://", 8) && strncmp(url, "http://", 7))) return 0;   // an address, never a file or a program
    char quiet[8] = "";
    if (plat_getenv("NPLN_NO_BROWSER", quiet, sizeof quiet) && quiet[0]) return 0;   // tests: never the real browser
    if (!on_path("xdg-open")) return 0;
    pid_t child = fork();
    if (child < 0) return 0;
    if (child == 0) {
        // a grandchild, so nothing is left to wait for; no shell: the address is one argument as it is
        pid_t grand = fork();
        if (grand == 0) {
            int null = open("/dev/null", O_RDWR);
            if (null >= 0) dup2(null, 0), dup2(null, 1), dup2(null, 2);
            execlp("xdg-open", "xdg-open", url, (char *)NULL);
            _exit(127);
        }
        _exit(grand < 0 ? 1 : 0);
    }
    int status = 0;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

int plat_clipboard_set(const char *text) {
    (void)text;
    return 0;   // the runtime's SDL has the clipboard, not the mod
}

int plat_clipboard_get(char *out, size_t cap) {
    if (out && cap) out[0] = 0;
    return 0;   // as plat_clipboard_set
}

int plat_user_data_dir(char *out, size_t cap, const char *app) {
    const char *xdg = getenv("XDG_DATA_HOME"), *home = getenv("HOME");
    if (xdg && xdg[0] == '/') return snprintf(out, cap, "%s/%s/", xdg, app) < (int)cap;
    if (home && home[0] == '/') return snprintf(out, cap, "%s/.local/share/%s/", home, app) < (int)cap;
    return 0;
}

int plat_config_dir(char *out, size_t cap, const char *app) {
    const char *xdg = getenv("XDG_CONFIG_HOME"), *home = getenv("HOME");
    if (xdg && xdg[0] == '/') return snprintf(out, cap, "%s/%s/", xdg, app) < (int)cap;
    if (home && home[0] == '/') return snprintf(out, cap, "%s/.config/%s/", home, app) < (int)cap;
    return 0;
}

int plat_lock_file(const char *path) {
    if (!path) return -1;
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) return errno == EEXIST ? 0 : -1;
    char line[48];
    int n = snprintf(line, sizeof line, "%ld %ld\n", (long)getpid(), (long)time(NULL));
    if (write(fd, line, (size_t)n) < 0) {}
    close(fd);
    return 1;
}

int plat_file_stamp(const char *path, uint64_t *ms, uint64_t *size) {
    struct stat st;
    if (ms) *ms = 0;
    if (size) *size = 0;
    if (!path || stat(path, &st)) return 0;
    if (ms) *ms = (uint64_t)st.st_mtim.tv_sec * 1000u + (uint64_t)st.st_mtim.tv_nsec / 1000000u;
    if (size) *size = (uint64_t)st.st_size;
    return 1;
}
