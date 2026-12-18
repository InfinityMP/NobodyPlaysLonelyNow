// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_win.c).
// plat.h on Windows.
#include "plat.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

typedef struct { void (*fn)(void *); void *arg; } Start;

static DWORD WINAPI thread_main(LPVOID p) {
    Start s = *(Start *)p;
    free(p);
    s.fn(s.arg);
    return 0;
}

int plat_thread_start(void (*fn)(void *arg), void *arg) {
    Start *s = malloc(sizeof *s);
    if (!s) return 0;
    s->fn = fn, s->arg = arg;
    HANDLE h = CreateThread(NULL, 0, thread_main, s, 0, NULL);
    if (!h) { free(s); return 0; }
    CloseHandle(h);
    return 1;
}

struct PlatThread { HANDLE h; void (*fn)(void *); void *arg; };

static DWORD WINAPI joined_main(LPVOID p) {
    PlatThread *t = p;
    t->fn(t->arg);
    return 0;
}

PlatThread *plat_thread_new(void (*fn)(void *arg), void *arg) {
    PlatThread *t = malloc(sizeof *t);
    if (!t) return NULL;
    t->fn = fn, t->arg = arg;
    t->h = CreateThread(NULL, 0, joined_main, t, 0, NULL);
    if (!t->h) { free(t); return NULL; }
    return t;
}

void plat_thread_join(PlatThread *t) {
    if (!t) return;
    WaitForSingleObject(t->h, INFINITE);   // signalled also when the process's end took the thread first
    CloseHandle(t->h);
    free(t);
}

// A PlatEvent is the Win32 event handle itself.
PlatEvent *plat_event_new(int manual_reset) { return (PlatEvent *)CreateEventW(NULL, manual_reset ? TRUE : FALSE, FALSE, NULL); }
void plat_event_set(PlatEvent *e) { SetEvent((HANDLE)e); }
void plat_event_reset(PlatEvent *e) { ResetEvent((HANDLE)e); }
int plat_event_wait(PlatEvent *e, uint32_t ms) {
    return WaitForSingleObject((HANDLE)e, ms == PLAT_FOREVER ? INFINITE : (DWORD)ms) == WAIT_OBJECT_0;
}

unsigned long plat_thread_id(void) { return GetCurrentThreadId(); }
unsigned long plat_last_error(void) { return GetLastError(); }

// ---- files
static int to_wide(const char *s, wchar_t *out, int cap) {
    return MultiByteToWideChar(CP_UTF8, 0, s, -1, out, cap) > 0;
}

static char g_home[MAX_PATH * 3];   // plat_set_home's folder (UTF-8), with a trailing separator; "" = the game executable's

void plat_set_home(const char *dir) {
    size_t n = dir ? strlen(dir) : 0;
    if (!n || n + 2 > sizeof g_home) { g_home[0] = 0; return; }
    memcpy(g_home, dir, n + 1);
    if (g_home[n - 1] != '\\' && g_home[n - 1] != '/') g_home[n] = '\\', g_home[n + 1] = 0;
}

int plat_home_path(char *out, size_t cap, const char *name) {
    if (g_home[0]) return snprintf(out, cap, "%s%s", g_home, name) < (int)cap;
    return plat_exe_path(out, cap, name);
}

int plat_exe_path(char *out, size_t cap, const char *name) {
    wchar_t path[MAX_PATH];
    DWORD n = GetModuleFileNameW(NULL, path, MAX_PATH);
    if (!n || n >= MAX_PATH) return 0;
    for (DWORD i = n; i > 0; i--) {
        if (path[i - 1] == L'\\' || path[i - 1] == L'/') { path[i] = 0; break; }
    }
    int len = WideCharToMultiByte(CP_UTF8, 0, path, -1, out, (int)cap, NULL, NULL);
    if (len <= 0) return 0;
    size_t at = (size_t)len - 1, nl = strlen(name);
    if (at + nl + 1 > cap) return 0;
    memcpy(out + at, name, nl + 1);
    return 1;
}

long plat_read_file(const char *path, void *buf, size_t cap) {
    wchar_t w[MAX_PATH];
    if (!to_wide(path, w, MAX_PATH)) return -1;
    HANDLE fh = CreateFileW(w, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (fh == INVALID_HANDLE_VALUE) return -1;
    DWORD got = 0;
    ReadFile(fh, buf, (DWORD)cap, &got, NULL);
    CloseHandle(fh);
    return (long)got;
}

PlatFile *plat_log_create(const char *path, int *in_use) {
    *in_use = 0;
    wchar_t w[MAX_PATH];
    if (!to_wide(path, w, MAX_PATH)) return NULL;
    // CREATE_ALWAYS truncates: each session starts a fresh log.
    HANDLE fh = CreateFileW(w, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (fh == INVALID_HANDLE_VALUE) {
        *in_use = GetLastError() == ERROR_SHARING_VIOLATION;
        return NULL;
    }
    return (PlatFile *)fh;
}

void plat_file_write(PlatFile *f, const void *p, size_t n) {
    DWORD wrote;
    WriteFile((HANDLE)f, p, (DWORD)n, &wrote, NULL);
}

// ---- environment
int plat_getenv(const char *name, char *buf, size_t cap) {
    if (!GetEnvironmentVariableA(name, NULL, 0)) return 0;
    if (buf && cap) {
        buf[0] = 0;
        GetEnvironmentVariableA(name, buf, (DWORD)cap);
    }
    return 1;
}

void plat_setenv(const char *name, const char *value) {
    SetEnvironmentVariableA(name, value);
    char kv[1024];   // and the CRT's copy, which getenv() reads ("NAME=" removes it)
    if (snprintf(kv, sizeof kv, "%s=%s", name, value ? value : "") < (int)sizeof kv) _putenv(kv);
}

// ---- dynamic libraries
void *plat_dl_open(const char *path) {
    wchar_t w[MAX_PATH];
    if (!to_wide(path, w, MAX_PATH)) return NULL;
    return (void *)LoadLibraryW(w);
}
void *plat_dl_sym(void *lib, const char *name) { return (void *)GetProcAddress((HMODULE)lib, name); }
void plat_dl_close(void *lib) { FreeLibrary((HMODULE)lib); }
void *plat_dl_loaded(const char *base) {
    char name[64];
    if (snprintf(name, sizeof name, "%s.dll", base) >= (int)sizeof name) return NULL;
    return (void *)GetModuleHandleA(name);
}

// ---- memory
size_t plat_mem_readable(const void *p) {
    MEMORY_BASIC_INFORMATION mi;
    if ((uintptr_t)p < 0x10000 || !VirtualQuery(p, &mi, sizeof mi) || mi.State != MEM_COMMIT || (mi.Protect & (PAGE_NOACCESS | PAGE_GUARD)))
        return 0;
    return (size_t)((const char *)mi.BaseAddress + mi.RegionSize - (const char *)p);
}

int plat_mem_write_u64(uint64_t *at, uint64_t v) {
    DWORD prot;
    if (!VirtualProtect(at, 8, PAGE_READWRITE, &prot)) return 0;
    __atomic_store_n(at, v, __ATOMIC_RELEASE);
    VirtualProtect(at, 8, prot, &prot);
    FlushInstructionCache(GetCurrentProcess(), at, 8);
    return 1;
}

// ---- input
int plat_game_focused(void) {
    HWND fg = GetForegroundWindow();
    DWORD pid = 0;
    if (fg) GetWindowThreadProcessId(fg, &pid);
    return pid == GetCurrentProcessId();
}

int plat_key_down(int key) {
    static const int vk[] = {[PLAT_KEY_SHIFT] = VK_SHIFT, [PLAT_KEY_TAB] = VK_TAB};
    if (key < 0 || key >= (int)(sizeof vk / sizeof vk[0])) return 0;
    return (GetAsyncKeyState(vk[key]) & 0x8000) != 0;
}

// ---- process
void plat_no_error_dialogs(void) { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX); }
unsigned long plat_process_id(void) { return GetCurrentProcessId(); }
void plat_allow_foreground(void) { AllowSetForegroundWindow(ASFW_ANY); }

int plat_spawn(const char *exe, const char *args) {
    uintptr_t proc;
    int ok = plat_spawn_proc(exe, args, &proc);
    plat_proc_close(proc);
    return ok;
}

int plat_proc_ended(uintptr_t proc, long *code) {
    DWORD c;
    if (!proc) return -1;
    if (WaitForSingleObject((HANDLE)proc, 0) != WAIT_OBJECT_0) return 0;
    if (code) *code = GetExitCodeProcess((HANDLE)proc, &c) ? (long)c : -1;
    return 1;
}

void plat_proc_close(uintptr_t proc) {
    if (proc) CloseHandle((HANDLE)proc);
}

int plat_spawn_proc(const char *exe, const char *args, uintptr_t *proc) {
    *proc = 0;
    wchar_t wexe[520], wdir[520], wline[1400], wargs[800];
    if (!MultiByteToWideChar(CP_UTF8, 0, exe, -1, wexe, 520) || !MultiByteToWideChar(CP_UTF8, 0, args ? args : "", -1, wargs, 800))
        return 0;
    if (_snwprintf(wline, 1400, L"\"%ls\" %ls", wexe, wargs) < 0) return 0;
    wline[1399] = 0;
    wcscpy(wdir, wexe);
    wchar_t *slash = wcsrchr(wdir, L'\\'), *fwd = wcsrchr(wdir, L'/');
    if (fwd > slash) slash = fwd;
    if (slash) *slash = 0;
    STARTUPINFOW si = {.cb = sizeof si};
    PROCESS_INFORMATION pi;
    if (!CreateProcessW(wexe, wline, NULL, NULL, FALSE, DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP, NULL, slash ? wdir : NULL, &si, &pi))
        return 0;
    CloseHandle(pi.hThread);
    *proc = (uintptr_t)pi.hProcess;
    return 1;
}
