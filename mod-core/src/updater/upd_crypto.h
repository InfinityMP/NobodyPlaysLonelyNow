// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/updater/upd_crypto.h).
// What the mod's updater checks a release with:
// SHA-256 of a file, and the Ed25519 signature of a release's SHA256SUMS (tools/signing.py writes both). Written here
// from the standards (FIPS 180-4; RFC 8032 section 5.1, with the field arithmetic in the form of TweetNaCl, which is
// in the public domain): the updater is one small program with no library beside it.
// Verification only: nothing here is secret, so nothing here needs to run in constant time.
#ifndef NPLN_UPD_CRYPTO_H
#define NPLN_UPD_CRYPTO_H

#include <stddef.h>
#include <stdint.h>

typedef struct {
    uint32_t h[8];
    uint64_t n;          // bytes taken so far
    uint8_t block[64];
} UpdSha256;
void upd_sha256_init(UpdSha256 *s);
void upd_sha256_update(UpdSha256 *s, const void *data, size_t n);
void upd_sha256_final(UpdSha256 *s, uint8_t out[32]);
void upd_hex(const uint8_t *bytes, size_t n, char *out);   // lowercase; out holds 2 n + 1

void upd_sha512(const void *data, size_t n, uint8_t out[64]);

// 1 when sig (64 bytes) is key's (32 bytes) signature of the n bytes at msg. 0 for a signature that does not verify,
// a key that is no point of the curve, or an S that is not below the group's order.
int upd_ed25519_verify(const uint8_t key[32], const void *msg, size_t n, const uint8_t sig[64]);

// base64url (RFC 4648 section 5), with or without padding, blanks around it ignored. The bytes written, -1 when the
// text is not base64url or does not fit.
int upd_b64url_decode(const char *text, uint8_t *out, size_t cap);

// A release's list. sums: the n bytes of SHA256SUMS exactly as downloaded. 1 when its first line is
// "# <id> <version>" (the list of another release must not pass under this one's name) AND every other line is
// "<64 hex>  <name>". why (may be NULL) gets the reason otherwise.
enum { UPD_SUMS_MAX = 1024 * 1024 };
int upd_sums_check(const char *sums, size_t n, const char *version, char *why, size_t why_cap);
// A release's signed list: upd_sums_check, AND sig_text (the text of SHA256SUMS.sig) is the signature of one of the
// keys ("kid:base64url" entries; a NULL or "" one is passed over) over those bytes.
int upd_sums_verify(const char *sums, size_t n, const char *sig_text, const char *const *keys, int nkeys,
                    const char *version, char *why, size_t why_cap);
// The hash the list gives for name (lowercase hex into out[65]); 0 when it does not name it. Only after
// upd_sums_check or upd_sums_verify said 1.
int upd_sums_find(const char *sums, size_t n, const char *name, char out[65]);

#endif
