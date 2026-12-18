// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// A server's privacy policy: see policy.h. One state behind a lock; the request is a job of the core's worker.
#include "policy.h"

#include "core.h"
#include "../plat.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static PlatLock g_lock = PLAT_LOCK_INIT;
static PolicyView g_view;
static char *g_text;        // POLICY_MAX + 1 bytes once a text came; under g_lock
static char g_asked[256];   // the server the queued job asks; under g_lock

static void job_fetch(void *arg) {
    (void)arg;
    char base[300];
    plat_lock_shared(&g_lock);
    snprintf(base, sizeof base, "%s", g_asked);
    plat_unlock_shared(&g_lock);
    if (!base[0]) return;
    char *text = malloc(POLICY_MAX + 1);
    SeatApiPrivacy info;
    memset(&info, 0, sizeof info);
    SeatApiResult r = {0};
    if (text) {
        text[0] = 0;
        r = seatapi_privacy_get(base, text, POLICY_MAX + 1, &info);
    }
    plat_lock(&g_lock);
    if (!strcmp(g_asked, base)) {   // not an older answer to a newer question
        g_view.state = r.status == 200 ? POLICY_READY : r.status == 404 ? POLICY_NOT_PUBLISHED : POLICY_UNREACHABLE;
        g_view.len = 0, g_view.truncated = 0;
        snprintf(g_view.version, sizeof g_view.version, "%s", info.version);
        g_view.enforced = info.enforced;
        if (g_view.state == POLICY_READY) {
            free(g_text);
            g_text = text, text = NULL;
            g_view.len = strlen(g_text);
            g_view.truncated = info.truncated;
        }
        g_view.rev++;
    }
    plat_unlock(&g_lock);
    free(text);
    online_core_log("policy: %d", r.status);
    online_core_edit(NULL, NULL);
}

int policy_want(const char *server, int again) {
    char base[300];
    if (!server || !server[0] || !seatapi_base(server, base, sizeof base)) return 0;
    plat_lock(&g_lock);
    int same = !strcmp(g_view.server, base);
    int ask = !same || g_view.state == POLICY_NONE || (again && g_view.state != POLICY_LOADING);
    if (ask) {
        snprintf(g_view.server, sizeof g_view.server, "%s", base);
        snprintf(g_asked, sizeof g_asked, "%s", base);
        g_view.state = POLICY_LOADING;
        g_view.version[0] = 0;
        g_view.len = 0, g_view.enforced = g_view.truncated = 0;
        g_view.rev++;
    }
    plat_unlock(&g_lock);
    if (!ask) return 1;
    if (online_core_post(job_fetch, NULL)) return 1;
    plat_lock(&g_lock);
    g_view.state = POLICY_NONE, g_view.rev++;
    plat_unlock(&g_lock);
    return 0;
}

void policy_view(PolicyView *out) {
    plat_lock_shared(&g_lock);
    *out = g_view;
    plat_unlock_shared(&g_lock);
}

size_t policy_text(char *out, size_t cap) {
    size_t n = 0;
    if (!cap) return 0;
    plat_lock_shared(&g_lock);
    if (g_view.state == POLICY_READY && g_text) {
        n = g_view.len < cap - 1 ? g_view.len : cap - 1;
        memcpy(out, g_text, n);
    }
    plat_unlock_shared(&g_lock);
    out[n] = 0;
    return n;
}

void policy_reset(void) {
    plat_lock(&g_lock);
    uint32_t rev = g_view.rev;
    memset(&g_view, 0, sizeof g_view);
    g_view.rev = rev + 1;
    g_asked[0] = 0;
    free(g_text);
    g_text = NULL;
    plat_unlock(&g_lock);
}
