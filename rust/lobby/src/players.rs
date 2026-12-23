// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Who plays here, for a game that has no seat server.
//!
//! By default a player signs in with the ticket the game's seat server signed for it, and is known by its gamertag.
//! A server program that knows its players another way (accounts of its own, a network's) says who they are instead:
//! it gives the [`Core`] its [`Players`] ([`Core::with_players`]). Such a player is known by a key that never changes,
//! so a new name takes nothing away from it.
//!
//! What the seat server tells the Core otherwise, the program tells it then, with keys where gamertags would be:
//!
//! - [`Core::live_sessions`] and [`Core::unknown_sessions`] name the players here, by key; the answer goes to
//!   [`Core::roster`]: who still plays, and their friends. Until a player's first one its friend list waits, so sync
//!   when [`Core::roster_signal`] wakes, and every few seconds.
//! - [`Core::set_bans`] says who is refused; [`Core::pending_bans`] are the bans the Core made itself (a game that
//!   claimed to be somebody else), to be kept by the program.
//!
//! [`Core`]: crate::Core
//! [`Core::with_players`]: crate::Core::with_players
//! [`Core::live_sessions`]: crate::Core::live_sessions
//! [`Core::unknown_sessions`]: crate::Core::unknown_sessions
//! [`Core::roster`]: crate::Core::roster
//! [`Core::roster_signal`]: crate::Core::roster_signal
//! [`Core::set_bans`]: crate::Core::set_bans
//! [`Core::pending_bans`]: crate::Core::pending_bans

use std::net::IpAddr;

/// A player, as the server program knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    /// What it is known by for good, whatever it is called: its account. Its user id comes from it
    /// ([`crate::users::ticket_user_id`]). Letter case makes no difference, and no two players share one.
    pub key: String,
    /// The name others see. A game that writes another one for itself claims to be somebody else.
    pub name: String,
}

impl Known {
    /// The key, where it isn't the name.
    pub(crate) fn own_key(&self) -> Option<&str> {
        (self.key != self.name).then_some(self.key.as_str())
    }
}

/// Who may sign in.
pub trait Players: Send + Sync + 'static {
    /// The player `token` belongs to, or why it is refused, in words the player may read. `peer` is where its game is;
    /// `None` when the voice relay asks who one of its players is. The Core waits for the answer: it must come at once,
    /// and nothing here may call the Core.
    fn sign_in(&self, token: &str, peer: Option<IpAddr>) -> Result<Known, String>;
}