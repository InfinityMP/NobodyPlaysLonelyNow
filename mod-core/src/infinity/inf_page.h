// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The Infinity Account page: the one place a player of any mod gets onto Infinity and sees how they are connected.
// Described with the runtime's own page builder (inf_ui.h), so it is the same page in the start screen and in game.
//
// A hero banner (the mod's, InfHero) heads it. Signed out, the way in is what the server's Identity Provider offers:
// - with Discord sign-in, a wizard, centred, one thing per screen; Discord is the only way in (the PIN stays the
//   device's hidden key, never asked for nor shown):
//   1. Join with Discord (one button; then the code in the browser, and a QR code of its page for a phone);
//   2. Choose a gamertag (a new account only: its Discord @handle to start with; asked whether it is free);
//   3. Our rules: the privacy policy, read in the runtime's sidebar, and its switch; switched on, it goes on by itself;
//   4. Thank you, and Take me to the game.
// - without it (a network of its own may run without Discord): a new gamertag, or a gamertag and its PIN, on the first
//   screen; the new PIN shown once, then Our rules.
// Until it is known which, "Connecting to Infinity..." and neither. No server chosen yet: the engine connects to one
// meanwhile, the best official one first, else a community one.
// Advanced, one quiet press away (and a row of the home): only the servers that answer now, official ones then
// community ones (name, host:port, players and round trip; pressed, one is used at once), then Other settings: Direct
// connection (a server by its address) and the directory listing (the default's address typed in). Back last.
// Opened again signed in it is the account home: the player in the banner (avatar, gamertag, server), play, the mod's
// own lines (its seat), then a few rows: Discord and the PIN for a gamertag with a PIN (not where Discord is the way
// in), Privacy, Advanced, Sign out.
// Alerts (the last error, the mod's own, "you're playing online") sit on top.
//
// Privacy is a part of its own, with Back: the consent (what the game keeps, the mod's notes, the switch and its
// withdrawal), deleting the gamertag, the server's policy (in the runtime's document area or in a browser). A mod needs
// no server or privacy page of its own.
//
// What it remembers between builds (the step's fields, the open part) is its own, kept for the one building thread.
#ifndef INF_INF_PAGE_H
#define INF_INF_PAGE_H

#include "account_view.h"
#include "inf_ui.h"

#ifdef __cplusplus
extern "C" {
#endif

// One build of the page, from the view of now; actions are queued through a. Pure apart from the page's own memory.
void inf_page_build(const InfUi *ui, const InfAccountView *v, const InfAccountActions *a);
void inf_page_reset(void);   // forget the fields and the open part (tests; a mod after a sign-out elsewhere is fine)

#ifdef __cplusplus
}
#endif

#endif
