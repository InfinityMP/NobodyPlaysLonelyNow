//! Lobbies: any number per mode, created on demand and dropped when empty.
//!
//! A ticket is placed when its TrackMatchmakingTicket stream opens (so a seat of a gathering lobby has a tracker to
//! receive its assignment), together with the tickets of the companions it brings ([`Ticket::companions`]); a
//! companion that tracks late gets its assignment then:
//! - into the joinable lobby of its mode with the most players (oldest first on a tie), or
//! - into a new GATHERING lobby when every lobby of the mode is full or past its join window.
//!
//! Where the game fills its lobbies ([`GameRules::fills_lobbies`]), a new lobby opens only when every other one is
//! full. An assigned lobby takes players whenever no match is played, also after its first player left; a search that
//! finds only lobbies in a match waits, with its seat kept, for the fullest of them; and a lobby still gathering
//! folds into one that has room again. Where a lobby is one match ([`GameRules::one_match`]), that match is joined
//! while it is played, until its first player leaves.
//!
//! A gathering lobby is assigned (one match assignment to every seat) when it reaches its
//! capacity, or [`Policy::min_start`] players and [`Policy::gather_secs`] have passed since. Where the game gives
//! its members teams, those players must also be on two of them: a party alone waits for opponents.
//! Each lobby owns its Gamesync documents, its listeners and its game's session rules: game document paths carry
//! no session id, so the lobby is resolved from the caller (token -> user -> seat).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use crate::docs::{Store, Write};
use crate::rules::{GameRules, NoRules, NoSessionRules, SessionRules, TeamMember};
use crate::{ConnId, StreamId};

pub type LobbyId = Uuid;
pub type TicketId = Uuid;
pub type StreamKey = (ConnId, StreamId);

/// A match that runs longer than this is stuck: no search waits for it to end. The longest seen live, Mario Kart
/// World's knockout tours, take about ten minutes.
pub const STUCK_MATCH_SECS: f64 = 900.0;
/// A search does not go back to a lobby its player left less than this ago, where a lobby is one match
/// ([`GameRules::one_match`]): the players of a match that ended leave it within seconds of each other.
pub const RETURN_SECS: f64 = 30.0;

/// Matchmaking rules. Defaults use only client behaviour seen working live.
#[derive(Clone, Debug)]
pub struct Policy {
    /// Players per lobby, by matchmaking config name.
    pub capacity: HashMap<String, usize>,
    /// Capacity of configs not listed, when the game's rules name none.
    pub default_capacity: usize,
    /// Players needed before a gathering lobby is assigned.
    pub min_start: usize,
    /// Seconds a gathering lobby keeps waiting for more players once `min_start` is reached.
    pub gather_secs: f64,
    /// Seconds after assignment during which an OPEN lobby still takes players (0 = never).
    pub join_window_secs: f64,
    /// Lobbies between events take players (always, where the game fills its lobbies).
    pub rejoin: bool,
    /// `__gs/f` `maxu`; `None` = the lobby capacity.
    pub maxu: Option<u32>,
    /// Seconds a seat may go without any KeepUserSession stream before it counts as left
    /// (covers a reconnect of the stream).
    pub leave_grace_secs: f64,
    /// Seconds an assigned seat may take to open its first KeepUserSession stream.
    pub connect_timeout_secs: f64,
    /// Friends may join a public (matchmade) lobby through its `SessionId` between events.
    /// Rooms always accept joins between events.
    pub friend_join_public: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            capacity: HashMap::new(),
            default_capacity: 24,
            min_start: 2,
            gather_secs: 10.0,
            join_window_secs: 0.0,
            rejoin: true,
            maxu: None,
            leave_grace_secs: 5.0,
            connect_timeout_secs: 120.0,
            friend_join_public: false,
        }
    }
}

impl Policy {
    /// Players a lobby of `mode` holds: the policy's entry, else the game's own number, else the default.
    pub fn capacity(&self, mode: &str, rules: &dyn GameRules) -> usize {
        self.capacity.get(mode).copied().or_else(|| rules.capacity(mode)).unwrap_or(self.default_capacity).max(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// Tickets waiting; nothing sent to the clients yet.
    Gathering,
    /// Assigned; members connecting or in free roam, no match yet.
    Open,
    /// A match is being played (the game's session rules say so).
    InEvent,
    /// Between matches, members back in the room.
    Intermission,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Gathering => "gathering",
            State::Open => "open",
            State::InEvent => "in_event",
            State::Intermission => "intermission",
        }
    }
}

/// A matchmaking ticket (one console; `players` local players).
#[derive(Clone, Debug)]
pub struct Ticket {
    pub id: TicketId,
    /// User resource, `tenants/<t>/users/<id>`.
    pub user: String,
    pub mode: String,
    /// The game's build, from the Player ([`GameRules::build_of`]); None = unknown.
    pub game: Option<&'static str>,
    /// The client's serialized Player (ticket field 4), echoed in assignments.
    pub player: Vec<u8>,
    pub players: usize,
    pub lobby: Option<LobbyId>,
    pub trackers: HashSet<StreamKey>,
    /// What names its user's party, the same for everyone in it.
    pub party: String,
    /// The leader's ticket this one came with: the game knows both by the leader's name.
    pub leader: Option<TicketId>,
    /// The tickets of the other users this one brings, each with a seat of its own.
    pub companions: Vec<TicketId>,
    /// It waits for a lobby's match to end (on the leader's ticket, for everyone it brings).
    pub waiting: Option<Waiting>,
    /// When its trackers last got a message (or opened).
    pub told: f64,
}

/// A search that waits for the match of a lobby with room to end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waiting {
    /// Its place in the line: the lowest is seated first.
    pub turn: u64,
    pub lobby: LobbyId,
    /// The seats it keeps there.
    pub players: usize,
}

impl Ticket {
    /// The id the game knows this ticket by.
    pub fn name_id(&self) -> TicketId {
        self.leader.unwrap_or(self.id)
    }

    pub fn uid(&self) -> &str {
        crate::users::tail(&self.user)
    }
}

/// A KeepUserSession listen.
#[derive(Clone, Debug, PartialEq)]
pub struct Watcher {
    pub stream: StreamKey,
    pub session: String,
    pub target_id: u64,
    /// Document name, or collection ending in "/".
    pub target: String,
}

/// One user in one lobby.
#[derive(Debug)]
pub struct Seat {
    pub ticket: TicketId,
    pub user: String,
    pub ussid: u32,
    pub players: usize,
    /// Order inside the lobby (P2P initiation order).
    pub join_seq: u64,
    /// What names its party ([`Ticket::party`]).
    pub party: String,
    /// Its team's name ([`GameRules::teams`]), from the assignment until it leaves.
    pub team: Option<String>,
    /// Seat has received its match assignment.
    pub assigned_at: Option<f64>,
    pub streams: HashSet<StreamKey>,
    /// When it opened its first KeepUserSession stream.
    pub connected_at: Option<f64>,
    pub streamless_since: Option<f64>,
    /// Deferment name -> writes to run when the seat ends.
    pub deferments: BTreeMap<String, Vec<Write>>,
}

impl Seat {
    pub fn uid(&self) -> &str {
        crate::users::tail(&self.user)
    }
}

#[derive(Debug)]
pub struct Lobby {
    pub id: LobbyId,
    pub mode: String,
    /// Build of its first ticket; only that build is placed or let in here.
    pub game: Option<&'static str>,
    pub state: State,
    pub capacity: usize,
    pub created: f64,
    pub assigned_at: Option<f64>,
    pub gather_since: Option<f64>,
    pub seats: Vec<Seat>,
    next_seq: u64,
    /// `__gs/f` `mcn` (Pia mesh creator): user id of the first seat.
    pub host: Option<String>,
    /// Takes no more players.
    pub closed: bool,
    /// Fills up before another lobby opens ([`GameRules::fills_lobbies`]); never a room.
    pub fills: bool,
    /// One match, on its first player's console ([`GameRules::one_match`]); never a room.
    pub one_match: bool,
    /// Who left it, and when (kept where `one_match`).
    left: HashMap<String, f64>,
    /// Its members are numbered in it, in join order ([`GameRules::numbers_by_session`]).
    own_numbers: bool,
    /// When the match being played started.
    event_since: Option<f64>,
    /// `__gs/f` `rs`.
    pub secret: [u8; 32],
    pub docs: Store,
    /// What the game keeps for this session.
    pub rules: Box<dyn SessionRules>,
    pub watchers: Vec<Watcher>,
    /// Deferred `__pus` collection listens (answered once earlier members wrote theirs).
    pub pending: Vec<Watcher>,
    /// A room (created with CreateGameSessionCreationTicket, not matchmade).
    pub room: Option<Room>,
}

/// What a room adds to a lobby.
#[derive(Debug, Default)]
pub struct Room {
    /// Empty = no password.
    pub password: String,
    /// The creator's GameSession attributes (field 11, encoded), shown to joiners.
    pub attributes: Vec<u8>,
    /// GameSessionCreationTicket id.
    pub creation_ticket: TicketId,
    /// Room ID shown to players (GameSessionShortAlias).
    pub alias: Option<String>,
}

impl Lobby {
    /// The members for the "room order" log line (matching game crash records to a lobby):
    /// `ussid:user` sorted by ussid, the lowest (the game's mesh host) marked `*`, and the ussids
    /// in join order.
    pub fn order(&self) -> (String, String) {
        let mut by: Vec<&Seat> = self.seats.iter().collect();
        by.sort_by_key(|s| s.ussid);
        let by_ussid = by
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}{}:{}", s.ussid, if i == 0 { "*" } else { "" }, s.uid()))
            .collect::<Vec<_>>()
            .join(",");
        let mut joined: Vec<&Seat> = self.seats.iter().collect();
        joined.sort_by_key(|s| s.join_seq);
        (by_ussid, joined.iter().map(|s| s.ussid.to_string()).collect::<Vec<_>>().join(","))
    }

    fn new(mode: &str, game: Option<&'static str>, capacity: usize, rules: &dyn GameRules, now: f64) -> Self {
        let id = Uuid::new_v4();
        Self {
            id,
            mode: mode.to_owned(),
            game,
            state: State::Gathering,
            capacity,
            created: now,
            assigned_at: None,
            gather_since: None,
            seats: Vec::new(),
            next_seq: 0,
            host: None,
            closed: false,
            fills: rules.fills_lobbies(mode),
            one_match: rules.one_match(mode),
            left: HashMap::new(),
            own_numbers: rules.numbers_by_session(mode),
            event_since: None,
            secret: rand::random(),
            docs: Store::default(),
            rules: rules.session(&id.to_string(), mode, game),
            watchers: Vec::new(),
            pending: Vec::new(),
            room: None,
        }
    }

    /// Whether a player of `game` may share this lobby (unknown on either side = yes).
    pub fn same_game(&self, game: Option<&str>) -> bool {
        self.game.is_none() || game.is_none() || self.game == game
    }

    /// Whether a JoinGameSession (a room by its Room ID, or a friend's `SessionId`) may enter.
    pub fn accepts_join(&self, policy: &Policy, players: usize) -> bool {
        let between_events = matches!(self.state, State::Open | State::Intermission);
        let allowed = if self.room.is_some() { true } else { policy.friend_join_public };
        allowed && between_events && !self.closed && self.players() + players <= self.capacity
    }

    /// A private one-player space for a user who is not seated anywhere (documents written
    /// before or outside a match). Not part of matchmaking.
    pub fn solo(user: &str, ussid: u32, now: f64) -> Self {
        let mut lobby = Self::new("solo", None, 1, &NoRules, now);
        lobby.rules = Box::new(NoSessionRules);
        lobby.state = State::Open;
        lobby.assigned_at = Some(now);
        let ticket = Ticket {
            id: Uuid::nil(),
            user: user.to_owned(),
            mode: "solo".into(),
            game: None,
            player: Vec::new(),
            players: 1,
            lobby: Some(lobby.id),
            trackers: HashSet::new(),
            party: String::new(),
            leader: None,
            companions: Vec::new(),
            waiting: None,
            told: now,
        };
        lobby.add_seat(&ticket, ussid);
        lobby.seats[0].assigned_at = Some(now);
        lobby
    }

    pub fn players(&self) -> usize {
        self.seats.iter().map(|s| s.players).sum()
    }

    pub fn seat(&self, uid: &str) -> Option<&Seat> {
        self.seats.iter().find(|s| s.uid() == uid)
    }

    pub fn seat_mut(&mut self, uid: &str) -> Option<&mut Seat> {
        self.seats.iter_mut().find(|s| s.uid() == uid)
    }

    /// Members' ussids in join order.
    pub fn ussids(&self) -> Vec<u32> {
        self.seats.iter().map(|s| s.ussid).collect()
    }

    pub fn joinable(&self, policy: &Policy, players: usize, now: f64) -> bool {
        if self.closed || self.players() + players > self.capacity {
            return false;
        }
        match self.state {
            State::Gathering => true,
            State::Open => self.fills || self.assigned_at.is_some_and(|t| now - t < policy.join_window_secs),
            State::Intermission => self.fills || policy.rejoin,
            State::InEvent => false,
        }
    }

    /// Whether a search may wait for this lobby: it takes players again once its match is over.
    fn worth_waiting(&self, now: f64) -> bool {
        self.fills
            && !self.closed
            && self.state == State::InEvent
            && self.event_since.map_or(true, |t| now - t < STUCK_MATCH_SECS)
    }

    /// Its original host left. A lobby that fills goes on taking players: the members choose the host among
    /// themselves, the one who joined first of those still here. Any other stops, and so does one whose match was
    /// played on that host.
    pub fn lost_host(&mut self) {
        self.host = self.seats.first().map(|s| s.uid().to_owned());
        self.closed |= !self.fills || (self.one_match && self.state != State::Gathering);
    }

    /// `uid` left its assigned seat.
    pub fn note_left(&mut self, uid: &str, now: f64) {
        if self.one_match {
            self.left.insert(uid.to_owned(), now);
        }
    }

    /// Whether `uid` left this lobby moments ago ([`RETURN_SECS`]).
    fn just_left(&self, uid: &str, now: f64) -> bool {
        self.left.get(uid).is_some_and(|t| now - t < RETURN_SECS)
    }

    /// Someone left before the assignment: nobody was told a number yet, so they start at 1 again.
    fn renumber(&mut self) {
        if !self.own_numbers || self.state != State::Gathering {
            return;
        }
        self.next_seq = 0;
        for s in &mut self.seats {
            self.next_seq += 1;
            s.join_seq = self.next_seq;
            s.ussid = self.next_seq as u32;
        }
    }

    pub fn maxu(&self, policy: &Policy) -> u32 {
        policy.maxu.unwrap_or(self.capacity as u32)
    }

    /// `number`: the user's own, for a session that does not number its members.
    fn add_seat(&mut self, ticket: &Ticket, number: u32) {
        self.next_seq += 1;
        let ussid = if self.own_numbers { self.next_seq as u32 } else { number };
        self.seats.push(Seat {
            ticket: ticket.id,
            user: ticket.user.clone(),
            ussid,
            players: ticket.players,
            join_seq: self.next_seq,
            party: ticket.party.clone(),
            team: None,
            assigned_at: None,
            streams: HashSet::new(),
            connected_at: None,
            streamless_since: None,
            deferments: BTreeMap::new(),
        });
        if self.host.is_none() {
            self.host = Some(ticket.uid().to_owned());
        }
    }

    /// The team of each member, in seat order, as the game's rules say now.
    fn teams(&self, rules: &dyn GameRules) -> Vec<Option<String>> {
        let members: Vec<TeamMember> = self
            .seats
            .iter()
            .map(|s| TeamMember {
                party: self.seats.iter().position(|o| o.party == s.party).expect("its own"),
                players: s.players,
                team: s.team.clone(),
            })
            .collect();
        rules.teams(&self.mode, &members)
    }

    /// Start the wait for more players once there are enough for a match, and stop it when there no longer are: the
    /// policy's number and, in a game with teams here, someone on two of them.
    fn gather(&mut self, policy: &Policy, rules: &dyn GameRules, now: f64) {
        let enough = self.players() >= policy.min_start && {
            let teams = self.teams(rules);
            let named: HashSet<&str> = teams.iter().flatten().map(String::as_str).collect();
            named.len() != 1
        };
        self.gather_since = enough.then(|| self.gather_since.unwrap_or(now));
    }

    /// Give a team to each member that has none.
    pub fn settle_teams(&mut self, rules: &dyn GameRules) {
        if self.seats.iter().all(|s| s.team.is_some()) {
            return;
        }
        let teams = self.teams(rules);
        for (seat, team) in self.seats.iter_mut().zip(teams) {
            if let (None, Some(team)) = (&seat.team, team) {
                tracing::info!(lobby = %self.id, user = %seat.uid(), %team, "team");
                seat.team = Some(team);
            }
        }
    }

    /// Ready to assign its gathering seats.
    fn ready(&self, policy: &Policy, now: f64) -> bool {
        self.state == State::Gathering
            && (self.players() >= self.capacity
                || self.gather_since.is_some_and(|t| now - t >= policy.gather_secs))
    }

    /// Track the event state from the game's session rules.
    pub fn refresh_state(&mut self, now: f64) {
        if self.state == State::Gathering {
            return;
        }
        self.state = if self.rules.in_event() {
            if self.state != State::InEvent {
                self.event_since = Some(now);
            }
            State::InEvent
        } else if self.state == State::InEvent {
            self.event_since = None;
            State::Intermission
        } else {
            self.state
        };
    }
}

/// What the core must do after a matchmaking step.
#[derive(Debug, PartialEq, Eq)]
pub struct Assignment {
    pub lobby: LobbyId,
    /// Tickets that receive their assignment now.
    pub recipients: Vec<TicketId>,
    /// Joined an already-assigned lobby (existing members get pushes).
    pub late: bool,
}

/// Where a search goes.
enum Place {
    In(LobbyId),
    /// Nowhere yet: this lobby has room, and a match to finish.
    Wait(LobbyId),
}

/// All tickets and lobbies.
pub struct Matchmaker {
    pub policy: Policy,
    pub rules: Arc<dyn GameRules>,
    pub tickets: HashMap<TicketId, Ticket>,
    pub lobbies: HashMap<LobbyId, Lobby>,
    /// The last [`Waiting::turn`] given.
    turns: u64,
}

impl Default for Matchmaker {
    fn default() -> Self {
        Self::new(Policy::default())
    }
}

impl Matchmaker {
    /// For a game with no rules of its own.
    pub fn new(policy: Policy) -> Self {
        Self::with_rules(policy, Arc::new(NoRules))
    }

    pub fn with_rules(policy: Policy, rules: Arc<dyn GameRules>) -> Self {
        Self { policy, rules, tickets: HashMap::new(), lobbies: HashMap::new(), turns: 0 }
    }

    /// The user's ticket, if any (one search per user).
    pub fn ticket_of(&self, uid: &str) -> Option<&Ticket> {
        self.tickets.values().find(|t| t.uid() == uid)
    }

    /// The lobby the user is seated in. A player of a game with two sessions at once
    /// ([`GameRules::dual_sessions`]) may sit in several: the main one is the answer then, else the newest that has its
    /// match; a Gamesync connection knows its own (the core's `gs_conns`).
    pub fn lobby_of(&self, uid: &str) -> Option<LobbyId> {
        let rank = |l: &Lobby| (!self.rules.side_session(&l.mode), l.state != State::Gathering);
        let since = |l: &Lobby| l.seat(uid).and_then(|s| s.assigned_at).unwrap_or(l.created);
        let seated = self.lobbies.values().filter(|l| l.seat(uid).is_some());
        seated.max_by(|a, b| rank(a).cmp(&rank(b)).then(since(a).total_cmp(&since(b)))).map(|l| l.id)
    }

    /// Every lobby the user is seated in, with whether a KeepUserSession stream is open on the seat and when the
    /// seat was made. A search that has no match yet counts only when there is nothing else: no game connects to it.
    pub fn seats_of(&self, uid: &str) -> Vec<(LobbyId, bool, f64)> {
        let mut seated: Vec<&Lobby> = self.lobbies.values().filter(|l| l.seat(uid).is_some()).collect();
        if seated.iter().any(|l| l.state != State::Gathering) {
            seated.retain(|l| l.state != State::Gathering);
        }
        seated.iter().filter_map(|l| l.seat(uid).map(|s| (l.id, !s.streams.is_empty(), s.assigned_at.unwrap_or(l.created)))).collect()
    }

    /// Side seats a newer side session has replaced. A search leaves its player's side session alone: the players'
    /// own connection to each other may belong to it, and a game that loses it gives the search up. The old seat ends
    /// once the player has been in the new session for [`Policy::leave_grace_secs`], and everyone who moves there with
    /// it has connected.
    pub fn superseded(&self, now: f64) -> Vec<(LobbyId, String)> {
        let mut seats: HashMap<&str, Vec<(&Lobby, &Seat)>> = HashMap::new();
        for l in self.lobbies.values().filter(|l| l.state != State::Gathering && self.rules.side_session(&l.mode)) {
            for s in &l.seats {
                seats.entry(s.uid()).or_default().push((l, s));
            }
        }
        let mut out = Vec::new();
        for (uid, mut held) in seats.into_iter().filter(|(_, held)| held.len() > 1) {
            held.sort_by(|a, b| a.1.assigned_at.unwrap_or(a.0.created).total_cmp(&b.1.assigned_at.unwrap_or(b.0.created)));
            let (new, seat) = held.pop().expect("two or more");
            if !seat.connected_at.is_some_and(|t| now - t >= self.policy.leave_grace_secs) {
                continue;
            }
            let arrived = |old: &Lobby| old.seats.iter().filter_map(|s| new.seat(s.uid())).all(|s| s.connected_at.is_some());
            out.extend(held.iter().filter(|(old, _)| arrived(old)).map(|(old, _)| (old.id, uid.to_owned())));
        }
        out
    }

    /// The user's tickets (a search, or one per seat).
    pub fn tickets_of(&self, uid: &str) -> Vec<&Ticket> {
        self.tickets.values().filter(|t| t.uid() == uid).collect()
    }

    pub fn create(&mut self, user: &str, mode: &str, player: Vec<u8>, players: usize) -> TicketId {
        let ticket = Ticket {
            id: Uuid::new_v4(),
            user: user.to_owned(),
            mode: mode.to_owned(),
            game: self.rules.build_of(&player),
            player,
            players: players.max(1),
            lobby: None,
            trackers: HashSet::new(),
            party: crate::users::tail(user).to_owned(),
            leader: None,
            companions: Vec::new(),
            waiting: None,
            told: 0.0,
        };
        let id = ticket.id;
        self.tickets.insert(id, ticket);
        id
    }

    /// Add another user to the search of `leader`, before anyone tracks it: a ticket of its own, for a seat in the
    /// same lobby.
    pub fn add_companion(&mut self, leader: TicketId, user: &str, player: Vec<u8>, players: usize) -> Option<TicketId> {
        let (mode, game) = self.tickets.get(&leader).map(|t| (t.mode.clone(), t.game))?;
        let id = self.create(user, &mode, player, players);
        let t = self.tickets.get_mut(&id).expect("created");
        (t.leader, t.game) = (Some(leader), game);
        self.tickets.get_mut(&leader).expect("exists").companions.push(id);
        Some(id)
    }

    /// `user`'s own ticket of the search the game calls `name`.
    pub fn ticket_named(&self, name: TicketId, user: &str) -> Option<&Ticket> {
        self.tickets.values().find(|t| t.name_id() == name && t.user == user)
    }

    /// Whether the ticket has its match.
    pub fn assigned(&self, id: TicketId) -> bool {
        self.tickets.get(&id).and_then(|t| t.lobby).and_then(|l| self.lobbies.get(&l)).is_some_and(|l| l.state != State::Gathering)
    }

    /// The tickets that end when this one does: itself and, while it still searches, the companions it brings.
    pub fn search_of(&self, id: TicketId) -> Vec<TicketId> {
        let Some(t) = self.tickets.get(&id) else { return Vec::new() };
        let with = if self.assigned(id) { &[][..] } else { &t.companions[..] };
        std::iter::once(id).chain(with.iter().copied().filter(|c| self.tickets.contains_key(c))).collect()
    }

    /// A TrackMatchmakingTicket stream opened: place the ticket and those it searches with (first tracker) and
    /// return what can be assigned now (`None` also when it has to wait: [`Self::waiting`]). `ussid`: a user id's number.
    /// `prefer`: a lobby to join when it can take the ticket (its group's).
    pub fn track(&mut self, ticket_id: TicketId, stream: StreamKey, ussid: impl FnMut(&str) -> u32, now: f64, prefer: Option<LobbyId>) -> Option<Assignment> {
        let ticket = self.tickets.get_mut(&ticket_id)?;
        ticket.trackers.insert(stream);
        ticket.told = now;
        if let Some(lobby_id) = ticket.lobby {
            // A reconnecting tracker of an assigned seat would wait forever; re-send.
            let lobby = self.lobbies.get(&lobby_id)?;
            return (lobby.state != State::Gathering)
                .then(|| Assignment { lobby: lobby_id, recipients: vec![ticket_id], late: false });
        }
        let first = Some(ticket.name_id()).filter(|l| self.tickets.contains_key(l)).unwrap_or(ticket_id);
        self.seat(first, ussid, now, prefer)
    }

    /// The searches that wait for a match to end, first come first.
    pub fn waiting(&self) -> Vec<TicketId> {
        let mut line: Vec<(u64, TicketId)> = self.tickets.values().filter_map(|t| t.waiting.map(|w| (w.turn, t.id))).collect();
        line.sort_unstable();
        line.into_iter().map(|(_, id)| id).collect()
    }

    /// Seat the search of the ticket `first` (its leader's), or leave it waiting.
    pub fn seat(&mut self, first: TicketId, mut ussid: impl FnMut(&str) -> u32, now: f64, prefer: Option<LobbyId>) -> Option<Assignment> {
        let together: Vec<Ticket> = self.search_of(first).iter().map(|t| self.tickets[t].clone()).collect();
        let before = together.first()?.waiting;
        let lobby_id = match self.place(&together, now, prefer) {
            Place::In(lobby) => lobby,
            Place::Wait(lobby) => {
                if before.map(|w| w.lobby) != Some(lobby) {
                    tracing::info!(user = %together[0].uid(), %lobby, "search waits for the lobby's match to end");
                }
                self.wait(first, lobby, together.iter().map(|t| t.players).sum());
                return None;
            }
        };
        self.tickets.get_mut(&first).expect("exists").waiting = None;
        let lobby = self.lobbies.get_mut(&lobby_id).expect("placed");
        if lobby.mode != together[0].mode {
            tracing::info!(lobby = %lobby_id, lobby_mode = %lobby.mode, user = %together[0].uid(), mode = %together[0].mode, "placed in a lobby of another mode (one queue)");
        }
        for t in &together {
            lobby.add_seat(t, ussid(t.uid()));
            self.tickets.get_mut(&t.id).expect("exists").lobby = Some(lobby_id);
        }
        if lobby.state == State::Gathering {
            lobby.gather(&self.policy, &*self.rules, now);
            return self.assign_if_ready(lobby_id, now);
        }
        for t in &together {
            lobby.seat_mut(t.uid()).expect("seated").assigned_at = Some(now);
        }
        Some(Assignment { lobby: lobby_id, recipients: together.iter().map(|t| t.id).collect(), late: true })
    }

    /// Keep `players` seats of `lobby` for the search of `first`, at its place in the line.
    fn wait(&mut self, first: TicketId, lobby: LobbyId, players: usize) {
        let Some(t) = self.tickets.get_mut(&first) else { return };
        let turn = t.waiting.map(|w| w.turn).unwrap_or_else(|| {
            self.turns += 1;
            self.turns
        });
        t.waiting = Some(Waiting { turn, lobby, players });
    }

    /// The seats of `lobby` kept for searches ahead of `turn` in the line.
    fn kept(&self, lobby: LobbyId, turn: u64) -> usize {
        self.tickets.values().filter_map(|t| t.waiting).filter(|w| w.lobby == lobby && w.turn < turn).map(|w| w.players).sum()
    }

    /// A lobby for tickets that search together (the leader's first). Never one where any of them still sits.
    fn place(&mut self, together: &[Ticket], now: f64, prefer: Option<LobbyId>) -> Place {
        let ticket = &together[0];
        let players: usize = together.iter().map(|t| t.players).sum();
        let turn = ticket.waiting.map_or(u64::MAX, |w| w.turn);
        let fits = |l: &Lobby| {
            self.rules.queue(&l.mode) == self.rules.queue(&ticket.mode)
                && l.game == ticket.game
                && l.players() + self.kept(l.id, turn) + players <= l.capacity
                && together.iter().all(|t| l.seat(t.uid()).is_none() && !l.just_left(t.uid(), now))
        };
        let takes = |l: &Lobby| l.joinable(&self.policy, players, now) && fits(l);
        let later = |l: &Lobby| l.worth_waiting(now) && fits(l);
        // Its group's lobby, then the one it waits for: a seat is kept for it there, so it does not move into a lobby
        // that opened since for someone who had no room.
        for l in [prefer, ticket.waiting.map(|w| w.lobby)].into_iter().flatten().filter_map(|id| self.lobbies.get(&id)) {
            if takes(l) {
                return Place::In(l.id);
            }
            if later(l) {
                return Place::Wait(l.id);
            }
        }
        let fullest = |a: &&Lobby, b: &&Lobby| a.players().cmp(&b.players()).then(b.created.total_cmp(&a.created));
        if let Some(l) = self.lobbies.values().filter(|l| takes(l)).max_by(fullest) {
            return Place::In(l.id);
        }
        if let Some(l) = self.lobbies.values().filter(|l| later(l)).max_by(fullest) {
            return Place::Wait(l.id);
        }
        let lobby = Lobby::new(&ticket.mode, ticket.game, self.policy.capacity(&ticket.mode, &*self.rules), &*self.rules, now);
        let id = lobby.id;
        tracing::info!(lobby = %id, mode = %ticket.mode, game = ticket.game.unwrap_or("unknown"), "lobby created");
        self.lobbies.insert(id, lobby);
        Place::In(id)
    }

    /// Gathering lobbies whose players all fit in an assigned lobby that takes players again: nothing was sent to
    /// them yet, so they go back to the line, for that lobby.
    pub fn fold(&mut self, now: f64) {
        let gathering: Vec<LobbyId> = self.lobbies.values().filter(|l| l.state == State::Gathering && l.fills).map(|l| l.id).collect();
        for id in gathering {
            let from = &self.lobbies[&id];
            let players = from.players();
            let to = self
                .lobbies
                .values()
                .filter(|l| {
                    l.state != State::Gathering
                        && l.fills
                        && self.rules.queue(&l.mode) == self.rules.queue(&from.mode)
                        && l.game == from.game
                        && l.joinable(&self.policy, players + self.kept(l.id, u64::MAX), now)
                        && from.seats.iter().all(|s| l.seat(s.uid()).is_none() && !l.just_left(s.uid(), now))
                })
                .max_by_key(|l| l.players())
                .map(|l| l.id);
            let Some(to) = to else { continue };
            let from = self.lobbies.remove(&id).expect("exists");
            tracing::info!(lobby = %id, into = %to, players, "gathering lobby folded into one with room");
            let tickets: Vec<TicketId> = from.seats.iter().map(|s| s.ticket).collect();
            for t in &tickets {
                if let Some(t) = self.tickets.get_mut(t) {
                    t.lobby = None;
                }
            }
            for t in tickets {
                // a companion goes with its leader
                if self.tickets.get(&t).is_some_and(|t| !t.leader.is_some_and(|l| self.tickets.contains_key(&l))) {
                    let seats = self.search_of(t).iter().map(|t| self.tickets[t].players).sum();
                    self.wait(t, to, seats);
                }
            }
        }
    }

    /// The tickets still searching whose trackers got nothing for `secs`, where the game fills its lobbies (a
    /// search may then be long): they are told now.
    pub fn silent(&mut self, secs: f64, now: f64) -> Vec<TicketId> {
        let due: Vec<TicketId> = self
            .tickets
            .values()
            .filter(|t| now - t.told >= secs && !t.trackers.is_empty() && self.rules.fills_lobbies(&t.mode) && !self.assigned(t.id))
            .map(|t| t.id)
            .collect();
        for id in &due {
            self.tickets.get_mut(id).expect("exists").told = now;
        }
        due
    }

    fn assign_if_ready(&mut self, lobby_id: LobbyId, now: f64) -> Option<Assignment> {
        let policy = &self.policy;
        let lobby = self.lobbies.get_mut(&lobby_id)?;
        if !lobby.ready(policy, now) {
            return None;
        }
        lobby.state = State::Open;
        lobby.assigned_at = Some(now);
        for seat in &mut lobby.seats {
            seat.assigned_at = Some(now);
        }
        tracing::info!(lobby = %lobby_id, mode = %lobby.mode, players = lobby.players(), "lobby assigned");
        Some(Assignment { lobby: lobby_id, recipients: lobby.seats.iter().map(|s| s.ticket).collect(), late: false })
    }

    /// A room with its creator seated (no gathering: assigned at once).
    pub fn create_room(&mut self, user: &str, mode: &str, player: Vec<u8>, players: usize, room: Room, ussid: u32, now: f64) -> (LobbyId, TicketId) {
        let game = self.rules.build_of(&player);
        let mut lobby = Lobby::new(mode, game, self.policy.capacity(mode, &*self.rules), &*self.rules, now);
        lobby.state = State::Open;
        lobby.assigned_at = Some(now);
        lobby.room = Some(room);
        lobby.fills = false;
        lobby.one_match = false;
        let id = lobby.id;
        let ticket = self.create(user, mode, player, players);
        let t = self.tickets.get_mut(&ticket).expect("created");
        t.lobby = Some(id);
        let t = t.clone();
        lobby.add_seat(&t, ussid);
        lobby.seats[0].assigned_at = Some(now);
        tracing::info!(lobby = %id, mode, "room created");
        self.lobbies.insert(id, lobby);
        (id, ticket)
    }

    /// Seat a user in an existing lobby (JoinGameSession). The caller checked `accepts_join`.
    pub fn join(&mut self, lobby_id: LobbyId, user: &str, player: Vec<u8>, players: usize, ussid: u32, now: f64) -> Option<TicketId> {
        let lobby = self.lobbies.get(&lobby_id)?;
        let mode = lobby.mode.clone();
        let ticket = self.create(user, &mode, player, players);
        let t = self.tickets.get_mut(&ticket).expect("created");
        t.lobby = Some(lobby_id);
        let t = t.clone();
        let lobby = self.lobbies.get_mut(&lobby_id).expect("exists");
        lobby.add_seat(&t, ussid);
        lobby.seat_mut(t.uid()).expect("seated").assigned_at = Some(now);
        Some(ticket)
    }

    /// The room with this creation ticket.
    pub fn room_by_ticket(&self, ticket: TicketId) -> Option<&Lobby> {
        self.lobbies.values().find(|l| l.room.as_ref().is_some_and(|r| r.creation_ticket == ticket))
    }

    /// The room with this Room ID.
    pub fn room_by_alias(&self, alias: &str) -> Option<&Lobby> {
        self.lobbies.values().find(|l| l.room.as_ref().and_then(|r| r.alias.as_deref()) == Some(alias))
    }

    /// Gathering lobbies whose wait is over.
    pub fn tick(&mut self, now: f64) -> Vec<Assignment> {
        let mut ids: Vec<LobbyId> = Vec::new();
        for l in self.lobbies.values_mut().filter(|l| l.state == State::Gathering) {
            l.gather(&self.policy, &*self.rules, now);
            ids.push(l.id);
        }
        ids.into_iter().filter_map(|id| self.assign_if_ready(id, now)).collect()
    }

    /// A tracker stream ended. Returns the tickets that lost their last tracker and were never assigned: their
    /// search is over, and the caller cancels it ([`Self::search_of`]).
    pub fn untrack(&mut self, stream: StreamKey) -> Vec<TicketId> {
        let lost: Vec<TicketId> = self.tickets.values_mut().filter_map(|t| (t.trackers.remove(&stream) && t.trackers.is_empty()).then_some(t.id)).collect();
        lost.into_iter().filter(|id| !self.assigned(*id)).collect()
    }

    /// Cancel a ticket. A seat in a gathering lobby is removed; an assigned seat is left to
    /// the core's leave handling (returned as Some(lobby, uid)).
    pub fn cancel(&mut self, ticket_id: TicketId) -> Option<(LobbyId, String)> {
        let ticket = self.tickets.remove(&ticket_id)?;
        let lobby_id = ticket.lobby?;
        let lobby = self.lobbies.get_mut(&lobby_id)?;
        if lobby.state == State::Gathering {
            lobby.seats.retain(|s| s.ticket != ticket_id);
            lobby.renumber();
            let since = lobby.gather_since.unwrap_or_default();
            lobby.gather(&self.policy, &*self.rules, since);
            if lobby.host.as_deref() == Some(ticket.uid()) {
                lobby.host = lobby.seats.first().map(|s| s.uid().to_owned());
            }
            if lobby.seats.is_empty() {
                self.lobbies.remove(&lobby_id);
                tracing::info!(lobby = %lobby_id, "lobby dropped (empty)");
            }
            return None;
        }
        Some((lobby_id, ticket.uid().to_owned()))
    }

    /// Remove a seat (the core has done the leave pushes). Drops the lobby when empty.
    pub fn remove_seat(&mut self, lobby_id: LobbyId, uid: &str) -> Option<Seat> {
        let lobby = self.lobbies.get_mut(&lobby_id)?;
        let pos = lobby.seats.iter().position(|s| s.uid() == uid)?;
        let seat = lobby.seats.remove(pos);
        lobby.renumber();
        self.tickets.remove(&seat.ticket);
        if lobby.seats.is_empty() {
            self.lobbies.remove(&lobby_id);
            tracing::info!(lobby = %lobby_id, "lobby dropped (empty)");
        }
        Some(seat)
    }

    /// Per-mode counts for the seat roster / status.
    pub fn counts(&self) -> BTreeMap<String, ModeCounts> {
        let mut out: BTreeMap<String, ModeCounts> = BTreeMap::new();
        for l in self.lobbies.values() {
            let c = out.entry(l.mode.clone()).or_default();
            c.lobbies += 1;
            c.players += l.players();
            match l.state {
                State::Gathering => c.gathering += 1,
                State::Open => c.open += 1,
                State::InEvent => c.in_event += 1,
                State::Intermission => c.intermission += 1,
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeCounts {
    pub lobbies: usize,
    pub players: usize,
    pub gathering: usize,
    pub open: usize,
    pub in_event: usize,
    pub intermission: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mm() -> Matchmaker {
        let mut p = Policy::default();
        p.capacity.insert("versus".into(), 3);
        Matchmaker::new(p)
    }

    fn join(m: &mut Matchmaker, name: &str, mode: &str, n: u64, now: f64) -> (TicketId, Option<Assignment>) {
        let t = m.create(&format!("tenants/t/users/{}", crate::users::ticket_user_id(name)), mode, vec![], 1);
        let a = m.track(t, (n, 1), |_| n as u32, now, None);
        (t, a)
    }

    #[test]
    fn a_group_preference_beats_the_fullest_lobby_when_it_can_take_the_ticket() {
        let mut m = mm();
        // Lobby X: the leader alone. Lobby Y: two others (fuller: normally preferred).
        let (_, _) = join(&mut m, "leader", "versus", 1, 0.0);
        let x = m.lobby_of(&crate::users::ticket_user_id("leader")).unwrap();
        let mut y_lobby = Lobby::new("versus", None, 3, &NoRules, 0.0);
        let y = y_lobby.id;
        for (i, n) in ["e", "f"].iter().enumerate() {
            let t = m.create(&format!("tenants/t/users/{}", crate::users::ticket_user_id(n)), "versus", vec![], 1);
            let ticket = m.tickets.get(&t).unwrap().clone();
            y_lobby.add_seat(&ticket, 10 + i as u32);
            m.tickets.get_mut(&t).unwrap().lobby = Some(y);
        }
        m.lobbies.insert(y, y_lobby);
        // Without a group: the fuller lobby.
        let (t, _) = join(&mut m, "stranger", "versus", 20, 1.0);
        assert_eq!(m.tickets[&t].lobby, Some(y));
        // A follower prefers its leader's lobby.
        let f = m.create(&format!("tenants/t/users/{}", crate::users::ticket_user_id("follower")), "versus", vec![], 1);
        m.track(f, (21, 1), |_| 21, 2.0, Some(x));
        assert_eq!(m.tickets[&f].lobby, Some(x));
        // A preference that can't take the ticket (other mode) is ignored.
        let g = m.create(&format!("tenants/t/users/{}", crate::users::ticket_user_id("g")), "race", vec![], 1);
        m.track(g, (22, 1), |_| 22, 3.0, Some(x));
        assert_ne!(m.tickets[&g].lobby, Some(x));
    }

    #[test]
    fn gathers_then_assigns_everyone_together() {
        let mut m = mm();
        let (a, none) = join(&mut m, "a", "race", 1, 0.0);
        assert!(none.is_none());
        let (b, none) = join(&mut m, "b", "race", 2, 1.0);
        assert!(none.is_none());
        assert!(m.tick(5.0).is_empty());
        let got = m.tick(11.0);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].recipients, vec![a, b]);
        assert_eq!(m.lobbies[&got[0].lobby].state, State::Open);
    }

    #[test]
    fn full_lobby_assigns_at_once_and_the_next_player_opens_a_new_one() {
        let mut m = mm();
        join(&mut m, "a", "versus", 1, 0.0);
        join(&mut m, "b", "versus", 2, 0.0);
        let (_, a) = join(&mut m, "c", "versus", 3, 0.0);
        let first = a.expect("capacity reached").lobby;
        let (_, none) = join(&mut m, "d", "versus", 4, 0.0);
        assert!(none.is_none());
        assert_eq!(m.lobbies.len(), 2);
        assert_ne!(m.lobby_of(&crate::users::ticket_user_id("d")), Some(first));
        let c = m.counts()["versus"];
        assert_eq!((c.lobbies, c.players, c.open, c.gathering), (2, 4, 1, 1));
    }

    /// Lobbies of three that fill, each one match on its first player's console, with their own member numbers.
    #[derive(Debug)]
    struct OneMatch;

    impl GameRules for OneMatch {
        fn capacity(&self, _mode: &str) -> Option<usize> {
            Some(3)
        }
        fn fills_lobbies(&self, _mode: &str) -> bool {
            true
        }
        fn one_match(&self, _mode: &str) -> bool {
            true
        }
        fn numbers_by_session(&self, _mode: &str) -> bool {
            true
        }
    }

    fn uid(name: &str) -> String {
        crate::users::ticket_user_id(name)
    }

    /// The core's part of a leave, as the matchmaker sees it.
    fn leaves(m: &mut Matchmaker, lobby: LobbyId, name: &str, now: f64) {
        let l = m.lobbies.get_mut(&lobby).unwrap();
        let host = l.host.as_deref() == Some(&uid(name));
        l.note_left(&uid(name), now);
        m.remove_seat(lobby, &uid(name));
        if let Some(l) = m.lobbies.get_mut(&lobby).filter(|_| host) {
            l.lost_host();
        }
    }

    #[test]
    fn a_lobby_that_is_one_match_fills_until_its_host_leaves() {
        let mut m = Matchmaker::with_rules(Policy::default(), Arc::new(OneMatch));
        // Users 40 and 41 of the server are 1 and 2 of the session.
        join(&mut m, "ana", "race", 40, 0.0);
        join(&mut m, "bia", "race", 41, 0.0);
        let first = m.tick(11.0)[0].lobby;
        assert_eq!(m.lobbies[&first].ussids(), [1, 2]);
        // The match runs: a newcomer gets in, also one the server knew first, and is never the lowest number.
        let (_, a) = join(&mut m, "cris", "race", 3, 100.0);
        assert_eq!(a.map(|a| (a.lobby, a.late)), Some((first, true)));
        assert_eq!(m.lobbies[&first].ussids(), [1, 2, 3]);
        // Full: the next opens another. A seat that frees up is taken before that one starts (it folds).
        let (_, a) = join(&mut m, "dan", "race", 4, 101.0);
        assert!(a.is_none() && m.lobbies.len() == 2);
        leaves(&mut m, first, "bia", 102.0);
        m.fold(102.0);
        assert_eq!((m.lobbies.len(), m.waiting().len()), (1, 1));
        let dan = m.waiting()[0];
        assert_eq!(m.seat(dan, |_| 4, 102.0, None).map(|a| a.lobby), Some(first));
        assert_eq!(m.lobbies[&first].ussids(), [1, 3, 4], "a number is not given twice");
        // The host leaves: nobody else is sent there.
        leaves(&mut m, first, "ana", 300.0);
        let (_, a) = join(&mut m, "eva", "race", 5, 301.0);
        assert!(a.is_none());
        assert_ne!(m.lobby_of(&uid("eva")), Some(first));
        assert_eq!(m.lobbies[&m.lobby_of(&uid("eva")).unwrap()].ussids(), [1]);
    }

    #[test]
    fn a_search_does_not_return_to_the_match_its_player_just_left() {
        let mut m = Matchmaker::with_rules(Policy::default(), Arc::new(OneMatch));
        join(&mut m, "ana", "race", 1, 0.0);
        join(&mut m, "bia", "race", 2, 0.0);
        let first = m.tick(11.0)[0].lobby;
        leaves(&mut m, first, "bia", 300.0);
        join(&mut m, "bia", "race", 2, 303.0);
        let next = m.lobby_of(&uid("bia")).unwrap();
        assert_ne!(next, first, "its match is ending");
        m.fold(304.0);
        assert_eq!(m.lobby_of(&uid("bia")), Some(next), "nor by folding");
        // The old match goes on after all: she may go back.
        m.fold(300.0 + RETURN_SECS);
        assert!(m.lobby_of(&uid("bia")).is_none() && m.waiting().len() == 1);
    }

    #[test]
    fn own_numbers_start_at_one_again_when_a_search_ends_before_the_match() {
        let mut m = Matchmaker::with_rules(Policy::default(), Arc::new(OneMatch));
        let (ana, _) = join(&mut m, "ana", "race", 1, 0.0);
        join(&mut m, "bia", "race", 2, 0.0);
        m.cancel(ana);
        join(&mut m, "cris", "race", 3, 1.0);
        let lobby = m.tick(12.0)[0].lobby;
        assert_eq!(m.lobbies[&lobby].ussids(), [1, 2]);
        assert_eq!(m.lobbies[&lobby].host, Some(uid("bia")));
    }

    #[test]
    fn room_order_marks_the_lowest_ussid_and_keeps_join_order() {
        let mut m = mm();
        for (n, (name, ussid)) in [("a", 7u32), ("b", 2), ("c", 5)].into_iter().enumerate() {
            let t = m.create(&format!("tenants/t/users/{}", crate::users::ticket_user_id(name)), "race", vec![], 1);
            m.track(t, (n as u64 + 1, 1), |_| ussid, 0.0, None);
        }
        let l = m.lobbies.values().next().unwrap();
        let (by, join) = l.order();
        let ids: Vec<&str> = by.split(',').map(|e| e.split(':').next().unwrap()).collect();
        assert_eq!(ids, vec!["2*", "5", "7"]);
        assert_eq!(join, "7,2,5");
    }

    #[test]
    fn modes_never_mix() {
        let mut m = mm();
        join(&mut m, "a", "race", 1, 0.0);
        join(&mut m, "b", "versus", 2, 0.0);
        assert_eq!(m.lobbies.len(), 2);
        assert!(m.tick(100.0).is_empty()); // one player each: nobody starts
    }

    #[test]
    fn fills_the_fullest_joinable_lobby() {
        let mut m = mm();
        m.policy.rejoin = true;
        join(&mut m, "a", "versus", 1, 0.0);
        join(&mut m, "b", "versus", 2, 0.0);
        let first = m.tick(20.0)[0].lobby;
        m.lobbies.get_mut(&first).unwrap().state = State::Intermission;
        let (_, a) = join(&mut m, "c", "versus", 3, 21.0);
        let a = a.expect("late join");
        assert!(a.late);
        assert_eq!(a.lobby, first);
    }

    #[test]
    fn a_lost_tracker_cancels_a_waiting_ticket_and_empty_lobbies_drop() {
        let mut m = mm();
        let (t, _) = join(&mut m, "a", "race", 1, 0.0);
        assert_eq!(m.untrack((1, 1)), vec![t]);
        assert_eq!(m.cancel(t), None);
        assert!(m.tickets.is_empty());
        assert!(m.lobbies.is_empty());
    }

    #[test]
    fn assigned_seats_leave_through_the_core() {
        let mut m = mm();
        let (a, _) = join(&mut m, "a", "race", 1, 0.0);
        join(&mut m, "b", "race", 2, 0.0);
        let lobby = m.tick(20.0)[0].lobby;
        assert!(m.untrack((1, 1)).is_empty()); // assignment ends the tracker: not a cancel
        let uid = crate::users::ticket_user_id("a");
        assert_eq!(m.cancel(a), Some((lobby, uid.clone())));
        m.remove_seat(lobby, &uid);
        m.remove_seat(lobby, &crate::users::ticket_user_id("b"));
        assert!(m.lobbies.is_empty());
    }
}
