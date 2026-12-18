// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! PIN guessing, beyond the sliding windows of [`crate::limits`]. In memory, like them: a restart forgets the counts,
//! never a ban (bans are in the registry).
//!
//! - **A Discord account's wrong PINs through `/link`:** the first [`FREE_TRIES`] cost nothing; after that, each try
//!   waits twice as long as the one before (1 min, 2, 4, … up to an hour). [`BAN_AFTER`] wrong PINs within 48 hours
//!   ban that Discord account for good: someone who forgot a PIN asks a moderator long before that.
//! - **An address that gets wrong PINs for [`IP_NAMES`] different gamertags within 24 hours** is banned for the
//!   registry's address-ban days: a player has a gamertag or two; an address trying many is guessing.

use std::collections::HashMap;

pub const FREE_TRIES: usize = 3;
pub const BAN_AFTER: usize = 20;
pub const DISCORD_WINDOW_MS: u64 = 48 * 3_600_000;
pub const WAIT_FIRST_MS: u64 = 60_000;
pub const WAIT_MAX_MS: u64 = 3_600_000;
pub const IP_NAMES: usize = 5;
pub const IP_WINDOW_MS: u64 = 24 * 3_600_000;
/// Past this many keys, a count drops every key with nothing recent.
const SWEEP_AT: usize = 10_000;

/// How long to wait after `count` wrong PINs before the next try.
pub fn wait_ms(count: usize) -> u64 {
    if count < FREE_TRIES {
        return 0;
    }
    WAIT_FIRST_MS.saturating_mul(1 << (count - FREE_TRIES).min(20)).min(WAIT_MAX_MS)
}

/// A Discord account's wrong PIN, counted.
#[derive(Debug, PartialEq, Eq)]
pub struct Failed {
    /// Wrong PINs within the window, this one included.
    pub count: usize,
    /// Before the next try.
    pub wait_ms: u64,
    /// This one reached [`BAN_AFTER`].
    pub ban: bool,
}

#[derive(Default)]
pub struct Guesses {
    /// Wrong PIN times, by Discord id.
    discord: HashMap<String, Vec<u64>>,
    /// (name key, time) of wrong PINs, by address.
    ip: HashMap<String, Vec<(String, u64)>>,
}

impl Guesses {
    fn recent(&mut self, id: &str, now: u64) -> &mut Vec<u64> {
        if self.discord.len() > SWEEP_AT {
            self.discord.retain(|_, v| v.last().is_some_and(|t| now.saturating_sub(*t) < DISCORD_WINDOW_MS));
        }
        let v = self.discord.entry(id.to_string()).or_default();
        v.retain(|t| now.saturating_sub(*t) < DISCORD_WINDOW_MS);
        v
    }

    /// How long this Discord account must still wait before its next try (0: now).
    pub fn discord_wait(&mut self, id: &str, now: u64) -> u64 {
        let v = self.recent(id, now);
        let Some(last) = v.last().copied() else { return 0 };
        (last + wait_ms(v.len())).saturating_sub(now)
    }

    pub fn discord_failed(&mut self, id: &str, now: u64) -> Failed {
        let v = self.recent(id, now);
        v.push(now);
        let count = v.len();
        Failed { count, wait_ms: wait_ms(count), ban: count >= BAN_AFTER }
    }

    /// Count a wrong PIN for `name_key` from `ip`: true when the address has now guessed at [`IP_NAMES`] gamertags.
    pub fn ip_failed(&mut self, ip: &str, name_key: &str, now: u64) -> bool {
        if self.ip.len() > SWEEP_AT {
            self.ip.retain(|_, v| v.last().is_some_and(|(_, t)| now.saturating_sub(*t) < IP_WINDOW_MS));
        }
        let v = self.ip.entry(ip.to_string()).or_default();
        v.retain(|(_, t)| now.saturating_sub(*t) < IP_WINDOW_MS);
        v.push((name_key.to_string(), now));
        let mut names: Vec<&str> = v.iter().map(|(n, _)| n.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        names.len() >= IP_NAMES
    }

    /// Forget an address (it was just banned).
    pub fn forget_ip(&mut self, ip: &str) {
        self.ip.remove(ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIN: u64 = 60_000;

    #[test]
    fn the_wait_doubles_after_the_free_tries_up_to_an_hour() {
        let waits: Vec<u64> = (0..12).map(|n| wait_ms(n) / MIN).collect();
        assert_eq!(waits, [0, 0, 0, 1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn a_discord_account_waits_and_is_banned_at_twenty_in_two_days() {
        let mut g = Guesses::default();
        let mut now = 1_000_000;
        for n in 1..BAN_AFTER {
            assert_eq!(g.discord_wait("1", now), 0, "try {n} may go");
            let f = g.discord_failed("1", now);
            assert_eq!((f.count, f.ban), (n, false));
            if n >= FREE_TRIES {
                assert!(g.discord_wait("1", now + f.wait_ms - 1) > 0, "too early after {n}");
            }
            now += f.wait_ms;
        }
        assert!(now < DISCORD_WINDOW_MS, "a guesser gets to 20 within two days ({} h)", now / 3_600_000);
        assert!(g.discord_failed("1", now).ban);
        // Another account, untouched; and two days on, the count starts again.
        assert_eq!(g.discord_wait("2", now), 0);
        assert_eq!(g.discord_failed("1", now + DISCORD_WINDOW_MS + 1).count, 1);
    }

    #[test]
    fn an_address_guessing_at_five_gamertags_in_a_day_is_caught() {
        let mut g = Guesses::default();
        for _ in 0..10 {
            assert!(!g.ip_failed("1.2.3.4", "mine", 0), "one gamertag, many typos: fine");
        }
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            assert!(!g.ip_failed("1.2.3.4", n, i as u64));
        }
        assert!(!g.ip_failed("5.6.7.8", "d", 5), "another address");
        assert!(g.ip_failed("1.2.3.4", "d", 6), "the fifth gamertag");
        assert!(!g.ip_failed("9.9.9.9", "a", 0));
        for (i, n) in ["b", "c", "d"].iter().enumerate() {
            g.ip_failed("9.9.9.9", n, 1 + i as u64);
        }
        assert!(!g.ip_failed("9.9.9.9", "e", IP_WINDOW_MS + 1), "a day later the old ones are gone");
    }
}
