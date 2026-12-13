// The Infinity Account page: the one place a player of any mod gets onto Infinity and sees how they are connected.
// Described with the runtime's own page builder (inf_ui.h), so it is the same page in the start screen and in game.
//
// Signed out it is a three-step welcome, one action per step:
//   1. pick a gamertag (the server makes its PIN, shown once) - or sign in with one the player has;
//   2. link Discord (the avatar shows as soon as the network has it); skippable where the server doesn't ask for it;
//   3. "You're good to go!" and the mod's play button.
// Signed in it is the player (avatar, gamertag, server) with play, then the details as rows: server, Discord, PIN,
// the mod's own status lines, and the rarer actions (check, sign out, Advanced: the server list, an address, the
// directory, deleting the gamertag). Alerts (the last error, the mod's own, "you're playing online") sit on top.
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
