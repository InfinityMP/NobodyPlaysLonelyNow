// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Launcher presence: a profile signed in with its PIN, without a seat. It
//! is what the friends API authenticates with, and it is what "online"
//! means for friends: the launcher is running (window or tray). It never
//! touches the seat pool. In memory: a seat-server restart signs launchers
//! out, and they sign in again with the PIN.
//!
//! A presence lasts `TTL_MS` past its last request (the friends long-poll
//! keeps it fresh), and is bound to the PIN hash it was made with: a new
//! PIN, a deleted or released profile, or a name taken over all end it.

use std::collections::{BTreeMap, HashMap};

use rand::RngCore;

use crate::names;

/// A presence without any request for this long is gone.
pub const TTL_MS: u64 = 90_000;
/// Presences per profile: several devices, and on each the launcher and the games it started, which sign in by
/// themselves.
const MAX_PER_NAME: usize = 16;

struct Entry {
    key: String,
    name: String,
    pin_hash: String,
    last_seen: u64,
    activity: Option<Activity>,
}

/// What a signed-in launcher says its player is doing: the game (its product id, e.g. `starfoxmp`), the server it
/// plays on (its public seat endpoint), and whether friends may join. Friends see it as "playing".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Activity {
    pub game: String,
    pub server: String,
    #[serde(default)]
    pub joinable: bool,
}

/// A game id (its product id, e.g. `starfoxmp`): 1-24 of `[a-z0-9-]`.
pub fn valid_game(game: &str) -> bool {
    (1..=24).contains(&game.len()) && game.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Activity {
    /// A game is a [`valid_game`]; a server, a URL `crate::token::valid_audience` takes.
    pub fn is_valid(&self) -> bool {
        valid_game(&self.game) && crate::token::valid_audience(&self.server)
    }
}

#[derive(Default)]
pub struct Presence {
    tokens: HashMap<String, Entry>,
    changes: u64,
}

pub struct Who {
    pub key: String,
    pub name: String,
    pub pin_hash: String,
}

impl Presence {
    /// A new presence for a profile whose PIN was just checked.
    pub fn sign_in(&mut self, name: &str, pin_hash: &str, now: u64) -> String {
        self.sweep(now);
        let key = names::key(name);
        // Oldest presences of this profile make room.
        let mut mine: Vec<(String, u64)> =
            self.tokens.iter().filter(|(_, e)| e.key == key).map(|(t, e)| (t.clone(), e.last_seen)).collect();
        mine.sort_by_key(|(_, seen)| *seen);
        let was_online = !mine.is_empty();
        while mine.len() >= MAX_PER_NAME {
            let (t, _) = mine.remove(0);
            self.tokens.remove(&t);
        }
        let mut b = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut b);
        let token: String = b.iter().map(|x| format!("{x:02x}")).collect();
        self.tokens.insert(
            token.clone(),
            Entry { key, name: name.to_string(), pin_hash: pin_hash.into(), last_seen: now, activity: None },
        );
        if !was_online {
            self.changes += 1;
        }
        token
    }

    /// The presence behind `token`, refreshed. The caller checks the PIN
    /// hash against the registry (and calls [`Presence::end`] if it moved).
    pub fn touch(&mut self, token: &str, now: u64) -> Option<Who> {
        let e = self.tokens.get_mut(token)?;
        if now.saturating_sub(e.last_seen) > TTL_MS {
            self.tokens.remove(token);
            self.changes += 1;
            return None;
        }
        e.last_seen = now;
        Some(Who { key: e.key.clone(), name: e.name.clone(), pin_hash: e.pin_hash.clone() })
    }

    pub fn end(&mut self, token: &str) {
        if let Some(e) = self.tokens.remove(token) {
            if !self.tokens.values().any(|x| x.key == e.key) {
                self.changes += 1;
            }
        }
    }

    /// End every presence of a profile (deleted, released, new PIN).
    pub fn end_name(&mut self, name: &str) {
        let key = names::key(name);
        let before = self.tokens.len();
        self.tokens.retain(|_, e| e.key != key);
        if self.tokens.len() != before {
            self.changes += 1;
        }
    }

    /// What the presence behind `token` is doing now (`None`: nothing, at the menu). Friends are told when it
    /// changes. False when there is no such presence.
    pub fn set_activity(&mut self, token: &str, activity: Option<Activity>) -> bool {
        let Some(e) = self.tokens.get_mut(token) else { return false };
        if e.activity != activity {
            e.activity = activity;
            self.changes += 1;
        }
        true
    }

    /// The activity of the profile `key`: its most recently seen live presence that has one.
    pub fn activity(&self, key: &str, now: u64) -> Option<&Activity> {
        self.tokens
            .values()
            .filter(|e| e.key == key && now.saturating_sub(e.last_seen) <= TTL_MS && e.activity.is_some())
            .max_by_key(|e| e.last_seen)
            .and_then(|e| e.activity.as_ref())
    }

    pub fn online(&self, key: &str, now: u64) -> bool {
        self.tokens.values().any(|e| e.key == key && now.saturating_sub(e.last_seen) <= TTL_MS)
    }

    /// How many profiles are online, and the [`names::initials`] of each one playing, by game, in alphabetical
    /// order (a profile counts once, by its [`Self::activity`], however many devices it is signed in on).
    pub fn totals(&self, now: u64) -> (usize, BTreeMap<String, Vec<String>>) {
        let mut latest: HashMap<&str, Option<&Entry>> = HashMap::new();
        for e in self.tokens.values().filter(|e| now.saturating_sub(e.last_seen) <= TTL_MS) {
            let best = latest.entry(&e.key).or_default();
            if e.activity.is_some() && best.is_none_or(|b| e.last_seen > b.last_seen) {
                *best = Some(e);
            }
        }
        let mut games: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in latest.values().flatten() {
            if let Some(a) = &e.activity {
                games.entry(a.game.clone()).or_default().push(names::initials(&e.name));
            }
        }
        // Sorted: the order tells nothing about who is who from one reading to the next.
        games.values_mut().for_each(|initials| initials.sort_unstable());
        (latest.len(), games)
    }

    pub fn sweep(&mut self, now: u64) {
        let before = self.tokens.len();
        self.tokens.retain(|_, e| now.saturating_sub(e.last_seen) <= TTL_MS);
        if self.tokens.len() != before {
            self.changes += 1;
        }
    }

    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn count(&self) -> usize {
        self.tokens.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_touch_expire() {
        let mut p = Presence::default();
        let t = p.sign_in("Ana", "h1", 0);
        assert!(p.online("ana", 1));
        assert_eq!(p.touch(&t, 50_000).unwrap().name, "Ana");
        assert!(p.online("ana", 50_000 + TTL_MS));
        assert!(p.touch(&t, 50_001 + TTL_MS).is_none());
        assert!(!p.online("ana", 50_001 + TTL_MS));
    }

    #[test]
    fn activity_is_the_latest_presence_s_and_tells_friends() {
        let mut p = Presence::default();
        let (pc, deck) = (p.sign_in("Ana", "h", 0), p.sign_in("Ana", "h", 1));
        let sf = Activity { game: "starfoxmp".into(), server: "https://play.example.net:8001".into(), joinable: true };
        let c = p.changes();
        assert!(p.set_activity(&pc, Some(sf.clone())));
        assert_eq!((p.activity("ana", 2), p.changes()), (Some(&sf), c + 1));
        assert!(p.set_activity(&pc, Some(sf.clone())));
        assert_eq!(p.changes(), c + 1, "the same activity again is no change");
        let mk = Activity { game: "mkwmp".into(), server: "https://play.example.net:8000".into(), joinable: false };
        p.set_activity(&deck, Some(mk.clone()));
        p.touch(&deck, 10);
        assert_eq!(p.activity("ana", 10), Some(&mk), "the most recently seen presence's");
        p.set_activity(&deck, None);
        assert_eq!(p.activity("ana", 10), Some(&sf));
        assert!(!p.set_activity("nobody", None));
        assert!(sf.is_valid() && mk.is_valid());
        assert!(!Activity { game: "Star Fox".into(), ..sf.clone() }.is_valid());
        assert!(!Activity { server: "play.example.net".into(), ..sf }.is_valid());
    }

    #[test]
    fn totals_count_a_profile_once_by_its_latest_activity() {
        let mut p = Presence::default();
        let play = |game: &str| Some(Activity { game: game.into(), server: "https://play.example.net".into(), joinable: false });
        let (pc, deck) = (p.sign_in("Ana", "h", 0), p.sign_in("ana", "h", 5));
        p.sign_in("Bia", "h", 5);
        p.set_activity(&pc, play("mkwmp"));
        p.set_activity(&deck, play("starfoxmp"));
        assert_eq!(p.totals(5), (2, BTreeMap::from([("starfoxmp".to_string(), vec!["A".to_string()])])));
        p.set_activity(&deck, None);
        assert_eq!(p.totals(5), (2, BTreeMap::from([("mkwmp".to_string(), vec!["A".to_string()])])));
        assert_eq!(p.totals(6 + TTL_MS), (0, BTreeMap::new()), "lapsed, not swept yet");
    }

    #[test]
    fn at_most_so_many_per_profile_and_end_name() {
        let mut p = Presence::default();
        let first = p.sign_in("Ana", "h", 0);
        for i in 1..=MAX_PER_NAME as u64 {
            p.sign_in("ana", "h", i);
        }
        assert_eq!(p.count(), MAX_PER_NAME);
        assert!(p.touch(&first, 20).is_none(), "the oldest made room");
        let c = p.changes();
        p.end_name("ANA");
        assert_eq!((p.count(), p.changes()), (0, c + 1));
    }
}
