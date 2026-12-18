// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Groups: friends who go into matchmaking together, a leader and its followers.
//!
//! The flow as far as it is known: a follower asks for a delegation token for its leader
//! (GameSessionService/IssueUserDelegationToken) and hands it to the leader, whose matchmaking carries its followers'
//! tokens in its game-supplied string lists (CreateMatchmakingTicket field 3, JoinGameSession field 4,
//! CreateGameSessionCreationTicket field 3). Only that binds a follower to its leader here: the follower gave the token,
//! the leader presented it. A delegation that names a leader binds nothing by itself (user ids are known to anyone, so
//! naming one is no consent of that player's), and its token binds only to the leader it names. A game may also say
//! who follows whom in a document of its own ([`crate::GameRules::group_write`]), the follower's own: that binds only
//! to a leader that has already presented one of the follower's tokens ([`Groups::follow`]). The lobby keeps a bound
//! group together whatever order its members search in.

use std::collections::HashMap;

use tracing::warn;
use uuid::Uuid;

/// A delegation token lives this long (the game asks again before it expires).
pub const DELEGATION_TTL_SECS: u64 = 12 * 3600;
/// A follower bond nobody refreshed for this long is forgotten.
pub const BOND_TTL_SECS: f64 = 4.0 * 3600.0;
/// Tokens kept at once (a client could ask in a loop; the oldest go first).
const MAX_DELEGATIONS: usize = 4096;
/// What a delegation token of this product starts with.
pub fn token_prefix() -> String {
    format!("{}-delegation-", product::get().id)
}

#[derive(Clone, Debug)]
struct Delegation {
    /// Who asked (the follower).
    follower: String,
    /// The other user the request named, if it named one (the leader).
    leader: Option<String>,
    /// The leader that presented this token ([`Groups::from_strings`]): its consent to lead the follower.
    presented_by: Option<String>,
    at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bond {
    pub leader: String,
    /// What bound it: "ticket" (the leader presented the follower's token) or "document" (the follower's own, once the
    /// leader had presented its token).
    pub via: &'static str,
    pub at: f64,
}

#[derive(Default)]
pub struct Groups {
    delegations: HashMap<String, Delegation>,
    /// follower uid -> its leader.
    bonds: HashMap<String, Bond>,
}

impl Groups {
    /// A new delegation token for `follower` (to follow `leader`, when the request named one). Nothing is bound yet:
    /// the follower is bound when its leader presents the token ([`Groups::from_strings`]), and a token that names a
    /// leader binds only to that leader.
    pub fn issue(&mut self, follower: &str, leader: Option<&str>, now: f64) -> String {
        if self.delegations.len() >= MAX_DELEGATIONS {
            if let Some(oldest) = self.delegations.iter().min_by(|a, b| a.1.at.total_cmp(&b.1.at)).map(|(k, _)| k.clone()) {
                self.delegations.remove(&oldest);
            }
        }
        let token = format!("{}{}", token_prefix(), Uuid::new_v4());
        let leader = leader.filter(|l| *l != follower).map(str::to_owned);
        self.delegations.insert(token.clone(), Delegation { follower: follower.to_owned(), leader, presented_by: None, at: now });
        token
    }

    /// `follower` follows `leader`. Returns true when that is new (for the log). Only after the leader's consent
    /// ([`Groups::from_strings`], [`Groups::follow`]).
    fn bind(&mut self, follower: &str, leader: &str, via: &'static str, now: f64) -> bool {
        if follower == leader || follower.is_empty() || leader.is_empty() {
            return false;
        }
        // A leader can't follow its own follower: the newer bond wins.
        if self.bonds.get(leader).is_some_and(|b| b.leader == follower) {
            self.bonds.remove(leader);
        }
        let new = self.bonds.get(follower).map_or(true, |b| b.leader != leader);
        self.bonds.insert(follower.to_owned(), Bond { leader: leader.to_owned(), via, at: now });
        new
    }

    /// `uid` stopped following (its game says it's no follower any more).
    pub fn unbind(&mut self, uid: &str) -> Option<Bond> {
        self.bonds.remove(uid)
    }

    /// Our tokens in a game-supplied string list sent by `caller` (a leader's ticket or join): each live one binds
    /// its follower to the caller, unless its request named another leader (refused). Returns the followers bound.
    pub fn from_strings(&mut self, caller: &str, strings: &[String], now: f64) -> Vec<String> {
        let mut bound = Vec::new();
        for s in strings {
            let Some(d) = self.delegations.get_mut(s.as_str()).filter(|d| now - d.at < DELEGATION_TTL_SECS as f64) else { continue };
            if crate::users::same_user(&d.follower, caller) {
                continue;
            }
            if let Some(named) = d.leader.as_deref().filter(|l| !crate::users::same_user(l, caller)) {
                warn!(follower = %d.follower, named_leader = %named, presenter = %caller, "delegation token presented by another than the leader it names: refused");
                continue;
            }
            d.presented_by = Some(caller.to_owned());
            let follower = d.follower.clone();
            self.bind(&follower, caller, "ticket", now);
            bound.push(follower);
        }
        bound
    }

    /// Has `leader` agreed to lead `follower`: did it present one of `follower`'s live tokens?
    pub fn consented(&self, follower: &str, leader: &str, now: f64) -> bool {
        self.delegations.values().any(|d| {
            now - d.at < DELEGATION_TTL_SECS as f64
                && crate::users::same_user(&d.follower, follower)
                && d.presented_by.as_deref().is_some_and(|p| crate::users::same_user(p, leader))
        })
    }

    /// `follower`'s own document says it follows `leader` ([`crate::GameRules::group_write`]): bound only when the
    /// leader has consented ([`Groups::consented`]); a document alone names anyone. `None`: refused; else whether the
    /// bond is new.
    pub fn follow(&mut self, follower: &str, leader: &str, now: f64) -> Option<bool> {
        self.consented(follower, leader, now).then(|| self.bind(follower, leader, "document", now))
    }

    /// The follower whose token `token` is, when `leader` may use it: the request it came from named nobody else.
    pub fn delegated(&self, token: &str, leader: &str, now: f64) -> Option<&str> {
        let d = self.delegations.get(token).filter(|d| now - d.at < DELEGATION_TTL_SECS as f64)?;
        let theirs = d.leader.as_deref().map_or(true, |l| crate::users::same_user(l, leader));
        (theirs && !crate::users::same_user(&d.follower, leader)).then_some(d.follower.as_str())
    }

    /// The leader `uid` follows, if any.
    pub fn leader_of(&self, uid: &str, now: f64) -> Option<&Bond> {
        self.bonds.get(uid).filter(|b| now - b.at < BOND_TTL_SECS)
    }

    /// Everyone in `uid`'s group but `uid`: its leader (if it follows one) and that leader's other
    /// followers, or its own followers when it leads.
    pub fn others(&self, uid: &str, now: f64) -> Vec<String> {
        let leader = self.leader_of(uid, now).map_or(uid, |b| b.leader.as_str()).to_owned();
        let mut out: Vec<String> = self
            .bonds
            .iter()
            .filter(|(f, b)| b.leader == leader && now - b.at < BOND_TTL_SECS && f.as_str() != uid)
            .map(|(f, _)| f.clone())
            .collect();
        if leader != uid {
            out.push(leader);
        }
        out.sort();
        out
    }

    /// What names `uid`'s group: its leader, or itself when it follows nobody. The same for everyone in a group.
    pub fn key(&self, uid: &str, now: f64) -> String {
        self.leader_of(uid, now).map_or(uid, |b| b.leader.as_str()).to_owned()
    }

    pub fn sweep(&mut self, now: f64) {
        self.bonds.retain(|_, b| now - b.at < BOND_TTL_SECS);
        self.delegations.retain(|_, d| now - d.at < DELEGATION_TTL_SECS as f64);
    }

    /// The follower a token was issued to (tests and logs).
    pub fn follower_of(&self, token: &str) -> Option<&str> {
        self.delegations.get(token).map(|d| d.follower.as_str())
    }

    /// The leader a token's request named, if any.
    pub fn named_leader(&self, token: &str) -> Option<&str> {
        self.delegations.get(token).and_then(|d| d.leader.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delegation_binds_nobody_until_its_leader_presents_it() {
        let mut g = Groups::default();
        let t = g.issue("bia", Some("ana"), 0.0);
        assert!(t.starts_with(&token_prefix()));
        assert!(g.leader_of("bia", 1.0).is_none(), "naming a leader is no consent of the leader's");
        assert!(g.others("ana", 1.0).is_empty() && g.others("bia", 1.0).is_empty());
        // The leader it names presents it: bound.
        assert_eq!(g.from_strings("ana", &[t], 2.0), vec!["bia"]);
        assert_eq!(g.leader_of("bia", 3.0).map(|b| (b.leader.as_str(), b.via)), Some(("ana", "ticket")));
    }

    #[test]
    fn a_token_naming_a_leader_is_refused_to_anyone_else() {
        let mut g = Groups::default();
        let t = g.issue("bia", Some("ana"), 0.0);
        assert!(g.from_strings("cris", &[t.clone()], 1.0).is_empty(), "not the leader it names");
        assert!(g.leader_of("bia", 2.0).is_none() && !g.consented("bia", "cris", 2.0));
        // An expired token binds nobody, even for its leader.
        assert!(g.from_strings("ana", &[t], DELEGATION_TTL_SECS as f64 + 1.0).is_empty());
        assert!(g.leader_of("bia", DELEGATION_TTL_SECS as f64 + 2.0).is_none());
    }

    #[test]
    fn groups_go_both_ways() {
        let mut g = Groups::default();
        let (tb, tc) = (g.issue("bia", Some("ana"), 0.0), g.issue("cris", None, 0.0));
        g.from_strings("ana", &[tb, tc], 1.0);
        assert_eq!(g.others("ana", 3.0), vec!["bia", "cris"]);
        assert_eq!(g.others("bia", 3.0), vec!["ana", "cris"]);
        assert!(g.others("dan", 3.0).is_empty());
    }

    #[test]
    fn a_followers_document_binds_only_to_a_leader_that_presented_its_token() {
        let mut g = Groups::default();
        assert_eq!(g.follow("bia", "ana", 0.0), None, "a document alone names anyone");
        assert!(g.leader_of("bia", 1.0).is_none());
        let t = g.issue("bia", None, 1.0);
        assert_eq!(g.follow("bia", "ana", 2.0), None, "a token nobody presented yet");
        g.from_strings("ana", &[t], 3.0);
        // The game ends the group and starts it again from its document: the leader's consent still stands.
        assert!(g.unbind("bia").is_some());
        assert_eq!(g.follow("bia", "ana", 4.0), Some(true));
        assert_eq!(g.leader_of("bia", 5.0).map(|b| (b.leader.as_str(), b.via)), Some(("ana", "document")));
        assert_eq!(g.follow("bia", "cris", 6.0), None, "another leader did not agree");
        assert_eq!(g.leader_of("bia", 7.0).map(|b| b.leader.as_str()), Some("ana"));
    }

    #[test]
    fn a_leaders_list_with_a_token_binds_its_follower() {
        let mut g = Groups::default();
        let t = g.issue("bia", None, 0.0);
        assert!(g.leader_of("bia", 1.0).is_none(), "no leader named yet");
        assert_eq!(g.from_strings("ana", &[String::from("x"), t.clone()], 2.0), vec!["bia"]);
        assert_eq!(g.leader_of("bia", 3.0).map(|b| (b.leader.as_str(), b.via)), Some(("ana", "ticket")));
        // Its own token in its own list binds nothing.
        assert!(g.from_strings("bia", &[t], 4.0).is_empty());
    }

    #[test]
    fn bonds_expire_unbind_and_never_loop() {
        let mut g = Groups::default();
        g.bind("bia", "ana", "document", 0.0);
        g.bind("ana", "bia", "document", 1.0);
        assert!(g.leader_of("bia", 2.0).is_none(), "the newer bond replaced the loop");
        assert_eq!(g.leader_of("ana", 2.0).map(|b| b.leader.as_str()), Some("bia"));
        assert!(g.leader_of("ana", 1.0 + BOND_TTL_SECS).is_none());
        g.bind("cris", "ana", "document", 0.0);
        assert!(g.unbind("cris").is_some() && g.leader_of("cris", 1.0).is_none());
    }
}
