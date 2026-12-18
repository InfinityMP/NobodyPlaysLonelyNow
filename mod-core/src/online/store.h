// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// The shared account store: one file per user of the computer that every mod built on this core reads and writes, so
// one sign-in, one PIN and one consent at an identity origin (an Identity Provider, or a server that keeps its own
// accounts) hold in every game. One account per origin.
//
// Where: <plat_config_dir("Infinity")>accounts.dat on Windows (%APPDATA%\Infinity\), protected for the current user
// with the data protection API (entropy STORE_PURPOSE); <plat_config_dir("infinity")>accounts.dat elsewhere
// ($XDG_CONFIG_HOME/infinity/ or ~/.config/infinity/), plain text in a file of mode 0600 in a folder of mode 0700.
//
// Inside: UTF-8 lines "key=value" (LF; CRLF read too), the value the rest of the line, unescaped, never with a line
// break. Blank lines and lines starting with '#' are ignored. The first line is "v=1".
//   v=1
//   rev=<n>                       counts the writes: how another process sees a change
//   acct.<k>.origin=<address>     the origin's address as seatapi_base spells it (no "#identity" tag)
//   acct.<k>.identity=1           the origin is an Identity Provider (absent: a server's own accounts)
//   acct.<k>.name=<gamertag>      as the server spells it
//   acct.<k>.pin=<6 digits>
//   acct.<k>.consent=1            the privacy policy is accepted (0 or absent: not)
//   acct.<k>.privacy=<version>    the policy version accepted, when the server said
//   acct.<k>.discord=1            the account was made or signed in with Discord: its PIN is a fallback, not shown
//   acct.<k>.updated=<unix s>     when the account was last written
//   acct.<k>.out=<unix s>         signed out or deleted at (name and PIN then absent) ...
//   acct.<k>.out_name=<gamertag>  ... and which gamertag
// <k>: store_key(). A key this version does not know is kept as it is when the file is written again; a file whose v is
// higher than STORE_VERSION is read, never written.
//
// Writing: the lock file accounts.lock beside it (plat_lock_file; older than 10 s: left behind by a process that
// ended, taken away), the whole file read again, changed, written in one step (a temporary file, then a rename), the
// lock removed. Reading takes no lock.
//
// Every call reads or writes files: the core's worker only, never a game's or the present thread.
#ifndef NPLN_ONLINE_STORE_H
#define NPLN_ONLINE_STORE_H

#include "../seatapi.h"

#include <stddef.h>
#include <stdint.h>

#define STORE_PURPOSE "infinity/accounts/v1"
enum { STORE_VERSION = 1, STORE_MAX = 64 * 1024 };

typedef struct StoreAccount {
    char name[SEATAPI_NAME_MAX + 1];      // "" when none
    char pin[SEATAPI_SECRET_MAX + 1];      // the PIN, or a device key (seatapi_is_device_key)
    int consent;
    char privacy[SEATAPI_PRIVACY_VERSION_MAX + 1];
    int discord;                           // made (or signed in) with Discord: its PIN is a fallback, not shown
    long long updated;
    long long out;                         // signed out at (0: never); out_name says who
    char out_name[SEATAPI_NAME_MAX + 1];
} StoreAccount;

// The folder the store is in from now on (UTF-8, with or without a trailing separator); NULL or "": the user's own
// (above). For tests, and a mod that must keep it elsewhere. Before the core starts.
void store_set_dir(const char *dir);
// The file's path into out. 1 on success.
int store_path(char *out, size_t cap);

// <k> of an accounts address (tagged or not): 16 lower-case hex digits of the FNV-1a 64-bit hash of the address as
// seatapi_base spells it, untagged, every byte lower-cased. 0 when it is no address. Pure.
int store_key(const char *accounts, char out[17]);

// What the store holds for the origin of accounts: 1 an account (name and PIN), 0 none (out->out may say it was signed
// out), -1 the store cannot be read (not this user's, damaged, from another computer): the caller changes nothing.
int store_get(const char *accounts, StoreAccount *out);
// a's name, PIN, consent, privacy and discord for the origin of accounts (out and out_name ignored), unless the store holds
// them already. 1 written or nothing to change; 0 not written (no lock in time, read-only, a disk error).
int store_put(const char *accounts, const StoreAccount *a);
// The account of that origin goes: signed out (or deleted) everywhere. Only when the store holds name (any letter case)
// or no account at all. 1 written or nothing to change, 0 not written.
int store_remove(const char *accounts, const char *name);

// 1 when the file changed since the last call (another process wrote it, or this one), 0 when not. The first call
// says 1. Cheap: the file's time and size.
int store_changed(void);
// 1 while the store is read-only here (a newer version wrote it).
int store_read_only(void);

#endif
