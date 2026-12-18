// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// A QR code of a short text: see inf_qr.h.
#include "inf_qr.h"

#include "../third_party/qrcodegen.h"

enum { VERSION_MAX = 10 };

int inf_qr(const char *text, uint8_t modules[INF_QR_MAX * INF_QR_MAX]) {
    uint8_t code[qrcodegen_BUFFER_LEN_FOR_VERSION(VERSION_MAX)], temp[qrcodegen_BUFFER_LEN_FOR_VERSION(VERSION_MAX)];
    if (!text || !*text) return 0;
    if (!qrcodegen_encodeText(text, temp, code, qrcodegen_Ecc_MEDIUM, qrcodegen_VERSION_MIN, VERSION_MAX,
                              qrcodegen_Mask_AUTO, true))
        return 0;
    const int size = qrcodegen_getSize(code);
    if (size <= 0 || size > INF_QR_MAX) return 0;
    for (int y = 0; y < size; y++)
        for (int x = 0; x < size; x++) modules[y * size + x] = qrcodegen_getModule(code, x, y) ? 1 : 0;
    return size;
}
