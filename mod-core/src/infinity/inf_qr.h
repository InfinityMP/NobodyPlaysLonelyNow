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
