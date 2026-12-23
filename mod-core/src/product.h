// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The product a mod is released as: the names this core writes into files, addresses and what players read. A game's
// mod gives them to the compiler (-DNPLN_PRODUCT_ID="\"examplemp\"" ...); without them the core builds under its own
// neutral names, as its tests do. Every one is a string literal: the sources join them to their own text.
#ifndef NPLN_PRODUCT_H
#define NPLN_PRODUCT_H

// Lowercase id: <id>.log, <id>.toml, mods/<id>, <id>-updater, <id>-mod-<version>.zip, .<id>-update, the HTTP
// user agent, the first line of SHA256SUMS.
#ifndef NPLN_PRODUCT_ID
#define NPLN_PRODUCT_ID "npln"
#endif
// The game's id at the directory (/v2/<id>/listings) and the Identity Provider (presence, invitations): the product's
// id, unless the product is known there under another one.
#ifndef NPLN_PRODUCT_GAME
#define NPLN_PRODUCT_GAME NPLN_PRODUCT_ID
#endif
// The app key its developer copied from the network's site ("": it has none): public, and in every copy (seatapi.h).
#ifndef NPLN_PRODUCT_APP_KEY
#define NPLN_PRODUCT_APP_KEY ""
#endif
// The name players read.
#ifndef NPLN_PRODUCT_NAME
#define NPLN_PRODUCT_NAME "NPLN"
#endif
// The GitHub repository of its releases and its issues, "owner/name".
#ifndef NPLN_PRODUCT_REPO
#define NPLN_PRODUCT_REPO "example/npln"
#endif
// Prefix of its environment variables, without the underscore: <ENV>_UPDATE_API, <ENV>_DATA_DIR, <ENV>_REPORT_DIR...
#ifndef NPLN_PRODUCT_ENV
#define NPLN_PRODUCT_ENV "NPLN"
#endif
// The program that loads the mod (a recompiled game's runtime), as players know it; no spaces.
#ifndef NPLN_RUNTIME_NAME
#define NPLN_RUNTIME_NAME "Runtime"
#endif
// What that runtime may put before a key of its settings file ("": nothing), any case.
#ifndef NPLN_RUNTIME_KEY_PREFIX
#define NPLN_RUNTIME_KEY_PREFIX ""
#endif
// A network the bug form has a field for ("": none): named there when the report's network is exactly this.
#ifndef NPLN_FORM_NETWORK
#define NPLN_FORM_NETWORK ""
#endif
// The product's own seat server ("": none) and the addresses it once had, lowercase, separated by ',' and the oldest
// first ("": none). seatapi.h.
#ifndef NPLN_DEFAULT_SERVER
#define NPLN_DEFAULT_SERVER ""
#endif
#ifndef NPLN_RETIRED_SERVER
#define NPLN_RETIRED_SERVER ""
#endif
// The public half of the key its releases are signed with, "kid:base64url" ("": its releases are not signed). With a
// key a release is <id>-mod-<version>.zip, SHA256SUMS and SHA256SUMS.sig, and the updater takes it only under that
// key's signature; without one it is the zip and SHA256SUMS, and the updater checks the zip's hash against the list.
#ifndef NPLN_RELEASE_KEY
#define NPLN_RELEASE_KEY ""
#endif

#endif
