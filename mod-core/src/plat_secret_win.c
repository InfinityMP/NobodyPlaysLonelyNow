// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_secret_win.c).
// plat.h's last section on Windows: random bytes (the system's generator), private files replaced in one step, a
// secret protected with the data protection API (DPAPI, crypt32: the blob is the current user's, as any
// DPAPI file), the browser and the clipboard. The plugin build only.
#include "plat.h"

#include <wincrypt.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { PATH_CAP = 1024, SECRET_MAX = 64 * 1024 };

static int to_wide(const char *s, wchar_t *out, int cap) { return MultiByteToWideChar(CP_UTF8, 0, s, -1, out, cap) > 0; }

int plat_random(void *out, size_t n) {
    // bcrypt.dll's system generator, found at run time (the plugin links nothing new for it)
    typedef LONG(WINAPI * GenRandom)(void *, unsigned char *, ULONG, ULONG);
    static GenRandom gen;
    if (!gen) {
        HMODULE lib = LoadLibraryW(L"bcrypt.dll");
        if (lib) gen = (GenRandom)(void *)GetProcAddress(lib, "BCryptGenRandom");
    }
    if (!gen || n > 0x7fffffffu) return 0;
    unsigned char tmp[64];
    for (size_t at = 0; at < n;) {
        size_t k = n - at < sizeof tmp ? n - at : sizeof tmp;
        if (gen(NULL, tmp, (ULONG)k, 2 /* BCRYPT_USE_SYSTEM_PREFERRED_RNG */) != 0) return 0;
        memcpy((unsigned char *)out + at, tmp, k);
        at += k;
    }
    SecureZeroMemory(tmp, sizeof tmp);
    return 1;
}

int plat_mkdirs(const char *dir) {
    wchar_t w[PATH_CAP];
    if (!dir || !dir[0] || !to_wide(dir, w, PATH_CAP)) return 0;
    for (wchar_t *p = w + 1; *p; p++) {
        if (*p != L'\\' && *p != L'/') continue;
        if (p[-1] == L':') continue;   // "C:\"
        wchar_t keep = *p;
        *p = 0;
        CreateDirectoryW(w, NULL);
        *p = keep;
    }
    CreateDirectoryW(w, NULL);
    DWORD attr = GetFileAttributesW(w);
    return attr != INVALID_FILE_ATTRIBUTES && (attr & FILE_ATTRIBUTE_DIRECTORY);
}

int plat_write_private(const char *path, const void *data, size_t n) {
    wchar_t w[PATH_CAP], tmp[PATH_CAP + 8];
    if (!path || !to_wide(path, w, PATH_CAP)) return 0;
    _snwprintf(tmp, PATH_CAP + 8, L"%ls.tmp", w);
    tmp[PATH_CAP + 7] = 0;
    HANDLE h = CreateFileW(tmp, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) return 0;
    int ok = 1;
    for (size_t at = 0; ok && at < n;) {
        DWORD k = 0, want = n - at > 0x100000 ? 0x100000 : (DWORD)(n - at);
        ok = WriteFile(h, (const char *)data + at, want, &k, NULL) && k;
        at += k;
    }
    ok = ok && FlushFileBuffers(h);   // on the disk before it takes the old file's place
    CloseHandle(h);
    ok = ok && MoveFileExW(tmp, w, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH);
    if (!ok) DeleteFileW(tmp);
    return ok;
}

int plat_remove(const char *path) {
    wchar_t w[PATH_CAP];
    if (!path || !to_wide(path, w, PATH_CAP)) return 0;
    return DeleteFileW(w) || GetLastError() == ERROR_FILE_NOT_FOUND || GetLastError() == ERROR_PATH_NOT_FOUND;
}

// CRYPTPROTECT_UI_FORBIDDEN: never a prompt.
static int transform(int protect, const char *purpose, const void *in, size_t n, DATA_BLOB *out) {
    DATA_BLOB data = {(DWORD)n, (BYTE *)(uintptr_t)in};
    DATA_BLOB entropy = {purpose ? (DWORD)strlen(purpose) : 0, (BYTE *)(uintptr_t)purpose};
    out->pbData = NULL, out->cbData = 0;
    if (!n || n > SECRET_MAX) return 0;
    BOOL ok = protect ? CryptProtectData(&data, NULL, purpose ? &entropy : NULL, NULL, NULL, CRYPTPROTECT_UI_FORBIDDEN, out)
                      : CryptUnprotectData(&data, NULL, purpose ? &entropy : NULL, NULL, NULL, CRYPTPROTECT_UI_FORBIDDEN, out);
    return ok && out->pbData;
}

int plat_secret_set(const char *path, const char *purpose, const void *data, size_t n) {
    DATA_BLOB hidden;
    if (!transform(1, purpose, data, n, &hidden)) return 0;
    int ok = plat_write_private(path, hidden.pbData, hidden.cbData);
    LocalFree(hidden.pbData);
    return ok;
}

long plat_secret_get(const char *path, const char *purpose, void *out, size_t cap) {
    unsigned char *hidden = malloc(SECRET_MAX);
    if (!hidden) return -1;
    long got = plat_read_file(path, hidden, SECRET_MAX), n = -1;
    DATA_BLOB plain;
    if (got > 0 && transform(0, purpose, hidden, (size_t)got, &plain)) {
        if (plain.cbData <= cap) {
            memcpy(out, plain.pbData, plain.cbData);
            n = (long)plain.cbData;
        }
        SecureZeroMemory(plain.pbData, plain.cbData);
        LocalFree(plain.pbData);
    }
    free(hidden);
    return n;
}

void plat_secret_clear(const char *path) {
    char tmp[PATH_CAP + 8];
    plat_remove(path);
    if (path && snprintf(tmp, sizeof tmp, "%s.tmp", path) < (int)sizeof tmp) plat_remove(tmp);
}

int plat_open_url(const char *url) {
    if (!url || (strncmp(url, "https://", 8) && strncmp(url, "http://", 7))) return 0;   // an address, never a file or a program
    char quiet[8] = "";
    if (plat_getenv("NPLN_NO_BROWSER", quiet, sizeof quiet) && quiet[0]) return 0;   // tests: never the real browser
    wchar_t w[4096];
    if (!to_wide(url, w, 4096)) return 0;
    typedef HINSTANCE(WINAPI * ShellExecuteFn)(HWND, LPCWSTR, LPCWSTR, LPCWSTR, LPCWSTR, INT);
    HMODULE lib = LoadLibraryW(L"shell32.dll");
    ShellExecuteFn run = lib ? (ShellExecuteFn)(void *)GetProcAddress(lib, "ShellExecuteW") : NULL;
    return run && (INT_PTR)run(NULL, L"open", w, NULL, NULL, SW_SHOWNORMAL) > 32;
}

int plat_clipboard_set(const char *text) {
    if (!text) return 0;
    int n = MultiByteToWideChar(CP_UTF8, 0, text, -1, NULL, 0);
    if (n <= 0) return 0;
    HGLOBAL mem = GlobalAlloc(GMEM_MOVEABLE, (size_t)n * sizeof(wchar_t));
    if (!mem) return 0;
    wchar_t *w = GlobalLock(mem);
    if (!w) {
        GlobalFree(mem);
        return 0;
    }
    MultiByteToWideChar(CP_UTF8, 0, text, -1, w, n);
    GlobalUnlock(mem);
    int ok = 0;
    if (OpenClipboard(NULL)) {
        EmptyClipboard();
        ok = SetClipboardData(CF_UNICODETEXT, mem) != NULL;   // the clipboard's from here on
        CloseClipboard();
    }
    if (!ok) GlobalFree(mem);
    return ok;
}

int plat_clipboard_get(char *out, size_t cap) {
    if (!out || !cap) return 0;
    out[0] = 0;
    if (!IsClipboardFormatAvailable(CF_UNICODETEXT) || !OpenClipboard(NULL)) return 0;
    int ok = 0;
    HANDLE mem = GetClipboardData(CF_UNICODETEXT);
    const wchar_t *w = mem ? GlobalLock(mem) : NULL;
    if (w) {
        // the first line only, at most what fits (whole characters): a field takes one line
        int n = 0;
        while (w[n] && w[n] != L'\r' && w[n] != L'\n' && n < 4096) n++;
        int len = n ? WideCharToMultiByte(CP_UTF8, 0, w, n, out, (int)cap - 1, NULL, NULL) : 0;
        while (len <= 0 && n > 1) len = WideCharToMultiByte(CP_UTF8, 0, w, --n, out, (int)cap - 1, NULL, NULL);
        out[len > 0 ? len : 0] = 0;
        ok = len > 0;
        GlobalUnlock(mem);
    }
    CloseClipboard();
    return ok;
}

static int env_dir(const wchar_t *var, char *out, size_t cap, const char *app) {
    wchar_t w[PATH_CAP];
    DWORD n = GetEnvironmentVariableW(var, w, PATH_CAP);
    if (!n || n >= PATH_CAP) return 0;
    char base[PATH_CAP * 3];
    if (!WideCharToMultiByte(CP_UTF8, 0, w, -1, base, sizeof base, NULL, NULL)) return 0;
    return snprintf(out, cap, "%s\\%s\\", base, app) < (int)cap;
}

int plat_user_data_dir(char *out, size_t cap, const char *app) { return env_dir(L"LOCALAPPDATA", out, cap, app); }
int plat_config_dir(char *out, size_t cap, const char *app) { return env_dir(L"APPDATA", out, cap, app); }

int plat_lock_file(const char *path) {
    wchar_t w[PATH_CAP];
    if (!path || !to_wide(path, w, PATH_CAP)) return -1;
    HANDLE h = CreateFileW(w, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) {
        DWORD e = GetLastError();
        return e == ERROR_FILE_EXISTS || e == ERROR_ALREADY_EXISTS || e == ERROR_SHARING_VIOLATION || e == ERROR_ACCESS_DENIED ? 0 : -1;
    }
    int64_t now[2];
    plat_realtime(now);
    char line[48];
    int n = snprintf(line, sizeof line, "%lu %lld\n", (unsigned long)GetCurrentProcessId(), (long long)now[0]);
    DWORD k = 0;
    WriteFile(h, line, (DWORD)n, &k, NULL);
    CloseHandle(h);
    return 1;
}

int plat_file_stamp(const char *path, uint64_t *ms, uint64_t *size) {
    wchar_t w[PATH_CAP];
    WIN32_FILE_ATTRIBUTE_DATA d;
    if (ms) *ms = 0;
    if (size) *size = 0;
    if (!path || !to_wide(path, w, PATH_CAP) || !GetFileAttributesExW(w, GetFileExInfoStandard, &d)) return 0;
    ULARGE_INTEGER t;
    t.LowPart = d.ftLastWriteTime.dwLowDateTime, t.HighPart = d.ftLastWriteTime.dwHighDateTime;
    if (ms) *ms = t.QuadPart >= 116444736000000000ull ? (t.QuadPart - 116444736000000000ull) / 10000ull : 0;
    if (size) *size = ((uint64_t)d.nFileSizeHigh << 32) | d.nFileSizeLow;
    return 1;
}
