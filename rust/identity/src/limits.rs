// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Sliding-window rate limits for the profile endpoints, in memory.
//!
//! | bucket             | key        | limit          |
//! | register           | ip         | 5 per hour     |
//! | pin failures       | ip         | 10 per 15 min  |
//! | pin failures       | name       | 10 per hour    |
//! | joins              | ip         | 30 per minute  |
//! | launcher sign-ins  | ip         | 30 per minute  |
//! | friend requests    | profile    | 20 per hour (sent; refused ones count only in the next row) |
//! | friend request tries | profile  | 60 per hour    |
//! | game invitations   | profile    | 60 per hour    |
//! | friend answers     | profile    | 120 per hour   |
//! | friends reads      | presence   | 120 per minute |
//! | poll / heartbeat   | session    | 60 per minute  |
//! | lobby roster       | token      | 120 per minute |
//! | reports filed      | profile    | 5 per day      |
//! | reports filed      | ip         | 10 per day     |
//! | report withdrawals | profile    | 5 per day      |
//! | report reads       | presence   | 60 per minute  |
//! | status, profile    | ip         | 120 per minute |
//! | privacy answers    | presence   | 10 per minute  |
//! | privacy text       | ip         | (status bucket)|
//! | activity updates   | presence   | 30 per minute  |
//! | player profiles    | presence   | 60 per minute  |
//! | others' profiles   | profile    | 20 per minute (within the row above) |
//! | profile settings   | presence   | 10 per minute  |
//! | identity tokens    | presence   | 30 per minute  |
//! | play keys made     | profile    | 60 per hour    |
//! | Discord links      | Discord id | 10 per hour    |
//! | /link wrong PINs   | Discord id | 3 free, then waits doubling 1 min → 1 h; the 20th in 48 h bans it (guessing.rs) |
//! | wrong PINs, names  | ip         | 5 different gamertags in 24 h ban the address (guessing.rs) |
//! | seat checks        | ip         | 30 per minute  |
//! | PIN resets (bot)   | Discord id | 1 per 30 min   |
//! | the site's calls   | Discord id | 120 per minute |
//! | apps' pictures     | ip         | 120 per minute |
//! | seals sent         | ip         | 60 per minute  |
//! | gamertags made (bot) | Discord id | 10 tries per hour; none for 30 min after deleting or untying one |
//!
//! Every refusal is a 429 with Retry-After.
//!
//! With 10 wrong PINs per name per hour, guessing a 6-digit PIN takes on the
//! order of 5 years on average.

use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub max: usize,
    pub window_ms: u64,
}

pub const REGISTER_PER_IP: Limit = Limit { max: 5, window_ms: 3_600_000 };
pub const PIN_FAIL_PER_IP: Limit = Limit { max: 10, window_ms: 900_000 };
pub const PIN_FAIL_PER_NAME: Limit = Limit { max: 10, window_ms: 3_600_000 };
pub const JOIN_PER_IP: Limit = Limit { max: 30, window_ms: 60_000 };
pub const PRESENCE_PER_IP: Limit = Limit { max: 30, window_ms: 60_000 };
/// Friend requests that went out (a refused one, an unknown name say, is not one).
pub const FRIEND_ADD_PER_NAME: Limit = Limit { max: 20, window_ms: 3_600_000 };
/// Every friend request, refused or not: looking gamertags up by asking stays slow.
pub const FRIEND_TRY_PER_NAME: Limit = Limit { max: 60, window_ms: 3_600_000 };
/// Game invitations: their own count, so inviting never uses up "Add a friend".
pub const INVITE_PER_NAME: Limit = Limit { max: 60, window_ms: 3_600_000 };
pub const FRIEND_ACT_PER_NAME: Limit = Limit { max: 120, window_ms: 3_600_000 };
pub const FRIENDS_GET_PER_TOKEN: Limit = Limit { max: 120, window_ms: 60_000 };
pub const POLL_PER_SESSION: Limit = Limit { max: 60, window_ms: 60_000 };
pub const ROSTER_PER_TOKEN: Limit = Limit { max: 120, window_ms: 60_000 };
pub const READS_PER_IP: Limit = Limit { max: 120, window_ms: 60_000 };
/// Seals (`crate::seal`): an operator sends one for each version they approved.
pub const SEALS_PER_IP: Limit = Limit { max: 60, window_ms: 60_000 };
/// Players' pictures: a friends list has up to a hundred, and a house one address.
pub const PICTURES_PER_IP: Limit = Limit { max: 600, window_ms: 60_000 };
const DAY_MS: u64 = 86_400_000;
pub const REPORT_PER_NAME: Limit = Limit { max: 5, window_ms: DAY_MS };
pub const REPORT_PER_IP: Limit = Limit { max: 10, window_ms: DAY_MS };
pub const REPORT_WITHDRAW_PER_NAME: Limit = Limit { max: 5, window_ms: DAY_MS };
pub const PRIVACY_PER_TOKEN: Limit = Limit { max: 10, window_ms: 60_000 };
pub const REPORT_GET_PER_TOKEN: Limit = Limit { max: 60, window_ms: 60_000 };
pub const ACTIVITY_PER_TOKEN: Limit = Limit { max: 30, window_ms: 60_000 };
/// `/players/*` reads, per presence.
pub const PLAYERS_PER_TOKEN: Limit = Limit { max: 60, window_ms: 60_000 };
/// Looking up someone else's profile, per profile (whichever device asks): browsing others stays slow.
pub const PLAYER_LOOKUPS_PER_NAME: Limit = Limit { max: 20, window_ms: 60_000 };
/// Profile settings changed (who sees the friends list), per presence.
pub const SETTINGS_PER_TOKEN: Limit = Limit { max: 10, window_ms: 60_000 };
pub const ID_TOKENS_PER_TOKEN: Limit = Limit { max: 30, window_ms: 60_000 };
/// Play keys made: a launcher makes one for each game, once.
pub const PLAY_KEYS_PER_NAME: Limit = Limit { max: 60, window_ms: 3_600_000 };
pub const LINK_PER_DISCORD: Limit = Limit { max: 10, window_ms: 3_600_000 };
/// What the network's site asks for one person (`crate::site`).
pub const SITE_PER_DISCORD: Limit = Limit { max: 120, window_ms: 60_000 };
/// A Discord account's PIN resets (only the resets that happen count): one, then 30 minutes.
pub const PIN_RESET_PER_DISCORD: Limit = Limit { max: 1, window_ms: 30 * 60_000 };
/// A Discord account's tries to make a gamertag through the bot (taken names count).
pub const REGISTER_PER_DISCORD: Limit = Limit { max: 10, window_ms: 3_600_000 };
/// After a Discord account deletes or unties its gamertag, it makes no new one for 30 minutes (recorded on the delete).
pub const CREATE_AFTER_DROP: Limit = Limit { max: 1, window_ms: 30 * 60_000 };
/// Discord sign-ins started per address (each holds a code for 10 minutes).
pub const OAUTH_BEGIN_PER_IP: Limit = Limit { max: 20, window_ms: 600_000 };
/// The sign-in pages per address: a code typed, back from Discord, confirmed (codes aren't guessed here).
pub const OAUTH_PAGE_PER_IP: Limit = Limit { max: 30, window_ms: 600_000 };
/// Discord sign-ins of a Discord account that has a gamertag (each makes it a new PIN).
pub const SIGN_IN_PER_DISCORD: Limit = Limit { max: 10, window_ms: 3_600_000 };
/// A game server asking whether its seated players still play (every 30 s, in batches).
pub const SEAT_CHECKS_PER_IP: Limit = Limit { max: 30, window_ms: 60_000 };
/// A service asking which of the accounts it keeps something about are gone (now and then, in batches).
pub const ACCOUNTS_GONE_PER_IP: Limit = Limit { max: 60, window_ms: 60_000 };

#[derive(Default)]
pub struct Limiter {
    hits: HashMap<String, VecDeque<u64>>,
}

impl Limiter {
    fn trim(q: &mut VecDeque<u64>, window_ms: u64, now: u64) {
        while q.front().is_some_and(|&t| now.saturating_sub(t) >= window_ms) {
            q.pop_front();
        }
    }

    /// Milliseconds until `key` may act again, or 0 if it may now.
    pub fn wait_ms(&mut self, key: &str, l: Limit, now: u64) -> u64 {
        let Some(q) = self.hits.get_mut(key) else { return 0 };
        Self::trim(q, l.window_ms, now);
        if q.len() < l.max {
            0
        } else {
            (q.front().copied().unwrap_or(now) + l.window_ms).saturating_sub(now)
        }
    }

    pub fn record(&mut self, key: &str, l: Limit, now: u64) {
        let q = self.hits.entry(key.to_string()).or_default();
        Self::trim(q, l.window_ms, now);
        q.push_back(now);
    }

    /// Check and count in one step.
    pub fn take(&mut self, key: &str, l: Limit, now: u64) -> Result<(), u64> {
        match self.wait_ms(key, l, now) {
            0 => {
                self.record(key, l, now);
                Ok(())
            }
            w => Err(w),
        }
    }

    /// Forget `key`'s count (a new PIN: the old one's wrong tries no longer hold the new one back).
    pub fn forget(&mut self, key: &str) {
        self.hits.remove(key);
    }

    /// Forget idle keys (memory bound).
    pub fn sweep(&mut self, now: u64) {
        self.hits.retain(|_, q| q.back().is_some_and(|&t| now.saturating_sub(t) < 3_600_000));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forgotten_key_starts_over() {
        let mut l = Limiter::default();
        let lim = Limit { max: 2, window_ms: 1000 };
        l.record("k", lim, 0);
        l.record("k", lim, 1);
        assert!(l.wait_ms("k", lim, 2) > 0);
        l.forget("k");
        assert_eq!(l.wait_ms("k", lim, 2), 0);
    }

    #[test]
    fn window_slides() {
        let mut l = Limiter::default();
        let lim = Limit { max: 2, window_ms: 1000 };
        assert!(l.take("a", lim, 0).is_ok());
        assert!(l.take("a", lim, 100).is_ok());
        assert_eq!(l.take("a", lim, 200), Err(800));
        assert!(l.take("b", lim, 200).is_ok());
        assert!(l.take("a", lim, 1000).is_ok());
    }
}
