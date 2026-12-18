// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The providers of online play: see providers.h. The list and the choice are two words read with plat_load; the
// setting is the worker's.
#include "providers.h"

#include "core.h"
#include "servers.h"
#include "../plat.h"

#include <ctype.h>
#include <stddef.h>

#define SETTING_PROVIDER "provider"

static const OnlineProvider *g_list;   // providers_set: before any other thread looks
static volatile int32_t g_count, g_current, g_picked;
static volatile int32_t g_saving;   // a choice waits to be written: the setting is not what the player chose yet

void providers_set(const OnlineProvider *list, int n) {
    int count = 0;
    while (list && count < n && count < PROVIDERS_MAX && list[count].id && list[count].id[0] && list[count].name) count++;
    plat_store(&g_count, 0);
    g_list = list;
    plat_store(&g_current, 0);
    plat_store(&g_picked, 0);
    plat_store(&g_saving, 0);
    plat_store(&g_count, count);
}

int providers_picked(void) { return providers_count() > 0 && plat_load(&g_picked) != 0; }

int providers_count(void) { return (int)plat_load(&g_count); }

const OnlineProvider *providers_at(int index) { return index >= 0 && index < providers_count() ? &g_list[index] : NULL; }

int providers_find(const char *id) {
    if (!id || !*id) return -1;
    for (int i = 0; i < providers_count(); i++) {
        const char *a = g_list[i].id, *b = id;
        while (*a && *b && tolower((unsigned char)*a) == tolower((unsigned char)*b)) a++, b++;
        if (!*a && !*b) return i;
    }
    return -1;
}

int providers_current(void) {
    int n = providers_count(), at = (int)plat_load(&g_current);
    return !n ? -1 : at >= 0 && at < n ? at : 0;
}

const OnlineProvider *providers_chosen(void) { return providers_at(providers_current()); }

static void announce(void) {
    const OnlineProvider *p = providers_chosen();
    servers_set_default_beholder(p && p->directory ? p->directory : "");
}

static void nothing(OnlineSnapshot *s, void *arg) { (void)s, (void)arg; }

static void job_load(void *arg) {
    (void)arg;
    char id[64] = "";
    online_core_setting_get(SETTING_PROVIDER, id, sizeof id);
    int at = providers_find(id);
    if (!plat_load(&g_saving)) {   // (a choice made before this read ran stands: its save is queued behind)
        plat_store(&g_current, at < 0 ? 0 : at);
        plat_store(&g_picked, at >= 0);
    }
    announce();
    online_core_edit(nothing, NULL);   // a page that shows the choice is built again
}

int providers_load(void) { return online_core_post(job_load, NULL); }

static void job_save(void *arg) {
    (void)arg;
    const OnlineProvider *p = providers_chosen();
    plat_store(&g_saving, 0);
    if (!p) return;
    online_core_setting_set(SETTING_PROVIDER, p->id);
    online_core_log("providers: %s", p->id);
    online_core_edit(nothing, NULL);
}

int providers_choose(int index) {
    if (!providers_at(index)) return PROVIDERS_NO_SUCH;
    if (online_core_setup_locked() || !online_core_running()) return PROVIDERS_LOCKED;
    if (index == providers_current() && plat_load(&g_picked)) return PROVIDERS_OK;
    plat_store(&g_current, index);
    plat_store(&g_picked, 1);
    announce();
    plat_store(&g_saving, 1);
    if (online_core_post(job_save, NULL)) return PROVIDERS_OK;
    plat_store(&g_saving, 0);
    return PROVIDERS_LOCKED;
}
