// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_http.h).
// HTTP(S) requests for the plugin build, which talks to the seat server itself when no a launcher runs
// (seatapi.c). Windows: WinHTTP (the system's TLS and proxy settings). Linux: libcurl, loaded at run time
// (libcurl.so.4; SteamOS and the desktop distributions ship it), so the plugin links nothing new.
#ifndef NPLN_PLAT_HTTP_H
#define NPLN_PLAT_HTTP_H

#include <stddef.h>

typedef struct {
    int status;        // the HTTP status; 0: no answer (offline, DNS, TLS, timeout, no HTTP library)
    int retry_after;   // the Retry-After header in seconds, 0 when absent
    size_t length;     // bytes of the body kept in out (cut at cap - 1)
} PlatHttpResult;

// One request. url: http:// or https://. bearer: the Authorization token, or NULL. json: a request body sent as
// application/json, or NULL for none. The answer's body goes into out, NUL-terminated. Blocks for at most timeout_ms.
// Any thread; requests on several threads run in parallel. Redirects are followed on both systems (at most 10 on Linux,
// never from https to http).
PlatHttpResult plat_http(const char *method, const char *url, const char *bearer, const char *json, char *out,
                         size_t cap, int timeout_ms);

// Why the last request on this thread got no answer (status 0), for the log: "libcurl not found", the OS error...
const char *plat_http_error(void);

// The same for a request plat_http cannot say (the mod's own sign-in on a third party's network): a body of any
// content type (a form), a bearer of any length up to 4 KiB, an Accept header, and an answer that may be bytes
// (out is still NUL-terminated; length says how many came). no_redirect: a 3xx is the answer and is never followed,
// so a token is never carried to another address.
typedef struct {
    const char *method, *url;
    const char *bearer;         // NULL: none
    const char *body;           // NULL: none
    size_t body_len;
    const char *content_type;   // of body; NULL: application/json
    const char *accept;         // NULL: none
    int timeout_ms;
    int no_redirect;
} PlatHttpRequest;
PlatHttpResult plat_http_ex(const PlatHttpRequest *q, char *out, size_t cap);

// A mod's debug log of every request above, when it has one: called once each request ends, on its thread, with its
// method, the URL up to its query (which may carry a code), the status (0: no answer, err says why), the body's bytes
// and how long it took. NULL (the default): none. A bearer or a body never reaches it.
typedef void (*PlatHttpLogFn)(const char *method, const char *url, int status, size_t bytes, unsigned ms, const char *err);
void plat_http_set_logger(PlatHttpLogFn fn);

#endif
