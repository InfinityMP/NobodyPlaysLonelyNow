// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// A server's privacy policy, for the page that shows it before the player accepts it: GET {server}/privacy (Markdown)
// with the version and whether the server enforces the consent (seatapi_privacy_get), read on the online core's
// worker and kept in memory for one server at a time. The consent itself is online/account.h's account_set_consent,
// given the version that was shown here.
//
// A page calls policy_want from its build (it never waits), reads policy_view, and copies the text once per rev.
#ifndef NPLN_ONLINE_POLICY_H
#define NPLN_ONLINE_POLICY_H

#include "../seatapi.h"

#include <stddef.h>
#include <stdint.h>

enum {
    POLICY_NONE,            // nothing asked yet
    POLICY_LOADING,
    POLICY_READY,           // the text is held
    POLICY_NOT_PUBLISHED,   // the server answered and has no policy of its own (404)
    POLICY_UNREACHABLE,     // no answer, or not a server's: policy_want(server, 1) asks again
};
enum { POLICY_MAX = 256 * 1024 };   // a text longer than this is cut (truncated)

typedef struct PolicyView {
    int state;              // POLICY_*
    uint32_t rev;           // counts the changes
    char server[300];       // the address the state is about ("" before any)
    char version[SEATAPI_PRIVACY_VERSION_MAX + 1];   // what a consent names; "" when the server says none
    int enforced, truncated;
    size_t len;             // the text's bytes
} PolicyView;

// The policy of server is wanted: asked for when another server's is held, when none was asked, or with again after
// a failure. 1 held, loading or queued; 0 when server is no address or the core does not run. Any thread.
// The consent is the accounts' (account_set_consent): pass the accounts address (OnlineSnapshot.accounts), so the
// policy shown is the one of the Identity Provider the server names. (A server's own address works too: a server that
// trusts an Identity Provider serves its policy and status.)
int policy_want(const char *server, int again);
void policy_view(PolicyView *out);
// The text into out (cap bytes with the NUL); returns its length, 0 while none is held.
size_t policy_text(char *out, size_t cap);
void policy_reset(void);    // forgets what is held (a core that starts again, the tests)

#endif
