// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The Infinity engine for a mod: the shared Account page (inf_page.h), filled from mod-core's online services
// (online/account.h, online/servers.h, online/friends.h). What a mod adds:
//
//   once, after online_core_start:   inf_start(); inf_set_links(discord_url, privacy_url, open_url);
//   its "Account" page's build:      InfUi ui = { ...its runtime's builder... }; inf_page(&ui);
//
// inf_page, inf_view and the actions only copy state and queue work on the core's worker: no I/O, so they run on the
// runtime's UI thread. inf_page, inf_view and inf_actions from that one thread; the rest from any thread.
#ifndef INF_INF_H
#define INF_INF_H

#include "account_view.h"
#include "inf_page.h"
#include "inf_ui.h"

#ifdef __cplusplus
extern "C" {
#endif

// After online_core_start: the servers' files read (no network). Again after a stop and start is fine.
void inf_start(void);
// The pages the Account page offers to open (NULL or "": not offered), and how the mod opens one (its runtime's or the
// system's browser; NULL: none is offered). Copied.
void inf_set_links(const char *discord_url, const char *privacy_url, void (*open_url)(const char *url));
// What this device is called in the account's device list after a Discord sign-in ("Steam Deck"; NULL: mod-core's
// guess: "Windows PC", "Linux PC", or "Steam Deck" when the system says so). Copied.
void inf_set_device_label(const char *label);
// What the mod forgets with the gamertag (its muted players, say): called on the UI thread when the page's "Delete my
// gamertag" was queued. It must only queue work of its own. NULL: nothing.
void inf_set_on_delete(void (*fn)(void));
// One build of the Account page. With ui->opened (the page just came on screen) old errors are no longer shown and the
// server list and the friends service are asked again.
void inf_page(const InfUi *ui);

void inf_view(InfAccountView *out);
const InfAccountActions *inf_actions(void);

#ifdef __cplusplus
}
#endif

#endif
