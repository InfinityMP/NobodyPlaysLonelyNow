// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_semver.h).
// A semantic version (1.4.0, 1.5.1-rc.2) with the semver order: a release is
// newer than its own pre-releases, numeric identifiers compare as numbers and sort below the others. Used by the mod
// (online/update.c: is a release newer than what runs) and by its updater (never an older version over a newer one).
// Pure.
#ifndef NPLN_UPD_SEMVER_H
#define NPLN_UPD_SEMVER_H

#include <stdint.h>

enum { UPD_SEMVER_TEXT = 48 };   // a version's text with the NUL: longer ones are not versions of ours

typedef struct {
    uint32_t major, minor, patch;
    char pre[UPD_SEMVER_TEXT];    // "rc.1"; "" for a release
} UpdSemVer;

// 1 when text is MAJOR.MINOR.PATCH[-pre][+build] by the semver rules (no leading zeros, identifiers of
// [0-9A-Za-z-]; numbers of at most 9 digits). The build part is checked and dropped.
int upd_semver_parse(const char *text, UpdSemVer *out);
int upd_semver_cmp(const UpdSemVer *a, const UpdSemVer *b);   // < 0, 0, > 0
// Exactly X.Y.Z-rc.N: the only pre-release the alpha channel takes.
int upd_semver_is_rc(const UpdSemVer *v);
// Both texts are versions and a is older than b.
int upd_semver_older(const char *a, const char *b);

// The version a release tag names, into out: "v1.5.0", "v1.5.1-rc.1", or "alpha-v1.5.1-rc.1" (that prefix only on a
// release candidate). 0 for any other tag.
int upd_tag_version(const char *tag, UpdSemVer *out, char text[UPD_SEMVER_TEXT]);

#endif
