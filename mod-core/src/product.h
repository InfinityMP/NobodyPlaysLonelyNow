// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The product a mod is released as: the names the seat server's client says. A game's mod gives them to the compiler
// (-DNPLN_PRODUCT_ID="\"examplemp\"" ...); without them it builds under a neutral name, as its test does. Every one is a
// string literal.
#ifndef NPLN_PRODUCT_H
#define NPLN_PRODUCT_H

// Lowercase id: the HTTP user agent.
#ifndef NPLN_PRODUCT_ID
#define NPLN_PRODUCT_ID "npln"
#endif
// The game's id at the Identity Provider, which its passes name: the product's id, unless it is known there under another one.
#ifndef NPLN_PRODUCT_GAME
#define NPLN_PRODUCT_GAME NPLN_PRODUCT_ID
#endif
// The app key its developer copied from the network's site ("": it has none): public, and in every copy (seatapi.h).
#ifndef NPLN_PRODUCT_APP_KEY
#define NPLN_PRODUCT_APP_KEY ""
#endif
// The product's own seat server ("": none) and the addresses it once had, lowercase, separated by ',' and the oldest
// first ("": none). seatapi.h.
#ifndef NPLN_DEFAULT_SERVER
#define NPLN_DEFAULT_SERVER ""
#endif
#ifndef NPLN_RETIRED_SERVER
#define NPLN_RETIRED_SERVER ""
#endif

#endif
