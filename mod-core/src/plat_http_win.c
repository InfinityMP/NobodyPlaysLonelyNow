// Adapted from MKWMP 7d3682a (native/probe/src/plat_http_win.c).
// plat_http.h on Windows: WinHTTP, synchronous, one session per request (a few requests a minute at most).
#include "product.h"
#include "plat_http.h"

#include <windows.h>
#include <winhttp.h>

#include <stdio.h>
#include <string.h>
#include <wchar.h>

static _Thread_local char g_error[160];
static PlatHttpLogFn g_http_log;

void plat_http_set_logger(PlatHttpLogFn fn) { __atomic_store_n(&g_http_log, fn, __ATOMIC_RELEASE); }

static void log_http(const char *method, const char *url, PlatHttpResult r, ULONGLONG t0) {
    PlatHttpLogFn log_fn = __atomic_load_n(&g_http_log, __ATOMIC_ACQUIRE);
    if (!log_fn) return;
    unsigned ms = (unsigned)(GetTickCount64() - t0);
    log_fn(method ? method : "?", url ? url : "?", r.status, r.length, ms, r.status ? NULL : g_error);
}

const char *plat_http_error(void) { return g_error; }

static void fail(const char *what) {
    snprintf(g_error, sizeof g_error, "%s (error %lu)", what, GetLastError());
}

// The answer's Retry-After in seconds, 0 without one (or with a date). Read as text: WinHTTP's own number conversion
// (WINHTTP_QUERY_FLAG_NUMBER) gives nothing for this header.
static int retry_after_of(HINTERNET q) {
    wchar_t text[32];
    DWORD size = sizeof text;
    if (!WinHttpQueryHeaders(q, WINHTTP_QUERY_RETRY_AFTER, WINHTTP_HEADER_NAME_BY_INDEX, text, &size, WINHTTP_NO_HEADER_INDEX))
        return 0;
    long seconds = wcstol(text, NULL, 10);
    return seconds > 0 && seconds < 1000000 ? (int)seconds : 0;
}

PlatHttpResult plat_http(const char *method, const char *url, const char *bearer, const char *json, char *out,
                         size_t cap, int timeout_ms) {
    ULONGLONG t0 = GetTickCount64();
    PlatHttpResult r = {0};
    if (cap) out[0] = 0;
    g_error[0] = 0;
    wchar_t wurl[1024], wmethod[16], host[256], path[1024];
    if (!MultiByteToWideChar(CP_UTF8, 0, url, -1, wurl, 1024) || !MultiByteToWideChar(CP_UTF8, 0, method, -1, wmethod, 16)) {
        fail("bad URL");
        log_http(method, url, r, t0);
        return r;
    }
    URL_COMPONENTS u;
    memset(&u, 0, sizeof u);
    u.dwStructSize = sizeof u;
    u.lpszHostName = host;
    u.dwHostNameLength = 256;
    u.lpszUrlPath = path;
    u.dwUrlPathLength = 1024;
    wchar_t extra[512];
    u.lpszExtraInfo = extra;
    u.dwExtraInfoLength = 512;
    if (!WinHttpCrackUrl(wurl, 0, 0, &u)) {
        fail("bad URL");
        log_http(method, url, r, t0);
        return r;
    }
    wcsncat(path, extra, 1023 - wcslen(path));   // the query string
    HINTERNET s = WinHttpOpen(L"" NPLN_PRODUCT_ID, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    if (!s) s = WinHttpOpen(L"" NPLN_PRODUCT_ID, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    if (!s) {
        fail("WinHttpOpen");
        log_http(method, url, r, t0);
        return r;
    }
    WinHttpSetTimeouts(s, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    HINTERNET c = WinHttpConnect(s, host, u.nPort, 0);
    HINTERNET q = c ? WinHttpOpenRequest(c, wmethod, path, NULL, WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES,
                                         u.nScheme == INTERNET_SCHEME_HTTPS ? WINHTTP_FLAG_SECURE : 0)
                  : NULL;
    if (!q) {
        fail("WinHttpConnect");
    } else {
        wchar_t headers[512] = L"";
        if (json) wcscat(headers, L"Content-Type: application/json\r\n");
        if (bearer && *bearer) {
            wchar_t b[300];
            MultiByteToWideChar(CP_UTF8, 0, bearer, -1, b, 300);
            b[299] = 0;
            _snwprintf(headers + wcslen(headers), 511 - wcslen(headers), L"Authorization: Bearer %ls\r\n", b);
        }
        DWORD n = json ? (DWORD)strlen(json) : 0;
        if (!WinHttpSendRequest(q, headers[0] ? headers : WINHTTP_NO_ADDITIONAL_HEADERS, headers[0] ? (DWORD)-1L : 0,
                                (void *)json, n, n, 0) ||
            !WinHttpReceiveResponse(q, NULL)) {
            fail("no answer");
        } else {
            DWORD status = 0, size = sizeof status;
            WinHttpQueryHeaders(q, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_HEADER_NAME_BY_INDEX,
                                &status, &size, WINHTTP_NO_HEADER_INDEX);
            r.retry_after = retry_after_of(q);
            size_t got = 0;
            for (;;) {
                DWORD avail = 0, read = 0;
                if (!WinHttpQueryDataAvailable(q, &avail) || !avail) break;
                char chunk[4096];
                if (avail > sizeof chunk) avail = sizeof chunk;
                if (!WinHttpReadData(q, chunk, avail, &read) || !read) break;
                if (cap && got < cap - 1) {
                    size_t k = read < cap - 1 - got ? read : cap - 1 - got;
                    memcpy(out + got, chunk, k);
                    got += k;
                }
            }
            if (cap) out[got] = 0;
            r.length = got;
            r.status = (int)status;
        }
        WinHttpCloseHandle(q);
    }
    if (c) WinHttpCloseHandle(c);
    WinHttpCloseHandle(s);
    log_http(method, url, r, t0);
    return r;
}

// ---- plat_http_ex: as above, with the request's own headers (built on the heap: a bearer may be 4 KiB)
#include <stdlib.h>

PlatHttpResult plat_http_ex(const PlatHttpRequest *rq, char *out, size_t cap) {
    ULONGLONG t0 = GetTickCount64();
    const char *method = rq ? rq->method : NULL;
    const char *url = rq ? rq->url : NULL;
    PlatHttpResult r = {0};
    if (cap) out[0] = 0;
    g_error[0] = 0;
    enum { HEADERS = 6144 };
    wchar_t wurl[2048], wmethod[16], host[256], path[2048], extra[2048];
    wchar_t *headers = calloc(HEADERS, sizeof(wchar_t)), *wide = calloc(4200, sizeof(wchar_t));
    if (!headers || !wide || !rq || !MultiByteToWideChar(CP_UTF8, 0, rq->url, -1, wurl, 2048) ||
        !MultiByteToWideChar(CP_UTF8, 0, rq->method, -1, wmethod, 16)) {
        fail("bad URL");
        free(headers), free(wide);
        log_http(method, url, r, t0);
        return r;
    }
    URL_COMPONENTS u;
    memset(&u, 0, sizeof u);
    u.dwStructSize = sizeof u;
    u.lpszHostName = host, u.dwHostNameLength = 256;
    u.lpszUrlPath = path, u.dwUrlPathLength = 2048;
    u.lpszExtraInfo = extra, u.dwExtraInfoLength = 2048;
    if (!WinHttpCrackUrl(wurl, 0, 0, &u) || wcslen(path) + wcslen(extra) >= 2048) {
        fail("bad URL");
        free(headers), free(wide);
        log_http(method, url, r, t0);
        return r;
    }
    wcscat(path, extra);   // the query string
    HINTERNET s = WinHttpOpen(L"" NPLN_PRODUCT_ID, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    if (!s) s = WinHttpOpen(L"" NPLN_PRODUCT_ID, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0);
    if (!s) {
        fail("WinHttpOpen");
        free(headers), free(wide);
        log_http(method, url, r, t0);
        return r;
    }
    WinHttpSetTimeouts(s, rq->timeout_ms, rq->timeout_ms, rq->timeout_ms, rq->timeout_ms);
    HINTERNET c = WinHttpConnect(s, host, u.nPort, 0);
    HINTERNET q = c ? WinHttpOpenRequest(c, wmethod, path, NULL, WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES,
                                         u.nScheme == INTERNET_SCHEME_HTTPS ? WINHTTP_FLAG_SECURE : 0)
                  : NULL;
    if (!q) {
        fail("WinHttpConnect");
    } else {
        if (rq->no_redirect) {
            DWORD never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            WinHttpSetOption(q, WINHTTP_OPTION_REDIRECT_POLICY, &never, sizeof never);
        }
        const char *names[3] = {"Content-Type", "Accept", "Authorization"};
        const char *values[3] = {rq->body ? (rq->content_type ? rq->content_type : "application/json") : NULL, rq->accept,
                                 rq->bearer && *rq->bearer ? rq->bearer : NULL};
        int fits = 1;
        for (int i = 0; i < 3 && fits; i++) {
            if (!values[i]) continue;
            size_t at = wcslen(headers);
            fits = MultiByteToWideChar(CP_UTF8, 0, values[i], -1, wide, 4200) > 0 &&
                   _snwprintf(headers + at, HEADERS - 1 - at, L"%hs: %ls%ls\r\n", names[i], i == 2 ? L"Bearer " : L"", wide) > 0;
        }
        DWORD n = rq->body ? (DWORD)rq->body_len : 0;
        if (!fits) {
            fail("headers too long");
        } else if (!WinHttpSendRequest(q, headers[0] ? headers : WINHTTP_NO_ADDITIONAL_HEADERS, headers[0] ? (DWORD)-1L : 0,
                                       (void *)(uintptr_t)rq->body, n, n, 0) ||
                   !WinHttpReceiveResponse(q, NULL)) {
            fail("no answer");
        } else {
            DWORD status = 0, size = sizeof status;
            WinHttpQueryHeaders(q, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_HEADER_NAME_BY_INDEX,
                                &status, &size, WINHTTP_NO_HEADER_INDEX);
            r.retry_after = retry_after_of(q);
            size_t got = 0;
            for (;;) {
                DWORD avail = 0, read = 0;
                if (!WinHttpQueryDataAvailable(q, &avail) || !avail) break;
                char chunk[4096];
                if (avail > sizeof chunk) avail = sizeof chunk;
                if (!WinHttpReadData(q, chunk, avail, &read) || !read) break;
                if (cap && got < cap - 1) {
                    size_t k = read < cap - 1 - got ? read : cap - 1 - got;
                    memcpy(out + got, chunk, k);
                    got += k;
                }   // more than fits: the rest is read and dropped
            }
            if (cap) out[got] = 0;
            r.length = got;
            r.status = (int)status;
        }
        WinHttpCloseHandle(q);
    }
    if (c) WinHttpCloseHandle(c);
    WinHttpCloseHandle(s);
    SecureZeroMemory(headers, HEADERS * sizeof(wchar_t));   // the bearer was in both
    SecureZeroMemory(wide, 4200 * sizeof(wchar_t));
    free(headers), free(wide);
    log_http(method, url, r, t0);
    return r;
}