// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_zip.h).
// A reader of zip files for the mod's updater: the central directory, stored and deflated entries (RFC 1951,
// written here from the standard), each entry's CRC-32 checked. No zip64, no encryption, no other method: a release
// zip that needs one is refused. An entry is read whole into memory (the largest file of a release is the runtime's
// executable), so the updater can pick the few files it wants out of a large archive without unpacking the rest.
// What is read is a download: every length is checked against the file, and a name that could leave the folder it
// is unpacked into (absolute, a drive, "..", a backslash) makes the whole archive unusable.
#ifndef NPLN_UPD_ZIP_H
#define NPLN_UPD_ZIP_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

typedef struct {
    char *name;            // as in the archive: '/' between folders; a folder's own entry ends with '/'
    uint32_t crc, csize, usize, offset;
    uint16_t method, flags;
    uint32_t mode;         // the Unix mode when the archive was made on one (0 otherwise)
} UpdZipEntry;

typedef struct {
    FILE *f;
    uint64_t size;
    UpdZipEntry *e;
    int n;
    char *names;           // the entries' names, one block
} UpdZip;

enum { UPD_ZIP_MAX_ENTRIES = 200000, UPD_ZIP_MAX_FILE = 1 << 30 };

// f: the archive, opened for reading in binary; the zip owns it from now on (also when 0 is returned). why gets the
// reason of a 0.
int upd_zip_open(UpdZip *z, FILE *f, char *why, size_t why_cap);
void upd_zip_close(UpdZip *z);
const UpdZipEntry *upd_zip_find(const UpdZip *z, const char *name);
// The entry's bytes, malloc'd (free them; one byte is allocated for an empty entry), with the CRC checked. NULL and
// why otherwise.
uint8_t *upd_zip_read(UpdZip *z, const UpdZipEntry *e, char *why, size_t why_cap);

// 1 when name is a plain relative path: no empty, "." or ".." part, no backslash, colon or control character, not
// absolute.
int upd_zip_name_ok(const char *name);
uint32_t upd_crc32(uint32_t crc, const void *data, size_t n);   // start with 0

// Inflates n bytes of raw deflate data into exactly out_n bytes. 1 on success.
int upd_inflate(const uint8_t *in, size_t n, uint8_t *out, size_t out_n);

#endif
