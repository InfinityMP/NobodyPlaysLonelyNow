// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Matchmaking rooms ("gatherings"): who is in, who owns and hosts them, and who is told what.
//!
//! Nothing here sends anything: each change answers the notifications it causes.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rand::Rng;

use crate::rmc::Error;
use crate::types::{AutoMatchmake, DateTime, Join, MatchmakeSession, Notification, SearchCriteria, Variant};

/// Bits of a room's `flags`.
pub mod flag {
    /// When the owner leaves, another player becomes the owner (otherwise the room closes).
    pub const MIGRATE_OWNER: u32 = 0x10;
    /// A player who becomes the host may take the ownership too.
    pub const HOST_TAKES_OWNERSHIP: u32 = 0x200;
    /// Everyone is told who comes and goes, not only the owner.
    pub const NOTIFY_ALL: u32 = 0x400;
    /// The same, and a newcomer is also told who was there before it.
    pub const NOTIFY_ALL_WITH_RECAP: u32 = 0x800;
}

/// Kinds of notification.
pub mod event {
    pub const JOINED: u32 = 3001;
    pub const DISCONNECTED: u32 = 3007;
    pub const LEFT: u32 = 3008;
    pub const OWNER_CHANGED: u32 = 4000;
    pub const ROOM_CLOSED: u32 = 109_000;
    pub const HOST_CHANGED: u32 = 110_000;
}

/// The attribute that holds a rating: a search takes the closest, not an equal one.
const RATING: usize = 1;
/// The most players a room may hold, whatever its creator asks.
const MAX_PARTICIPANTS: u16 = 32;
/// The most players at one console.
const MAX_AT_CONSOLE: u16 = 4;
/// The most bytes of a message said on joining or leaving.
const MAX_MESSAGE: usize = 256;
/// Codes are five characters: a game's keyboard may take exactly that many. Numbers, unless the game's codes are made
/// of other characters ([`Rooms::set_code_alphabet`]). There are far more of them than rooms a server holds.
const CODES: std::ops::Range<u32> = 10_000..100_000;
const CODE_LENGTH: usize = 5;
/// The fewest characters codes may be made of.
const MIN_ALPHABET: usize = 10;
/// The most rooms one search lists.
const MAX_LISTED: usize = 100;
/// The `participation_policy` of rooms only the owner's friends may join.
const FRIENDS_ONLY: u32 = 98;
/// The `progress_score` a room is opened with. Its owner's game sends another call before each match, again and again
/// during one, and near its end. That less than this means a match is on is not confirmed yet.
const NO_MATCH: u8 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub to: u64,
    pub notification: Notification,
}

fn tell(to: &[u64], notification: &Notification, out: &mut Vec<Event>) {
    out.extend(to.iter().map(|to| Event { to: *to, notification: notification.clone() }));
}

struct Room {
    session: MatchmakeSession,
    players: Vec<u64>,
    /// Of `players`, those with guests at their console, once per guest.
    guests: Vec<u64>,
    /// What its owner asks of who joins it by id. Never told to anyone.
    password: String,
    /// What names it to those who are told, once a player in it has asked for one.
    code: Option<String>,
    /// Somebody opened it for those they bring, rather than a search that found no other.
    made: bool,
    /// When its match started, while one is played, and when the last one was over (ms since 1970).
    started: Option<u64>,
    ended: Option<u64>,
    /// Its opener's partition: only players of the same one find it, see it or join it.
    partition: Vec<u8>,
}

/// A room as a status page may show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub session: MatchmakeSession,
    /// Each player, with the players at their console.
    pub players: Vec<(u64, usize)>,
    /// It was opened for those its owner brings; a search opens the others.
    pub made: bool,
    /// What names it to those who are told, if anybody asked for it.
    pub code: Option<String>,
    pub started: Option<u64>,
    pub ended: Option<u64>,
}

impl Room {
    fn note(&self, source: u64, kind: u32, param2: u64) -> Notification {
        Notification { source, kind, param1: self.session.id.into(), param2, ..Default::default() }
    }
    fn tells_everyone(&self) -> bool {
        self.session.flags & (flag::NOTIFY_ALL | flag::NOTIFY_ALL_WITH_RECAP) != 0
    }

    /// Places taken: every player and every guest.
    fn taken(&self) -> u32 {
        (self.players.len() + self.guests.len()) as u32
    }

    fn add(&mut self, player: u64, places: u16, message: &str, out: &mut Vec<Event>) {
        self.players.push(player);
        self.guests.extend((1..places).map(|_| player));
        self.session.num_participants = self.taken();
        let count = self.taken().into();
        let joined = |who| Notification {
            text: message.to_owned(),
            param3: count,
            ..self.note(player, event::JOINED, who)
        };
        let owner = [self.session.owner];
        let told = if self.tells_everyone() { &self.players[..] } else { &owner[..] };
        tell(told, &joined(player), out);
        if self.session.flags & flag::NOTIFY_ALL_WITH_RECAP != 0 {
            for other in self.players.iter().filter(|p| **p != player) {
                tell(&[player], &joined(*other), out);
            }
        }
    }

    /// Whether a search that lists rooms shows this one. Locked ones too (joining asks for the password), unless the
    /// search leaves them out; never those for friends only, which friends find through each other.
    fn listed_by(&self, c: &SearchCriteria) -> bool {
        let s = &self.session;
        let vacant = u32::from(s.max_participants).saturating_sub(self.taken());
        (!c.vacant_only || vacant >= u32::from(c.vacant_participants.max(1)))
            && s.participation_policy != FRIENDS_ONLY
            && (s.open_participation || !c.exclude_locked)
            && !(c.exclude_user_password && s.user_password_enabled)
            && !(c.exclude_system_password && s.system_password_enabled)
            && (c.attribs.is_empty() || c.attribs.len() == s.attribs.len())
            && s.codeword == c.codeword
            && s.refer_gid == c.refer_gid
            && matches(&c.game_mode, s.game_mode)
            && matches(&c.matchmake_system, s.matchmake_system)
            && matches(&c.min_participants, s.min_participants.into())
            && matches(&c.max_participants, s.max_participants.into())
            && c.attribs.iter().enumerate().all(|(i, a)| matches(a, s.attribs.get(i).copied().unwrap_or(0)))
    }

    fn fits(&self, want: &MatchmakeSession, c: &SearchCriteria, places: u16) -> bool {
        let s = &self.session;
        let vacant = u32::from(s.max_participants).saturating_sub(self.taken());
        // A room is never overfilled, whatever the search says of vacancies.
        vacant >= u32::from(c.vacant_participants.max(places))
            && s.participation_policy != FRIENDS_ONLY
            && (c.attribs.is_empty() || c.attribs.len() == s.attribs.len())
            && (s.open_participation || !c.exclude_locked)
            && !s.user_password_enabled
            && !s.system_password_enabled
            && s.codeword == c.codeword
            && s.refer_gid == c.refer_gid
            && s.game_mode == want.game_mode
            && s.matchmake_system == want.matchmake_system
            && matches(&c.game_mode, s.game_mode)
            && matches(&c.matchmake_system, s.matchmake_system)
            && matches(&c.min_participants, s.min_participants.into())
            && matches(&c.max_participants, s.max_participants.into())
            && c.attribs
                .iter()
                .enumerate()
                .all(|(i, a)| i == RATING || matches(a, s.attribs.get(i).copied().unwrap_or(0)))
    }
}

/// Whether `value` is what a search asks: nothing, a number, or `low,high`.
fn matches(asked: &str, value: u32) -> bool {
    let number = |s: &str| s.trim().parse::<u32>().ok();
    match asked.split_once(',') {
        _ if asked.is_empty() => true,
        None => number(asked) == Some(value),
        Some((low, high)) => {
            number(low).is_some_and(|low| low <= value) && number(high).is_some_and(|high| value <= high)
        }
    }
}

#[derive(Default)]
pub struct Rooms {
    rooms: BTreeMap<u32, Room>,
    last_id: u32,
    /// The partition of each player who has one other than the empty one ([`crate::service::Admitted::partition`]).
    partitions: HashMap<u64, Vec<u8>>,
    /// What codes are made of; empty: numbers.
    alphabet: Vec<u8>,
    shown: Option<Shown>,
}

type Outcome<T> = Result<T, Error>;

/// What more a game hides of a room from players not in it ([`crate::service::Extension::shown`]).
pub type Shown = Arc<dyn Fn(&mut MatchmakeSession) + Send + Sync>;

/// Whether codes may be made of `alphabet`: empty (numbers), or at least ten different digits and capital letters. A
/// code is found whatever the case it is asked in.
pub fn code_alphabet_ok(alphabet: &str) -> bool {
    let mut seen = alphabet.as_bytes().to_vec();
    seen.sort_unstable();
    seen.dedup();
    alphabet.is_empty()
        || (seen.len() == alphabet.len()
            && seen.len() >= MIN_ALPHABET
            && seen.iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()))
}

impl Rooms {
    /// Codes are made of `alphabet` from now on ([`code_alphabet_ok`]); empty: numbers. Those already given stay.
    pub fn set_code_alphabet(&mut self, alphabet: &str) {
        assert!(code_alphabet_ok(alphabet), "codes cannot be made of {alphabet:?}");
        self.alphabet = alphabet.as_bytes().to_vec();
    }

    /// Rooms are shown to players not in them through `shown` too, from now on.
    pub fn set_shown(&mut self, shown: Shown) {
        self.shown = Some(shown);
    }

    /// `session` as a player not in its room is shown it: without the key its players talk with, and with what the
    /// game hides.
    fn to_outsider(&self, session: &mut MatchmakeSession) {
        let id = session.id;
        session.session_key.clear();
        if let Some(shown) = &self.shown {
            shown(session);
            session.id = id; // what names it, whatever the game did
        }
    }

    fn new_code(&self) -> String {
        let mut rng = rand::thread_rng();
        if self.alphabet.is_empty() {
            return rng.gen_range(CODES).to_string();
        }
        (0..CODE_LENGTH).map(|_| char::from(self.alphabet[rng.gen_range(0..self.alphabet.len())])).collect()
    }

    /// `player`'s partition from now on; empty: the one of everybody without.
    pub fn place(&mut self, player: u64, partition: &[u8]) {
        if partition.is_empty() {
            self.partitions.remove(&player);
        } else {
            self.partitions.insert(player, partition.to_vec());
        }
    }

    fn partition(&self, player: u64) -> &[u8] {
        self.partitions.get(&player).map_or(&[], Vec::as_slice)
    }

    /// Whether `player` may know of `room` at all.
    fn meets(&self, room: &Room, player: u64) -> bool {
        room.partition == self.partition(player)
    }

    /// The players in room `id`.
    pub fn players(&self, id: u32) -> Vec<u64> {
        self.rooms.get(&id).map(|r| r.players.clone()).unwrap_or_default()
    }

    /// Puts `player` in the fitting room whose rating is closest to its own (the oldest of equals), or in a new one.
    pub fn matchmake(
        &mut self,
        player: u64,
        want: AutoMatchmake,
        out: &mut Vec<Event>,
    ) -> Outcome<MatchmakeSession> {
        self.matchmake_meeting(player, want, |_, _| true, out)
    }

    /// [`Rooms::matchmake`], where a room is found only if `meets(player, p)` holds for each player `p` already in it (the
    /// host program's own rule, [`crate::service::Accounts::meets`]); else the player opens a room of its own. Only a
    /// search asks it: rooms joined by id, owner, participant or code, and those a game creates, don't.
    pub fn matchmake_meeting(
        &mut self,
        player: u64,
        want: AutoMatchmake,
        meets: impl Fn(u64, u64) -> bool,
        out: &mut Vec<Event>,
    ) -> Outcome<MatchmakeSession> {
        if want.join_message.len() > MAX_MESSAGE {
            return Err(Error::INVALID_ARGUMENT);
        }
        if want.shared_room != 0 {
            self.room(want.shared_room, player)?;
        }
        // Whatever it was in, the player is there no more: it would be matched with its own ghost.
        self.leave_all(player, out);
        let AutoMatchmake { session, join_message, players, mut criteria, .. } = want;
        // A game may say its guests as players joining or only as the places it searches.
        let searched = criteria.iter().map(|c| c.vacant_participants).max().unwrap_or(0);
        let places = players.max(searched).clamp(1, MAX_AT_CONSOLE);
        if criteria.is_empty() {
            criteria.push(SearchCriteria { exclude_locked: true, ..Default::default() });
        }
        let rating = |s: &MatchmakeSession| s.attribs.get(RATING).copied().unwrap_or(0);
        let found = self
            .rooms
            .iter()
            .filter(|(_, r)| self.meets(r, player) && criteria.iter().any(|c| r.fits(&session, c, places)))
            .filter(|(_, r)| r.players.iter().all(|&p| p == player || meets(player, p)))
            .min_by_key(|(id, r)| (rating(&r.session).abs_diff(rating(&session)), **id))
            .map(|(id, _)| *id);
        let id = found.unwrap_or_else(|| self.open(player, session, false));
        Ok(self.enter(id, player, places, &join_message, found.is_none(), out))
    }

    fn enter(
        &mut self,
        id: u32,
        player: u64,
        places: u16,
        message: &str,
        opened: bool,
        out: &mut Vec<Event>,
    ) -> MatchmakeSession {
        let room = self.rooms.get_mut(&id).expect("found or just opened");
        room.add(player, places, message, out);
        let policy = room.session.participation_policy;
        tracing::info!(room = id, player, players = room.players.len(), opened, policy, "joined a room");
        room.session.clone()
    }

    /// Opens the room `player` asks for.
    pub fn create(&mut self, player: u64, want: AutoMatchmake, out: &mut Vec<Event>) -> Outcome<MatchmakeSession> {
        let AutoMatchmake { session, shared_room, join_message, players, .. } = want;
        if join_message.len() > MAX_MESSAGE {
            return Err(Error::INVALID_ARGUMENT);
        }
        if shared_room != 0 {
            self.room(shared_room, player)?;
        }
        self.leave_all(player, out);
        let id = self.open(player, session, true);
        Ok(self.enter(id, player, players.clamp(1, MAX_AT_CONSOLE), &join_message, true, out))
    }

    /// Puts `player` in one room, found by its id. `friend` says who is their friend.
    pub fn join(
        &mut self,
        player: u64,
        want: &Join,
        friend: impl Fn(u64) -> bool,
        out: &mut Vec<Event>,
    ) -> Outcome<MatchmakeSession> {
        if want.message.len() > MAX_MESSAGE {
            return Err(Error::INVALID_ARGUMENT);
        }
        if want.shared_room != 0 {
            self.room(want.shared_room, player)?;
        }
        if want.again {
            return Ok(self.room(want.room, player)?.session.clone());
        }
        let room = self.rooms.get(&want.room).filter(|r| self.meets(r, player)).ok_or(Error::SESSION_VOID)?;
        let places = want.players.clamp(1, MAX_AT_CONSOLE);
        let s = &room.session;
        if room.players.contains(&player) {
            return Err(Error::ALREADY_PARTICIPATED);
        }
        if s.participation_policy == FRIENDS_ONLY && !friend(s.owner) {
            return Err(Error::NOT_FRIEND);
        }
        if room.password != want.password {
            return Err(Error::WRONG_PASSWORD);
        }
        if !s.open_participation {
            return Err(Error::SESSION_CLOSED);
        }
        if room.taken() + u32::from(places) > s.max_participants.into() {
            return Err(Error::SESSION_FULL);
        }
        Ok(self.enter(want.room, player, places, &want.message, false, out))
    }

    /// The room `id` as `player` may see it: whole only when in it, and not at all when it is for friends and they
    /// have none there.
    pub fn seen(&self, id: u32, player: u64, friend: impl Fn(u64) -> bool) -> Outcome<MatchmakeSession> {
        let room = self.rooms.get(&id).filter(|r| self.meets(r, player)).ok_or(Error::SESSION_VOID)?;
        let mut session = room.session.clone();
        if !room.players.contains(&player) {
            if session.participation_policy == FRIENDS_ONLY && !room.players.iter().any(|p| friend(*p)) {
                return Err(Error::SESSION_VOID);
            }
            self.to_outsider(&mut session);
        }
        Ok(session)
    }

    /// The code that names the room `id`, for a player in it. The same one for as long as the room lives.
    pub fn code(&mut self, id: u32, player: u64) -> Outcome<String> {
        if let Some(code) = &self.room(id, player)?.code {
            return Ok(code.clone());
        }
        let code = loop {
            let code = self.new_code();
            if !self.rooms.values().any(|r| r.code.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&code))) {
                break code;
            }
        };
        self.room(id, player)?.code = Some(code.clone());
        Ok(code)
    }

    /// The id of the room a code names, for `player`, whatever the case it is asked in. Joining it still takes what it
    /// takes by id.
    pub fn coded(&self, code: &str, player: u64) -> Outcome<u32> {
        let named = |r: &Room| r.code.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(code)) && self.meets(r, player);
        self.rooms.iter().find(|(_, r)| named(r)).map(|(id, _)| *id).ok_or(Error::SESSION_VOID)
    }

    /// The rooms a search lists for `player`, oldest first, as it may see them: of its partition, and without the key
    /// their players talk with unless it is in one. At most [`MAX_LISTED`], from where the search says.
    pub fn browse(&self, player: u64, c: &SearchCriteria) -> Vec<MatchmakeSession> {
        let (from, most) = c.result_range.unwrap_or((0, MAX_LISTED as u32));
        self.rooms
            .values()
            .filter(|r| self.meets(r, player) && r.listed_by(c))
            .skip(from as usize)
            .take((most as usize).min(MAX_LISTED))
            .map(|r| {
                let mut session = r.session.clone();
                if !r.players.contains(&player) {
                    self.to_outsider(&mut session);
                }
                session
            })
            .collect()
    }

    /// The room `player` is in.
    pub fn of(&self, player: u64) -> Option<&MatchmakeSession> {
        self.rooms.values().rev().find(|r| r.players.contains(&player)).map(|r| &r.session)
    }

    fn open(&mut self, owner: u64, mut session: MatchmakeSession, made: bool) -> u32 {
        // An id comes back only after all the others.
        loop {
            self.last_id = self.last_id.wrapping_add(1).max(1);
            if !self.rooms.contains_key(&self.last_id) {
                break;
            }
        }
        session.id = self.last_id;
        (session.owner, session.host) = (owner, owner);
        session.max_participants = session.max_participants.clamp(1, MAX_PARTICIPANTS);
        session.session_key = rand::random::<[u8; 32]>().to_vec();
        session.started_time = DateTime::now();
        session.user_password_enabled |= !session.user_password.is_empty();
        let password = std::mem::take(&mut session.user_password);
        session.params.retain(|(k, _)| k != "@SR" && k != "@GIR");
        session.params.push(("@SR".into(), Variant::Bool(true)));
        session.params.push(("@GIR".into(), Variant::Int(3)));
        let (players, guests, partition) = (Vec::new(), Vec::new(), self.partition(owner).to_vec());
        let room = Room { session, players, guests, password, code: None, made, started: None, ended: None, partition };
        self.rooms.insert(room.session.id, room);
        self.last_id
    }

    /// The room `id`, for `player`, who must be in it.
    fn room(&mut self, id: u32, player: u64) -> Outcome<&mut Room> {
        let room = self.rooms.get_mut(&id).ok_or(Error::SESSION_VOID)?;
        if room.players.contains(&player) {
            Ok(room)
        } else {
            Err(Error::NOT_PARTICIPATED)
        }
    }

    /// The session of the room `id`, for its owner to change.
    pub fn owned(&mut self, id: u32, player: u64) -> Outcome<&mut MatchmakeSession> {
        let session = &mut self.room(id, player)?.session;
        if session.owner == player {
            Ok(session)
        } else {
            Err(Error::PERMISSION_DENIED)
        }
    }

    /// The owner's game says how far the match is, at `now` (ms since 1970).
    pub fn progress(&mut self, id: u32, player: u64, score: u8, now: u64) -> Outcome<()> {
        if score > NO_MATCH {
            return Err(Error::INVALID_ARGUMENT);
        }
        self.owned(id, player)?.progress_score = score;
        let room = self.room(id, player)?;
        match (score < NO_MATCH, room.started) {
            (true, None) => room.started = Some(now),
            (false, Some(_)) => (room.started, room.ended) = (None, Some(now)),
            _ => {}
        }
        tracing::info!(room = id, score, "match progress");
        Ok(())
    }

    /// Every room, oldest first.
    pub fn listed(&self) -> Vec<Listed> {
        let mut rooms: Vec<&Room> = self.rooms.values().collect();
        rooms.sort_by_key(|r| r.session.started_time.0);
        let places = |r: &Room, p: u64| 1 + r.guests.iter().filter(|g| **g == p).count();
        rooms
            .into_iter()
            .map(|r| Listed {
                session: r.session.clone(),
                players: r.players.iter().map(|p| (*p, places(r, *p))).collect(),
                made: r.made,
                code: r.code.clone(),
                started: r.started,
                ended: r.ended,
            })
            .collect()
    }

    pub fn host(&mut self, id: u32, player: u64) -> Outcome<u64> {
        Ok(self.room(id, player)?.session.host)
    }

    pub fn share_a_room(&self, a: u64, b: u64) -> bool {
        self.rooms.values().any(|r| r.players.contains(&a) && r.players.contains(&b))
    }

    /// `player` becomes the host, and the owner too when `owner` says so (`None`: when the room allows it).
    pub fn take_host(&mut self, id: u32, player: u64, owner: Option<bool>, out: &mut Vec<Event>) -> Outcome<()> {
        let room = self.room(id, player)?;
        let allowed = room.session.flags & flag::HOST_TAKES_OWNERSHIP != 0;
        let owner = owner.unwrap_or(allowed);
        if owner && !allowed {
            return Err(Error::INVALID_OPERATION);
        }
        room.session.host = player;
        if owner && room.session.owner != player {
            room.session.owner = player;
            tell(&room.players, &room.note(player, event::OWNER_CHANGED, player), out);
        }
        tracing::info!(room = id, player, owner, "new host");
        Ok(())
    }

    /// The owner closes the room.
    pub fn close(&mut self, id: u32, player: u64, out: &mut Vec<Event>) -> Outcome<()> {
        self.owned(id, player)?;
        if let Some(room) = self.rooms.remove(&id) {
            tell(&room.players, &room.note(player, event::ROOM_CLOSED, 0), out);
            tracing::info!(room = id, player, "room closed");
        }
        Ok(())
    }

    /// `player` leaves by itself.
    pub fn leave(&mut self, id: u32, player: u64, message: &str, out: &mut Vec<Event>) -> Outcome<()> {
        if message.len() > MAX_MESSAGE {
            return Err(Error::INVALID_ARGUMENT);
        }
        self.room(id, player)?;
        self.remove(id, player, event::LEFT, message, out);
        Ok(())
    }

    /// `player` is gone from wherever it was.
    pub fn leave_all(&mut self, player: u64, out: &mut Vec<Event>) {
        let ids: Vec<u32> = self.rooms.iter().filter(|(_, r)| r.players.contains(&player)).map(|(id, _)| *id).collect();
        for id in ids {
            self.remove(id, player, event::DISCONNECTED, "", out);
        }
    }

    fn remove(&mut self, id: u32, player: u64, kind: u32, message: &str, out: &mut Vec<Event>) {
        let Some(mut room) = self.rooms.remove(&id) else { return };
        let mut told = room.players.clone();
        room.players.retain(|p| *p != player);
        room.guests.retain(|p| *p != player);
        if kind == event::DISCONNECTED {
            told.clone_from(&room.players); // it can't be told any more
        }
        room.session.num_participants = room.taken();
        tracing::info!(room = id, player, kind, left = room.players.len(), "left a room");

        let was_owner = room.session.owner == player;
        if room.players.is_empty() || (was_owner && room.session.flags & flag::MIGRATE_OWNER == 0) {
            tell(&room.players, &room.note(player, event::ROOM_CLOSED, 0), out);
            return;
        }
        if was_owner {
            room.session.owner = room.players[0];
            tell(&told, &room.note(player, event::OWNER_CHANGED, room.session.owner), out);
        }
        if room.session.host == player {
            room.session.host = room.session.owner;
            tell(&told, &room.note(player, event::HOST_CHANGED, 0), out);
        }
        if !room.tells_everyone() {
            told = vec![room.session.owner];
        }
        tell(&told, &Notification { text: message.to_owned(), ..room.note(player, kind, player) }, out);
        self.rooms.insert(id, room);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search() -> AutoMatchmake {
        AutoMatchmake {
            session: MatchmakeSession {
                min_participants: 2,
                max_participants: 3,
                flags: flag::MIGRATE_OWNER | flag::HOST_TAKES_OWNERSHIP | flag::NOTIFY_ALL_WITH_RECAP,
                game_mode: 1,
                attribs: vec![0, 1000, 7],
                open_participation: true,
                matchmake_system: 1,
                ..Default::default()
            },
            criteria: vec![SearchCriteria {
                attribs: vec!["0".into(), "1000".into(), "7".into()],
                game_mode: "1".into(),
                max_participants: "3".into(),
                vacant_only: true,
                exclude_locked: true,
                vacant_participants: 1,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn rated(rating: u32) -> AutoMatchmake {
        let mut s = search();
        s.session.attribs[RATING] = rating;
        s
    }

    fn told(out: &mut Vec<Event>) -> Vec<(u64, u32, u64)> {
        let mut v: Vec<_> =
            out.drain(..).map(|e| (e.to, e.notification.kind, e.notification.param2)).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn players_meet_and_the_newcomer_is_told_who_is_there() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let first = rooms.matchmake(1, search(), &mut out).unwrap();
        assert_eq!((first.owner, first.host, first.num_participants, first.session_key.len()), (1, 1, 1, 32));
        assert_eq!(told(&mut out), [(1, event::JOINED, 1)]);
        let second = rooms.matchmake(2, search(), &mut out).unwrap();
        assert_eq!((second.id, second.num_participants), (first.id, 2));
        assert_eq!((second.session_key, second.params), (first.session_key, first.params));
        assert_eq!(told(&mut out), [(1, event::JOINED, 2), (2, event::JOINED, 1), (2, event::JOINED, 2)]);
        assert!(rooms.share_a_room(1, 2) && !rooms.share_a_room(1, 3));
    }

    #[test]
    fn a_search_respects_the_room() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let id = rooms.matchmake(1, search(), &mut out).unwrap().id;
        let mut other = search();
        other.session.attribs[2] = 8;
        other.criteria[0].attribs[2] = "8".into();
        let other = rooms.matchmake(2, other, &mut out).unwrap().id;
        assert_ne!(other, id, "another kind of game");

        rooms.owned(id, 1).unwrap().open_participation = false;
        assert_ne!(rooms.matchmake(3, search(), &mut out).unwrap().id, id, "closed to newcomers");
        rooms.leave_all(3, &mut out);
        rooms.owned(id, 1).unwrap().open_participation = true;
        for p in [3, 4] {
            assert_eq!(rooms.matchmake(p, search(), &mut out).unwrap().id, id);
        }
        assert_ne!(rooms.matchmake(5, search(), &mut out).unwrap().id, id, "full");
    }

    #[test]
    fn friends_meet_in_a_room_of_their_own() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let mut want = search();
        want.session.participation_policy = FRIENDS_ONLY;
        let id = rooms.create(1, want, &mut out).unwrap().id;
        let of_one = |p: u64| p == 1;
        let join = |players| Join { room: id, players, ..Default::default() };
        assert_ne!(rooms.matchmake(9, search(), &mut out).unwrap().id, id, "nobody finds it");
        assert_eq!(rooms.join(2, &join(1), |_| false, &mut out), Err(Error::NOT_FRIEND));
        assert_eq!(rooms.seen(id, 2, |_| false), Err(Error::SESSION_VOID));
        assert!(rooms.seen(id, 2, of_one).unwrap().session_key.is_empty(), "to talk there, join it");
        out.clear();
        let joined = rooms.join(2, &join(1), of_one, &mut out).unwrap();
        assert_eq!((joined.num_participants, joined.session_key.len()), (2, 32));
        assert_eq!(told(&mut out), [(1, event::JOINED, 2), (2, event::JOINED, 1), (2, event::JOINED, 2)]);
        assert_eq!(rooms.join(2, &join(1), of_one, &mut out), Err(Error::ALREADY_PARTICIPATED));
        assert_eq!(rooms.join(2, &Join { again: true, ..join(1) }, of_one, &mut out).unwrap().id, id);
        assert_eq!(rooms.join(3, &join(2), of_one, &mut out), Err(Error::SESSION_FULL));
        rooms.owned(id, 1).unwrap().open_participation = false;
        assert_eq!(rooms.join(3, &join(1), of_one, &mut out), Err(Error::SESSION_CLOSED));
        assert_eq!((rooms.of(2).map(|s| s.id), rooms.of(3).map(|s| s.id)), (Some(id), None));
        assert_eq!(rooms.join(3, &Join { room: 99, ..join(1) }, of_one, &mut out), Err(Error::SESSION_VOID));

        let mut want = search();
        want.session.user_password = "1234".into();
        let locked = rooms.create(4, want, &mut out).unwrap();
        assert!(locked.user_password_enabled && locked.user_password.is_empty());
        let mut try_it = Join { room: locked.id, ..Default::default() };
        assert_eq!(rooms.join(5, &try_it, |_| false, &mut out), Err(Error::WRONG_PASSWORD));
        try_it.password = "1234".into();
        assert_eq!(rooms.join(5, &try_it, |_| false, &mut out).unwrap().num_participants, 2);
    }

    #[test]
    fn a_code_names_a_room_while_it_lives() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let id = rooms.create(1, search(), &mut out).unwrap().id;
        let code = rooms.code(id, 1).unwrap();
        assert!(code.len() == 5 && code.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!((rooms.code(id, 1), rooms.coded(&code, 2)), (Ok(code.clone()), Ok(id)));
        assert_eq!(rooms.code(id, 2), Err(Error::NOT_PARTICIPATED));
        assert_eq!((rooms.code(99, 1), rooms.coded("", 2)), (Err(Error::SESSION_VOID), Err(Error::SESSION_VOID)));
        rooms.leave_all(1, &mut out);
        assert_eq!(rooms.coded(&code, 2), Err(Error::SESSION_VOID));
    }

    #[test]
    fn a_list_shows_what_may_be_joined() {
        let mut rooms = Rooms::default();
        let open = |game_mode: u32, password: &str, policy: u32| AutoMatchmake {
            session: MatchmakeSession {
                game_mode,
                attribs: vec![0, 5],
                max_participants: 2,
                open_participation: true,
                participation_policy: policy,
                user_password: password.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut out = Vec::new();
        let free = rooms.create(1, open(7, "", 0), &mut out).unwrap().id;
        let locked = rooms.create(2, open(7, "secret", 0), &mut out).unwrap().id;
        let full = rooms.create(3, open(7, "", 0), &mut out).unwrap().id;
        rooms.join(4, &Join { room: full, players: 1, ..Default::default() }, |_| false, &mut out).unwrap();
        let closed = rooms.create(5, open(7, "", 0), &mut out).unwrap().id;
        rooms.owned(closed, 5).unwrap().open_participation = false;
        rooms.create(6, open(7, "", FRIENDS_ONLY), &mut out).unwrap();
        rooms.create(7, open(4, "", 0), &mut out).unwrap();
        rooms.place(8, b"v2");
        rooms.create(8, open(7, "", 0), &mut out).unwrap();

        let ids = |c: &SearchCriteria| rooms.browse(9, c).iter().map(|s| s.id).collect::<Vec<_>>();
        let mut c = SearchCriteria {
            game_mode: "7".into(),
            attribs: vec![String::new(), "5".into()],
            vacant_only: true,
            vacant_participants: 1,
            exclude_locked: true,
            ..Default::default()
        };
        assert_eq!(ids(&c), [free, locked]);
        let listed = rooms.browse(9, &c);
        assert!(listed[1].user_password_enabled && listed[1].user_password.is_empty() && listed[1].session_key.is_empty());
        c.exclude_user_password = true;
        assert_eq!(ids(&c), [free]);
        (c.exclude_user_password, c.vacant_only, c.exclude_locked) = (false, false, false);
        assert_eq!(ids(&c), [free, locked, full, closed]);
        c.result_range = Some((1, 2));
        assert_eq!(ids(&c), [locked, full]);
        c.attribs[1] = "6".into();
        assert!(ids(&c).is_empty(), "every attribute is asked, the rating's too");
        assert_eq!(rooms.browse(8, &SearchCriteria { game_mode: "7".into(), ..Default::default() }).len(), 1, "v2");
    }

    #[test]
    fn codes_may_be_made_of_letters() {
        assert!(code_alphabet_ok("") && code_alphabet_ok("0123456789") && code_alphabet_ok("ABCDEFGHJK"));
        assert!(!code_alphabet_ok("012345678"), "too few");
        assert!(!code_alphabet_ok("0123456789a"), "lower case: codes are found whatever the case");
        assert!(!code_alphabet_ok("00123456789"), "twice");
        let mut rooms = Rooms::default();
        rooms.set_code_alphabet("ABCDEFGHJK");
        let id = rooms.create(1, search(), &mut Vec::new()).unwrap().id;
        let code = rooms.code(id, 1).unwrap();
        assert!(code.len() == CODE_LENGTH && code.bytes().all(|b| b"ABCDEFGHJK".contains(&b)), "{code}");
        assert_eq!(rooms.coded(&code.to_lowercase(), 2), Ok(id));
    }

    #[test]
    fn players_of_another_partition_never_meet() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        rooms.place(1, b"v1");
        rooms.place(2, b"v2");
        rooms.place(3, b"v1");
        let id = rooms.matchmake(1, search(), &mut out).unwrap().id;
        let code = rooms.code(id, 1).unwrap();
        let join = Join { room: id, players: 1, ..Default::default() };
        // Player 2 is told of no such room, however it asks; player 4 has no partition, which is one more.
        for other in [2, 4] {
            assert_ne!(rooms.matchmake(other, search(), &mut out).unwrap().id, id);
            rooms.leave_all(other, &mut out);
            assert_eq!(rooms.seen(id, other, |_| true), Err(Error::SESSION_VOID));
            assert_eq!(rooms.coded(&code, other), Err(Error::SESSION_VOID));
            assert_eq!(rooms.join(other, &join, |_| true, &mut out), Err(Error::SESSION_VOID));
        }
        assert_eq!(rooms.matchmake(3, search(), &mut out).unwrap().id, id, "the same partition");
        assert_eq!(rooms.players(id), [1, 3]);
        rooms.place(2, b"");
        rooms.leave_all(3, &mut out);
        assert_eq!(rooms.seen(id, 2, |_| true), Err(Error::SESSION_VOID), "the empty one is a partition too");
    }

    #[test]
    fn the_closest_rating_wins() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let low = rooms.matchmake(1, rated(1000), &mut out).unwrap().id;
        rooms.owned(low, 1).unwrap().open_participation = false;
        let high = rooms.matchmake(2, rated(5000), &mut out).unwrap().id;
        rooms.owned(low, 1).unwrap().open_participation = true;
        assert_eq!(rooms.matchmake(3, rated(4000), &mut out).unwrap().id, high);
        assert_eq!(rooms.matchmake(4, rated(1100), &mut out).unwrap().id, low);
    }

    #[test]
    fn a_search_meets_only_whom_the_host_lets_it() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        // Player 9 is kept from meeting player 1 (a ping limit, say), by either side's word.
        let meets = |a: u64, b: u64| !matches!((a, b), (9, 1) | (1, 9));
        let one = rooms.matchmake_meeting(1, search(), meets, &mut out).unwrap().id;
        let nine = rooms.matchmake_meeting(9, search(), meets, &mut out).unwrap().id;
        assert_ne!(nine, one, "9 passes 1's room over and opens its own");
        assert_eq!(rooms.matchmake_meeting(2, search(), meets, &mut out).unwrap().id, one, "the oldest of equals");
        assert_eq!(rooms.players(one), [1, 2]);
        assert_eq!(rooms.players(nine), [9]);
        // A room with one player it may not meet is passed over, whoever else is there.
        rooms.leave_all(9, &mut out);
        let again = rooms.matchmake_meeting(9, search(), meets, &mut out).unwrap().id;
        assert_ne!(again, one);
        // Without the host's rule everyone meets, as before.
        rooms.leave_all(9, &mut out);
        assert_eq!(rooms.matchmake(9, search(), &mut out).unwrap().id, one);
    }

    #[test]
    fn a_lost_host_is_replaced() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let id = rooms.matchmake(1, search(), &mut out).unwrap().id;
        rooms.matchmake(2, search(), &mut out).unwrap();
        rooms.matchmake(3, search(), &mut out).unwrap();
        out.clear();
        rooms.leave_all(1, &mut out);
        let gone = [(event::DISCONNECTED, 1), (event::OWNER_CHANGED, 2), (event::HOST_CHANGED, 0)];
        let expected: Vec<_> = [2, 3].iter().flat_map(|p| gone.map(|(kind, who)| (*p, kind, who))).collect();
        assert_eq!(told(&mut out), expected);
        assert_eq!(rooms.host(id, 3), Ok(2));
        assert_eq!(rooms.host(id, 1), Err(Error::NOT_PARTICIPATED));
        let now = rooms.seen(id, 3, |_| false).unwrap();
        assert_eq!((now.owner, now.host, now.num_participants, now.session_key.len()), (2, 2, 2, 32));
        assert!(rooms.seen(id, 1, |_| false).unwrap().session_key.is_empty(), "no longer in it");

        rooms.take_host(id, 3, Some(true), &mut out).unwrap();
        assert_eq!(rooms.owned(id, 3).unwrap().host, 3);
        assert_eq!(rooms.owned(id, 2).err(), Some(Error::PERMISSION_DENIED));
        out.clear();
        rooms.leave(id, 2, "bye", &mut out).unwrap();
        assert_eq!(told(&mut out), [(2, event::LEFT, 2), (3, event::LEFT, 2)]);
        rooms.leave(id, 3, "", &mut out).unwrap();
        assert_eq!(rooms.host(id, 3), Err(Error::SESSION_VOID));
    }

    #[test]
    fn a_room_that_cannot_change_owner_closes() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let mut s = search();
        s.session.flags = 0;
        let id = rooms.matchmake(1, s, &mut out).unwrap().id;
        rooms.matchmake(2, search(), &mut out).unwrap();
        assert_eq!(rooms.take_host(id, 2, Some(true), &mut out), Err(Error::INVALID_OPERATION));
        assert_eq!(rooms.close(id, 2, &mut out), Err(Error::PERMISSION_DENIED));
        out.clear();
        rooms.leave_all(1, &mut out);
        assert_eq!(told(&mut out), [(2, event::ROOM_CLOSED, 0)]);
        assert_eq!(rooms.host(id, 2), Err(Error::SESSION_VOID));
    }

    #[test]
    fn searching_again_leaves_no_ghost() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let first = rooms.matchmake(1, search(), &mut out).unwrap().id;
        let second = rooms.matchmake(1, search(), &mut out).unwrap();
        assert_ne!(second.id, first);
        assert_eq!((second.num_participants, rooms.rooms.len()), (1, 1));
    }

    #[test]
    fn guests_take_places() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let pair = AutoMatchmake { players: 2, ..search() };
        let room = rooms.matchmake(1, pair.clone(), &mut out).unwrap();
        assert_eq!((room.num_participants, out[0].notification.param3), (2, 2));
        assert_ne!(rooms.matchmake(2, pair, &mut out).unwrap().id, room.id, "one place left, two wanted");
        assert_eq!(rooms.matchmake(3, search(), &mut out).unwrap().num_participants, 3);
        rooms.leave(room.id, 1, "", &mut out).unwrap();
        assert_eq!(rooms.owned(room.id, 3).unwrap().num_participants, 1);
    }

    #[test]
    fn a_room_is_listed_with_its_match() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let id = rooms.matchmake(1, AutoMatchmake { players: 2, ..search() }, &mut out).unwrap().id;
        rooms.matchmake(2, search(), &mut out).unwrap();
        rooms.create(3, search(), &mut out).unwrap();
        let listed = rooms.listed();
        assert_eq!((listed[0].players.clone(), listed[0].made), (vec![(1, 2), (2, 1)], false));
        assert_eq!((listed[1].players.clone(), listed[1].made), (vec![(3, 1)], true));

        let mut say = |player, score, now| {
            rooms.progress(id, player, score, now).map(|()| (rooms.listed()[0].started, rooms.listed()[0].ended))
        };
        assert_eq!(say(1, 100, 10), Ok((None, None)), "as it was opened");
        assert_eq!(say(1, 0, 20), Ok((Some(20), None)));
        assert_eq!(say(1, 40, 30), Ok((Some(20), None)));
        assert_eq!(say(1, 100, 40), Ok((None, Some(40))));
        assert_eq!(say(2, 0, 50), Err(Error::PERMISSION_DENIED));
        assert_eq!(say(1, 101, 50), Err(Error::INVALID_ARGUMENT));
    }

    #[test]
    fn what_a_search_may_not_ask() {
        let (mut rooms, mut out) = (Rooms::default(), Vec::new());
        let long = AutoMatchmake { join_message: "x".repeat(MAX_MESSAGE + 1), ..search() };
        assert_eq!(rooms.matchmake(1, long, &mut out), Err(Error::INVALID_ARGUMENT));
        let shared = AutoMatchmake { shared_room: 9, ..search() };
        assert_eq!(rooms.matchmake(1, shared, &mut out), Err(Error::SESSION_VOID));
        let mut private = search();
        private.session.user_password = "secret".into();
        let private = rooms.matchmake(1, private, &mut out).unwrap();
        assert!(private.user_password_enabled && private.user_password.is_empty());
        let mut friends = search();
        friends.session.participation_policy = FRIENDS_ONLY;
        rooms.matchmake(2, friends, &mut out).unwrap();
        assert_eq!(rooms.matchmake(3, search(), &mut out).unwrap().num_participants, 1, "neither is open to all");
    }

    #[test]
    fn asked_numbers() {
        assert!(matches("", 5) && matches("5", 5) && matches("1,9", 5));
        assert!(!matches("4", 5) && !matches("6,9", 5) && !matches("x", 0) && !matches("1,", 5));
    }
}
