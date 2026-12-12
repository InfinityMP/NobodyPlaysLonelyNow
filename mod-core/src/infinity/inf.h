// The Infinity engine for a mod: fills the overlay's InfAccountView (account_view.h) from mod-core's online services
// (online/account.h, online/servers.h) and gives the overlay their actions. What a mod adds:
//
//   once, after online_core_start:   inf_start(); inf_set_links(discord_url, privacy_url, open_url);
//   its "Account" entry:             inf_open();
//   its overlay callback, each frame:
//       if (inf_overlay_is_open()) { InfAccountView v; inf_view(&v); inf_overlay_draw(&frame, &v, inf_actions()); }
//   and while inf_overlay_is_open(): the runtime's overlay shown and the input captured (with text while
//   inf_overlay_wants_text()).
//
// inf_view and the actions only copy state and queue work on the core's worker: no I/O, so they run on the present
// thread. inf_view and inf_actions from the one drawing thread; the rest from any thread.
#ifndef INF_INF_H
#define INF_INF_H

#include "account_view.h"
#include "inf_overlay.h"

#ifdef __cplusplus
extern "C" {
#endif

// After online_core_start: the servers' files read (no network). Again after a stop and start is fine.
void inf_start(void);
// The pages the overlay offers to open (NULL or "": not offered), and how the mod opens one (its runtime's or the
// system's browser; NULL: none is offered). Copied.
void inf_set_links(const char *discord_url, const char *privacy_url, void (*open_url)(const char *url));
// Opens the overlay with no old error shown.
void inf_open(void);

void inf_view(InfAccountView *out);
const InfAccountActions *inf_actions(void);

#ifdef __cplusplus
}
#endif

#endif
