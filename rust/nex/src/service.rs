// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The calls this server answers.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gateway::limits::{Bucket, TURN_BYTES_PER_SEC};
use tokio::sync::mpsc::UnboundedSender;

use crate::flood;
use crate::kerberos::{self, Key};
use crate::relay::{self, Route};
use crate::rmc::{Error, SUCCESS};
use crate::rooms::{Event, Listed, Rooms};
use crate::stream::{Malformed, Reader, Writer};
use crate::types::{read_data_holder, AutoMatchmake, DateTime, Join, MatchmakeSession, SearchCriteria, StationUrl};

/// The PRUDP port a game signs in on, and the one it then works on.
pub const SIGN_IN_PORT: u8 = 1;
pub const SECURE_PORT: u8 = 2;
/// The secure stream's own principal id.
const SECURE_PID: u64 = 2;
/// The most local stations taken from a game, and the most players one probe request reaches.
const MAX_STATIONS: usize = 16;
/// The most players or rooms one call may ask about: a whole friends list.
const MAX_ASKED: usize = 300;
/// The most common data a player has, and the most players whose data is kept once they left.
const MAX_COMMON_DATA: usize = 1024;
const MAX_KEPT: usize = 20_000;

const NAT_TRAVERSAL: u16 = 0x3;
const SIGN_IN: u16 = 0xa;
const SECURE: u16 = 0xb;
const NOTIFICATION: u16 = 0xe;
const MATCH_MAKING: u16 = 0x15;
const MATCH_MAKING_EXT: u16 = 0x32;
const MATCHMAKE_EXTENSION: u16 = 0x6d;
const UTILITY: u16 = 0x6e;
const RANKING: u16 = 0x70;

/// How long a room's code is said to hold, in seconds.
const CODE_HOLDS: u64 = 24 * 60 * 60;
/// How many codes a player may try at once, and then per second: there are few enough to go through.
const CODE_TRIES: f64 = 10.0;
const CODE_TRIES_PER_SEC: f64 = 0.1;

const INITIATE_PROBE: u32 = 2;
const PROCESS_NOTIFICATION: u32 = 1;

/// Who may sign in.
pub trait Accounts: Send + Sync + 'static {
    /// The principal id of the player who signs in as `username` with `token`, or `None` to refuse. A player keeps
    /// its id between sign-ins, and no two players share one.
    fn sign_in(&self, peer: IpAddr, username: &str, token: &str) -> Option<u64>;

    /// Whether a player who signed in may still play. Asked again and again: their connection ends when not.
    fn may_play(&self, pid: u64) -> bool;

    /// Whether two players who are both playing here are friends.
    fn friends(&self, _a: u64, _b: u64) -> bool {
        false
    }

    /// Whether `pid`, who plays here, has `other` as a friend. `other` may be away; one who plays here agrees.
    fn befriended(&self, pid: u64, other: u64) -> bool {
        self.friends(pid, other)
    }

    /// `pid` looks for players: the room their game would make, with what it says of the player.
    fn searching(&self, _pid: u64, _want: &MatchmakeSession) {}

    /// The principal id of a player the host program already knows on this connection ([`Admitted`]), or `None` to
    /// refuse. Asked in place of [`Accounts::sign_in`] when the connection came with one, and again when its secure
    /// stream opens, which must give the id its ticket names. The same rules as `sign_in` hold for the id.
    fn admit(&self, _peer: IpAddr, _who: &Admitted) -> Option<u64> {
        None
    }

    /// The gamertag of a player who signed in, as its ticket or the host program says it: the only name its game may
    /// show others it by ([`Service::check_names`]). `None`: not known; what its game uploads is then kept as it came.
    fn name(&self, _pid: u64) -> Option<String> {
        None
    }
}

/// What a game's name check ([`NameCheck`]) makes of what a player's game uploaded for others to show it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// It shows the player by its gamertag: this is kept.
    Gamertag(Vec<u8>),
    /// It claims another name: `fixed`, the same with the gamertag in its place, is kept.
    Other { claimed: String, fixed: Vec<u8> },
}

/// A game's check of what its players' games upload for others to show them with (Ranking UploadCommonData), given
/// the player's gamertag and the upload. Called with the service's lock held: it must not call the service.
pub type NameCheck = Arc<dyn Fn(&str, &[u8]) -> Named + Send + Sync>;

/// [`Service::check_names`]: the check, and whether a game that claims another name is kicked.
#[derive(Clone)]
struct Names {
    check: NameCheck,
    kick: bool,
}

/// A player the host program knows on a connection before the game says anything: its own lobby checked who it is.
/// The game's sign-in token is then not looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// The player's account, as the host knows it.
    pub account: String,
    /// The name it is shown with.
    pub name: String,
    /// Players meet only those with the same one: in searches, rooms found by id, owner, participant or code, and
    /// joins. What sets them apart (a build, a set of mods, a lobby code) is the host's to say. Empty is one like any.
    pub partition: Vec<u8>,
}

/// What the game's [`Extension`] makes of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Reply(Vec<u8>),
    Error(Error),
    /// No answer at all: some calls must get none.
    Silent,
}

/// What an [`Extension`] is told of who calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub pid: u64,
    /// The room the player is in, and every player in it (the caller too).
    pub room: Option<(u32, Vec<u64>)>,
}

/// The calls a game answers itself: those of protocols this crate does not speak (DataStore, say), and those it leaves
/// to the game. Only a registered player's calls come here, and only those this crate does not answer.
pub trait Extension: Send + Sync + 'static {
    /// `None`: not the game's either; the call is refused as not implemented.
    fn call(&self, cx: &Context, protocol: u16, method: u32, body: &[u8]) -> Option<Outcome>;

    /// A room as a player not in it is shown it, in lists and when found by id, owner or participant, once this crate
    /// took out its password and the key its players talk with: a game may hide more, such as what its players' games
    /// wrote in its application data. Its players are shown it whole, and its id stays. By default nothing more is
    /// hidden. Called with the service's lock held: it must not call the service.
    fn shown(&self, _room: &mut MatchmakeSession) {}
}

/// A call from the server to a game, which never answers it.
#[derive(Debug)]
pub struct Push {
    pub protocol: u16,
    pub method: u32,
    pub body: Vec<u8>,
}

/// One connection, as the calls see it.
pub struct Client {
    /// Tells two connections of one player apart.
    pub link: u64,
    pub peer: SocketAddr,
    /// Who it is, on the secure stream.
    pub pid: Option<u64>,
    pub push: UnboundedSender<Push>,
    /// Who the host program said it is, if it did.
    pub admitted: Option<Admitted>,
}

struct Player {
    link: u64,
    /// The address it connects from.
    ip: Ipv4Addr,
    connection_id: u32,
    /// The address it registered from, as the server told it: what it goes by on the relay, whatever its UDP port.
    registered: SocketAddrV4,
    /// The public station, then the private one. Games accept one or two, in this order.
    stations: Vec<StationUrl>,
    push: UnboundedSender<Push>,
    /// Where its relayed packets really come from: its NAT may give the relay another port than the players.
    relayed_from: Option<SocketAddrV4>,
    relayed: Bucket,
}

impl Player {
    /// Where its UDP packets come from, as far as its NAT check could tell.
    fn udp(&self) -> Option<SocketAddrV4> {
        Some(SocketAddrV4::new(self.ip, self.stations.get(1)?.number("port")?.try_into().ok()?))
    }
}

#[derive(Default)]
struct State {
    players: HashMap<u64, Player>,
    /// Players by the address they registered from, for the relay.
    addresses: HashMap<SocketAddrV4, u64>,
    rooms: Rooms,
    last_connection: u32,
    /// What each player's game uploaded for others to show them with, in memory only.
    common_data: HashMap<u64, Vec<u8>>,
    /// The codes each player may still try. Kept over a reconnection.
    code_tries: HashMap<u64, Bucket>,
    /// That of players who uploaded none.
    no_common_data: Vec<u8>,
    /// Flooding: every player's calls, strikes and timeouts ([`crate::flood`]), and when it was last swept.
    flood: flood::Watch,
    flood_swept: f64,
    /// The game's name check, if it has one ([`Service::check_names`]).
    names: Option<Names>,
    /// The connections (links) of players kicked for the name they claimed, until they end ([`Service::kicked`]).
    kicked: HashSet<u64>,
}

impl State {
    fn keep_common_data(&mut self, pid: u64, data: &[u8]) -> Result<(), Error> {
        if data.len() > MAX_COMMON_DATA {
            return Err(Error::INVALID_ARGUMENT);
        }
        if self.common_data.len() >= MAX_KEPT && !self.common_data.contains_key(&pid) {
            let away = self.common_data.keys().find(|p| !self.players.contains_key(p)).copied();
            self.common_data.remove(&away.ok_or(Error::INVALID_ARGUMENT)?);
        }
        self.common_data.insert(pid, data.to_vec());
        Ok(())
    }

    /// `pid` plays here no longer: out of its rooms, as if it left. Every later call of its connection is refused.
    fn leaves(&mut self, pid: u64) {
        self.players.remove(&pid);
        self.readdress(pid);
        let mut events = Vec::new();
        self.rooms.leave_all(pid, &mut events);
        self.rooms.place(pid, &[]);
        self.send(events);
    }

    /// `pid` is kicked: it leaves ([`State::leaves`]), and its connection ends ([`Service::kicked`]). It may sign in
    /// again.
    fn kick(&mut self, pid: u64) {
        if let Some(link) = self.players.get(&pid).map(|p| p.link) {
            self.kicked.insert(link);
        }
        self.leaves(pid);
    }

    /// `pid` registered, or left. An address another player has stays that player's.
    fn readdress(&mut self, pid: u64) {
        self.addresses.retain(|_, p| *p != pid);
        if let Some(address) = self.players.get(&pid).map(|p| p.registered) {
            self.addresses.entry(address).or_insert(pid);
        }
    }

    fn send(&self, events: Vec<Event>) {
        for e in events {
            let Some(player) = self.players.get(&e.to) else { continue };
            let mut w = Writer::new();
            e.notification.write(&mut w);
            // A connection that just ended is cleaned up by its own task.
            let _ = player.push.send(Push {
                protocol: NOTIFICATION,
                method: PROCESS_NOTIFICATION,
                body: w.finish(),
            });
        }
    }
}

pub struct Service {
    accounts: Box<dyn Accounts>,
    extension: Option<Arc<dyn Extension>>,
    secret: Key,
    station: String,
    relay: Option<relay::Config>,
    public_ip: Option<Ipv4Addr>,
    /// `NEX_FLOOD` when the service was made ([`crate::flood`]).
    flood_mode: flood::Mode,
    state: Mutex<State>,
}

type Answer = Result<Vec<u8>, Error>;

impl Service {
    /// `address` and `port` are where games reach the secure stream. `public_ip` replaces the address players are seen
    /// from (for tests on one computer). `no_common_data` is what friends who never uploaded any are shown with.
    pub fn new(
        accounts: Box<dyn Accounts>,
        address: &str,
        port: u16,
        relay: Option<relay::Config>,
        public_ip: Option<Ipv4Addr>,
        no_common_data: Vec<u8>,
    ) -> Self {
        Self {
            accounts,
            extension: None,
            secret: rand::random(),
            station: format!(
                "prudps:/address={address};port={port};CID=1;PID={SECURE_PID};sid={SECURE_PORT};stream=10;type=2"
            ),
            relay,
            public_ip,
            flood_mode: flood::Mode::from_env(std::env::var("NEX_FLOOD").ok().as_deref()),
            state: Mutex::new(State { no_common_data, ..State::default() }),
        }
    }

    /// What is done about flooding, whatever `NEX_FLOOD` says (tests).
    pub fn with_flood(mut self, mode: flood::Mode) -> Self {
        self.flood_mode = mode;
        self
    }

    /// The calls this crate does not answer go to `extension` first, and rooms are shown to players not in them as it
    /// says ([`Extension::shown`]).
    pub fn with_extension(mut self, extension: Box<dyn Extension>) -> Self {
        let extension: Arc<dyn Extension> = Arc::from(extension);
        let shows = extension.clone();
        let rooms = &mut self.state.get_mut().unwrap_or_else(PoisonError::into_inner).rooms;
        rooms.set_shown(Arc::new(move |room: &mut MatchmakeSession| shows.shown(room)));
        self.extension = Some(extension);
        self
    }

    /// Room codes are made of `alphabet` ([`crate::rooms::code_alphabet_ok`]); empty: numbers.
    pub fn with_code_alphabet(mut self, alphabet: &str) -> Self {
        self.state.get_mut().unwrap_or_else(PoisonError::into_inner).rooms.set_code_alphabet(alphabet);
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on, what a player's game uploads for others to show it with (Ranking UploadCommonData) goes through
    /// `check` with the player's gamertag ([`Accounts::name`]), and what the check gives back is kept: others are only
    /// ever shown the gamertag. A game that claims another name is kicked at once with `kick` (out of its rooms, its
    /// connection ended, no ban: it may sign in again), and only logged without.
    pub fn check_names(&self, check: NameCheck, kick: bool) {
        self.state().names = Some(Names { check, kick });
    }

    /// Whether this connection's player was kicked for the name it claimed ([`Service::check_names`]): the connection
    /// ends now.
    pub fn kicked(&self, client: &Client) -> bool {
        self.state().kicked.contains(&client.link)
    }

    /// Decides a connection: the sign-in stream takes anyone, the secure one whoever shows a ticket. On a connection
    /// the host program vouched for, the ticket must name the player it said.
    pub fn connect(&self, client: &Client, port: u8, request: &[u8]) -> Result<(Option<u64>, Vec<u8>), Malformed> {
        match port {
            SIGN_IN_PORT => Ok((None, Vec::new())),
            SECURE_PORT => {
                let (pid, answer) = kerberos::accept(&self.secret, request)?;
                if let Some(who) = &client.admitted {
                    if self.accounts.admit(client.peer.ip().to_canonical(), who) != Some(pid) {
                        tracing::info!(pid, account = who.account, "a ticket of another player");
                        return Err(Malformed);
                    }
                }
                // A ticket outlives what let the player sign in.
                self.accounts.may_play(pid).then_some((Some(pid), answer)).ok_or(Malformed)
            }
            _ => Err(Malformed),
        }
    }

    /// The player who registered from `address`, as this server told it its address, while it plays here.
    pub fn pid_at(&self, address: SocketAddrV4) -> Option<u64> {
        self.state().addresses.get(&address).copied()
    }

    /// `pid`'s game plays on UDP `port` now, as the host program saw its socket: for games that never say it
    /// themselves (ReplaceURL). The stations others are given from now on (GetSessionURLs and any other answer with
    /// them) carry it, the public one and the private one. What it goes by on the relay and in [`Service::pid_at`]
    /// stays the address it registered from. A player not registered is not kept waiting for: say it again once its
    /// game registered.
    pub fn plays_on(&self, pid: u64, port: u16) {
        let mut state = self.state();
        let Some(player) = state.players.get_mut(&pid) else { return };
        for station in &mut player.stations {
            station.set("port", port);
        }
        tracing::debug!(pid, port, "plays on");
    }

    /// Whether `a` and `b` may send each other the game's own traffic: two players who both play here, may still play,
    /// and share a room.
    pub fn may_talk(&self, a: u64, b: u64) -> bool {
        let together = {
            let state = self.state();
            a != b && state.players.contains_key(&a) && state.players.contains_key(&b) && state.rooms.share_a_room(a, b)
        };
        together && self.accounts.may_play(a) && self.accounts.may_play(b)
    }

    /// Every room, oldest first.
    pub fn rooms(&self) -> Vec<Listed> {
        self.state().rooms.listed()
    }

    pub fn may_stay(&self, client: &Client) -> bool {
        !self.kicked(client) && client.pid.is_none_or(|pid| self.accounts.may_play(pid))
    }

    /// Where a relayed packet of `len` bytes, seen coming from `seen`, goes: nowhere unless its ends share a room and
    /// the sender is at the address it says it has.
    pub fn relay(&self, route: Route, seen: SocketAddr, len: usize) -> Option<SocketAddrV4> {
        let IpAddr::V4(ip) = seen.ip().to_canonical() else { return None };
        if *route.from.ip() != self.public_ip.unwrap_or(ip) {
            return None;
        }
        let mut state = self.state();
        let (from, to) = (*state.addresses.get(&route.from)?, *state.addresses.get(&route.to)?);
        if from == to || !state.rooms.share_a_room(from, to) {
            return None;
        }
        let sender = state.players.get_mut(&from)?;
        let seen = SocketAddrV4::new(ip, seen.port());
        if sender.relayed_from.replace(seen).is_none() {
            tracing::info!(from, to, "relaying");
        }
        if !sender.relayed.take(len as f64) {
            return None;
        }
        let receiver = state.players.get(&to)?;
        receiver.relayed_from.or_else(|| receiver.udp())
    }

    /// The connection ended.
    pub fn disconnected(&self, client: &Client) {
        let mut state = self.state();
        state.kicked.remove(&client.link);
        let Some(pid) = client.pid else { return };
        // Not the player's, when it is already back on another one.
        if state.players.get(&pid).is_some_and(|p| p.link == client.link) {
            state.leaves(pid);
        }
    }

    /// The answer to a call; `None`: it gets none.
    pub fn call(&self, client: &Client, protocol: u16, method: u32, body: &[u8]) -> Option<Answer> {
        let r = &mut Reader::new(body);
        let Some(pid) = client.pid else {
            return Some(match (protocol, method) {
                (SIGN_IN, 2) => self.sign_in(client, r),
                (SIGN_IN, 6) => self.sign_in_with_param(client, r),
                _ => unanswered(protocol, method, body),
            });
        };
        if (protocol, method) == (SECURE, 1) || (protocol, method) == (SECURE, 4) {
            return Some(self.register(client, pid, r));
        }
        let mut state = self.state();
        if state.players.get(&pid).is_none_or(|p| p.link != client.link) {
            return Some(Err(Error::PERMISSION_DENIED));
        }
        if self.flood_mode != flood::Mode::Off {
            if let Some(refused) = self.flooding(&mut state, client, pid, protocol, method) {
                return Some(refused);
            }
        }
        let mut events = Vec::new();
        let answer = match (protocol, method) {
            (NAT_TRAVERSAL, 6) => Ok(self.relay_settings()),
            _ => call(self.accounts.as_ref(), &mut state, &mut events, pid, protocol, method, body),
        };
        state.send(events);
        if answer != Err(NOT_OURS) {
            return Some(answer);
        }
        let Some(extension) = &self.extension else {
            return Some(unanswered(protocol, method, body));
        };
        let room = state.rooms.of(pid).map(|s| s.id);
        let cx = Context { pid, room: room.map(|id| (id, state.rooms.players(id))) };
        // The game's code runs without the lock: it may ask this service what it needs.
        drop(state);
        match extension.call(&cx, protocol, method, body) {
            Some(Outcome::Reply(answer)) => Some(Ok(answer)),
            Some(Outcome::Error(e)) => Some(Err(e)),
            Some(Outcome::Silent) => None,
            None => Some(unanswered(protocol, method, body)),
        }
    }

    /// GetRelaySignatureKey.
    fn relay_settings(&self) -> Vec<u8> {
        let relay = self.relay.as_ref();
        let mut w = Writer::new();
        w.u32(relay.is_some().into()); // is there one
        w.u64(DateTime::now().0);
        w.string(&relay.map(|r| r.address.to_string()).unwrap_or_default());
        w.u16(relay.map_or(0, |r| r.port));
        w.u32(0); // the address is a number (1: a name)
        w.u32(relay.map_or(0, |r| r.game_server));
        w.finish()
    }

    /// ValidateAndRequestTicketWithCustomData.
    fn sign_in(&self, client: &Client, r: &mut Reader<'_>) -> Answer {
        let username = r.string()?;
        let token = authentication_token(r)?;
        let pid = self.signed_in(client, &username, &token).ok_or(Error::VALIDATION_FAILED)?;

        let (ticket, source_key) = self.ticket(pid);
        let mut w = Writer::new();
        w.u32(SUCCESS);
        w.u64(pid);
        w.buffer(&ticket);
        w.structure(1, |w| {
            w.string(&self.station);
            w.u32(0); // special protocols
            w.string("prudp:/");
            w.u64(DateTime::now().0);
        });
        w.string("npln");
        w.string(&source_key);
        Ok(w.finish())
    }

    /// ValidateAndRequestTicketWithParam: the same, its arguments in one structure and its answer in another.
    fn sign_in_with_param(&self, client: &Client, r: &mut Reader<'_>) -> Answer {
        let (_, mut param) = r.structure()?;
        param.u32()?; // the platform
        let username = param.string()?;
        let token = authentication_token(&mut param)?;
        // Then whether to skip the version check, and the NEX and game versions: no version is refused here.
        let pid = self.signed_in(client, &username, &token).ok_or(Error::VALIDATION_FAILED)?;

        let (ticket, source_key) = self.ticket(pid);
        let mut w = Writer::new();
        w.structure(0, |w| {
            w.u64(pid);
            w.buffer(&ticket);
            w.string(&self.station);
            w.u64(DateTime::now().0);
            w.string("npln");
            w.string(&source_key);
        });
        Ok(w.finish())
    }

    /// A ticket for the secure stream, and the key it is sealed with for the game (in hexadecimal).
    fn ticket(&self, pid: u64) -> (Vec<u8>, String) {
        let source_key: Key = rand::random();
        let ticket = kerberos::issue(&self.secret, &source_key, pid, SECURE_PID);
        (ticket, source_key.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Who signs in on `client`: the player the host program said, or whoever the game's token names.
    fn signed_in(&self, client: &Client, username: &str, token: &str) -> Option<u64> {
        let peer = client.peer.ip().to_canonical();
        let pid = match &client.admitted {
            Some(who) => self.accounts.admit(peer, who),
            None => self.accounts.sign_in(peer, username, token),
        }?;
        // A player kicked for flooding signs in again only when its timeout ends.
        if self.flood_mode != flood::Mode::Off {
            if let Some(left) = self.state().flood.timed_out(pid, now_secs()) {
                tracing::warn!(pid, %peer, mins_left = (left / 60.0).ceil() as u64, "sign-in refused (timed out for flooding)");
                return None;
            }
        }
        Some(pid)
    }

    /// [`crate::flood`]: one call counted in its player's bucket. `Some`: refused, with this answer.
    fn flooding(&self, state: &mut State, client: &Client, pid: u64, protocol: u16, method: u32) -> Option<Answer> {
        let now = now_secs();
        if now - state.flood_swept >= 60.0 {
            state.flood_swept = now;
            // Floods that stopped with no call since, such as a player who quit while flooding.
            for (pid, e) in state.flood.sweep(now) {
                tracing::info!(pid, secs = %format!("{:.0}", e.secs), calls = e.calls, per_sec = %format!("{:.1}", e.per_sec()),
                               top = %e.shown_top(), "flooding ended");
            }
        }
        if state.flood.timed_out(pid, now).is_some() {
            return Some(Err(Error::PERMISSION_DENIED));
        }
        let enforce = self.flood_mode == flood::Mode::Enforce;
        match state.flood.call(pid, (protocol, method), now) {
            flood::Flooding::No => None,
            // NEX has no rate-limit code: a refused call is a denied one.
            flood::Flooding::Over => enforce.then_some(Err(Error::PERMISSION_DENIED)),
            flood::Flooding::Sustained(e) if !enforce => {
                tracing::warn!(pid, peer = %client.peer, secs = %format!("{:.0}", e.secs), calls = e.calls,
                               per_sec = %format!("{:.1}", e.per_sec()), top = %e.shown_top(), "flooding (watch only): would kick");
                None
            }
            flood::Flooding::Sustained(e) => {
                let (strike, secs) = state.flood.kick(pid, now);
                tracing::warn!(pid, peer = %client.peer, strike, timeout_mins = (secs / 60.0) as u64, secs = %format!("{:.0}", e.secs),
                               calls = e.calls, per_sec = %format!("{:.1}", e.per_sec()), top = %e.shown_top(), "flooding: kicked");
                // Out of its rooms, as if it left; every later call is refused (it is no player here anymore).
                state.leaves(pid);
                Some(Err(Error::PERMISSION_DENIED))
            }
            flood::Flooding::Ended(e) => {
                tracing::info!(pid, peer = %client.peer, secs = %format!("{:.0}", e.secs), calls = e.calls,
                               per_sec = %format!("{:.1}", e.per_sec()), top = %e.shown_top(), "flooding ended");
                None
            }
        }
    }

    /// Register and RegisterEx: the player says where it is, and learns how it is seen.
    fn register(&self, client: &Client, pid: u64, r: &mut Reader<'_>) -> Answer {
        let stations = r.list(|r| r.string())?;
        let mut stations = stations.iter().take(MAX_STATIONS).filter_map(|s| StationUrl::parse(s).ok());
        // The private one (its type lacks the public bit); what the game says is public, this server sees for itself.
        let mut local =
            stations.find(|s| s.number("type").unwrap_or(0) & 2 == 0).ok_or(Error::INVALID_ARGUMENT)?;
        let IpAddr::V4(ip) = client.peer.ip().to_canonical() else {
            return Err(Error::INVALID_ARGUMENT); // stations are IPv4
        };
        let address = self.public_ip.unwrap_or(ip);

        let mut state = self.state();
        let mut events = Vec::new();
        state.rooms.leave_all(pid, &mut events); // an older connection's
        state.rooms.place(pid, client.admitted.as_ref().map_or(&[][..], |a| &a.partition));
        state.last_connection = state.last_connection.wrapping_add(1).max(1);
        let connection_id = state.last_connection;
        local.set("PID", pid);
        local.set("RVCID", connection_id);
        let mut public = local.clone();
        public.set("natm", 0); // not known yet
        public.set("natf", 0);
        public.set("address", address);
        public.set("port", client.peer.port());
        public.set("type", 3); // public, behind a NAT

        let mut w = Writer::new();
        w.u32(SUCCESS);
        w.u32(connection_id);
        w.string(&public.to_string());
        state.players.insert(
            pid,
            Player {
                link: client.link,
                ip,
                connection_id,
                registered: SocketAddrV4::new(address, client.peer.port()),
                stations: vec![public, local],
                push: client.push.clone(),
                relayed_from: None,
                relayed: Bucket::new(TURN_BYTES_PER_SEC, TURN_BYTES_PER_SEC),
            },
        );
        state.readdress(pid);
        state.send(events);
        tracing::info!(pid, connection_id, "player registered");
        Ok(w.finish())
    }
}

/// The token in a sign-in's `AuthenticationInfo`.
fn authentication_token(r: &mut Reader<'_>) -> Result<String, Error> {
    let (name, mut data) = read_data_holder(r)?;
    if name != "AuthenticationInfo" {
        return Err(Error::VALIDATION_FAILED);
    }
    data.structure()?; // its base, `Data`, is empty
    Ok(data.structure()?.1.string()?)
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Seconds since the epoch, for the flood buckets.
fn now_secs() -> f64 {
    unix_ms() as f64 / 1000.0
}

/// What [`call`] says of a call it does not know, for the game's [`Extension`] to have. Nothing it knows answers so.
const NOT_OURS: Error = Error::NOT_IMPLEMENTED;

fn unanswered(protocol: u16, method: u32, body: &[u8]) -> Answer {
    tracing::warn!(protocol, method, "a call this server does not answer");
    tracing::debug!(protocol, method, body = ?&body[..body.len().min(256)], "its arguments");
    Err(Error::NOT_IMPLEMENTED)
}

/// The calls of a registered player.
fn call(
    accounts: &dyn Accounts,
    state: &mut State,
    events: &mut Vec<Event>,
    pid: u64,
    protocol: u16,
    method: u32,
    body: &[u8],
) -> Answer {
    let r = &mut Reader::new(body);
    let mut w = Writer::new();
    let friend = |other| accounts.friends(pid, other);
    match (protocol, method) {
        // ---- secure connection ------------------------------------------------------------------
        (SECURE, 7) => replace_url(state, pid, r)?,
        (SECURE, 5 | 8) => {} // TestConnectivity, SendReport

        // ---- NAT traversal ----------------------------------------------------------------------
        (NAT_TRAVERSAL, 3) => request_probes(state, pid, r)?,
        (NAT_TRAVERSAL, 4 | 7) => {
            let (connection, ok) = (r.u32()?, r.bool()?);
            tracing::info!(pid, connection, ok, "NAT traversal result");
        }
        (NAT_TRAVERSAL, 5) => {
            let (mapping, filtering) = (r.u32()?, r.u32()?);
            for s in state.players.get_mut(&pid).into_iter().flat_map(|p| &mut p.stations) {
                s.set("natm", mapping);
                s.set("natf", filtering);
            }
            tracing::info!(pid, mapping, filtering, "NAT properties");
        }


        // ---- matchmaking ------------------------------------------------------------------------
        (MATCH_MAKING, 2) => {
            state.rooms.close(r.u32()?, pid, events)?;
            w.bool(true);
        }
        (MATCH_MAKING, 27) => {
            state.rooms.take_host(r.u32()?, pid, Some(false), events)?; // UpdateSessionURL
            w.bool(true);
        }
        (MATCH_MAKING, 40) => state.rooms.take_host(r.u32()?, pid, None, events)?,
        (MATCH_MAKING, 42) => state.rooms.take_host(r.u32()?, pid, Some(r.bool()?), events)?,
        (MATCH_MAKING, 41) => {
            let host = state.rooms.host(r.u32()?, pid)?;
            let stations = state.players.get(&host).map_or(&[][..], |p| &p.stations);
            w.list(stations, |w, s| w.string(&s.to_string()));
        }
        (MATCH_MAKING_EXT, 1) => {
            let (room, message) = (r.u32()?, r.string()?);
            state.rooms.leave(room, pid, &message, events)?;
            w.bool(true);
        }
        (MATCHMAKE_EXTENSION, 1 | 2) => state.rooms.owned(r.u32()?, pid)?.open_participation = method == 2,
        (MATCHMAKE_EXTENSION, 8) => {
            let (room, index, value) = (r.u32()?, r.u32()?, r.u32()?);
            let attribs = &mut state.rooms.owned(room, pid)?.attribs;
            *attribs.get_mut(index as usize).ok_or(Error::INVALID_INDEX)? = value;
        }
        (MATCHMAKE_EXTENSION, 11) => {
            let (room, data) = (r.u32()?, r.buffer()?);
            state.rooms.owned(room, pid)?.application_data = data.to_vec();
        }
        (MATCHMAKE_EXTENSION, 12) => {
            let (room, attribs) = (r.u32()?, r.list(|r| r.u32())?);
            let session = state.rooms.owned(room, pid)?;
            if attribs.len() != session.attribs.len() {
                return Err(Error::INVALID_ARGUMENT);
            }
            session.attribs = attribs;
        }
        (MATCHMAKE_EXTENSION, 34) => {
            let (room, score) = (r.u32()?, r.u8()?);
            state.rooms.progress(room, pid, score, unix_ms())?;
        }
        (MATCHMAKE_EXTENSION, 38) => state.rooms.create(pid, AutoMatchmake::read_create(r)?, events)?.write(&mut w),
        (MATCHMAKE_EXTENSION, 39) => state.rooms.join(pid, &Join::read(r)?, friend, events)?.write(&mut w),
        (MATCHMAKE_EXTENSION, 40) => {
            let want = AutoMatchmake::read(r)?;
            accounts.searching(pid, &want.session);
            state.rooms.matchmake(pid, want, events)?.write(&mut w);
        }

        // ---- rooms one knows of: by their ids, and those of friends ------------------------------
        (MATCHMAKE_EXTENSION, 41 | 49) => state.rooms.seen(r.u32()?, pid, friend)?.write(&mut w),
        (MATCHMAKE_EXTENSION, 48) => {
            let ids = r.list(|r| r.u32())?;
            let seen = ids.into_iter().take(MAX_ASKED).filter_map(|id| state.rooms.seen(id, pid, friend).ok());
            w.list(&seen.collect::<Vec<_>>(), |w, s| s.write(w));
        }
        // BrowseMatchmakeSessionNoHolderNoResultRange: rooms to pick from, the range in the search
        (MATCHMAKE_EXTENSION, 52) => w.list(&state.rooms.browse(pid, &SearchCriteria::read(r)?), |w, s| s.write(w)),
        (MATCHMAKE_EXTENSION, 31 | 60) => {
            // GetSimplePlayingSession, and the game's own CustomGetSimplePlayingSession
            let mut asked = r.list(|r| r.u64())?;
            asked.retain(|p| *p != pid);
            if r.bool()? {
                asked.push(pid);
            }
            w.list(&rooms_of(state, accounts, pid, asked), |w, (who, s)| {
                w.structure(0, |w| {
                    w.u64(*who);
                    w.u32(s.id);
                    w.u32(s.game_mode);
                    w.u32(s.attribs.first().copied().unwrap_or(0));
                });
            });
        }
        (MATCHMAKE_EXTENSION, 50) => {
            let owner = r.u64()?; // then which of its rooms: there is at most one
            let mut rooms = rooms_of(state, accounts, pid, vec![owner]);
            rooms.retain(|(_, s)| s.owner == owner);
            w.list(&rooms, |w, (_, s)| s.write(w));
        }
        (MATCHMAKE_EXTENSION, 51) => {
            let asked = r.structure()?.1.list(|r| r.u64())?;
            w.list(&rooms_of(state, accounts, pid, asked), |w, (who, s)| {
                w.structure(0, |w| {
                    w.u64(*who);
                    s.write(w);
                });
            });
        }

        // ---- what a game only asks in passing ---------------------------------------------------
        (UTILITY, 7 | 8) => w.u32(0), // GetIntegerSettings, GetStringSettings: none
        (RANKING, 18) => w.u32(0),    // GetCompetitionInfo: none
        (MATCHMAKE_EXTENSION, 65) => w.u32(0), // GetFavoriteCompetition: none

        // ---- a code that names a room: asked by a player in it, and told back by whoever was given it ----
        // Games number these two calls 68 and 69, or 55 and 56; one asking with a code may add 8 bytes to it.
        (MATCHMAKE_EXTENSION, 55 | 68) => {
            let code = state.rooms.code(r.u32()?, pid)?;
            w.structure(0, |w| {
                w.string(&code);
                // A date whose meaning is not known; perhaps until when the code holds. It holds while the room lives.
                w.u64(DateTime::from_unix(DateTime::unix_now() + CODE_HOLDS).0);
            });
        }
        (MATCHMAKE_EXTENSION, 56 | 69) => {
            let code = r.structure()?.1.string()?;
            if state.code_tries.len() >= MAX_KEPT {
                state.code_tries.clear();
            }
            let tries = state.code_tries.entry(pid).or_insert_with(|| Bucket::new(CODE_TRIES_PER_SEC, CODE_TRIES));
            if !tries.take(1.0) {
                tracing::info!(pid, "too many room codes tried");
                return Err(Error::PERMISSION_DENIED);
            }
            w.u32(state.rooms.coded(&code, pid)?);
        }

        // ---- what players are shown with --------------------------------------------------------
        (RANKING, 4) => upload_common_data(state, accounts, pid, r.buffer()?)?,
        (RANKING, 22) => {
            // GetCommonDataByPidList: one for each player asked about, in that order, empty for strangers. A game may
            // hide a friend without any, and not ask again.
            let mut asked = r.list(|r| r.u64())?;
            asked.truncate(MAX_ASKED);
            w.structure(0, |w| {
                w.list(&asked, |w, who| {
                    let known = *who == pid || accounts.befriended(pid, *who) || state.rooms.share_a_room(pid, *who);
                    let data = if known { state.common_data.get(who).unwrap_or(&state.no_common_data) } else { &vec![] };
                    w.u16(data.len() as u16);
                    w.bytes(data);
                });
            });
        }
        _ => return Err(NOT_OURS),
    }
    Ok(w.finish())
}

/// UploadCommonData: what `pid`'s game shows others it by. With the game's name check ([`Service::check_names`]),
/// what the check makes of it is kept; a game that claims another name than the player's gamertag is kicked at once
/// when kicks are on, and its call refused.
fn upload_common_data(state: &mut State, accounts: &dyn Accounts, pid: u64, data: &[u8]) -> Result<(), Error> {
    if data.len() > MAX_COMMON_DATA {
        return Err(Error::INVALID_ARGUMENT);
    }
    let Some(names) = state.names.clone() else { return state.keep_common_data(pid, data) };
    let Some(gamertag) = accounts.name(pid) else {
        tracing::warn!(pid, "common data of a player whose gamertag is not known: kept as it came");
        return state.keep_common_data(pid, data);
    };
    match (names.check)(&gamertag, data) {
        Named::Gamertag(fixed) => {
            tracing::info!(pid, gamertag, "name uploaded (the gamertag's)");
            state.keep_common_data(pid, &fixed)
        }
        Named::Other { claimed, fixed } => {
            state.keep_common_data(pid, &fixed)?;
            // Both go in the log, so the account behind a claimed name is known.
            let shown: String = claimed.chars().take(64).collect();
            let peer = state.players.get(&pid).map(|p| p.ip.to_string()).unwrap_or_default();
            if !names.kick {
                tracing::warn!(pid, peer, gamertag, claimed = ?shown, "name spoofing (logged only)");
                return Ok(());
            }
            tracing::warn!(pid, peer, gamertag, claimed = ?shown, "name spoofing: kicked");
            state.kick(pid);
            Err(Error::PERMISSION_DENIED)
        }
    }
}

/// Where those of `asked` who are friends of `pid` (or `pid`) play: nobody can look strangers up.
fn rooms_of(state: &State, accounts: &dyn Accounts, pid: u64, asked: Vec<u64>) -> Vec<(u64, MatchmakeSession)> {
    let friend = |other| accounts.friends(pid, other);
    asked
        .into_iter()
        .take(MAX_ASKED)
        .filter(|who| *who == pid || friend(*who))
        .filter_map(|who| Some((who, state.rooms.seen(state.rooms.of(who)?.id, pid, friend).ok()?)))
        .collect()
}

/// ReplaceURL: after its NAT check a game sends its private station again, now with the port its players use and what
/// its NAT does. Its public station keeps the port it registered from: others know it on the relay by that one, and
/// learn the one it plays on when it asks them to probe it.
fn replace_url(state: &mut State, pid: u64, r: &mut Reader<'_>) -> Result<(), Error> {
    r.string()?; // the station it replaces
    let mut new = StationUrl::parse(&r.string()?)?;
    let player = state.players.get_mut(&pid).ok_or(Error::PERMISSION_DENIED)?;
    for key in ["natm", "natf"] {
        if let Some(v) = new.number(key) {
            player.stations[0].set(key, v);
        }
    }
    new.set("PID", pid);
    new.set("RVCID", player.connection_id);
    player.stations.truncate(1);
    player.stations.push(new);
    tracing::debug!(pid, public = %player.stations[0], "stations replaced");
    Ok(())
}

/// RequestProbeInitiationExt: the players behind `targets` are asked to probe the caller's station. Only players who
/// share a room with the caller are: nobody can have strangers send packets anywhere.
fn request_probes(state: &State, pid: u64, r: &mut Reader<'_>) -> Result<(), Error> {
    let targets = r.list(|r| r.string())?;
    let station = r.string()?;
    for target in targets.iter().take(MAX_STATIONS) {
        let Ok(url) = StationUrl::parse(target) else { continue };
        let connection = url.number("RVCID");
        let found = state
            .players
            .iter()
            .find(|(_, p)| connection == Some(p.connection_id.into()))
            .or_else(|| state.players.get_key_value(&url.number("PID")?));
        let Some((target, player)) = found.filter(|(target, _)| state.rooms.share_a_room(pid, **target)) else {
            tracing::debug!(pid, "probe asked of nobody in the room");
            continue;
        };
        let mut w = Writer::new();
        w.string(&station);
        tracing::debug!(pid, target, station, "probe asked");
        let _ = player.push.send(Push { protocol: NAT_TRAVERSAL, method: INITIATE_PROBE, body: w.finish() });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MatchmakeSession;

    struct Anyone;

    impl Accounts for Anyone {
        fn sign_in(&self, _: IpAddr, _: &str, _: &str) -> Option<u64> {
            None
        }
        fn may_play(&self, _: u64) -> bool {
            true
        }
    }

    /// 1 and 2 are friends.
    struct Friends;

    impl Accounts for Friends {
        fn sign_in(&self, _: IpAddr, _: &str, _: &str) -> Option<u64> {
            None
        }
        fn may_play(&self, _: u64) -> bool {
            true
        }
        fn friends(&self, a: u64, b: u64) -> bool {
            a + b == 3
        }
    }

    #[test]
    fn only_friends_are_found() {
        let mut state = State::default();
        let mut out = Vec::new();
        let session = MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() };
        let want = AutoMatchmake { session, ..Default::default() };
        let id = state.rooms.create(1, want, &mut out).unwrap().id;
        let mut w = Writer::new();
        w.list(&[1, 2, 3, 1], |w, p| w.u64(*p));
        w.bool(false);
        let body = w.finish();
        let mut ask = |pid| {
            let answer = call(&Friends, &mut state, &mut Vec::new(), pid, MATCHMAKE_EXTENSION, 31, &body);
            let answer = answer.unwrap();
            let mut r = Reader::new(&answer);
            r.list(|r| {
                let (_, mut r) = r.structure()?;
                Ok((r.u64()?, r.u32()?))
            })
            .unwrap()
        };
        assert_eq!(ask(2), [(1, id), (1, id)]);
        assert_eq!(ask(3), []);
    }

    #[test]
    fn a_code_leads_to_its_room() {
        let mut state = State::default();
        let want = AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let id = state.rooms.create(1, want, &mut Vec::new()).unwrap().id;
        let mut ask = |pid, method, body: &[u8]| {
            call(&Friends, &mut state, &mut Vec::new(), pid, MATCHMAKE_EXTENSION, method, body)
        };
        let answer = ask(1, 68, &id.to_le_bytes()).unwrap();
        let mut r = Reader::new(&answer);
        let (version, mut fields) = r.structure().unwrap();
        let (code, date) = (fields.string().unwrap(), fields.u64().unwrap());
        assert_eq!((version, code.len()), (0, 5));
        assert!(date > DateTime::now().0);
        assert_eq!(answer.len(), 1 + 4 + 2 + 6 + 8, "nothing more");
        // It is asked about with the very structure it came in.
        assert_eq!(ask(2, 69, &answer).unwrap(), id.to_le_bytes());
        assert_eq!(ask(2, 68, &id.to_le_bytes()), Err(Error::NOT_PARTICIPATED));
    }

    #[test]
    fn codes_cannot_be_gone_through() {
        let mut state = State::default();
        let mut w = Writer::new();
        w.structure(0, |w| {
            w.string("00000");
            w.u64(0);
        });
        let body = w.finish();
        let mut ask = |pid| call(&Friends, &mut state, &mut Vec::new(), pid, MATCHMAKE_EXTENSION, 69, &body);
        for _ in 0..CODE_TRIES as usize {
            assert_ne!(ask(1), Err(Error::PERMISSION_DENIED), "no such room");
        }
        assert_eq!(ask(1), Err(Error::PERMISSION_DENIED));
        assert_ne!(ask(2), Err(Error::PERMISSION_DENIED), "another player");
    }

    #[test]
    fn friends_are_shown_with_what_their_game_uploaded() {
        let mut state = State { no_common_data: vec![9], ..State::default() };
        let mut upload = |pid, data: &[u8]| {
            let mut w = Writer::new();
            w.buffer(data);
            w.u64(0);
            call(&Friends, &mut state, &mut Vec::new(), pid, RANKING, 4, &w.finish())
        };
        assert_eq!(upload(1, &[0; MAX_COMMON_DATA + 1]), Err(Error::INVALID_ARGUMENT));
        upload(1, &[1, 1]).unwrap();
        upload(3, &[3]).unwrap();
        let mut ask = |pid| {
            let mut w = Writer::new();
            w.list(&[3, 1, 2], |w, p| w.u64(*p));
            let answer = call(&Friends, &mut state, &mut Vec::new(), pid, RANKING, 22, &w.finish()).unwrap();
            let (_, mut r) = Reader::new(&answer).structure().unwrap();
            let one = |r: &mut Reader<'_>| {
                let n = r.u16()?;
                Ok(r.bytes(n.into())?.to_vec())
            };
            r.list(one).unwrap()
        };
        // In the order asked: a stranger, the friend, and the asker, who uploaded nothing.
        assert_eq!(ask(2), [vec![], vec![1, 1], vec![9]]);
        assert_eq!(ask(1), [vec![], vec![1, 1], vec![9]], "a friend whose game uploaded nothing");
    }

    /// As the game does it: it registers over TCP, says its UDP port later, and still goes by the first on the relay.
    #[test]
    fn the_relay_knows_players_by_where_they_registered() {
        let service = Service::new(Box::new(Anyone), "192.0.2.1", 443, None, None, Vec::new());
        let at = |s: &str| s.parse::<SocketAddrV4>().unwrap();
        let join = |pid: u64, tcp: &str, udp: u16| {
            let (push, _) = tokio::sync::mpsc::unbounded_channel();
            let client = Client { link: pid, peer: SocketAddr::V4(at(tcp)), pid: Some(pid), push, admitted: None };
            let station = |port: u16| format!("prudp:/address=10.0.0.2;port={port};natm=1;natf=1;type=0");
            let mut w = Writer::new();
            w.list(&[station(1)], |w, s| w.string(s));
            service.call(&client, SECURE, 1, &w.finish()).unwrap().unwrap();
            let mut w = Writer::new();
            w.string(&station(1));
            w.string(&station(udp));
            service.call(&client, SECURE, 7, &w.finish()).unwrap().unwrap();
            let session = MatchmakeSession { max_participants: 2, open_participation: true, ..Default::default() };
            let want = AutoMatchmake { session, ..Default::default() };
            service.state().rooms.matchmake(pid, want, &mut Vec::new()).unwrap();
        };
        join(1, "198.51.100.1:57656", 54187);
        join(2, "198.51.100.2:57659", 57067);
        let (one, two) = (at("198.51.100.1:57656"), at("198.51.100.2:57659"));
        // What others are told is the address it goes by, or their games do not match the two.
        let told = |pid: u64| {
            let state = service.state();
            let public = &state.players[&pid].stations[0];
            at(&format!("{}:{}", public.get("address").unwrap(), public.get("port").unwrap()))
        };
        assert_eq!((told(1), told(2)), (one, two));
        let relay = |from, to, seen: &str| service.relay(Route { from, to }, seen.parse().unwrap(), 128);

        assert_eq!(relay(one, two, "198.51.100.1:54187"), Some(at("198.51.100.2:57067")));
        // Its NAT gave the relay another port: answers go there.
        assert_eq!(relay(two, one, "198.51.100.2:40000"), Some(at("198.51.100.1:54187")));
        assert_eq!(relay(one, two, "198.51.100.1:54187"), Some(at("198.51.100.2:40000")));
        // A stranger, and a UDP port in place of the registered one.
        assert_eq!(relay(one, two, "203.0.113.9:54187"), None);
        assert_eq!(relay(at("198.51.100.1:54187"), two, "198.51.100.1:54187"), None);
        // Another room.
        join(3, "198.51.100.3:50000", 50001);
        assert_eq!(relay(at("198.51.100.3:50000"), one, "198.51.100.3:50001"), None);
    }

    /// The host vouches for players 7 ("ana") and 8 ("bia"), refuses anyone else, and never looks at tokens.
    struct Vouched;

    impl Accounts for Vouched {
        fn sign_in(&self, _: IpAddr, _: &str, _: &str) -> Option<u64> {
            None
        }
        fn may_play(&self, pid: u64) -> bool {
            pid != 9
        }
        fn admit(&self, _: IpAddr, who: &Admitted) -> Option<u64> {
            match who.account.as_str() {
                "ana" => Some(7),
                "bia" => Some(8),
                "cid" => Some(9),
                _ => None,
            }
        }
        fn name(&self, pid: u64) -> Option<String> {
            ["Ana", "Bia", "Cid"].get(pid.checked_sub(7)? as usize).map(|n| n.to_string())
        }
    }

    /// Answers protocol 115 (DataStore) itself: method 1 with who asks and their room, method 2 with nothing at all.
    struct Store;

    impl Extension for Store {
        fn call(&self, cx: &Context, protocol: u16, method: u32, _: &[u8]) -> Option<Outcome> {
            match (protocol, method) {
                (115, 1) => {
                    let mut w = Writer::new();
                    w.u64(cx.pid);
                    w.u32(cx.room.as_ref().map_or(0, |(id, players)| id + players.len() as u32 * 1000));
                    Some(Outcome::Reply(w.finish()))
                }
                (115, 2) => Some(Outcome::Silent),
                (115, 3) => Some(Outcome::Error(Error::PERMISSION_DENIED)),
                _ => None,
            }
        }

        /// Blanks the first byte of a room's application data, and would rename it if it could.
        fn shown(&self, room: &mut MatchmakeSession) {
            if let Some(b) = room.application_data.first_mut() {
                *b = 0;
            }
            room.id = 0;
        }
    }

    fn admitted(account: &str, partition: &[u8]) -> Option<Admitted> {
        Some(Admitted { account: account.into(), name: account.into(), partition: partition.to_vec() })
    }

    /// A client of `service`, signed in as `pid`, registered from `peer`, in `partition`.
    fn registered(service: &Service, pid: u64, peer: &str, who: Option<Admitted>) -> Client {
        let (push, _) = tokio::sync::mpsc::unbounded_channel();
        let client = Client { link: pid, peer: peer.parse().unwrap(), pid: Some(pid), push, admitted: who };
        let mut w = Writer::new();
        w.list(&["prudp:/address=10.0.0.2;port=1;type=0"], |w, s| w.string(s));
        service.call(&client, SECURE, 1, &w.finish()).unwrap().unwrap();
        client
    }

    #[test]
    fn a_vouched_for_player_signs_in_and_its_ticket_must_be_its_own() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let (push, _) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client { link: 1, peer: "10.99.0.2:50000".parse().unwrap(), pid: None, push, admitted: None };
        assert_eq!(service.signed_in(&client, "x", "any token"), None, "the token is the game's only word");
        client.admitted = admitted("ana", b"");
        assert_eq!(service.signed_in(&client, "x", "any token"), Some(7));
        client.admitted = admitted("nobody", b"");
        assert_eq!(service.signed_in(&client, "x", "any token"), None);

        let ticket = kerberos::issue(&service.secret, b"source", 7, SECURE_PID);
        let request = kerberos::tests::connect(&ticket, b"source", 7, 1);
        client.admitted = admitted("bia", b"");
        assert!(service.connect(&client, SECURE_PORT, &request).is_err(), "Ana's ticket on Bia's connection");
        client.admitted = admitted("ana", b"");
        assert_eq!(service.connect(&client, SECURE_PORT, &request).unwrap().0, Some(7));
        client.admitted = None;
        assert_eq!(service.connect(&client, SECURE_PORT, &request).unwrap().0, Some(7), "nobody vouched: the ticket");
    }

    #[test]
    fn the_game_answers_what_this_crate_does_not() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        assert_eq!(service.call(&ana, 115, 1, &[]), Some(Err(Error::NOT_IMPLEMENTED)), "no extension");

        let service = service.with_extension(Box::new(Store));
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        let mut answer = Writer::new();
        answer.u64(7);
        answer.u32(0);
        assert_eq!(service.call(&ana, 115, 1, &[]), Some(Ok(answer.finish())));
        let want = AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let room = service.state().rooms.matchmake(7, want, &mut Vec::new()).unwrap().id;
        let mut answer = Writer::new();
        answer.u64(7);
        answer.u32(room + 1000);
        assert_eq!(service.call(&ana, 115, 1, &[]), Some(Ok(answer.finish())), "with its room");
        assert_eq!(service.call(&ana, 115, 2, &[]), None, "no answer at all");
        assert_eq!(service.call(&ana, 115, 3, &[]), Some(Err(Error::PERMISSION_DENIED)));
        assert_eq!(service.call(&ana, 115, 4, &[]), Some(Err(Error::NOT_IMPLEMENTED)), "not the game's either");
        // What this crate answers never reaches the game.
        assert_eq!(service.call(&ana, UTILITY, 7, &[]), Some(Ok(vec![0, 0, 0, 0])));
        // Nor does a connection that is not the player's.
        let (push, _) = tokio::sync::mpsc::unbounded_channel();
        let stale = Client { link: 99, peer: ana.peer, pid: Some(7), push, admitted: None };
        assert_eq!(service.call(&stale, 115, 1, &[]), Some(Err(Error::PERMISSION_DENIED)));
    }

    #[test]
    fn the_host_s_relay_asks_who_may_talk() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b"v1"));
        registered(&service, 8, "10.99.0.3:50000", admitted("bia", b"v1"));
        registered(&service, 9, "10.99.0.4:50000", admitted("cid", b"v1"));
        assert_eq!(service.pid_at("10.99.0.3:50000".parse().unwrap()), Some(8));
        assert_eq!(service.pid_at("10.99.0.3:50001".parse().unwrap()), None);
        let want = || AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        assert!(!service.may_talk(7, 8), "no room yet");
        for pid in [7, 8, 9] {
            service.state().rooms.matchmake(pid, want(), &mut Vec::new()).unwrap();
        }
        assert!(service.may_talk(7, 8) && service.may_talk(8, 7));
        assert!(!service.may_talk(7, 9), "Cid may no longer play");
        assert!(!service.may_talk(7, 7));
        service.disconnected(&ana);
        assert!(!service.may_talk(7, 8), "gone");
        assert_eq!(service.pid_at("10.99.0.2:50000".parse().unwrap()), None);
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// ValidateAndRequestTicketWithParam as a game sent it, its name and token masked with as many `*`.
    const SIGN_IN_WITH_PARAM: &str = concat!(
        "007a0000000300000014002a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a00130041757468656e7469636174696f6e496e666f00",
        "3e0000003a0000000000000000003000000025002a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a",
        "2a2a2a2a00040000000200000000009b9e000028000000",
    );

    #[test]
    fn a_game_signs_in_with_one_structure_too() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let client = |who| {
            let (push, _) = tokio::sync::mpsc::unbounded_channel();
            Client { link: 1, peer: "10.99.0.2:50000".parse().unwrap(), pid: None, push, admitted: who }
        };
        let ana = client(admitted("ana", b""));
        let answer = service.call(&ana, SIGN_IN, 6, &unhex(SIGN_IN_WITH_PARAM)).unwrap().unwrap();
        let (version, mut r) = Reader::new(&answer).structure().unwrap();
        assert_eq!((version, r.u64().unwrap()), (0, 7));
        let ticket = r.buffer().unwrap().to_vec();
        assert_eq!(r.string().unwrap(), service.station);
        assert!(r.u64().unwrap() > DateTime::from_unix(DateTime::unix_now() - 60).0);
        assert_eq!(r.string().unwrap(), "npln");
        let key = unhex(&r.string().unwrap());
        assert!(r.is_empty(), "nothing more");
        let request = kerberos::tests::connect(&ticket, &key, 7, 1);
        assert_eq!(service.connect(&ana, SECURE_PORT, &request).unwrap().0, Some(7), "the ticket opens the stream");
        let nobody = client(None);
        let refused = service.call(&nobody, SIGN_IN, 6, &unhex(SIGN_IN_WITH_PARAM));
        assert_eq!(refused, Some(Err(Error::VALIDATION_FAILED)), "nobody vouched, and the token names nobody");
    }

    /// The arenas a game lists: game mode 7, matchmaking system 1, rooms with a place and open to join, not those with
    /// a password the server made, at most 50.
    const ARENAS: &str = concat!(
        "004f00000006000000020030000100000100000100000200310002003100020037000100000100000200310001010100000000",
        "010000040000000000000000010000000001000000080000000000000032000000",
    );

    #[test]
    fn a_game_lists_rooms_locked_ones_too() {
        let c = SearchCriteria::read(&mut Reader::new(&unhex(ARENAS))).unwrap();
        assert_eq!((c.game_mode.as_str(), c.matchmake_system.as_str(), c.vacant_participants), ("7", "1", 1));
        assert_eq!(c.attribs, ["0", "", "", "", "1", "1"]);
        assert!(c.vacant_only && c.exclude_locked && !c.exclude_user_password && c.exclude_system_password);
        assert_eq!(c.result_range, Some((0, 50)));

        let mut state = State::default();
        let arena = |game_mode, password: &str| AutoMatchmake {
            session: MatchmakeSession {
                game_mode,
                matchmake_system: 1,
                attribs: vec![0, 1, 3, 2, 1, 1],
                max_participants: 6,
                open_participation: true,
                user_password: password.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let open = state.rooms.create(1, arena(7, ""), &mut Vec::new()).unwrap().id;
        let locked = state.rooms.create(2, arena(7, "123"), &mut Vec::new()).unwrap().id;
        state.rooms.create(3, arena(4, ""), &mut Vec::new()).unwrap();
        let answer = call(&Friends, &mut state, &mut Vec::new(), 4, MATCHMAKE_EXTENSION, 52, &unhex(ARENAS)).unwrap();
        let listed = Reader::new(&answer).list(MatchmakeSession::read).unwrap();
        assert_eq!(listed.iter().map(|s| s.id).collect::<Vec<_>>(), [open, locked]);
        assert!(listed[1].user_password_enabled && listed[1].user_password.is_empty(), "locked, its password untold");
        assert!(listed.iter().all(|s| s.session_key.is_empty()));
    }

    #[test]
    fn players_not_in_a_room_see_what_the_game_leaves() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new())
            .with_extension(Box::new(Store));
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        let bia = registered(&service, 8, "10.99.0.3:50000", admitted("bia", b""));
        let mut want = AutoMatchmake {
            session: MatchmakeSession {
                game_mode: 7,
                matchmake_system: 1,
                attribs: vec![0, 1, 3, 2, 1, 1],
                max_participants: 6,
                open_participation: true,
                application_data: vec![9, 9],
                ..Default::default()
            },
            ..Default::default()
        };
        let made = service.state().rooms.create(7, want.clone(), &mut Vec::new()).unwrap();
        assert_eq!(made.application_data, [9, 9], "who opened it");
        let room = made.id;
        let one = |client: &Client, method| {
            let answer = service.call(client, MATCHMAKE_EXTENSION, method, &room.to_le_bytes()).unwrap().unwrap();
            MatchmakeSession::read(&mut Reader::new(&answer)).unwrap()
        };
        let (theirs, mine) = (one(&bia, 49), one(&ana, 49));
        assert_eq!((theirs.id, theirs.application_data), (room, vec![0, 9]));
        assert_eq!((mine.id, mine.application_data), (room, vec![9, 9]), "a player in it sees it whole");
        let listed = service.call(&bia, MATCHMAKE_EXTENSION, 52, &unhex(ARENAS)).unwrap().unwrap();
        let listed = Reader::new(&listed).list(MatchmakeSession::read).unwrap();
        assert_eq!(listed.iter().map(|s| (s.id, s.application_data.clone())).collect::<Vec<_>>(), [(room, vec![0, 9])]);
        // Without an extension, nothing more is hidden.
        let plain = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        registered(&plain, 7, "10.99.0.2:50000", admitted("ana", b""));
        let bia = registered(&plain, 8, "10.99.0.3:50000", admitted("bia", b""));
        want.session.application_data = vec![9, 9];
        let room = plain.state().rooms.create(7, want, &mut Vec::new()).unwrap().id;
        let answer = plain.call(&bia, MATCHMAKE_EXTENSION, 49, &room.to_le_bytes()).unwrap().unwrap();
        assert_eq!(MatchmakeSession::read(&mut Reader::new(&answer)).unwrap().application_data, [9, 9]);
    }

    /// As Smash does it: its stations name its stream's ports, it never sends ReplaceURL, and the host sees the UDP
    /// socket it plays on, another one for each match.
    #[test]
    fn the_host_says_where_a_player_plays() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        let bia = registered(&service, 8, "10.99.0.3:50000", admitted("bia", b""));
        let want = AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let room = service.state().rooms.create(7, want, &mut Vec::new()).unwrap().id;
        service.state().rooms.join(8, &Join { room, players: 1, ..Default::default() }, |_| false, &mut Vec::new()).unwrap();
        let ports = || {
            let answer = service.call(&bia, MATCH_MAKING, 41, &room.to_le_bytes()).unwrap().unwrap();
            let stations = Reader::new(&answer).list(|r| r.string()).unwrap();
            stations.iter().map(|s| StationUrl::parse(s).unwrap().number("port").unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(ports(), [50000, 1], "what it registered with");
        service.plays_on(7, 55170);
        assert_eq!(ports(), [55170, 55170]);
        service.plays_on(7, 49850);
        assert_eq!(ports(), [49850, 49850], "the next match's");
        assert_eq!(service.pid_at("10.99.0.2:50000".parse().unwrap()), Some(7), "still known where it registered");
        service.plays_on(99, 1234); // nobody
        service.disconnected(&ana);
        service.plays_on(7, 1234);
    }

    #[test]
    fn some_games_number_the_code_calls_otherwise() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new())
            .with_code_alphabet("23456789ABCDEFGHJKLMNPQRSTUVWXY");
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        let bia = registered(&service, 8, "10.99.0.3:50000", admitted("bia", b""));
        let want = AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let id = service.state().rooms.create(7, want, &mut Vec::new()).unwrap().id;
        let answer = service.call(&ana, MATCHMAKE_EXTENSION, 55, &id.to_le_bytes()).unwrap().unwrap();
        let (_, mut fields) = Reader::new(&answer).structure().unwrap();
        let code = fields.string().unwrap();
        assert!(code.len() == 5 && code.bytes().all(|b| b"23456789ABCDEFGHJKLMNPQRSTUVWXY".contains(&b)));
        // Asked with the code and 8 more bytes, in whatever case the player typed it.
        let mut w = Writer::new();
        w.structure(0, |w| {
            w.string(&code.to_lowercase());
            w.u64(0);
        });
        assert_eq!(service.call(&bia, MATCHMAKE_EXTENSION, 56, &w.finish()), Some(Ok(id.to_le_bytes().to_vec())));
    }

    #[test]
    fn players_of_another_partition_are_not_found() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        registered(&service, 7, "10.99.0.2:50000", admitted("ana", b"v1"));
        registered(&service, 8, "10.99.0.3:50000", admitted("bia", b"v2"));
        let want = || AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let one = service.state().rooms.matchmake(7, want(), &mut Vec::new()).unwrap().id;
        let two = service.state().rooms.matchmake(8, want(), &mut Vec::new()).unwrap().id;
        assert_ne!(one, two);
    }

    /// A name check as a game's rules make one: an upload shows the name it starts with, up to a 0. The fixed one has
    /// the gamertag there, and whatever followed.
    fn first_name(gamertag: &str, data: &[u8]) -> Named {
        let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
        let mut fixed = gamertag.as_bytes().to_vec();
        fixed.extend_from_slice(&data[end..]);
        if &data[..end] == gamertag.as_bytes() {
            Named::Gamertag(fixed)
        } else {
            Named::Other { claimed: String::from_utf8_lossy(&data[..end]).into_owned(), fixed }
        }
    }

    fn upload(data: &[u8]) -> Vec<u8> {
        let mut w = Writer::new();
        w.buffer(data);
        w.u64(0);
        w.finish()
    }

    #[test]
    fn others_see_only_the_gamertag_and_a_game_that_claims_another_is_kicked() {
        let service = Service::new(Box::new(Vouched), "10.99.0.1", 60001, None, None, Vec::new());
        let ana = registered(&service, 7, "10.99.0.2:50000", admitted("ana", b""));
        let bia = registered(&service, 8, "10.99.0.3:50000", admitted("bia", b""));
        let kept = |pid| service.state().common_data.get(&pid).cloned();
        service.call(&bia, RANKING, 4, &upload(b"Zed\0!")).unwrap().unwrap();
        assert_eq!(kept(8).unwrap(), b"Zed\0!", "no check: kept as it came");

        service.check_names(Arc::new(first_name), true);
        let want = || AutoMatchmake {
            session: MatchmakeSession { max_participants: 4, open_participation: true, ..Default::default() },
            ..Default::default()
        };
        let room = service.state().rooms.matchmake(7, want(), &mut Vec::new()).unwrap().id;
        service.state().rooms.matchmake(8, want(), &mut Vec::new()).unwrap();
        assert_eq!(service.state().rooms.players(room), [7, 8]);
        assert_eq!(service.call(&ana, RANKING, 4, &upload(b"Ana\0!")), Some(Ok(vec![])));
        let mut w = Writer::new();
        w.list(&[7u64], |w, p| w.u64(*p));
        let answer = service.call(&bia, RANKING, 22, &w.finish()).unwrap().unwrap();
        let (_, mut r) = Reader::new(&answer).structure().unwrap();
        let one = |r: &mut Reader<'_>| {
            let n = r.u16()?;
            Ok(r.bytes(n.into())?.to_vec())
        };
        let shown = r.list(one).unwrap();
        assert_eq!(shown, [b"Ana\0!"], "what a player in the room is shown");

        // Another name: the gamertag is kept in its place, the player leaves its room, and its connection ends.
        assert_eq!(service.call(&bia, RANKING, 4, &upload(b"Someone\0!")), Some(Err(Error::PERMISSION_DENIED)));
        assert_eq!(kept(8).unwrap(), b"Bia\0!");
        assert!(service.kicked(&bia) && !service.may_stay(&bia));
        assert!(!service.kicked(&ana) && service.may_stay(&ana));
        assert_eq!(service.state().rooms.players(room), [7]);
        assert_eq!(service.call(&bia, UTILITY, 7, &[]), Some(Err(Error::PERMISSION_DENIED)), "no player here anymore");
        service.disconnected(&bia);
        assert!(service.state().kicked.is_empty(), "forgotten with its connection");

        // It may sign in again. With kicks off another name is only logged, and still never shown.
        let bia = registered(&service, 8, "10.99.0.3:50000", admitted("bia", b""));
        service.check_names(Arc::new(first_name), false);
        assert_eq!(service.call(&bia, RANKING, 4, &upload(b"Someone\0?")), Some(Ok(vec![])));
        assert_eq!(kept(8).unwrap(), b"Bia\0?");
        assert!(!service.kicked(&bia) && service.may_stay(&bia));
        assert_eq!(service.call(&bia, RANKING, 4, &upload(&[0; MAX_COMMON_DATA + 1])), Some(Err(Error::INVALID_ARGUMENT)));
    }

    #[test]
    fn what_a_player_whose_gamertag_is_not_known_uploads_is_kept() {
        let names = Names { check: Arc::new(first_name), kick: true };
        let mut state = State { names: Some(names), ..State::default() };
        call(&Anyone, &mut state, &mut Vec::new(), 5, RANKING, 4, &upload(b"Zed")).unwrap();
        assert_eq!(state.common_data[&5], b"Zed");
    }
}
