// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_files_win.c).
// plat_files.h on Windows. shell32 is loaded when the Desktop is asked for (the mod links no more libraries for it).
#include "plat_files.h"

#include <windows.h>

#include <stdio.h>
#include <string.h>
#include <wchar.h>

static int wide(const char *s, wchar_t *out, int cap) { return s && MultiByteToWideChar(CP_UTF8, 0, s, -1, out, cap) > 0; }
static int narrow(const wchar_t *s, char *out, size_t cap) {
    return WideCharToMultiByte(CP_UTF8, 0, s, -1, out, (int)cap, NULL, NULL) > 0;
}

FILE *plat_fopen(const char *path, const char *mode) {
    wchar_t p[MAX_PATH * 2], m[16];
    if (!wide(path, p, MAX_PATH * 2) || !wide(mode, m, 16)) return NULL;
    return _wfopen(p, m);
}

static int64_t unix_seconds(FILETIME t) {
    uint64_t v = ((uint64_t)t.dwHighDateTime << 32) | t.dwLowDateTime;   // 100 ns since 1601
    return (int64_t)(v / 10000000ull) - 11644473600ll;
}

int plat_list_dir(const char *dir, PlatDirEntry *out, int cap) {
    char pattern[MAX_PATH * 2];
    wchar_t w[MAX_PATH * 2];
    snprintf(pattern, sizeof pattern, "%s\\*", dir);
    if (!wide(pattern, w, MAX_PATH * 2)) return -1;
    WIN32_FIND_DATAW fd;
    HANDLE h = FindFirstFileW(w, &fd);
    if (h == INVALID_HANDLE_VALUE) return GetLastError() == ERROR_FILE_NOT_FOUND ? 0 : -1;
    int n = 0;
    do {
        if (!wcscmp(fd.cFileName, L".") || !wcscmp(fd.cFileName, L"..")) continue;
        if (n >= cap) break;
        PlatDirEntry *e = &out[n];
        if (!narrow(fd.cFileName, e->name, sizeof e->name)) continue;
        e->dir = (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        e->size = e->dir ? 0 : ((uint64_t)fd.nFileSizeHigh << 32) | fd.nFileSizeLow;
        e->mtime = unix_seconds(fd.ftLastWriteTime);
        n++;
    } while (FindNextFileW(h, &fd));
    FindClose(h);
    return n;
}

int plat_desktop_dir(char *out, size_t cap) {
    typedef HRESULT(WINAPI * GetPath)(HWND, int, HANDLE, DWORD, LPWSTR);
    HMODULE shell = LoadLibraryW(L"shell32.dll");
    GetPath get = shell ? (GetPath)(void *)GetProcAddress(shell, "SHGetFolderPathW") : NULL;
    wchar_t path[MAX_PATH];
    int ok = get && get(NULL, 0x0010 /* CSIDL_DESKTOPDIRECTORY */, NULL, 0, path) == S_OK && narrow(path, out, cap);
    DWORD attr = ok ? GetFileAttributesW(path) : INVALID_FILE_ATTRIBUTES;
    return ok && attr != INVALID_FILE_ATTRIBUTES && (attr & FILE_ATTRIBUTE_DIRECTORY);
}

int plat_show_file(const char *path) {
    wchar_t p[MAX_PATH * 2], cmd[MAX_PATH * 2 + 64];
    if (!wide(path, p, MAX_PATH * 2)) return 0;
    swprintf(cmd, sizeof cmd / sizeof cmd[0], L"explorer.exe /select,\"%ls\"", p);
    STARTUPINFOW si = {.cb = sizeof si};
    PROCESS_INFORMATION pi;
    if (!CreateProcessW(NULL, cmd, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi)) return 0;
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return 1;
}

int plat_user_name(char *out, size_t cap) {
    wchar_t w[256];
    DWORD n = GetEnvironmentVariableW(L"USERNAME", w, 256);
    return n > 0 && n < 256 && narrow(w, out, cap);
}

int plat_os_text(char *out, size_t cap) {
    typedef LONG(WINAPI * GetVersion)(OSVERSIONINFOW *);
    HMODULE nt = GetModuleHandleW(L"ntdll.dll");
    GetVersion get = nt ? (GetVersion)(void *)GetProcAddress(nt, "RtlGetVersion") : NULL;
    OSVERSIONINFOW v = {.dwOSVersionInfoSize = sizeof v};
    if (!get || get(&v) != 0) return 0;
    // Windows 11 still says 10.0: its builds start at 22000
    const char *name = v.dwMajorVersion == 10 && v.dwBuildNumber >= 22000 ? "11" : v.dwMajorVersion == 10 ? "10" : "";
    snprintf(out, cap, "Windows %s %lu.%lu.%lu", name, v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber);
    return 1;
}
