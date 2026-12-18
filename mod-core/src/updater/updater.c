// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/updater.c).
// <id>-updater(.exe): the mod's own updater, for Windows and Linux (where <id>-updater.sh only starts it). It
// ships inside the mod's folder and runs OUTSIDE the game: the mod (online/update.c) found a newer release, the
// player chose Update, the mod started this program and the game closed.
//
//   <id>-updater --version X.Y.Z [--tag TAG] [--source DIR|https://...] [--mod-dir DIR] [--game-dir DIR]
//                 [--wait-pid PID] [--wait-seconds N] [--keep-runtime] [--restart] [--live] [--quiet]
//   <id>-updater --rollback [--mod-dir DIR] [--game-dir DIR] [--wait-seconds N] [--restart] [--quiet]
//   <id>-updater --verify-sums SHA256SUMS SHA256SUMS.sig X.Y.Z        (checks a signed list, changes nothing)
//   <id>-updater --verify-sums SHA256SUMS X.Y.Z                       (the same for a product without a release key)
//
// The mod's folder is this program's own unless --mod-dir says so; the game's folder is two above it (<game>/mods/
// <mod>), so a portable install is updated where it stands. Everything this program writes besides the install's own
// files is in <game>/.<id>-update/ (the same volume: every swap is a rename).
//
// What it does, in this order, and what it never does:
//   1. gets SHA256SUMS, SHA256SUMS.sig and <id>-mod-<version>.zip of the release (from GitHub, or from a folder
//      that already holds them) into .<id>-update/stage/;
//   2. VERIFIES before anything else is touched: the Ed25519 signature of SHA256SUMS by the release key built into
//      this program (no option, variable or file replaces the key), that the list is for exactly <version>, the
//      zip's SHA-256 against the list, then the zip itself (safe names, CRC of every file, mod.json's version).
//      A product without a release key (NPLN_RELEASE_KEY, product.h) has no SHA256SUMS.sig: this program then asks
//      for none and checks everything else the same, so the list says the package arrived whole, not who made it:
//      that rests on where it came from (GitHub, over https);
//   3. replaces the mod's files and nothing else: the runtime is never touched (--keep-runtime is taken and means
//      nothing);
//   4. waits until the game is gone: --wait-pid, then no program running from a folder below the game's (mods/ apart: the
//      runtime has no fixed name). It never swaps a file
//      while the game runs; after --wait-seconds it gives up with nothing changed. With --live (the mod's Update from
//      the runtime's start screen, which cannot end its own process) an update of the mod's own files alone does not
//      wait: a file the running process holds is renamed away (Windows lets a loaded library be renamed, never
//      deleted), the new one takes its name, and the next process (the next Play: a new one) loads it.;
//   5. swaps file by file: the old file is moved into .<id>-update/backup/, the new one moved in, each step
//      written to backup/manifest.txt first. Any failure puts every file back (so does the next start after a
//      crash in the middle). The backup of the last update is kept: --rollback puts it back;
//   6. with --restart, starts the program --wait-pid named again, with its command line, whether or not the update
//      went in.
// The release's files come from GitHub, or, with <ENV>_UPDATE_API set (the variable online/update.c reads the list
// from), from <api>/repos/<repo>/releases/download/<tag>/: over https, or over plain http when the host is this PC
// (127.0.0.1, localhost: the tests, a trial). The signature is checked all the same. A test build (UPDATER_TEST_KEY,
// UPDATER_TESTING) opens no window with <ENV>_UPDATER_QUIET set.
// The outcome is also written to .<id>-update/result.txt ("code=N", "version=X.Y.Z", "message=..."), which the mod
// reads after a --live start (it shows no window then: --quiet). Before that folder can be used (no game two folders above,
// a game folder this user cannot write) it goes to updater-result.txt in the mod's own folder, which the mod reads too.
// Exit: 0 updated (or nothing to do), 1 bad arguments, 2 the release did not verify, 3 the game is still running,
// 4 the swap failed and everything was put back, 5 it failed and could NOT all be put back, 6 anything else
// (download, disk, another updater running). The log is .<id>-update/updater.log.
//
#ifndef _WIN32
#define _FILE_OFFSET_BITS 64
#define _DEFAULT_SOURCE
#endif
#include "../product.h"
#include "upd_crypto.h"
#include "upd_semver.h"
#include "upd_zip.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <cpuid.h>

#ifdef _WIN32
#include <windows.h>
#include <shellapi.h>
#include <tlhelp32.h>
#include <winhttp.h>
#define PLATFORM "windows-x64"
#else
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/stat.h>
#include <unistd.h>
#define PLATFORM "linux-x64"
#endif

// The public release keys ("kid:base64url"). The private half never
// leaves the release machine. A test build adds the tests' own key; a shipped build has no way to add one.
static const char *const kKeys[] = {
    // the build gives the product's public key (the updater's own flag, else the product's: product.h); with none
    // at all the product's releases are not signed (releases_signed)
#ifdef UPDATER_RELEASE_KEY
    UPDATER_RELEASE_KEY,
#else
    NPLN_RELEASE_KEY,
#endif
#ifdef UPDATER_TEST_KEY
    UPDATER_TEST_KEY,
#endif
};
enum { N_KEYS = sizeof kKeys / sizeof kKeys[0] };
#if defined(UPDATER_TEST_KEY) && !defined(UPDATER_TESTING)
#define UPDATER_TESTING 1   // what a test may ask of this program: a step that fails, no window
#endif

// 1 when this program was built with a key: a release then needs SHA256SUMS.sig, and that key's signature in it.
static int releases_signed(void) {
    for (int i = 0; i < N_KEYS; i++)
        if (kKeys[i] && kKeys[i][0]) return 1;
    return 0;
}

#define RELEASES "https://github.com/" NPLN_PRODUCT_REPO "/releases/download"
#define WORK_DIR "." NPLN_PRODUCT_ID "-update"
enum { PATH_CAP = 1024, MAX_DOWNLOAD_MB = 2048 };
enum { EXIT_OK, EXIT_USAGE, EXIT_VERIFY, EXIT_RUNNING, EXIT_ROLLED_BACK, EXIT_INCOMPLETE, EXIT_OTHER };

typedef char Path[PATH_CAP];
static struct {
    Path mod, game, work, source;
    char version[UPD_SEMVER_TEXT], tag[64];
    unsigned long wait_pid;
    int wait_seconds, keep_runtime, restart, quiet, rollback, live, relaunch;
    FILE *log;
} C;

static void ui_status(const char *text);
static void ui_pump(void);

// ---- the log
static void logf_(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void logf_(const char *fmt, ...) {
    char line[1600];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    time_t now = time(NULL);
    struct tm *t = gmtime(&now);
    char stamp[32] = "";
    if (t) strftime(stamp, sizeof stamp, "%Y-%m-%dT%H:%M:%SZ", t);
    if (C.log) fprintf(C.log, "%s %s\n", stamp, line), fflush(C.log);
    fprintf(stderr, NPLN_PRODUCT_ID "-updater: %s\n", line);
}

static int join(char *out, const char *a, const char *b) {
    size_t n = strlen(a);
    int sep = n && a[n - 1] != '/' && a[n - 1] != '\\';
    return snprintf(out, PATH_CAP, "%s%s%s", a, sep ? "/" : "", b) < PATH_CAP;
}

// ---- the release host
// url is plain http to this PC itself: the one place a release's files may come from without TLS.
static int upd_rt_loopback_http(const char *url) {
    static const char *const hosts[] = {"http://127.0.0.1", "http://localhost", "http://[::1]"};
    if (strchr(url, '@')) return 0;
    for (size_t i = 0; i < sizeof hosts / sizeof hosts[0]; i++) {
        size_t n = strlen(hosts[i]);
        if (!strncmp(url, hosts[i], n) && (url[n] == ':' || url[n] == '/' || !url[n])) return 1;
    }
    return 0;
}

// <ENV>_UPDATE_API into C.source (see the top). upd_rt_api_refused when it names a host this program does not ask.
static int upd_rt_api_refused;
static void upd_rt_source_from_env(void) {
    const char *api = getenv(NPLN_PRODUCT_ENV "_UPDATE_API");
    if (!api || !api[0]) return;
    size_t n = strlen(api);
    while (n && api[n - 1] == '/') n--;
    if (n > 300 || (strncmp(api, "https://", 8) && !upd_rt_loopback_http(api))) {
        upd_rt_api_refused = 1;
        return;
    }
    snprintf(C.source, PATH_CAP, "%.*s/repos/" NPLN_PRODUCT_REPO "/releases/download/%s", (int)n, api, C.tag);
}

// ---- the system
#ifdef _WIN32
static wchar_t *wide(const char *utf8, wchar_t *buf) {
    if (!MultiByteToWideChar(CP_UTF8, 0, utf8, -1, buf, PATH_CAP)) buf[0] = 0;
    for (wchar_t *p = buf; *p; p++)
        if (*p == L'/') *p = L'\\';
    return buf;
}
static FILE *x_fopen(const char *path, const char *mode) {
    wchar_t w[PATH_CAP], m[8];
    MultiByteToWideChar(CP_UTF8, 0, mode, -1, m, 8);
    return _wfopen(wide(path, w), m);
}
static int x_kind(const char *path) {   // 0 none, 1 file, 2 folder
    wchar_t w[PATH_CAP];
    DWORD a = GetFileAttributesW(wide(path, w));
    return a == INVALID_FILE_ATTRIBUTES ? 0 : a & FILE_ATTRIBUTE_DIRECTORY ? 2 : 1;
}
static int x_mkdir(const char *path) {
    wchar_t w[PATH_CAP];
    return CreateDirectoryW(wide(path, w), NULL) || GetLastError() == ERROR_ALREADY_EXISTS;
}
static int x_rename(const char *from, const char *to) {   // never over an existing file
    wchar_t a[PATH_CAP], b[PATH_CAP];
    return MoveFileExW(wide(from, a), wide(to, b), 0) != 0;
}
static int x_remove(const char *path) {
    wchar_t w[PATH_CAP];
    wide(path, w);
    SetFileAttributesW(w, FILE_ATTRIBUTE_NORMAL);
    return DeleteFileW(w) || GetLastError() == ERROR_FILE_NOT_FOUND || GetLastError() == ERROR_PATH_NOT_FOUND;
}
static void x_rmdir(const char *path) {
    wchar_t w[PATH_CAP];
    RemoveDirectoryW(wide(path, w));
}
typedef void (*ListFn)(const char *rel, int is_dir, void *arg);
// Every file and folder under root/rel, a folder after what it holds.
static void x_list(const char *root, const char *rel, ListFn fn, void *arg) {
    Path dir, pattern, child;
    wchar_t w[PATH_CAP];
    if (!join(dir, root, rel) || !join(pattern, dir, "*")) return;
    WIN32_FIND_DATAW fd;
    HANDLE h = FindFirstFileW(wide(pattern, w), &fd);
    if (h == INVALID_HANDLE_VALUE) return;
    do {
        char name[PATH_CAP];
        if (!wcscmp(fd.cFileName, L".") || !wcscmp(fd.cFileName, L"..")) continue;
        if (!WideCharToMultiByte(CP_UTF8, 0, fd.cFileName, -1, name, sizeof name, NULL, NULL)) continue;
        if (rel[0] ? !join(child, rel, name) : snprintf(child, PATH_CAP, "%s", name) >= PATH_CAP) continue;
        int is_dir = (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) && !(fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT);
        if (is_dir) x_list(root, child, fn, arg);
        fn(child, is_dir, arg);
    } while (FindNextFileW(h, &fd));
    FindClose(h);
}
static unsigned long x_pid(void) { return GetCurrentProcessId(); }
static int x_pid_alive(unsigned long pid) {
    HANDLE h = OpenProcess(SYNCHRONIZE, FALSE, pid);
    if (!h) return GetLastError() == ERROR_ACCESS_DENIED;   // there, but not ours to ask
    int alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
    CloseHandle(h);
    return alive;
}
static void x_sleep(int ms) { Sleep((DWORD)ms); }
static int x_self_dir(char *out) {
    wchar_t w[PATH_CAP];
    DWORD n = GetModuleFileNameW(NULL, w, PATH_CAP);
    if (!n || n >= PATH_CAP) return 0;
    wchar_t *slash = wcsrchr(w, L'\\');
    if (!slash) return 0;
    *slash = 0;
    return WideCharToMultiByte(CP_UTF8, 0, w, -1, out, PATH_CAP, NULL, NULL) != 0;
}
static int x_lock(const char *path) {   // 1 when this process made the file
    wchar_t w[PATH_CAP];
    HANDLE h = CreateFileW(wide(path, w), GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) return 0;
    char text[32];
    DWORD done, n = (DWORD)snprintf(text, sizeof text, "%lu\n", x_pid());
    WriteFile(h, text, n, &done, NULL);
    CloseHandle(h);
    return 1;
}
static void x_mode(const char *path, uint32_t mode) { (void)path, (void)mode; }

static void ui_progress(uint64_t got, uint64_t total);
// url (https only) into dest, through dest.part. 1 on success.
static int x_download(const char *url, const char *dest, uint64_t max, char *why, size_t cap) {
    wchar_t wurl[2048], host[256], path[1800];
    Path part;
    URL_COMPONENTS u = {.dwStructSize = sizeof u, .lpszHostName = host, .dwHostNameLength = 256, .lpszUrlPath = path, .dwUrlPathLength = 1800};
    const int plain = upd_rt_loopback_http(url);   // this PC's own release host, without TLS or a proxy
    if (!MultiByteToWideChar(CP_UTF8, 0, url, -1, wurl, 2048) || !WinHttpCrackUrl(wurl, 0, 0, &u) ||
        (u.nScheme != INTERNET_SCHEME_HTTPS && !(plain && u.nScheme == INTERNET_SCHEME_HTTP)))
        return snprintf(why, cap, "not an https address: %s", url), 0;
    if (snprintf(part, PATH_CAP, "%s.part", dest) >= PATH_CAP) return snprintf(why, cap, "path too long"), 0;
    HINTERNET s = WinHttpOpen(L"" NPLN_PRODUCT_ID L"-updater", plain ? WINHTTP_ACCESS_TYPE_NO_PROXY : WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    if (!s) s = WinHttpOpen(L"" NPLN_PRODUCT_ID L"-updater", WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    HINTERNET c = NULL, r = NULL;
    FILE *f = NULL;
    int ok = 0;
    snprintf(why, cap, "no connection (error %lu)", GetLastError());
    if (!s) goto out;
    WinHttpSetTimeouts(s, 30000, 30000, 30000, 60000);
    c = WinHttpConnect(s, host, u.nPort, 0);
    r = c ? WinHttpOpenRequest(c, L"GET", path, NULL, WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES, plain ? 0 : WINHTTP_FLAG_SECURE) : NULL;
    if (!r || !WinHttpSendRequest(r, WINHTTP_NO_ADDITIONAL_HEADERS, 0, WINHTTP_NO_REQUEST_DATA, 0, 0, 0) || !WinHttpReceiveResponse(r, NULL)) {
        snprintf(why, cap, "no answer from %ls (error %lu)", host, GetLastError());
        goto out;
    }
    DWORD status = 0, size = sizeof status, length = 0;
    WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_HEADER_NAME_BY_INDEX, &status, &size, WINHTTP_NO_HEADER_INDEX);
    if (status != 200) {
        snprintf(why, cap, "HTTP %lu for %s", status, url);
        goto out;
    }
    size = sizeof length;
    if (!WinHttpQueryHeaders(r, WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_HEADER_NAME_BY_INDEX, &length, &size, WINHTTP_NO_HEADER_INDEX))
        length = 0;
    if (!(f = x_fopen(part, "wb"))) {
        snprintf(why, cap, "cannot write %s", part);
        goto out;
    }
    static uint8_t buf[1 << 16];
    uint64_t got = 0;
    for (;;) {
        DWORD n = 0;
        if (!WinHttpReadData(r, buf, sizeof buf, &n)) {
            snprintf(why, cap, "the download stopped (error %lu)", GetLastError());
            goto out;
        }
        if (!n) break;
        got += n;
        if (got > max || fwrite(buf, 1, n, f) != n) {
            snprintf(why, cap, "%s", got > max ? "the download is larger than it may be" : "the disk is full");
            goto out;
        }
        ui_progress(got, length);
    }
    if (length && got != length) {
        snprintf(why, cap, "the connection closed early");
        goto out;
    }
    ok = 1;
out:
    if (f) fclose(f);
    if (r) WinHttpCloseHandle(r);
    if (c) WinHttpCloseHandle(c);
    if (s) WinHttpCloseHandle(s);
    if (ok) {
        x_remove(dest);
        ok = x_rename(part, dest);
        if (!ok) snprintf(why, cap, "cannot write %s", dest);
    }
    return ok;
}

// A small window that says what is going on: the game is closed and nothing else would show for the minutes a
// large download takes.
static HWND g_window, g_label;
static char g_status[300];
static void ui_pump(void) {
    MSG m;
    while (g_window && PeekMessageW(&m, NULL, 0, 0, PM_REMOVE)) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
}
static void ui_show(const char *text) {
    wchar_t w[400];
    if (!g_label || !MultiByteToWideChar(CP_UTF8, 0, text, -1, w, 400)) return;
    SetWindowTextW(g_label, w);
    ui_pump();
}
static void ui_status(const char *text) {
    snprintf(g_status, sizeof g_status, "%s", text);
    ui_show(text);
}
static void ui_progress(uint64_t got, uint64_t total) {
    static DWORD last;
    DWORD now = GetTickCount();
    if (now - last < 200) return;
    last = now;
    char line[400];
    if (total) snprintf(line, sizeof line, "%s  %u of %u MB", g_status, (unsigned)(got >> 20), (unsigned)(total >> 20));
    else snprintf(line, sizeof line, "%s  %u MB", g_status, (unsigned)(got >> 20));
    ui_show(line);
}
static void ui_open(void) {
    if (C.quiet) return;
    WNDCLASSW wc = {.lpfnWndProc = DefWindowProcW, .hInstance = GetModuleHandleW(NULL), .lpszClassName = L"" NPLN_PRODUCT_NAME L"Updater",
                    .hbrBackground = (HBRUSH)(COLOR_BTNFACE + 1), .hCursor = LoadCursorW(NULL, (LPCWSTR)IDC_ARROW)};
    RegisterClassW(&wc);
    int w = 520, h = 130;
    g_window = CreateWindowExW(WS_EX_TOPMOST, wc.lpszClassName, L"" NPLN_PRODUCT_NAME L" update", WS_POPUP | WS_CAPTION | WS_VISIBLE,
                               (GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2, w, h, NULL, NULL, wc.hInstance, NULL);
    if (!g_window) return;
    g_label = CreateWindowExW(0, L"STATIC", L"", WS_CHILD | WS_VISIBLE, 16, 20, w - 40, h - 70, g_window, NULL, wc.hInstance, NULL);
    if (g_label) SendMessageW(g_label, WM_SETFONT, (WPARAM)GetStockObject(DEFAULT_GUI_FONT), TRUE);
    ui_pump();
}
static void ui_close(const char *problem) {
    if (g_window) DestroyWindow(g_window);
    g_window = g_label = NULL;
    wchar_t w[1200];
    if (problem && !C.quiet && MultiByteToWideChar(CP_UTF8, 0, problem, -1, w, 1200))
        MessageBoxW(NULL, w, L"" NPLN_PRODUCT_NAME L" update", MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
}
#else
static FILE *x_fopen(const char *path, const char *mode) { return fopen(path, mode); }
static int x_kind(const char *path) {
    struct stat st;
    return lstat(path, &st) ? 0 : S_ISDIR(st.st_mode) ? 2 : 1;
}
static int x_mkdir(const char *path) { return !mkdir(path, 0755) || errno == EEXIST; }
static int x_rename(const char *from, const char *to) { return !x_kind(to) && !rename(from, to); }
static int x_remove(const char *path) { return !unlink(path) || errno == ENOENT; }
static void x_rmdir(const char *path) { rmdir(path); }
typedef void (*ListFn)(const char *rel, int is_dir, void *arg);
static void x_list(const char *root, const char *rel, ListFn fn, void *arg) {
    Path dir, child, full;
    if (!join(dir, root, rel)) return;
    DIR *d = opendir(dir);
    if (!d) return;
    for (struct dirent *e; (e = readdir(d));) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        if (rel[0] ? !join(child, rel, e->d_name) : snprintf(child, PATH_CAP, "%s", e->d_name) >= PATH_CAP) continue;
        if (!join(full, root, child)) continue;
        int is_dir = x_kind(full) == 2;
        if (is_dir) x_list(root, child, fn, arg);
        fn(child, is_dir, arg);
    }
    closedir(d);
}
static unsigned long x_pid(void) { return (unsigned long)getpid(); }
static int x_pid_alive(unsigned long pid) { return !kill((pid_t)pid, 0) || errno == EPERM; }
static void x_sleep(int ms) { usleep((useconds_t)ms * 1000); }
static int x_self_dir(char *out) {
    ssize_t n = readlink("/proc/self/exe", out, PATH_CAP - 1);
    if (n <= 0) return 0;
    out[n] = 0;
    char *slash = strrchr(out, '/');
    if (!slash) return 0;
    *slash = 0;
    return 1;
}
static int x_lock(const char *path) {
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0644);
    if (fd < 0) return 0;
    char text[32];
    int n = snprintf(text, sizeof text, "%lu\n", x_pid());
    if (write(fd, text, (size_t)n) != n) n = 0;
    close(fd);
    return 1;
}
static void x_mode(const char *path, uint32_t mode) {
    if (mode & 0777) chmod(path, mode & 0777);
}
// Linux ships this program too, so it downloads: with curl, as that
// script does. https, or plain http to this PC (sf_loopback_http).
#include <sys/wait.h>
static int x_download(const char *url, const char *dest, uint64_t max, char *why, size_t cap) {
    Path part;
    char limit[32];
    const int plain = upd_rt_loopback_http(url);
    if (strncmp(url, "https://", 8) && !plain) return snprintf(why, cap, "not an https address: %s", url), 0;
    if (snprintf(part, PATH_CAP, "%s.part", dest) >= PATH_CAP) return snprintf(why, cap, "path too long"), 0;
    snprintf(limit, sizeof limit, "%llu", (unsigned long long)max);
    pid_t pid = fork();
    if (pid < 0) return snprintf(why, cap, "curl could not be started"), 0;
    if (pid == 0) {
        execlp("curl", "curl", "-fsSL", "--proto", plain ? "=http" : "=https", "--proto-redir", plain ? "=http" : "=https",
               "--connect-timeout", "30", "--max-filesize", limit, "-A", NPLN_PRODUCT_ID "-updater", "-o", part, url, (char *)NULL);
        _exit(127);
    }
    int status = 0;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status)) {
        x_remove(part);
        if (WIFEXITED(status) && WEXITSTATUS(status) == 127) return snprintf(why, cap, "curl is not installed"), 0;
        return snprintf(why, cap, "curl failed (%d) for %s", WIFEXITED(status) ? WEXITSTATUS(status) : -1, url), 0;
    }
    struct stat st;
    if (stat(part, &st) || (uint64_t)st.st_size > max) {
        x_remove(part);
        return snprintf(why, cap, "the download is larger than it may be"), 0;
    }
    x_remove(dest);
    if (!x_rename(part, dest)) return snprintf(why, cap, "cannot write %s", dest), 0;
    return 1;
}
static void ui_pump(void) {}
static void ui_status(const char *text) { (void)text; }
static void ui_open(void) {}
static void ui_close(const char *problem) { (void)problem; }
#endif

// ---- the game's processes
// A runtime is a program in a folder below the game's (recomp/build/full/recomp_main*): not the launcher, which is
// beside mods/, and nothing under mods/ (this program).
#ifdef _WIN32
#include <winternl.h>
static int upd_rt_game_prefix(wchar_t *out) {   // the game's folder as the system spells it, a separator at its end
    wchar_t w[PATH_CAP], full[PATH_CAP];
    DWORD n = GetFullPathNameW(wide(C.game, w), PATH_CAP, full, NULL);
    if (!n || n >= PATH_CAP - 2) return 0;
    if (GetLongPathNameW(full, w, PATH_CAP) - 1 < PATH_CAP - 2) wcscpy(full, w);
    n = (DWORD)wcslen(full);
    if (full[n - 1] != L'\\') full[n++] = L'\\', full[n] = 0;
    wcscpy(out, full);
    return 1;
}
static int upd_rt_is_runtime(const wchar_t *image, const wchar_t *prefix) {
    size_t n = wcslen(prefix);
    if (_wcsnicmp(image, prefix, n)) return 0;
    return wcschr(image + n, L'\\') && _wcsnicmp(image + n, L"mods\\", 5);
}
static int upd_rt_game_running(void) {
    wchar_t prefix[PATH_CAP], image[PATH_CAP], w[PATH_CAP];
    if (!upd_rt_game_prefix(prefix)) return 0;
    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) return 0;
    PROCESSENTRY32W pe = {.dwSize = sizeof pe};
    int running = 0;
    for (BOOL ok = Process32FirstW(snap, &pe); ok && !running; ok = Process32NextW(snap, &pe)) {
        if (pe.th32ProcessID == GetCurrentProcessId()) continue;
        HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pe.th32ProcessID);
        DWORD n = PATH_CAP;
        if (!h) continue;   // not this player's: no game of this folder
        if (QueryFullProcessImageNameW(h, 0, image, &n) && WaitForSingleObject(h, 0) == WAIT_TIMEOUT) {
            if (GetLongPathNameW(image, w, PATH_CAP) - 1 < PATH_CAP - 1) wcscpy(image, w);
            running = upd_rt_is_runtime(image, prefix);
        }
        CloseHandle(h);
    }
    CloseHandle(snap);
    return running;
}
// The game that started this program (--wait-pid), while it still runs: its program and its command line, for
// --restart. Only a runtime of this game's folder is ever started again.
static wchar_t upd_rt_exe[PATH_CAP], *upd_rt_cmd;
static void upd_rt_remember_game(void) {
    wchar_t prefix[PATH_CAP], w[PATH_CAP];
    if (!C.restart || !C.wait_pid || !upd_rt_game_prefix(prefix)) return;
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, (DWORD)C.wait_pid);
    if (!h) return;
    DWORD n = PATH_CAP;
    if (QueryFullProcessImageNameW(h, 0, upd_rt_exe, &n)) {
        if (GetLongPathNameW(upd_rt_exe, w, PATH_CAP) - 1 < PATH_CAP - 1) wcscpy(upd_rt_exe, w);
        if (!upd_rt_is_runtime(upd_rt_exe, prefix)) upd_rt_exe[0] = 0;
    } else {
        upd_rt_exe[0] = 0;
    }
    ULONG len = 0;
    NtQueryInformationProcess(h, (PROCESSINFOCLASS)60, NULL, 0, &len);   // ProcessCommandLineInformation
    UNICODE_STRING *u = upd_rt_exe[0] && len ? malloc(len) : NULL;
    if (u && NtQueryInformationProcess(h, (PROCESSINFOCLASS)60, u, len, &len) >= 0 && u->Buffer && u->Length &&
        (upd_rt_cmd = calloc(u->Length / sizeof(wchar_t) + 1, sizeof(wchar_t))))
        memcpy(upd_rt_cmd, u->Buffer, u->Length);
    free(u);
    CloseHandle(h);
    if (upd_rt_exe[0]) logf_("the game to start again: %ls", upd_rt_cmd ? upd_rt_cmd : upd_rt_exe);
}
static void upd_rt_restart(void) {
    wchar_t dir[PATH_CAP], plain[PATH_CAP + 4];
    if (!upd_rt_exe[0]) {
        logf_("the game is not started again: --wait-pid named no running program of this game's folder");
        return;
    }
    wcscpy(dir, upd_rt_exe);
    wchar_t *slash = wcsrchr(dir, L'\\');
    if (slash) *slash = 0;
    _snwprintf(plain, PATH_CAP + 4, L"\"%ls\"", upd_rt_exe);
    STARTUPINFOW si = {.cb = sizeof si};
    PROCESS_INFORMATION pi;
    if (!CreateProcessW(upd_rt_exe, upd_rt_cmd ? upd_rt_cmd : plain, NULL, NULL, FALSE, CREATE_NEW_PROCESS_GROUP, NULL, dir, &si, &pi)) {
        logf_("could not start %ls (error %lu)", upd_rt_exe, GetLastError());
        return;
    }
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    logf_("started %ls", upd_rt_exe);
}
#else
static int upd_rt_game_prefix(char *out) {
    Path real;
    if (!realpath(C.game, real)) return 0;
    return snprintf(out, PATH_CAP, "%s/", real) < PATH_CAP;
}
static int upd_rt_is_runtime(const char *image, const char *prefix) {
    size_t n = strlen(prefix);
    if (strncmp(image, prefix, n)) return 0;
    return strchr(image + n, '/') && strncmp(image + n, "mods/", 5);
}
static int upd_rt_game_running(void) {
    Path prefix, link, image;
    if (!upd_rt_game_prefix(prefix)) return 0;
    DIR *d = opendir("/proc");
    if (!d) return 0;
    int running = 0;
    for (struct dirent *e; !running && (e = readdir(d));) {
        if (e->d_name[0] < '0' || e->d_name[0] > '9' || strtoul(e->d_name, NULL, 10) == x_pid()) continue;
        snprintf(link, PATH_CAP, "/proc/%.32s/exe", e->d_name);
        ssize_t n = readlink(link, image, PATH_CAP - 1);
        if (n <= 0) continue;
        image[n] = 0;
        running = upd_rt_is_runtime(image, prefix);
    }
    closedir(d);
    return running;
}
static uint8_t *x_read(const char *path, size_t *n, size_t max);
static Path upd_rt_exe, upd_rt_cwd;
static char *upd_rt_cmd;
static size_t upd_rt_cmd_n;
static void upd_rt_remember_game(void) {
    Path prefix, link;
    if (!C.restart || !C.wait_pid || !upd_rt_game_prefix(prefix)) return;
    snprintf(link, PATH_CAP, "/proc/%lu/exe", C.wait_pid);
    ssize_t n = readlink(link, upd_rt_exe, PATH_CAP - 1);
    upd_rt_exe[n > 0 ? n : 0] = 0;
    if (!upd_rt_is_runtime(upd_rt_exe, prefix)) upd_rt_exe[0] = 0;
    snprintf(link, PATH_CAP, "/proc/%lu/cwd", C.wait_pid);
    n = readlink(link, upd_rt_cwd, PATH_CAP - 1);
    upd_rt_cwd[n > 0 ? n : 0] = 0;
    snprintf(link, PATH_CAP, "/proc/%lu/cmdline", C.wait_pid);
    if (upd_rt_exe[0]) upd_rt_cmd = (char *)x_read(link, &upd_rt_cmd_n, 1 << 20);
    if (upd_rt_exe[0]) logf_("the game to start again: %s", upd_rt_exe);
}
static void upd_rt_restart(void) {
    if (!upd_rt_exe[0]) {
        logf_("the game is not started again: --wait-pid named no running program of this game's folder");
        return;
    }
    size_t words = 0;
    for (size_t i = 0; i < upd_rt_cmd_n; i++) words += !upd_rt_cmd[i];
    char **argv = calloc(words + 2, sizeof *argv);
    if (!argv) return;
    size_t k = 0;
    for (size_t i = 0; upd_rt_cmd && i < upd_rt_cmd_n && k < words; i += strlen(upd_rt_cmd + i) + 1) argv[k++] = upd_rt_cmd + i;
    if (!k) argv[k++] = upd_rt_exe;
    pid_t pid = fork();
    if (pid == 0) {
        if (fork() == 0) {
            setsid();
            if (!upd_rt_cwd[0] || !chdir(upd_rt_cwd)) execv(upd_rt_exe, argv);
        }
        _exit(0);
    }
    logf_(pid > 0 ? "started %s" : "could not start %s", upd_rt_exe);
    free(argv);
}
#endif

static int x_mkdirs(const char *dir) {   // dir and its missing parents
    Path p;
    if (snprintf(p, PATH_CAP, "%s", dir) >= PATH_CAP) return 0;
    for (char *s = p + 1; *s; s++) {
        if (*s != '/' && *s != '\\') continue;
        if (s[-1] == ':') continue;   // "C:\"
        char c = *s;
        *s = 0;
        x_mkdir(p);
        *s = c;
    }
    x_mkdir(p);
    return x_kind(p) == 2;
}

static int x_mkdirs_for(const char *file) {
    Path p;
    snprintf(p, PATH_CAP, "%s", file);
    char *a = strrchr(p, '/'), *b = strrchr(p, '\\');
    if (b > a) a = b;
    if (!a) return 1;
    *a = 0;
    return x_mkdirs(p);
}

static void rm_one(const char *rel, int is_dir, void *arg) {
    Path p;
    if (!join(p, arg, rel)) return;
    if (is_dir) x_rmdir(p);
    else x_remove(p);
}
static void x_rmtree(const char *dir) {
    if (x_kind(dir) != 2) return;
    Path root;
    snprintf(root, PATH_CAP, "%s", dir);
    x_list(root, "", rm_one, root);
    x_rmdir(dir);
}

// The whole file, malloc'd with a NUL after it; NULL when it is not there or longer than max.
static uint8_t *x_read(const char *path, size_t *n, size_t max) {
    FILE *f = x_fopen(path, "rb");
    if (!f) return NULL;
    uint8_t *data = NULL;
    size_t cap = 0, len = 0;
    for (;;) {
        if (len == cap) {
            cap = cap ? cap * 2 : 1 << 16;
            uint8_t *bigger = realloc(data, cap + 1);
            if (!bigger) break;
            data = bigger;
        }
        size_t got = fread(data + len, 1, cap - len, f);
        len += got;
        if (len > max) break;
        if (got == 0) {
            fclose(f);
            data[len] = 0;
            *n = len;
            return data;
        }
    }
    fclose(f);
    free(data);
    return NULL;
}

static int x_write(const char *path, const void *data, size_t n) {
    if (!x_mkdirs_for(path)) return 0;
    FILE *f = x_fopen(path, "wb");
    if (!f) return 0;
    int ok = fwrite(data, 1, n, f) == n;
    return !fclose(f) && ok;
}

static int x_copy(const char *from, const char *to) {
    FILE *in = x_fopen(from, "rb");
    if (!in || !x_mkdirs_for(to)) return in ? fclose(in), 0 : 0;
    FILE *out = x_fopen(to, "wb");
    static uint8_t buf[1 << 16];
    int ok = out != NULL;
    for (size_t n; ok && (n = fread(buf, 1, sizeof buf, in));) ok = fwrite(buf, 1, n, out) == n;
    ok = ok && !ferror(in);
    fclose(in);
    if (out && fclose(out)) ok = 0;
    return ok;
}

static int x_sha256(const char *path, char hex[65]) {
    FILE *f = x_fopen(path, "rb");
    if (!f) return 0;
    static uint8_t buf[1 << 16];
    UpdSha256 s;
    upd_sha256_init(&s);
    for (size_t n; (n = fread(buf, 1, sizeof buf, f));) {
        upd_sha256_update(&s, buf, n);
        ui_pump();
    }
    int ok = !ferror(f);
    fclose(f);
    uint8_t digest[32];
    upd_sha256_final(&s, digest);
    upd_hex(digest, 32, hex);
    return ok;
}

// ---- small readers
static int charset_ok(const char *s, const char *extra) {
    if (!s[0]) return 0;
    for (; *s; s++)
        if (!((*s >= '0' && *s <= '9') || (*s >= 'A' && *s <= 'Z') || (*s >= 'a' && *s <= 'z') || strchr(extra, *s))) return 0;
    return 1;
}

// "version": "..." of a mod.json (the mod's own file: one flat object).
static int mod_json_version(const char *text, char *out, size_t cap) {
    const char *p = strstr(text, "\"version\"");
    if (!p || !(p = strchr(p + 9, ':')) || !(p = strchr(p, '"'))) return 0;
    const char *end = strchr(++p, '"');
    if (!end || (size_t)(end - p) >= cap) return 0;
    memcpy(out, p, (size_t)(end - p));
    out[end - p] = 0;
    return 1;
}

// ---- the plan: what the swap will do, and what it did
typedef struct {
    char op;      // 'R' replaced (the old file is in the backup), 'A' added (there was none), 'D' taken away (in the backup)
    char root;    // 'm' the mod's folder, 'g' the game's
    char *rel;
} Step;
static Step *g_steps;
static int g_nsteps, g_cap;

static int step_add(char op, char root, const char *rel) {
    if (g_nsteps == g_cap) {
        int cap = g_cap ? g_cap * 2 : 256;
        Step *bigger = realloc(g_steps, (size_t)cap * sizeof *bigger);
        if (!bigger) return 0;
        g_steps = bigger, g_cap = cap;
    }
    char *copy = malloc(strlen(rel) + 1);
    if (!copy) return 0;
    strcpy(copy, rel);
    g_steps[g_nsteps++] = (Step){op, root, copy};
    return 1;
}

static int step_paths(const Step *s, char *dest, char *fresh, char *backup) {
    Path sub;
    snprintf(sub, PATH_CAP, "new/%c/%s", s->root, s->rel);
    int ok = join(dest, s->root == 'm' ? C.mod : C.game, s->rel) && join(fresh, C.work, sub);
    snprintf(sub, PATH_CAP, "backup/%c/%s", s->root, s->rel);
    return ok && join(backup, C.work, sub);
}

// A file of the new version for root/rel: nothing when the install has the same bytes, else written under new/ and
// planned. 0 on an error (why).
static int plan_file(char root, const char *rel, const uint8_t *data, size_t n, uint32_t mode, char *why, size_t cap) {
    Step s = {0, root, (char *)(uintptr_t)rel};
    Path dest, fresh, backup;
    if (!step_paths(&s, dest, fresh, backup)) return snprintf(why, cap, "path too long: %s", rel), 0;
    int kind = x_kind(dest);
    if (kind == 2) return snprintf(why, cap, "%s is a folder in the install", rel), 0;
    if (kind == 1) {
        size_t have_n = 0;
        uint8_t *have = x_read(dest, &have_n, n);
        int same = have && have_n == n && !memcmp(have, data, n);
        free(have);
        if (same) return 1;
    }
    if (!x_write(fresh, data, n)) return snprintf(why, cap, "cannot write %s", fresh), 0;
    x_mode(fresh, mode);
    if (!step_add(kind ? 'R' : 'A', root, rel)) return snprintf(why, cap, "out of memory"), 0;
    return 1;
}

// Undoes the first n steps, last first. A step that was written down but not (or half) done is undone as far as it
// went. Returns how many files could not be put back.
static int roll_back(int n) {
    int failed = 0;
    for (int i = n - 1; i >= 0; i--) {
        const Step *s = &g_steps[i];
        Path dest, fresh, backup;
        if (!step_paths(s, dest, fresh, backup)) continue;
        if (s->op == 'A') {
            if (x_kind(dest) == 1 && !x_remove(dest)) failed++, logf_("rollback: cannot remove %s", dest);
            continue;
        }
        if (x_kind(backup) != 1) continue;   // the old file never left
        if ((x_kind(dest) && !x_remove(dest)) || !x_rename(backup, dest)) failed++, logf_("rollback: cannot put back %s", dest);
    }
    return failed;
}

static int manifest_path(char *out) { return join(out, C.work, "backup/manifest.txt"); }

// The steps of a manifest into the plan. 1 when it ends with "done" (a finished update's backup), 0 when the swap
// it describes was cut short, -1 when there is none.
static int manifest_load(void) {
    Path path;
    size_t n = 0;
    manifest_path(path);
    char *text = (char *)x_read(path, &n, 64 << 20);
    if (!text) return -1;
    int done = 0;
    for (char *line = text, *next; line && *line; line = next) {
        next = strchr(line, '\n');
        if (next) *next++ = 0;
        size_t len = strlen(line);
        if (len && line[len - 1] == '\r') line[--len] = 0;
        if (!strcmp(line, "done")) done = 1;
        else if (len > 4 && strchr("RAD", line[0]) && line[1] == ' ' && (line[2] == 'm' || line[2] == 'g') && line[3] == ' ' &&
                 upd_zip_name_ok(line + 4))
            step_add(line[0], line[2], line + 4);
    }
    free(text);
    return done;
}

static void manifest_retire(const char *suffix) {
    Path path, to;
    manifest_path(path);
    snprintf(to, PATH_CAP, "%s.%s", path, suffix);
    x_remove(to);
    x_rename(path, to);
}

// Moves the old files out and the new ones in. EXIT_OK, or after putting everything back EXIT_ROLLED_BACK, or
// EXIT_INCOMPLETE.
static int swap(const char *from_version) {
    Path path, dest, fresh, backup;
    manifest_path(path);
    if (!x_mkdirs_for(path)) return logf_("cannot write %s", path), EXIT_ROLLED_BACK;
    FILE *m = x_fopen(path, "wb");
    if (!m) return logf_("cannot write %s", path), EXIT_ROLLED_BACK;
    fprintf(m, NPLN_PRODUCT_ID "-update 1\nfrom %s\nto %s\n", from_version, C.version);
    long fail_at = -1;
#ifdef UPDATER_TESTING
    if (getenv(NPLN_PRODUCT_ENV "_UPDATER_FAIL_AT")) fail_at = strtol(getenv(NPLN_PRODUCT_ENV "_UPDATER_FAIL_AT"), NULL, 10);   // tests: the disk "fails" at a step
#endif
    int i = 0, ok = 1;
    for (; i < g_nsteps && ok; i++) {
        const Step *s = &g_steps[i];
        ok = step_paths(s, dest, fresh, backup);
        fprintf(m, "%c %c %s\n", s->op, s->root, s->rel);   // written down before it is done
        if (fflush(m)) ok = 0;
        if (ok && i == fail_at) ok = 0, logf_("test: step %d fails", i);
        if (ok && s->op != 'A') ok = x_mkdirs_for(backup) && x_rename(dest, backup);
        if (ok && s->op != 'D') ok = x_mkdirs_for(dest) && x_rename(fresh, dest);
        if (!ok) logf_("swap: step %d failed at %s", i, dest);
        ui_pump();
    }
    if (ok) {
        fprintf(m, "done\n");
        ok = !fclose(m);
        if (ok) return EXIT_OK;
        logf_("swap: the manifest could not be finished");
    } else {
        fclose(m);
    }
    int failed = roll_back(i);
    if (failed) return logf_("ROLLBACK INCOMPLETE: %d files could not be put back; they are in %s/backup", failed, C.work), EXIT_INCOMPLETE;
    manifest_retire("failed");
    logf_("everything was put back: the install is as it was");
    return EXIT_ROLLED_BACK;
}

// Waits for the game to be gone. 1 when it is.
static int wait_for_game(void) {
    time_t until = time(NULL) + C.wait_seconds;
    int said = 0;
    for (;;) {
        int pid_alive = C.wait_pid && x_pid_alive(C.wait_pid);
        if (!pid_alive && !upd_rt_game_running()) {   // any runtime of the game's folder
            if (said) x_sleep(500);   // the files of a process that just ended are let go a moment later
            return 1;
        }
        if (!said) logf_("waiting for the game to close"), ui_status("Close the game to finish the update."), said = 1;
        if (time(NULL) >= until) return 0;
        for (int i = 0; i < 5; i++) x_sleep(50), ui_pump();
    }
}

// name of the release into stage/: copied from the source folder, or downloaded from base/name.
static int fetch(const char *base, const char *name, const char *stage, uint64_t max, char *why, size_t cap) {
    Path from, to;
    char url[1500];
    if (!join(to, stage, name)) return snprintf(why, cap, "path too long"), 0;
    if (!strncmp(base, "https://", 8) || upd_rt_loopback_http(base)) {   // or this PC's release host
        snprintf(url, sizeof url, "%s/%s", base, name);
        logf_("downloading %s", url);
        return x_download(url, to, max, why, cap);
    }
    if (!join(from, base, name) || x_kind(from) != 1) return snprintf(why, cap, "%s is not in %s", name, base), 0;
    if (!x_copy(from, to)) return snprintf(why, cap, "cannot copy %s", name), 0;
    return 1;
}

static Path g_lock_path;
static void unlock(void) {
    if (g_lock_path[0]) x_remove(g_lock_path);
    g_lock_path[0] = 0;
}

// One updater at a time: the lock names its process; one left by an updater that is gone is taken over.
static int lock(void) {
    Path path;
    join(path, C.work, "lock");
    if (!x_lock(path)) {
        size_t n = 0;
        char *text = (char *)x_read(path, &n, 64);
        unsigned long pid = text ? strtoul(text, NULL, 10) : 0;
        free(text);
        if (pid && pid != x_pid() && x_pid_alive(pid)) return 0;
        x_remove(path);
        if (!x_lock(path)) return 0;
    }
    snprintf(g_lock_path, PATH_CAP, "%s", path);
    return 1;
}

static void stale_one(const char *rel, int is_dir, void *arg) {
    const UpdZip *zip = arg;
    char name[PATH_CAP], in_mod[PATH_CAP];
    if (is_dir || snprintf(in_mod, PATH_CAP, "plugin/%s", rel) >= PATH_CAP || snprintf(name, PATH_CAP, NPLN_PRODUCT_ID "/%s", in_mod) >= PATH_CAP) return;
    if (!upd_zip_find(zip, name)) step_add('D', 'm', in_mod);
}

// What the mod reads after it started this program with --live (update.c): the exit code, the version, the problem.
// Without a work folder (no game, a game folder this user cannot write) in the mod's own, as RESULT_FALLBACK.
#define RESULT_FALLBACK "updater-result.txt"
static void write_result(int code, const char *problem) {
    Path path;
    if (!(C.work[0] ? join(path, C.work, "result.txt") : C.mod[0] && join(path, C.mod, RESULT_FALLBACK))) return;
    FILE *f = x_fopen(path, "wb");
    if (!f) return;
    fprintf(f, "code=%d\nversion=%s\nmessage=%s\n", code, C.version, problem ? problem : "");
    fclose(f);
}

static int finish(int code, const char *problem) {
    write_result(code, problem);
    unlock();
    ui_close(problem);
    if (C.restart && C.game[0]) upd_rt_restart();   // the game --wait-pid named
    logf_("exit %d", code);
    if (C.log) fclose(C.log);
    return code;
}

// sig_path NULL: the list of a product without a release key. Each build takes its own kind only: one with a key
// never passes a list without its signature, one without a key cannot say anything of a signature.
static int verify_sums_command(const char *sums_path, const char *sig_path, const char *version) {
    size_t n = 0, sn = 0;
    char why[200] = "";
    char *sums = (char *)x_read(sums_path, &n, UPD_SUMS_MAX), *sig = sig_path ? (char *)x_read(sig_path, &sn, 4096) : NULL;
    int ok = 0;
    if (releases_signed() != (sig_path != NULL))
        snprintf(why, sizeof why, "%s", sig_path ? "this updater has no release key: it checks no signature" : "this updater has a release key: it wants SHA256SUMS.sig");
    else if (sig_path) ok = sums && sig && upd_sums_verify(sums, n, sig, kKeys, N_KEYS, version, why, sizeof why);
    else ok = sums && upd_sums_check(sums, n, version, why, sizeof why);
    printf("%s\n", ok ? "verified" : why[0] ? why : "cannot read the files");
    return ok ? EXIT_OK : EXIT_VERIFY;
}

static int run(void) {
    char why[400] = "", line[900];
    Path stage, path, fresh;
    join(stage, C.work, "stage");
    join(fresh, C.work, "new");

    // an update that was cut short in the middle of its swap (a crash, the power): everything back first
    int before = manifest_load();
    if (before == 0) {
        logf_("an update was interrupted while it swapped files: putting %d files back", g_nsteps);
        if (!wait_for_game()) return finish(EXIT_RUNNING, "The game is still running. " NPLN_PRODUCT_NAME " was not updated.");
        if (roll_back(g_nsteps)) return finish(EXIT_INCOMPLETE, "An interrupted update could not be undone. See ." NPLN_PRODUCT_ID "-update\\updater.log in the game's folder.");
        manifest_retire("failed");
    }
    if (C.rollback) {
        if (before != 1) return logf_("there is no finished update to undo"), finish(EXIT_OTHER, "There is no update to undo.");
        ui_status("Putting the previous version back...");
        if (!wait_for_game()) return finish(EXIT_RUNNING, "The game is still running. Nothing was changed.");
        if (roll_back(g_nsteps)) return finish(EXIT_INCOMPLETE, "The previous version could not be put back completely. See ." NPLN_PRODUCT_ID "-update\\updater.log in the game's folder.");
        manifest_retire("undone");
        logf_("the previous version is back (%d files)", g_nsteps);
        return finish(EXIT_OK, NULL);
    }
    for (int i = 0; i < g_nsteps; i++) free(g_steps[i].rel);
    g_nsteps = 0;

    // ---- 1 and 2: the release's files, verified
    x_rmtree(stage), x_rmtree(fresh);
    if (!x_mkdirs(stage)) return logf_("cannot write %s", stage), finish(EXIT_OTHER, "The update could not be written into the game's folder.");
    char zip_name[96], base[700];
    snprintf(zip_name, sizeof zip_name, NPLN_PRODUCT_ID "-mod-%s.zip", C.version);
    if (C.source[0]) snprintf(base, sizeof base, "%s", C.source);
    else snprintf(base, sizeof base, "%s/%s", RELEASES, C.tag);
    ui_status("Downloading the update...");
    const int with_sig = releases_signed();   // a product without a release key: no SHA256SUMS.sig is asked for
    if (!fetch(base, "SHA256SUMS", stage, UPD_SUMS_MAX, why, sizeof why) || (with_sig && !fetch(base, "SHA256SUMS.sig", stage, 4096, why, sizeof why)) ||
        !fetch(base, zip_name, stage, (uint64_t)MAX_DOWNLOAD_MB << 20, why, sizeof why)) {
        logf_("%s", why);
        snprintf(line, sizeof line, "The update could not be downloaded (%s). " NPLN_PRODUCT_NAME " was not changed.", why);
        return finish(EXIT_OTHER, line);
    }
    ui_status("Checking the update...");
    size_t sums_n = 0, sig_n = 0;
    join(path, stage, "SHA256SUMS");
    char *sums = (char *)x_read(path, &sums_n, UPD_SUMS_MAX);
    join(path, stage, "SHA256SUMS.sig");
    char *sig = with_sig ? (char *)x_read(path, &sig_n, 4096) : NULL;
    char want[65], have[65];
    Path zip_path;
    join(zip_path, stage, zip_name);
    if (with_sig && (!sums || !sig || !upd_sums_verify(sums, sums_n, sig, kKeys, N_KEYS, C.version, why, sizeof why))) {
        logf_("NOT VERIFIED: %s", why[0] ? why : "the signed list cannot be read");
        return finish(EXIT_VERIFY, "The update's signature is not " NPLN_PRODUCT_NAME "'s. Nothing was changed.");
    }
    if (!with_sig && (!sums || !upd_sums_check(sums, sums_n, C.version, why, sizeof why))) {
        logf_("NOT VERIFIED: %s", why[0] ? why : "the list cannot be read");
        return finish(EXIT_VERIFY, "The update's list of files is not this version's. Nothing was changed.");
    }
    if (!upd_sums_find(sums, sums_n, zip_name, want) || !x_sha256(zip_path, have) || strcmp(want, have)) {
        logf_("NOT VERIFIED: %s does not have the hash the %s gives", zip_name, with_sig ? "signed list" : "list");
        return finish(EXIT_VERIFY, with_sig ? "The update's files are not the ones " NPLN_PRODUCT_NAME " signed. Nothing was changed."
                                            : "The update's package is not the one its list names. Nothing was changed.");
    }
    logf_("verified: SHA256SUMS is %s %s, %s is %s", with_sig ? "signed for" : "for", C.version, zip_name, have);

    // what is installed: never an older version over a newer one
    char installed[UPD_SEMVER_TEXT] = "";
    size_t n = 0;
    join(path, C.mod, "mod.json");
    char *text = (char *)x_read(path, &n, 1 << 20);
    if (!text) return logf_("%s: no mod.json, not a mod's folder", C.mod), finish(EXIT_USAGE, "This is not the " NPLN_PRODUCT_NAME " mod's folder.");
    mod_json_version(text, installed, sizeof installed);
    free(text);
    if (upd_semver_older(C.version, installed)) {
        logf_("refused: %s is older than the installed %s", C.version, installed);
        return finish(EXIT_VERIFY, "The update is older than the installed version. Nothing was changed.");
    }

    // ---- the mod's files
    UpdZip zip;
    FILE *f = x_fopen(zip_path, "rb");
    if (!f || !upd_zip_open(&zip, f, why, sizeof why)) {
        logf_("NOT VERIFIED: %s: %s", zip_name, f ? why : "cannot be opened");
        return finish(EXIT_VERIFY, "The update's package is damaged. Nothing was changed.");
    }
    const UpdZipEntry *meta = upd_zip_find(&zip, NPLN_PRODUCT_ID "/mod.json");
    char inside[UPD_SEMVER_TEXT] = "";
    uint8_t *data = meta ? upd_zip_read(&zip, meta, why, sizeof why) : NULL;
    if (data) data[meta->usize] = 0, mod_json_version((char *)data, inside, sizeof inside);
    free(data);
    if (strcmp(inside, C.version)) {
        logf_("NOT VERIFIED: the package's mod.json says \"%s\", not %s", inside, C.version);
        return finish(EXIT_VERIFY, "The update's package is not the version it claims. Nothing was changed.");
    }
    for (int i = 0; i < zip.n; i++) {
        const UpdZipEntry *e = &zip.e[i];
        size_t len = strlen(e->name);
        if (strncmp(e->name, NPLN_PRODUCT_ID "/", sizeof NPLN_PRODUCT_ID "/" - 1)) {
            logf_("NOT VERIFIED: the package holds %s, outside " NPLN_PRODUCT_ID "/", e->name);
            return finish(EXIT_VERIFY, "The update's package is not a mod. Nothing was changed.");
        }
        if (len == sizeof NPLN_PRODUCT_ID "/" - 1 || e->name[len - 1] == '/') continue;
        if (!(data = upd_zip_read(&zip, e, why, sizeof why))) {
            logf_("NOT VERIFIED: %s: %s", e->name, why);
            return finish(EXIT_VERIFY, "The update's package is damaged. Nothing was changed.");
        }
        int ok = plan_file('m', e->name + sizeof NPLN_PRODUCT_ID "/" - 1, data, e->usize, e->mode, why, sizeof why);
        free(data);
        if (!ok) return logf_("%s", why), finish(EXIT_OTHER, "The update could not be written into the game's folder.");
        ui_pump();
    }
    // a library of the old version that the new one no longer has must not stay: the runtime loads every one in plugin/
    Path plugin;
    join(plugin, C.mod, "plugin");
    x_list(plugin, "", stale_one, &zip);
    upd_zip_close(&zip);

    free(sums), free(sig);

    if (g_nsteps == 0) {
        logf_("nothing to do: the install has every file of %s", C.version);
        x_rmtree(stage), x_rmtree(fresh);
        return finish(EXIT_OK, NULL);
    }

    // ---- 4: never while the game runs; with --live, the mod's own files alone at once (the next start loads them)
    int live = C.live;
    for (int i = 0; i < g_nsteps && live; i++) live = g_steps[i].root == 'm';
    if (C.live && !live) logf_("--live: this update also replaces the runtime: it waits for the game to close");
    if (live) {
        logf_("--live: the mod's files are swapped now; the game's next start loads %s", C.version);
    } else if (!wait_for_game()) {
        logf_("the game is still running after %d s: nothing was changed", C.wait_seconds);
        x_rmtree(stage), x_rmtree(fresh);
        return finish(EXIT_RUNNING, "The game is still running. " NPLN_PRODUCT_NAME " was not updated: close the game and choose Update again.");
    }

    // ---- 5: the swap. The backup of the update before this one goes now, not earlier: until here it could be put back
    ui_status("Installing the update...");
    join(path, C.work, "backup");
    x_rmtree(path);
    if (live && x_kind(path)) {
        // a file of the last update's backup is still loaded (an earlier --live update in this run): that backup moves
        // aside whole, and goes at a later update once nothing holds it
        Path old;
        join(old, C.work, "backup.old");
        x_rmtree(old);
        if (!x_kind(old) && x_rename(path, old)) logf_("--live: the last backup is still in use: kept as backup.old");
    }
    logf_("installing %s over %s: %d files", C.version, installed[0] ? installed : "?", g_nsteps);
    int code = swap(installed[0] ? installed : "?");
    x_rmtree(stage), x_rmtree(fresh);
    if (code == EXIT_OK) {
        logf_("updated to %s; the files it replaced are in %s/backup (" NPLN_PRODUCT_ID "-updater --rollback puts them back)", C.version, C.work);
        return finish(EXIT_OK, NULL);
    }
    return finish(code, code == EXIT_INCOMPLETE
                            ? "The update failed and could not be undone completely. The files it replaced are in ." NPLN_PRODUCT_ID "-update\\backup in the game's folder."
                            : "The update could not be installed (a file could not be replaced). Everything was put back.");
}

// --relaunch --wait-pid PID: the update in the runtime's start screen is in place and that start screen closes
// (online/update.c): waits for the process and starts it again as it was started. Nothing is changed here, so no lock
// and no result.txt; a process still there after --wait-seconds: nothing is started.
static int relaunch(void) {
    time_t until = time(NULL) + C.wait_seconds;
    C.restart = 1;
    upd_rt_remember_game();   // while it still runs
    while (x_pid_alive(C.wait_pid)) {
        if (time(NULL) >= until) {
            logf_("--relaunch: process %lu is still there after %d s: nothing is started", C.wait_pid, C.wait_seconds);
            return EXIT_RUNNING;
        }
        x_sleep(100);
    }
    x_sleep(500);   // the files of a process that just ended are let go a moment later
    upd_rt_restart();
    return EXIT_OK;
}

static int usage(void) {
    fprintf(stderr, "usage: " NPLN_PRODUCT_ID "-updater --version X.Y.Z [--tag TAG] [--source DIR|https://...] [--mod-dir DIR] [--game-dir DIR]\n"
                    "                     [--wait-pid PID] [--wait-seconds N] [--keep-runtime] [--restart] [--live] [--quiet]\n"
                    "       " NPLN_PRODUCT_ID "-updater --rollback [--mod-dir DIR] [--game-dir DIR] [--wait-seconds N] [--restart] [--quiet]\n"
                    "       " NPLN_PRODUCT_ID "-updater --verify-sums SHA256SUMS [SHA256SUMS.sig] X.Y.Z\n");
    return EXIT_USAGE;
}

static int updater_main(int argc, char **argv) {
    C.wait_seconds = 900;
#ifdef UPDATER_TESTING
    if (getenv(NPLN_PRODUCT_ENV "_UPDATER_QUIET")) C.quiet = 1;   // no window when online/update.c starts this
#endif
    if (argc == 5 && !strcmp(argv[1], "--verify-sums")) return verify_sums_command(argv[2], argv[3], argv[4]);
    if (argc == 4 && !strcmp(argv[1], "--verify-sums")) return verify_sums_command(argv[2], NULL, argv[3]);
    for (int i = 1; i < argc; i++) {
        const char *a = argv[i], *v = i + 1 < argc ? argv[i + 1] : NULL;
        if (!strcmp(a, "--keep-runtime")) C.keep_runtime = 1;
        else if (!strcmp(a, "--restart")) C.restart = 1;
        else if (!strcmp(a, "--quiet")) C.quiet = 1;
        else if (!strcmp(a, "--rollback")) C.rollback = 1;
        else if (!strcmp(a, "--live")) C.live = 1;
        else if (!strcmp(a, "--relaunch")) C.relaunch = 1;
        else if (!v) return usage();
        else if (!strcmp(a, "--version")) snprintf(C.version, sizeof C.version, "%s", v), i++;
        else if (!strcmp(a, "--tag")) snprintf(C.tag, sizeof C.tag, "%s", v), i++;
        else if (!strcmp(a, "--source")) snprintf(C.source, PATH_CAP, "%s", v), i++;
        else if (!strcmp(a, "--mod-dir")) snprintf(C.mod, PATH_CAP, "%s", v), i++;
        else if (!strcmp(a, "--game-dir")) snprintf(C.game, PATH_CAP, "%s", v), i++;
        else if (!strcmp(a, "--wait-pid")) C.wait_pid = strtoul(v, NULL, 10), i++;
        else if (!strcmp(a, "--wait-seconds")) C.wait_seconds = atoi(v), i++;
        else return usage();
    }
    UpdSemVer version;
    if (C.relaunch && (!C.wait_pid || C.rollback || C.version[0])) return usage();
    if (!C.rollback && !C.relaunch) {
        if (!upd_semver_parse(C.version, &version)) return usage();
        if (!C.tag[0]) snprintf(C.tag, sizeof C.tag, "%s%s", upd_semver_is_rc(&version) ? "alpha-v" : "v", C.version);
        if (!charset_ok(C.tag, "._-")) return usage();
        if (C.source[0] && !strncmp(C.source, "http://", 7)) return usage();   // never a release over plain HTTP
        if (!C.source[0]) upd_rt_source_from_env();   // <ENV>_UPDATE_API's host (https, or this PC's)
    }
    if (!C.mod[0] && !x_self_dir(C.mod)) return usage();
    if (!C.game[0]) {
        Path up;
        if (!join(up, C.mod, "../..")) return usage();
        snprintf(C.game, PATH_CAP, "%s", up);
    }
    Path path;
    join(path, C.game, "mods");   // the folder whose mods/ holds the mod
    if (x_kind(path) != 2) {
        fprintf(stderr, NPLN_PRODUCT_ID "-updater: %s is not the game's folder (no mods folder)\n", C.game);
        C.game[0] = 0;
        write_result(EXIT_USAGE, "The mod is not in the game's mods folder. Nothing was changed.");
        return EXIT_USAGE;
    }
    if (!join(C.work, C.game, WORK_DIR) || !x_mkdirs(C.work)) {
        C.work[0] = 0;
        write_result(EXIT_OTHER, "The update could not be written into the game's folder.");
        return fprintf(stderr, NPLN_PRODUCT_ID "-updater: cannot write into %s\n", C.game), EXIT_OTHER;
    }
    join(path, C.work, "updater.log");
    C.log = x_fopen(path, "ab");
    if (C.relaunch) {
        int code = relaunch();
        if (C.log) fclose(C.log);
        return code;
    }
    logf_(NPLN_PRODUCT_ID "-updater: %s%s, mod %s, game %s", C.rollback ? "rollback" : "to ", C.rollback ? "" : C.version, C.mod, C.game);
    if (!lock()) {
        logf_("another " NPLN_PRODUCT_ID "-updater is at work here");
        write_result(EXIT_OTHER, "Another update is already being installed.");
        if (C.log) fclose(C.log);
        return EXIT_OTHER;
    }
    upd_rt_remember_game();   // while it still runs
    ui_open();
    if (upd_rt_api_refused) {
        logf_(NPLN_PRODUCT_ENV "_UPDATE_API names a release host that is neither https nor this PC");
        return finish(EXIT_OTHER, "The release host in " NPLN_PRODUCT_ENV "_UPDATE_API is not an https address. Nothing was changed.");
    }
    return run();
}

#ifdef _WIN32
int main(void) {
    int argc = 0;
    wchar_t **wargv = CommandLineToArgvW(GetCommandLineW(), &argc);
    char **argv = wargv ? calloc((size_t)argc + 1, sizeof *argv) : NULL;
    if (!argv) return EXIT_OTHER;
    for (int i = 0; i < argc; i++) {
        int n = WideCharToMultiByte(CP_UTF8, 0, wargv[i], -1, NULL, 0, NULL, NULL);
        if (n <= 0 || !(argv[i] = malloc((size_t)n))) return EXIT_OTHER;
        WideCharToMultiByte(CP_UTF8, 0, wargv[i], -1, argv[i], n, NULL, NULL);
    }
    return updater_main(argc, argv);
}
#else
int main(int argc, char **argv) { return updater_main(argc, argv); }
#endif
