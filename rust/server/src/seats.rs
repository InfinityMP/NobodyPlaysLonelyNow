// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Players with a seat: they sign in with the ticket the game's seat server signed for them, and play while that
//! server says so ([`Seats::ended`], [`Seats::refuse`]).
//!
//! A game whose lobby reads tickets of its own has its host program vouch for the player instead, by account
//! ([`Accounts::admit`]). The seat server is then asked about that account ([`Seats::unseated`]) until it gives the
//! player's seat ([`Seats::seated_as`]); one it has no seat for plays no longer ([`Seats::not_seated`]).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use ticket::{TicketError, TicketVerifier};

use nex::{Accounts, Admitted, MatchmakeSession};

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
    /// When the last seat of each account ended here (unix seconds), for a day.
    ended_accounts: HashMap<String, u64>,
    refused: HashSet<String>,
    refused_ips: HashSet<IpAddr>,
}

/// How long [`Seats::ended_at`] remembers: longer than any ticket a lobby takes.
const ENDED_KEPT: u64 = 24 * 3600;

struct Player {
    name: String,
    /// Empty while the seat server has not said it yet (a player vouched for by account).
    seat: String,
    /// The account the host program vouched for it by, if it did.
    account: Option<String>,
    /// When the ticket expires (unix seconds): no sign-in after that, though a game it opened goes on.
    expires: u64,
    /// Their friends, as the seat server last said.
    friends: HashSet<u64>,
    /// Asked about by account in a roster call that has not been answered yet.
    asked: bool,
    /// What its ticket says its game plays with ([`ticket::Issuer::sign_content`]): it meets only players whose
    /// tickets say the same ([`Accounts::partition`]). Empty: none.
    content: String,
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
        self.held().players.values().filter(|p| !p.seat.is_empty()).map(|p| p.seat.clone()).collect()
    }

    /// The accounts of players whose seat is not known yet, to ask the seat server about now: the answer goes to
    /// [`Seats::seated_as`] and [`Seats::not_seated`].
    pub fn unseated(&self) -> Vec<String> {
        let mut held = self.held();
        let unseated = held.players.values_mut().filter(|p| p.seat.is_empty());
        unseated.filter_map(|p| {
            p.asked = true;
            p.account.clone()
        })
        .collect()
    }

    /// The seat server says the player of `account` has `seat`.
    pub fn seated_as(&self, account: &str, seat: &str) {
        let mut held = self.held();
        if let Some(p) = held.players.values_mut().find(|p| p.account.as_deref() == Some(account)) {
            (p.seat, p.asked) = (seat.to_owned(), false);
        }
    }

    /// The seat server, asked about `account` ([`Seats::unseated`]), has no seat for it: its player, if it was asked
    /// about, plays no longer. One vouched for since is asked about next time.
    pub fn not_seated(&self, account: &str) {
        let mut held = self.held();
        let asked = |p: &Player| p.asked && p.seat.is_empty() && p.account.as_deref() == Some(account);
        let Some((&pid, player)) = held.players.iter().find(|(_, p)| asked(p)) else { return };
        tracing::info!(pid, name = player.name, "no seat");
        held.players.remove(&pid);
        Self::account_ended(&mut held, account);
    }

    /// When the last seat of `account` ended here (unix seconds), for a day: a lobby takes no ticket of it signed before.
    pub fn ended_at(&self, account: &str) -> Option<u64> {
        self.held().ended_accounts.get(account).copied()
    }

    fn account_ended(held: &mut Held, account: &str) {
        let now = now();
        held.ended_accounts.retain(|_, at| now.saturating_sub(*at) < ENDED_KEPT);
        held.ended_accounts.insert(account.to_owned(), now);
    }

    /// The seat and the gamertag of a player here, once its seat is known.
    pub fn who(&self, pid: u64) -> Option<(String, String)> {
        self.held().players.get(&pid).filter(|p| !p.seat.is_empty()).map(|p| (p.seat.clone(), p.name.clone()))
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
        let (expires, account) = (player.expires, player.account.clone());
        held.players.remove(&pid);
        let now = now();
        held.ended.retain(|_, expires| *expires > now);
        held.ended.insert(seat.to_owned(), expires);
        if let Some(account) = account {
            Self::account_ended(&mut held, &account);
        }
    }

    /// Whether the seat server refuses players from `ip`: for a host program whose connections come from somewhere
    /// else than its players (a tunnel, a relay), which checks their own addresses itself.
    pub fn refuses_ip(&self, ip: IpAddr) -> bool {
        self.held().refused_ips.contains(&ip.to_canonical())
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
        let (claims, content) = match self.0.verifier.verify_content(token, now()) {
            Ok(signed) => signed,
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
        if content.is_empty() {
            tracing::info!(pid, name = claims.name, "signed in");
        } else {
            let shown: String = content.chars().take(12).collect();
            tracing::info!(pid, name = claims.name, content = shown, "signed in");
        }
        let friends = held.players.remove(&pid).map(|p| p.friends).unwrap_or_default();
        let (seat, expires) = (claims.sid, claims.exp);
        let player = Player { name: claims.name, seat, account: None, expires, friends, asked: false, content };
        held.players.insert(pid, player);
        self.0.joined.notify_one();
        Some(pid)
    }

    /// The host program checked the player's own ticket, which names its account and gamertag. Refused names and
    /// addresses still are; a ticket signed before the account's last seat ended ([`Seats::ended_at`]) is the host's to
    /// refuse. Its seat is asked about at the next roster call.
    fn admit(&self, peer: IpAddr, who: &Admitted) -> Option<u64> {
        let key = who.name.to_ascii_lowercase();
        let mut held = self.held();
        if who.account.is_empty() || held.refused.contains(&key) || held.refused_ips.contains(&peer.to_canonical()) {
            tracing::info!(%peer, name = who.name, "refused");
            return None;
        }
        let pid = pid(&key);
        let old = held.players.remove(&pid);
        // The same account keeps its seat, if known, and its friends; another one with this name starts over.
        let (seat, friends) = match old.filter(|p| p.account.as_deref() == Some(who.account.as_str())) {
            Some(p) => (p.seat, p.friends),
            None => (String::new(), HashSet::new()),
        };
        tracing::info!(pid, name = who.name, "vouched for");
        let account = Some(who.account.clone());
        // Who it meets is the host's word ([`Admitted::partition`]), not a ticket's.
        let player = Player { name: who.name.clone(), seat, account, expires: u64::MAX, friends, asked: false, content: String::new() };
        held.players.insert(pid, player);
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

    /// The gamertag its ticket, or the host program, said: also while its seat is not known yet.
    fn name(&self, pid: u64) -> Option<String> {
        self.held().players.get(&pid).map(|p| p.name.clone())
    }

    /// The content its ticket said: players whose content differs never meet (a pack of tracks that reuses the stock
    /// ones' ids would have them race different tracks). None, as for every ticket that says none, is one more. A player
    /// no longer here (its seat ended since it signed in) meets nobody: in the pool of those with none it could meet
    /// players whose content differs. No content has a 0 byte, so its partition is nobody's.
    fn partition(&self, pid: u64) -> Vec<u8> {
        match self.held().players.get(&pid) {
            Some(p) => p.content.as_bytes().to_vec(),
            None => format!("\0gone:{pid}").into_bytes(),
        }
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

    fn claims(name: &str, sid: &str, exp: u64) -> Claims {
        Claims { v: 1, iss: "t".into(), kid: String::new(), sid: sid.into(), name: name.into(), iat: 0, exp }
    }

    fn ticket(issuer: &Issuer, name: &str, sid: &str, exp: u64) -> String {
        issuer.sign(claims(name, sid, exp))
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
        // The ticket's name, never the one the game gave.
        assert_eq!((seats.name(ana).as_deref(), seats.name(bia).as_deref(), seats.name(ana + 100)), (Some("ANA"), Some("Bia"), None));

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
    fn a_ticket_s_content_is_its_player_s_partition() {
        let (seats, issuer) = seats();
        let later = now() + 60;
        let with = |name: &str, content: &str| issuer.sign_content(claims(name, name, later), content);
        let ana = seats.sign_in(PEER, "", &with("Ana", "aa")).unwrap();
        let bia = seats.sign_in(PEER, "", &with("Bia", "")).unwrap();
        assert_eq!((seats.partition(ana), seats.partition(bia)), (b"aa".to_vec(), vec![]));
        // One no longer here meets nobody, not even another such.
        let gone = seats.partition(ana + 100);
        assert!(gone.contains(&0) && gone != seats.partition(ana + 101));
        // A new ticket says the content now: the player's game changed packs.
        assert_eq!(seats.sign_in(PEER, "", &with("Ana", "cc")), Some(ana));
        assert_eq!(seats.partition(ana), b"cc");
        // One the host vouches for is in the host's partition, whatever a ticket said before.
        let who = Admitted { account: "acc".into(), name: "Ana".into(), partition: b"host".to_vec() };
        assert_eq!(seats.admit(PEER, &who), Some(ana));
        assert!(seats.partition(ana).is_empty());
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
