// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// A QR code of a short text (the Discord sign-in's page), as the modules InfUi.qr draws. Pure; no allocation.
#ifndef INF_INF_QR_H
#define INF_INF_QR_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Up to version 10 (57 x 57 modules): a text of up to about 200 bytes, at medium error correction or better.
enum { INF_QR_MAX = 57 };
// text as modules: size x size, row-major, 1 dark, 0 light, into modules (INF_QR_MAX * INF_QR_MAX bytes). The size, or
// 0 when the text is empty or does not fit.
int inf_qr(const char *text, uint8_t modules[INF_QR_MAX * INF_QR_MAX]);

#ifdef __cplusplus
}
#endif

#endif
