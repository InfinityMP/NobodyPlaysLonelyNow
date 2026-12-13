// The Infinity Account page: the one place a player of any mod gets onto Infinity and sees how they are connected.
// Described with the runtime's own page builder (inf_ui.h), so it is the same page in the start screen and in game.
//
// A hero banner (the mod's, InfHero) heads it. Signed out it is a wizard, centred, one thing per screen:
//   1. Join via Discord (one button; then the code in the browser, and a QR code of its page for a phone);
//   2. Choose a gamertag (a new account only: its Discord @handle to start with);
//   3. Our rules: the privacy policy, read in the runtime's sidebar, and its switch; switched on, it goes on by itself;
//   4. Thank you, and Take me to the game.
// No server chosen yet: the engine connects to one meanwhile, the best official one first, else a community one. Advanced,
// one quiet press away: a gamertag and its PIN, a new gamertag (the server makes its PIN, shown once), the servers.
// Opened again signed in it is the account home: the player in the banner (avatar, gamertag, server), play, the mod's
// own lines (its seat), then a few rows: Discord and the PIN for a gamertag with a PIN, Privacy, Advanced (the servers),
// Sign out.
// Alerts (the last error, the mod's own, "you're playing online") sit on top.
//
// Parts of their own, each with Back: Privacy (the consent: what the game keeps, the mod's notes, the switch and its
// withdrawal; deleting the gamertag; the server's policy, in the runtime's document area or in a browser) and the servers
// (the list: name, region, players and round trip, the one in use, Hide, "Closest first", the hidden ones to show
// again; a server by its address, the directory). A mod needs no server or privacy page of its own.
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
