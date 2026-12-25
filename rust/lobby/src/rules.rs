// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What a game adds to the lobby: its rules.
//!
//! The lobby speaks the protocol every game on these services shares. Where games differ (how many players a session
//! holds, which sessions a player keeps at once, what its documents mean, which builds may meet), the [`Core`] asks
//! the [`GameRules`] the game's server program gave it ([`Core::with_rules`]). Every method has the answer of a game
//! with no rules of its own, so a game implements only what it needs; [`NoRules`] is that game.
//!
//! [`Core`]: crate::Core
//! [`Core::with_rules`]: crate::Core::with_rules

use crate::value::{Document, Fields};

/// The hosts most of these games ask for ([`GameRules::host_names`]).
pub const HOST_NAMES: [&str; 2] = ["*.lp1.t.npln.srv.nintendo.net", "gamesync.npln.nintendo.net"];

/// A game's rules. One value serves every lobby; what one session keeps (a match in progress) lives in the
/// [`SessionRules`] made for it.
pub trait GameRules: Send + Sync + 'static {
    // ---- players ----------------------------------------------------------------------------

    /// The tenant of a sign-in that names none.
    fn default_tenant(&self) -> &str {
        "tenants/current"
    }

    /// The user id a player of `tenant` signs in under. `id` is the id of its seat ticket's name
    /// ([`crate::users::ticket_user_id`], a UUID string). A game that keeps fewer characters of a user id than that
    /// answers the start of `id` it keeps whole (at least [`crate::users::SHORT_ID_MIN`] characters): the lobby knows
    /// both forms as one player.
    fn user_id(&self, tenant: &str, id: &str) -> String {
        let _ = tenant;
        id.to_owned()
    }

    /// The build of the game a Player message (as sent in a ticket, a room or a join) comes from, when builds must
    /// not meet: a lobby takes only the build of its first player. `None`: unknown, meets anyone.
    fn build_of(&self, player: &[u8]) -> Option<&'static str> {
        let _ = player;
        None
    }

    /// Whether a message a client sends to its own user comes back to that client too, as to the user's other devices.
    /// A game that waits for a receipt of it (`SendAck`, which its own inbox answers) needs this; others take it for
    /// a second device signed in.
    fn own_messages_return(&self) -> bool {
        false
    }

    /// The region this server's players are in, for a game that measures its delay to each region and needs one
    /// (Mario Tennis Fever reads the nearest without asking whether there is any). `None`: no region is listed.
    fn latency_region(&self) -> Option<&str> {
        None
    }

    /// The hosts this game's services are at, as the game asks for them: what the certificate a server makes for itself
    /// (`server host`) is for. `*` stands for one part of a name.
    fn host_names(&self) -> Vec<String> {
        HOST_NAMES.map(str::to_owned).into()
    }

    // ---- sessions ---------------------------------------------------------------------------

    /// Whether a search for rooms (`QueryGameSessions`) of `config` for the attributes `wanted` finds the room with
    /// the attributes `room` and `players` in it. By default no search finds a room: one is for those given its id.
    fn search_finds(&self, config: &str, wanted: &Fields, room: &Fields, players: usize) -> bool {
        let _ = (config, wanted, room, players);
        false
    }

    /// Players a session of `mode` holds, when the server's policy does not say. `None`: the policy's default.
    fn capacity(&self, mode: &str) -> Option<usize> {
        let _ = mode;
        None
    }

    /// Players a room of `mode` holds by the attributes its creator gave it. `None`: what a session of the mode holds.
    fn room_capacity(&self, mode: &str, attributes: &Fields) -> Option<usize> {
        let _ = (mode, attributes);
        None
    }

    /// Whether this server runs sessions of `mode` (a search or a room of another is refused).
    fn supports_mode(&self, mode: &str) -> bool {
        let _ = mode;
        true
    }

    /// The mode of a room created without a matchmaking config.
    fn default_room_mode(&self) -> &str {
        "default"
    }

    /// What a matchmade lobby of `mode` is called in the list of live lobbies ([`crate::Core::listing`]), for a status
    /// page: one lower-case word of ours, never the game's own mode name (`race`, `battle`). A room: [`Self::room_kind`].
    fn lobby_kind(&self, mode: &str) -> &'static str {
        let _ = mode;
        "match"
    }

    /// What a room of `mode` with these attributes is called in that list: letters, digits, `-` and `_` only.
    fn room_kind(&self, mode: &str, attributes: &Fields) -> &'static str {
        let _ = (mode, attributes);
        "friend"
    }

    /// Whether a player of `mode` holds two sessions at once: a main one and a side one ([`Self::side_session`]).
    /// Then a new session replaces only the player's session of its own kind; otherwise it replaces whatever the
    /// player was in.
    fn dual_sessions(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// Whether `mode` is a side session: one a player holds beside its main session, which stays.
    fn side_session(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// The queue a search of `mode` waits in: searches of one queue meet in one lobby, whose mode is the first one's,
    /// and each player's assignment names the mode it searched. Modes of one queue must agree in everything else asked
    /// here (capacity, teams, side session). By default a mode is a queue of its own.
    fn queue<'a>(&self, mode: &'a str) -> &'a str {
        mode
    }

    /// Which searches of `mode` meet, and how many players their match has, when the game says it in the attributes of
    /// its player (one config for several modes) and starts no match with fewer. Searches of one queue then meet only
    /// with the same `key`, and get their match when its `players` are there, not before. `None`: the mode alone says.
    fn match_group(&self, mode: &str, attributes: &Fields) -> Option<MatchGroup> {
        let _ = (mode, attributes);
        None
    }

    /// Whether a search of `mode` without a match ends now as timed out, for a game that goes on by itself then (asks
    /// its player, or searches for something else). By default a search lasts until its player ends it.
    fn search_over(&self, mode: &str, search: &Search) -> bool {
        let _ = (mode, search);
        false
    }

    /// Whether matchmade lobbies of `mode` fill up before another one opens: one takes players in every state,
    /// whoever left it, during a match too (a late join: the game itself tells the newcomer a match is on and seats it
    /// in the next one; a room of `mode` takes them by its id then as well), unless the match is stuck. By default a
    /// lobby takes players as the server's policy says, and a search that finds none open opens another. Where this is
    /// true the server's policy has no say in it: its `rejoin`, `join_window_secs`, `capacity` and `maxu` are ignored.
    /// The window for newcomers between two matches ([`Self::rejoin_window_secs`]) still holds: a search that comes
    /// after it waits, and is seated when the next match starts.
    fn fills_lobbies(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// Seconds after a match's final verdict during which a lobby of `mode` between events takes newcomers (0 = the
    /// whole time between events), for a game whose members' games cannot take one later (in the vote, while the next
    /// match loads). The server's `rejoin_window_secs`, when set, wins. `None`: no window.
    fn rejoin_window_secs(&self, mode: &str) -> Option<f64> {
        let _ = mode;
        None
    }

    /// Whether a matchmade lobby of `mode` is one match, played on the console of its first player: it takes no more
    /// players once that one left, and a search never goes back to a lobby its player has just left (everyone leaves
    /// when the match ends, not all at the same moment). By default a lobby goes on to the next match, and who hosts
    /// is the members' to settle.
    fn one_match(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// Whether the members of a session of `mode` are numbered 1, 2, 3... in it, in join order, for a game that makes
    /// the lowest number its host or its leader, or that takes only small numbers. By default a player has one number
    /// in every session, for as long as the server runs: it only grows, and a later member's can be the lower one.
    fn numbers_by_session(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// The gRPC status that ends the Track stream of a search that ends without a match (cancelled, or replaced by
    /// another). `None`: the ticket as CANCELLED and OK, sent after the Cancel's answer, as the contract says. `Some`
    /// is for a game whose players were only ever served a status: no last state, and before the Cancel's answer. A
    /// ban ends the stream with its own status in any case.
    fn cancelled_search_status(&self) -> Option<u32> {
        None
    }

    /// The id a member's `docs/__us/<id>` document is listed under in the member collection.
    fn member_document_id(&self, mode: &str, ussid: u32) -> String {
        let _ = mode;
        ussid.to_string()
    }

    /// Whether the members of a session of `mode` are listed under their user ids (`docs/__us/<user id>`) in place of
    /// [`Self::member_document_id`]. Each then adds attributes of its own (`att`) to its document and gives the
    /// session up when it can't (Mario Tennis Fever); the rest of the document stays the server's.
    fn members_by_user(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// The team names of a session of `mode`, one per member in the order given, when the game takes them from the
    /// server (`tn` in the member's `docs/__us/<id>`). An empty answer: the game has none, or makes its own.
    ///
    /// Asked when a gathering session is assigned, with everyone in it, and again at each later join. Only members
    /// with no team yet take one from the answer: a team never changes while its member is in the session.
    ///
    /// Also asked while a session gathers, about who is there so far: it starts only with someone on two teams, or
    /// when it is full. Nobody takes a team from that answer.
    fn teams(&self, mode: &str, members: &[TeamMember]) -> Vec<Option<String>> {
        let _ = (mode, members);
        Vec::new()
    }

    /// The attributes a room of `mode` shows its joiners, from the ones its creator sent (encoded `Attributes`).
    fn room_attributes(&self, mode: &str, attributes: Vec<u8>) -> Vec<u8> {
        let _ = mode;
        attributes
    }

    /// Whether a room of `mode` has a session document (`docs/__gs/m`) from the start, with its attributes as `prp`.
    /// The game then changes the attributes there, on the condition that the document exists, and waits for the
    /// server's copy of them (`prp` of `docs/__gs/s`, which is the server's alone). The room shows the changed ones.
    fn room_properties(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }

    /// Whether a room of `mode` takes new players by `meta`, its session document (`docs/__gs/m`) as the game last
    /// wrote it: a game that shuts its rooms during a match says so there. A shut room is in no search's answer, and
    /// the list of live lobbies shows it as in a match.
    fn room_open(&self, mode: &str, meta: &Fields) -> bool {
        let _ = (mode, meta);
        true
    }

    /// Whether a match assignment for a player of `build` carries the session's size (GameSession fields 2 and 3).
    fn sized_assignment(&self, build: Option<&str>) -> bool {
        let _ = build;
        false
    }

    /// The rules of one new session of `mode` (`lobby` is its id).
    fn session(&self, lobby: &str, mode: &str, build: Option<&'static str>) -> Box<dyn SessionRules> {
        let _ = (lobby, mode, build);
        Box::new(NoSessionRules)
    }

    // ---- documents --------------------------------------------------------------------------

    /// May the member `writer` (its user id; `ussid` its number) write or delete the document `name`? The member
    /// documents (`docs/__us/*`) are the server's whatever the answer (but see [`Self::members_by_user`]).
    fn may_write(&self, name: &str, writer: &str, ussid: u32) -> bool {
        let _ = (name, writer, ussid);
        true
    }

    /// The field of the document `name` that holds its writer's own display name, when `name` is the writer's own
    /// such document. The lobby then shows the others the name of the writer's seat ticket in it, and takes any other
    /// name written there as a claim to a name that is not the player's (a ban, when the server enforces them).
    fn name_field(&self, name: &str, writer: &str, ussid: u32) -> Option<&'static str> {
        let _ = (name, writer, ussid);
        None
    }

    /// A member's write of the document `name` in a lobby of `mode`, before it is stored: the rules may change the
    /// values of its fields, for a value the server keeps and the writer's game must not decide (a rating the server
    /// holds, say). Direct writes and deferments alike, after [`Self::name_field`]'s name. Only the fields the write
    /// carries count: a field the rules add is dropped, so a merge's mask and the rest of the document stay the writer's.
    /// The stored document keeps its writer (it still goes when its writer leaves). Runs under the lobby's lock: keep it
    /// quick (no disk or network).
    fn rewrite_fields(&self, mode: &str, name: &str, writer: &str, ussid: u32, fields: &mut Fields) {
        let _ = (mode, name, writer, ussid, fields);
    }

    /// What a write of the document `name` says about its writer's group, when the game keeps groups in a document.
    fn group_write(&self, name: &str, fields: &Fields) -> Option<GroupWrite> {
        let _ = (name, fields);
        None
    }

    /// The fields of the stored document `name` (Ugcstore `BulkGetDocuments`) for a player of `build`.
    fn stored_document(&self, name: &str, build: Option<&str>) -> Fields {
        let _ = (name, build);
        Fields::new()
    }

    // ---- other services ---------------------------------------------------------------------

    /// The game's answer to a unary call the lobby leaves to it: the leaderboard's, the application config's
    /// and one stored document's ([`crate::leaderboard`] has their messages). `user`: the signed-in caller's id; `name`:
    /// its seat ticket's. `Err`: a gRPC status. `None`: the lobby's own answer (an empty OK, or UNIMPLEMENTED).
    fn call(&self, path: &str, user: &str, name: Option<&str>, body: &[u8], now: f64) -> Option<Result<Vec<u8>, (u32, String)>> {
        let _ = (path, user, name, body, now);
        None
    }

    /// Whether the documents of a session of `mode` are logged whole (a game whose flow is still being learned).
    fn traces_documents(&self, mode: &str) -> bool {
        let _ = mode;
        false
    }
}

/// What a search looks for ([`GameRules::match_group`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchGroup {
    pub key: String,
    /// Players of the match: all of them, or there is none.
    pub players: usize,
}

/// A search that has no match yet ([`GameRules::search_over`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Search {
    /// Seconds since the last one came to the lobby it gathers in (itself, when alone).
    pub waited: f64,
    /// What it did when its last search timed out: searched for another [`MatchGroup`] at once (true) or for the same
    /// one again. `None`: there was no such search.
    pub moves: Option<bool>,
    /// Nobody else is in its lobby.
    pub alone: bool,
    /// Players its match still needs ([`MatchGroup::players`]).
    pub missing: usize,
    /// Searches of its queue for another [`MatchGroup`], and whether one of them began before it.
    pub others: usize,
    pub older: bool,
    /// Seconds since the last player behind those began to search (not: went on after a timeout).
    pub settled: f64,
}

/// A `CreateRound` request's Round: `{1 name (the answer's), 2 config, 3 scope, 4 repeated user, 5 fields}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Round {
    /// `roundConfigs/<config>`, without the collection.
    pub config: String,
    /// `tenants/current/gameRecordScopes/<scope>`, likewise: what the result counts for.
    pub scope: String,
    /// The players' user ids.
    pub users: Vec<String>,
    pub fields: Fields,
}

/// A member of a session as [`GameRules::teams`] sees it, in join order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamMember {
    /// Members with the same number are one party: they share a main session, when this is a side session
    /// ([`GameRules::side_session`]); else one follows the other ([`crate::groups`]).
    pub party: usize,
    /// Local players on this console.
    pub players: usize,
    /// The team it has already.
    pub team: Option<String>,
}

/// What a document says about its writer's group ([`GameRules::group_write`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupWrite {
    /// The writer follows this user (its id): matchmaking keeps them together.
    Follow(String),
    /// The writer follows nobody (any more).
    Leave,
}

/// What a game keeps for one session: its matches, whatever the server judges. The documents a method returns are stored
/// in the session and sent to its listeners as the server's.
pub trait SessionRules: Send + std::fmt::Debug {
    /// A member wrote the document `name` (`fields` as stored). `members`: the session's member numbers in join
    /// order. `now`: seconds since 1970.
    fn on_write(&mut self, name: &str, fields: &Fields, members: &[u32], now: f64) -> Vec<Document> {
        let _ = (name, fields, members, now);
        Vec::new()
    }

    /// A member asks for an official round of the session (Gamesync `CreateRound`): its name and the documents that
    /// open it. `members`: the session's (number, user id) in join order. `None`: the game has none (UNIMPLEMENTED).
    fn create_round(&mut self, round: &Round, members: &[(u32, String)], now: f64) -> Option<(String, Vec<Document>)> {
        let _ = (round, members, now);
        None
    }

    /// The member `ussid` left.
    fn on_leave(&mut self, ussid: u32, now: f64) -> Vec<Document> {
        let _ = (ussid, now);
        Vec::new()
    }

    /// Twice a second.
    fn tick(&mut self, now: f64) -> Vec<Document> {
        let _ = now;
        Vec::new()
    }

    /// A match is being played: the session takes no player until it is over.
    fn in_event(&self) -> bool {
        false
    }

    /// The game's own number of what the match is played on (a map, a stage), for the list of live lobbies
    /// ([`crate::Core::listing`]). Asked only while [`Self::in_event`]; `None`: unknown. A game whose released clients
    /// read another word than `map` (or than `playing`, `startedAt`, `endedAt`) gives its words with `seat::Options`.
    fn map(&self) -> Option<u32> {
        None
    }

    /// Whether the document `name` stays when the member that last wrote it leaves.
    fn keeps(&self, name: &str) -> bool {
        let _ = name;
        false
    }
}

/// A game with no rules of its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRules;

impl GameRules for NoRules {}

/// A session with no rules of its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSessionRules;

impl SessionRules for NoSessionRules {}
