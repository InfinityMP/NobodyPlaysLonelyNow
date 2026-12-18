// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_files.h).
// Files and folders for the bug report (online/bugreport.c) and the performance log's the runtime's settings file lines (ui/page_support.c),
// plat.h's sibling: plat_files_win.c, plat_files_posix.c. Paths are UTF-8 with '/' or '\' between folders. Not in the
// built-in target (a console has no Desktop and no browser to drag a file into).
#ifndef NPLN_PLAT_FILES_H
#define NPLN_PLAT_FILES_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

FILE *plat_fopen(const char *path, const char *mode);   // fopen with a UTF-8 path (Windows: _wfopen); NULL on failure

typedef struct {
    char name[256];    // the entry's name, UTF-8 (no folder)
    uint64_t size;     // bytes (0 for a folder)
    int64_t mtime;     // last write, Unix seconds
    int dir;
} PlatDirEntry;
// The entries of dir (not "." or ".."), at most cap of them, in no particular order: how many, -1 when dir cannot be
// read.
int plat_list_dir(const char *dir, PlatDirEntry *out, int cap);

int plat_desktop_dir(char *out, size_t cap);   // the player's Desktop folder, when there is one: 1
int plat_show_file(const char *path);          // opens the file's folder (Windows: with the file selected): 1 asked
int plat_user_name(char *out, size_t cap);     // the account's name (USERNAME / USER): 1 when known
int plat_os_text(char *out, size_t cap);       // "Windows 11 10.0.26300", "Linux 6.8.0 x86_64": 1 when known

#endif
