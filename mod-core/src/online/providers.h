// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The providers of online play: who runs the servers the game goes online on. A mod lists the ones it knows (its own
// community servers first; another network later), the player picks one on the servers page, and the choice decides
// what that page and the profile page show. The choice is the setting `provider` (a provider's id; empty or unknown:
// the first of the list), and the announcer the server list asks while the player named none is the chosen provider's
// (servers_set_default_beholder).
//
// The list is the mod's own and static; nothing here asks a server. The choice is read and written on the online
// core's worker (core.h); providers_current answers from memory, on any thread.
#ifndef NPLN_ONLINE_PROVIDERS_H
#define NPLN_ONLINE_PROVIDERS_H

enum { PROVIDERS_MAX = 8 };

typedef struct OnlineProvider {
    const char *id;          // what the setting holds: lowercase letters, digits, - and _; never changed once released
    const char *name;        // what the player reads
    const char *about;       // one line under the choice; NULL: none
    const char *directory;   // the announcer its servers are listed by; "" or NULL: none known, the player names one
} OnlineProvider;

// The mod's providers, the default first. Kept, not copied (static data); at most PROVIDERS_MAX (the rest is ignored),
// and one without an id or a name ends the list. The choice becomes the first until providers_load has read the
// setting. Before the pages are built.
void providers_set(const OnlineProvider *list, int n);
int providers_count(void);
const OnlineProvider *providers_at(int index);   // NULL outside the list
// The index of the provider with this id, letter case ignored; -1 when there is none (also NULL and "").
int providers_find(const char *id);
// The provider in use: its index (0 when the setting names none of the list), -1 while there is no list. No I/O.
int providers_current(void);
const OnlineProvider *providers_chosen(void);    // providers_at(providers_current())
// 1 once the player chose: the setting names a provider of the list (read by providers_load, or written by
// providers_choose). 0: the provider in use is only the list's first, and a setup may still ask.
int providers_picked(void);

// Reads the setting on the core's worker and gives the server list the provider's announcer. 1 queued; 0 when the
// core does not run.
int providers_load(void);
// The player's choice: in use at once (providers_current, the announcer), written to the setting on the worker.
enum { PROVIDERS_OK, PROVIDERS_NO_SUCH, PROVIDERS_LOCKED };
// PROVIDERS_LOCKED: the game went online with the setup (online_core_setup_locked), or the core does not run.
// Choosing the provider in use writes the setting when it was not there yet (providers_picked).
int providers_choose(int index);

#endif
