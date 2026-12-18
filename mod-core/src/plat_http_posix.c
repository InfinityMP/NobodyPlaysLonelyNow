// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_http_posix.c).
// plat_http.h on Linux: libcurl, loaded at run time (dlopen), so the plugin needs no build-time dependency and still
// loads where libcurl is missing (every request then answers status 0 with "libcurl not found").
// The curl_easy option and info numbers are libcurl's stable ABI (curl/curl.h: CURLOPT_* = type base + number).
#include "product.h"
#include "plat_http.h"
#include "plat.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <strings.h>
#include <stdlib.h>

enum {
    OPT_WRITEDATA = 10001, OPT_URL = 10002, OPT_POSTFIELDS = 10015, OPT_USERAGENT = 10018, OPT_HTTPHEADER = 10023,
    OPT_HEADERDATA = 10029, OPT_CUSTOMREQUEST = 10036, OPT_WRITEFUNCTION = 20011, OPT_HEADERFUNCTION = 20079,
    OPT_POSTFIELDSIZE = 60, OPT_NOSIGNAL = 99, OPT_TIMEOUT_MS = 155, OPT_CONNECTTIMEOUT_MS = 156,
    OPT_FOLLOWLOCATION = 52, OPT_MAXREDIRS = 68, OPT_REDIR_PROTOCOLS = 182,
    PROTO_HTTP = 1, PROTO_HTTPS = 2,
    INFO_RESPONSE_CODE = 0x200002,
    GLOBAL_DEFAULT = 3,
};

static struct {
    int loaded;
    void *(*easy_init)(void);
    int (*easy_setopt)(void *, int, ...);
    int (*easy_perform)(void *);
    int (*easy_getinfo)(void *, int, ...);
    void (*easy_cleanup)(void *);
    const char *(*easy_strerror)(int);
    void *(*slist_append)(void *, const char *);
    void (*slist_free_all)(void *);
    int (*global_init)(long);
} C;

static pthread_once_t once = PTHREAD_ONCE_INIT;
static _Thread_local char g_error[160];

const char *plat_http_error(void) { return g_error; }

// ---- the mod's debug log (plat_http_set_logger)
static PlatHttpLogFn g_log;

void plat_http_set_logger(PlatHttpLogFn fn) { plat_store(&g_log, fn); }

static void logged(const char *method, const char *url, PlatHttpResult r, uint64_t t0) {
    PlatHttpLogFn fn = plat_load(&g_log);
    if (!fn) return;
    char where[600];
    const size_t n = url ? strcspn(url, "?#") : 0;
    snprintf(where, sizeof where, "%.*s", (int)n, url ? url : "");
    fn(method ? method : "?", where, r.status, r.length, (unsigned)(plat_ms() - t0), r.status ? NULL : g_error);
}

static void load(void) {
    static const char *const names[] = {"libcurl.so.4", "libcurl-gnutls.so.4", "libcurl.so"};
    void *lib = NULL;
    for (size_t i = 0; i < sizeof names / sizeof *names && !lib; i++) lib = dlopen(names[i], RTLD_NOW | RTLD_LOCAL);
    if (!lib) return;
#define SYM(field, name) *(void **)&C.field = dlsym(lib, name)
    SYM(easy_init, "curl_easy_init");
    SYM(easy_setopt, "curl_easy_setopt");
    SYM(easy_perform, "curl_easy_perform");
    SYM(easy_getinfo, "curl_easy_getinfo");
    SYM(easy_cleanup, "curl_easy_cleanup");
    SYM(easy_strerror, "curl_easy_strerror");
    SYM(slist_append, "curl_slist_append");
    SYM(slist_free_all, "curl_slist_free_all");
    SYM(global_init, "curl_global_init");
#undef SYM
    if (!C.easy_init || !C.easy_setopt || !C.easy_perform || !C.easy_getinfo || !C.easy_cleanup || !C.slist_append ||
        !C.slist_free_all || !C.global_init)
        return;
    C.global_init(GLOBAL_DEFAULT);   // once, before any thread uses curl
    C.loaded = 1;
}

typedef struct {
    char *out;
    size_t cap, got;
    int retry_after;
} Sink;

static size_t on_body(char *data, size_t size, size_t n, void *user) {
    Sink *s = user;
    size_t len = size * n;
    if (s->cap && s->got < s->cap - 1) {
        size_t k = len < s->cap - 1 - s->got ? len : s->cap - 1 - s->got;
        memcpy(s->out + s->got, data, k);
        s->got += k;
    }
    return len;
}

static size_t on_header(char *data, size_t size, size_t n, void *user) {
    Sink *s = user;
    size_t len = size * n;
    if (len > 12 && !strncasecmp(data, "Retry-After:", 12)) s->retry_after = atoi(data + 12);
    return len;
}

// Redirects as WinHTTP's default policy follows them (plat_http_win.c): followed, at most 10, never from https down to
// http. GitHub answers a renamed repository's old addresses with 301.
static void follow(void *h, const char *url, int on) {
    C.easy_setopt(h, OPT_FOLLOWLOCATION, on ? 1L : 0L);
    if (!on) return;
    C.easy_setopt(h, OPT_MAXREDIRS, 10L);
    C.easy_setopt(h, OPT_REDIR_PROTOCOLS, !strncasecmp(url, "https:", 6) ? (long)PROTO_HTTPS : (long)(PROTO_HTTP | PROTO_HTTPS));
}

static PlatHttpResult request(const char *method, const char *url, const char *bearer, const char *json, char *out,
                              size_t cap, int timeout_ms) {
    PlatHttpResult r = {0};
    if (cap) out[0] = 0;
    g_error[0] = 0;
    pthread_once(&once, load);
    if (!C.loaded) {
        snprintf(g_error, sizeof g_error, "libcurl not found");
        return r;
    }
    void *h = C.easy_init();
    if (!h) {
        snprintf(g_error, sizeof g_error, "curl_easy_init failed");
        return r;
    }
    Sink sink = {out, cap, 0, 0};
    void *headers = NULL;
    if (json) headers = C.slist_append(headers, "Content-Type: application/json");
    if (bearer && *bearer) {
        char b[320];
        snprintf(b, sizeof b, "Authorization: Bearer %s", bearer);
        headers = C.slist_append(headers, b);
    }
    C.easy_setopt(h, OPT_URL, url);
    C.easy_setopt(h, OPT_CUSTOMREQUEST, method);
    C.easy_setopt(h, OPT_USERAGENT, NPLN_PRODUCT_ID);
    C.easy_setopt(h, OPT_NOSIGNAL, 1L);
    C.easy_setopt(h, OPT_TIMEOUT_MS, (long)timeout_ms);
    C.easy_setopt(h, OPT_CONNECTTIMEOUT_MS, (long)timeout_ms);
    follow(h, url, 1);
    C.easy_setopt(h, OPT_WRITEFUNCTION, on_body);
    C.easy_setopt(h, OPT_WRITEDATA, &sink);
    C.easy_setopt(h, OPT_HEADERFUNCTION, on_header);
    C.easy_setopt(h, OPT_HEADERDATA, &sink);
    if (headers) C.easy_setopt(h, OPT_HTTPHEADER, headers);
    if (json || !strcmp(method, "POST")) {   // a POST without a body still says Content-Length: 0
        C.easy_setopt(h, OPT_POSTFIELDS, json ? json : "");
        C.easy_setopt(h, OPT_POSTFIELDSIZE, (long)(json ? strlen(json) : 0));
    }
    int e = C.easy_perform(h);
    if (e == 0) {
        long status = 0;
        C.easy_getinfo(h, INFO_RESPONSE_CODE, &status);
        r.status = (int)status;
        r.retry_after = sink.retry_after;
        r.length = sink.got;
    } else {
        snprintf(g_error, sizeof g_error, "%s", C.easy_strerror ? C.easy_strerror(e) : "curl error");
    }
    if (cap) out[sink.got < cap ? sink.got : cap - 1] = 0;
    if (headers) C.slist_free_all(headers);
    C.easy_cleanup(h);
    return r;
}

// ---- plat_http_ex: as above, with the request's own headers
static PlatHttpResult request_ex(const PlatHttpRequest *rq, char *out, size_t cap) {
    PlatHttpResult r = {0};
    if (cap) out[0] = 0;
    g_error[0] = 0;
    pthread_once(&once, load);
    if (!C.loaded) {
        snprintf(g_error, sizeof g_error, "libcurl not found");
        return r;
    }
    void *h = rq ? C.easy_init() : NULL;
    char *line = malloc(4400);
    if (!h || !line) {
        snprintf(g_error, sizeof g_error, "curl_easy_init failed");
        if (h) C.easy_cleanup(h);
        free(line);
        return r;
    }
    Sink sink = {out, cap, 0, 0};
    void *headers = NULL;
    if (rq->body) {
        snprintf(line, 4400, "Content-Type: %s", rq->content_type ? rq->content_type : "application/json");
        headers = C.slist_append(headers, line);
    }
    if (rq->accept) {
        snprintf(line, 4400, "Accept: %s", rq->accept);
        headers = C.slist_append(headers, line);
    }
    int fits = 1;
    if (rq->bearer && *rq->bearer) {
        fits = snprintf(line, 4400, "Authorization: Bearer %s", rq->bearer) < 4400;
        if (fits) headers = C.slist_append(headers, line);
    }
    memset(line, 0, 4400);   // the bearer was in it
    free(line);
    C.easy_setopt(h, OPT_URL, rq->url);
    C.easy_setopt(h, OPT_CUSTOMREQUEST, rq->method);
    C.easy_setopt(h, OPT_USERAGENT, NPLN_PRODUCT_ID);
    C.easy_setopt(h, OPT_NOSIGNAL, 1L);
    C.easy_setopt(h, OPT_TIMEOUT_MS, (long)rq->timeout_ms);
    C.easy_setopt(h, OPT_CONNECTTIMEOUT_MS, (long)rq->timeout_ms);
    follow(h, rq->url, !rq->no_redirect);
    C.easy_setopt(h, OPT_WRITEFUNCTION, on_body);
    C.easy_setopt(h, OPT_WRITEDATA, &sink);
    C.easy_setopt(h, OPT_HEADERFUNCTION, on_header);
    C.easy_setopt(h, OPT_HEADERDATA, &sink);
    if (headers) C.easy_setopt(h, OPT_HTTPHEADER, headers);
    if (rq->body || !strcmp(rq->method, "POST")) {   // a POST without a body still says Content-Length: 0
        C.easy_setopt(h, OPT_POSTFIELDS, rq->body ? rq->body : "");
        C.easy_setopt(h, OPT_POSTFIELDSIZE, (long)(rq->body ? rq->body_len : 0));
    }
    int e = fits ? C.easy_perform(h) : -1;
    if (e == 0) {
        long status = 0;
        C.easy_getinfo(h, INFO_RESPONSE_CODE, &status);
        r.status = (int)status;
        r.retry_after = sink.retry_after;
        r.length = sink.got;
    } else {
        snprintf(g_error, sizeof g_error, "%s", !fits ? "headers too long" : C.easy_strerror ? C.easy_strerror(e) : "curl error");
    }
    if (cap) out[sink.got < cap ? sink.got : cap - 1] = 0;
    if (headers) C.slist_free_all(headers);
    C.easy_cleanup(h);
    return r;
}

PlatHttpResult plat_http(const char *method, const char *url, const char *bearer, const char *json, char *out,
                         size_t cap, int timeout_ms) {
    const uint64_t t0 = plat_ms();
    PlatHttpResult r = request(method, url, bearer, json, out, cap, timeout_ms);
    logged(method, url, r, t0);
    return r;
}

PlatHttpResult plat_http_ex(const PlatHttpRequest *rq, char *out, size_t cap) {
    const uint64_t t0 = plat_ms();
    PlatHttpResult r = request_ex(rq, out, cap);
    logged(rq ? rq->method : NULL, rq ? rq->url : NULL, r, t0);
    return r;
}
