// The Infinity Account page: the one place a player of any mod gets onto Infinity and sees how they are connected.
// Described with the runtime's own page builder (inf_ui.h), so it is the same page in the start screen and in game.
//
// A hero banner (the mod's, InfHero) heads it. Signed out it is a three-step welcome, one main action per step:
//   1. pick a gamertag (the server makes its PIN, shown once) - or sign in with one the player has;
//   2. link Discord (the avatar pops into the banner as soon as the network has it); skippable where the server
//      doesn't ask for it;
//   3. "You're good to go!" and the mod's play button.
// Signed in it is the player in the banner (avatar, gamertag, server) with play, then the status as a list with a dot
// each: server, Discord, privacy, the mod's own lines (its seat). The rarer things wait in a closed "Manage" group: the
// PIN, check, Advanced, sign out. Alerts (the last error, the mod's own, "you're playing online") sit on top.
//
// Two parts of their own, each with Back: Privacy (the consent: what the game keeps, the mod's notes, the switch and
// its withdrawal; then the server's policy, in the runtime's document area or in a browser) and Advanced (the server
// list: name, region, players and round trip, the one in use, Hide, "Closest first", the hidden ones to show again;
// a server by its address, the directory, deleting the gamertag). A mod needs no server or privacy page of its own.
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
