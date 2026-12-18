// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Players with a seat: they sign in with the ticket the game's seat server signed for them, and play while that
//! server says so ([`Seats::seen`], [`Seats::refuse`]).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use ticket::{TicketError, TicketVerifier};

use crate::service::Accounts;
use crate::types::MatchmakeSession;

/// Told of every player who looks for others: their gamertag, their id and the room their game asks for.
pub type Watch = Box<dyn Fn(&str, u64, &MatchmakeSession) + Send + Sync>;

/// The id of the player with this gamertag, the same on every server and while they are away: games show friends by
/// id, so a launcher that only knows a friend's gamertag works it out the same way.
pub fn pid(name: &str) -> u64 {
    let hash = Sha256::digest(name.to_ascii_lowercase());
    let id = u64::from_le_bytes(hash[..8].try_into().expect("32 bytes"));
    (id >> 1) | 1 << 32 // positive, and above the server's own
}

#[derive(Clone)]
pub struct Seats(Arc<Inner>);

struct Inner {
    joined: tokio::sync::Notify,
    verifier: TicketVerifier,
    watch: Option<Watch>,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    players: HashMap<u64, Player>,
    /// Seats that ended, until their ticket would have too.
    ended: HashMap<String, u64>,
    refused: HashSet<String>,
    refused_ips: HashSet<IpAddr>,
}

struct Player {
    name: String,
    seat: String,
    /// When the ticket expires (unix seconds): no sign-in after that, though a game it opened goes on.
    expires: u64,
    /// Their friends, as the seat server last said.
    friends: HashSet<u64>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Seats {
    /// `keys` are the seat server's, as `kid:base64url`.
    pub fn new<S: AsRef<str>>(keys: &[S]) -> Result<Self, TicketError> {
        Self::watched(keys, None)
    }

    pub fn watched<S: AsRef<str>>(keys: &[S], watch: Option<Watch>) -> Result<Self, TicketError> {
        let verifier = TicketVerifier::from_entries(keys)?;
        Ok(Self(Arc::new(Inner { joined: tokio::sync::Notify::new(), verifier, watch, held: Mutex::default() })))
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Somebody signed in since the last time: a game asks about the player's friends right after.
    pub async fn joined(&self) {
        self.0.joined.notified().await;
    }

    /// The seats to ask the seat server about.
    pub fn live(&self) -> Vec<String> {
        self.held().players.values().map(|p| p.seat.clone()).collect()
    }

    /// The seat and the gamertag of a player here.
    pub fn who(&self, pid: u64) -> Option<(String, String)> {
        self.held().players.get(&pid).map(|p| (p.seat.clone(), p.name.clone()))
    }

    /// The friends of the player in this seat, all of them.
    pub fn befriend<'a>(&self, seat: &str, friends: impl IntoIterator<Item = &'a str>) {
        let friends = friends.into_iter().map(pid).collect();
        if let Some(player) = self.held().players.values_mut().find(|p| p.seat == seat) {
            player.friends = friends;
        }
    }

    /// The seat server said that this seat ended.
    pub fn ended(&self, seat: &str) {
        let mut held = self.held();
        let Some((&pid, player)) = held.players.iter().find(|(_, p)| p.seat == seat) else { return };
        tracing::info!(pid, name = player.name, "seat ended");
        let expires = player.expires;
        held.players.remove(&pid);
        let now = now();
        held.ended.retain(|_, expires| *expires > now);
        held.ended.insert(seat.to_owned(), expires);
    }

    /// Every gamertag and address the seat server refuses now. It replaces the last list.
    pub fn refuse(&self, names: impl IntoIterator<Item = String>, ips: impl IntoIterator<Item = IpAddr>) {
        let mut held = self.held();
        held.refused = names.into_iter().map(|n| n.to_ascii_lowercase()).collect();
        held.refused_ips = ips.into_iter().map(|ip| ip.to_canonical()).collect();
    }
}

impl Accounts for Seats {
    /// The ticket says who it is: the name a game gives is not looked at.
    fn sign_in(&self, peer: IpAddr, _username: &str, token: &str) -> Option<u64> {
        let claims = match self.0.verifier.verify(token, now()) {
            Ok(claims) => claims,
            Err(e) => {
                tracing::info!(%peer, "sign-in refused: {e}");
                return None;
            }
        };
        let key = claims.name.to_ascii_lowercase();
        let mut held = self.held();
        if held.refused.contains(&key) || held.refused_ips.contains(&peer) || held.ended.contains_key(&claims.sid) {
            tracing::info!(%peer, name = claims.name, "sign-in refused: no longer plays here");
            return None;
        }
        let pid = pid(&key);
        tracing::info!(pid, name = claims.name, "signed in");
        let friends = held.players.remove(&pid).map(|p| p.friends).unwrap_or_default();
        held.players.insert(pid, Player { name: claims.name, seat: claims.sid, expires: claims.exp, friends });
        self.0.joined.notify_one();
        Some(pid)
    }

    fn searching(&self, pid: u64, want: &MatchmakeSession) {
        let Some(watch) = &self.0.watch else { return };
        let name = self.held().players.get(&pid).map(|p| p.name.clone());
        if let Some(name) = name {
            watch(&name, pid, want);
        }
    }

    fn may_play(&self, pid: u64) -> bool {
        let held = self.held();
        held.players.get(&pid).is_some_and(|p| !held.refused.contains(&p.name.to_ascii_lowercase()))
    }

    /// Both say so: who was just removed is no longer a friend.
    fn friends(&self, a: u64, b: u64) -> bool {
        let held = self.held();
        let has = |a, b| held.players.get(a).is_some_and(|p| p.friends.contains(b));
        has(&a, &b) && has(&b, &a)
    }

    fn befriended(&self, pid: u64, other: u64) -> bool {
        let held = self.held();
        let has = |a, b| held.players.get(a).map(|p| p.friends.contains(b));
        has(&pid, &other) == Some(true) && has(&other, &pid) != Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ticket::{Claims, Issuer};

    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));

    fn seats() -> (Seats, Issuer) {
        let issuer = Issuer::new("t", Issuer::generate());
        let seats = Seats::new(&[format!("t:{}", issuer.public_key_b64())]).unwrap();
        (seats, issuer)
    }

    fn ticket(issuer: &Issuer, name: &str, sid: &str, exp: u64) -> String {
        issuer.sign(Claims {
            v: 1,
            iss: "t".into(),
            kid: String::new(),
            sid: sid.into(),
            name: name.into(),
            iat: 0,
            exp,
        })
    }

    #[test]
    fn only_a_ticket_of_the_seat_server_signs_in() {
        let (seats, issuer) = seats();
        let later = now() + 60;
        let ana = seats.sign_in(PEER, "whoever", &ticket(&issuer, "Ana", "a", later)).unwrap();
        let bia = seats.sign_in(PEER, "Ana", &ticket(&issuer, "Bia", "b", later)).unwrap();
        assert_ne!(ana, bia);
        assert_eq!(seats.sign_in(PEER, "", &ticket(&issuer, "ANA", "a2", later)), Some(ana), "keeps its id");
        assert!(seats.may_play(ana) && !seats.may_play(ana + 100));

        let other = Issuer::new("t", Issuer::generate());
        for bad in [String::new(), "Ana".into(), ticket(&other, "Ana", "a", later), ticket(&issuer, "Ana", "a", now())] {
            assert_eq!(seats.sign_in(PEER, "Ana", &bad), None);
        }
    }

    #[test]
    fn friends_are_mutual_and_known_by_gamertag() {
        // A launcher works these out too: they never change.
        assert_eq!((pid("Ana"), pid("ANA")), (2681591406612245010, 2681591406612245010));
        let (seats, issuer) = seats();
        let sit = |name: &str| seats.sign_in(PEER, "", &ticket(&issuer, name, name, now() + 60)).unwrap();
        let (ana, bia) = (sit("Ana"), sit("Bia"));
        assert_eq!(ana, pid("ana"));
        seats.befriend("Ana", ["bia", "Away"]);
        assert!(!seats.friends(ana, bia), "only one says so");
        seats.befriend("Bia", ["Ana"]);
        assert!(seats.friends(ana, bia) && seats.friends(bia, ana) && !seats.friends(ana, pid("Away")));
        sit("Ana");
        assert!(seats.friends(ana, bia), "back on another connection");
        seats.befriend("Ana", []);
        assert!(!seats.friends(bia, ana));
    }

    #[test]
    fn an_ended_seat_is_over_and_a_new_one_is_not() {
        let (seats, issuer) = seats();
        let old = ticket(&issuer, "Ana", "a", now() + 60);
        let pid = seats.sign_in(PEER, "", &old).unwrap();
        assert_eq!(seats.live(), ["a"]);
        seats.ended("a");
        assert!(!seats.may_play(pid) && seats.live().is_empty());
        assert_eq!(seats.sign_in(PEER, "", &old), None, "its ticket is good for hours");
        assert_eq!(seats.sign_in(PEER, "", &ticket(&issuer, "Ana", "b", now() + 60)), Some(pid));
        seats.ended("a");
        assert!(seats.may_play(pid), "an older seat of the same player");
    }

    #[test]
    fn who_is_refused_stops_playing() {
        let (seats, issuer) = seats();
        let ana = ticket(&issuer, "Ana", "a", now() + 60);
        let pid = seats.sign_in(PEER, "", &ana).unwrap();
        seats.refuse(["ana".to_owned()], []);
        assert!(!seats.may_play(pid) && seats.sign_in(PEER, "", &ana).is_none());
        seats.refuse([], [PEER]);
        assert!(seats.may_play(pid), "lifted");
        assert_eq!(seats.sign_in(PEER, "", &ana), None, "its address");
    }
}
