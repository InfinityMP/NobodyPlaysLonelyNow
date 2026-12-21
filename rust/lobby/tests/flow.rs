// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! End-to-end through the Core's transport API: game clients sign in, search, get matched, join the Gamesync
//! session, play a match and leave. The clients are the test kit's (`lobby::testkit`); the game is [`Example`], whose
//! rules use every hook the lobby leaves to a game.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use lobby::docs::ChangeKind;
use lobby::testkit::*;
use lobby::value::{Document, Fields, Value};
use lobby::wire::{self, Msg};
use lobby::{Core, CoreConfig, GameRules, GroupWrite, Out, Policy, SessionRules, TeamMember};

/// An example game:
/// - a member writes its name into `docs/Profile/<its ussid>`, and nobody else's;
/// - `docs/Party/<n>` says whom its writer follows (`leader`), or that it follows nobody;
/// - a Player's `build` attribute names its build; every build but "b1" reads the session's size in its assignment;
/// - lobbies of the modes `fill*` fill up before another opens; between two `fill-ten` matches only the first 10 s
///   take newcomers;
/// - modes named `Closed*` are not run; `party` and `side` sessions hold 8 and are held together (`side` and
///   `side-teams` beside `party`);
/// - a match opens with `docs/Match/start` and ends with `docs/Match/end`, with `docs/Result/current` as the
///   server's word on it;
/// - searches of `side-teams` and `side-teams-new` wait in one queue;
/// - `teams` and `side-teams` sessions have two teams, "red" and "blue": a party stays on one, the smaller one takes the next.
struct Example;

fn own_profile(name: &str, writer: &str, ussid: u32) -> Option<bool> {
    let id = name.strip_prefix("docs/Profile/")?;
    Some(id == writer || id.parse::<u32>().is_ok_and(|n| n == ussid))
}

impl GameRules for Example {
    fn build_of(&self, player: &[u8]) -> Option<&'static str> {
        lobby::msgs::build_key(lobby::msgs::player_attributes(player)?.get("build")?.as_str()?)
    }
    fn sized_assignment(&self, build: Option<&str>) -> bool {
        build.is_some_and(|b| b != "b1")
    }
    fn capacity(&self, mode: &str) -> Option<usize> {
        self.dual_sessions(mode).then_some(8)
    }
    fn supports_mode(&self, mode: &str) -> bool {
        !mode.starts_with("Closed")
    }
    fn fills_lobbies(&self, mode: &str) -> bool {
        mode.starts_with("fill")
    }
    fn rejoin_window_secs(&self, mode: &str) -> Option<f64> {
        (mode == "fill-ten").then_some(10.0)
    }
    fn lobby_kind(&self, mode: &str) -> &'static str {
        if mode == "versus" { "race" } else { "match" }
    }
    fn dual_sessions(&self, mode: &str) -> bool {
        mode == "party" || self.side_session(mode)
    }
    fn side_session(&self, mode: &str) -> bool {
        mode == "side" || self.queue(mode) == "side-teams"
    }
    fn queue<'a>(&self, mode: &'a str) -> &'a str {
        if mode == "side-teams-new" { "side-teams" } else { mode }
    }
    fn teams(&self, mode: &str, members: &[TeamMember]) -> Vec<Option<String>> {
        if mode != "teams" && self.queue(mode) != "side-teams" {
            return Vec::new();
        }
        let mut out: Vec<Option<String>> = members.iter().map(|m| m.team.clone()).collect();
        for i in 0..members.len() {
            if out[i].is_some() {
                continue;
            }
            let size = |t: &str| members.iter().zip(&out).filter(|(_, o)| o.as_deref() == Some(t)).map(|(m, _)| m.players).sum::<usize>();
            let with_party = (0..members.len()).find(|j| members[*j].party == members[i].party && out[*j].is_some());
            out[i] = match with_party {
                Some(j) => out[j].clone(),
                None => Some(if size("blue") < size("red") { "blue" } else { "red" }.to_owned()),
            };
        }
        out
    }
    fn session(&self, _lobby: &str, _mode: &str, _build: Option<&'static str>) -> Box<dyn SessionRules> {
        Box::new(Match::default())
    }
    fn may_write(&self, name: &str, writer: &str, ussid: u32) -> bool {
        own_profile(name, writer, ussid).unwrap_or(true)
    }
    fn name_field(&self, name: &str, writer: &str, ussid: u32) -> Option<&'static str> {
        own_profile(name, writer, ussid)?.then_some("name")
    }
    fn rewrite_fields(&self, mode: &str, name: &str, writer: &str, ussid: u32, fields: &mut Fields) {
        // the server's rating in the member's own Profile, whatever its game wrote (versus only); an added field is dropped
        if mode == "versus" && own_profile(name, writer, ussid) == Some(true) && fields.contains("vr") {
            fields.set("vr", Value::Int(4_500));
            fields.set("server", Value::Int(1));
        }
    }
    fn group_write(&self, name: &str, fields: &Fields) -> Option<GroupWrite> {
        name.starts_with("docs/Party/").then(|| match fields.get("leader").and_then(Value::as_str) {
            Some(leader) if !leader.is_empty() => GroupWrite::Follow(leader.to_owned()),
            _ => GroupWrite::Leave,
        })
    }
    fn stored_document(&self, _name: &str, build: Option<&str>) -> Fields {
        Fields::new().with("format", Value::Int(if build == Some("b1") { 1 } else { 2 }))
    }
}

#[derive(Debug, Default)]
struct Match {
    playing: bool,
}

impl SessionRules for Match {
    fn on_write(&mut self, name: &str, _fields: &Fields, members: &[u32], now: f64) -> Vec<Document> {
        let result = |status: i64| {
            let fields = Fields::new().with("status", Value::Int(status)).with("players", Value::Int(members.len() as i64));
            vec![Document::new("docs/Result/current", fields, now as u64)]
        };
        match name {
            "docs/Match/start" => {
                self.playing = true;
                result(0)
            }
            "docs/Match/end" => {
                self.playing = false;
                result(1)
            }
            _ => Vec::new(),
        }
    }
    fn in_event(&self) -> bool {
        self.playing
    }
    fn course(&self) -> Option<u32> {
        Some(7)
    }
    fn keeps(&self, name: &str) -> bool {
        name.starts_with("docs/Result/")
    }
}

/// A lobby of the example game.
fn world(policy: Policy) -> World {
    World::with_rules(CoreConfig::default(), policy, Arc::new(Example))
}

/// The list of live lobbies: what each is, who is in it and its match; who searches is not in it yet.
#[test]
fn the_listing_follows_the_lobbies() {
    use lobby::lobbies::State;
    let lobby = || World::with_rules(CoreConfig { token_secret: Some(b"kept across restarts".to_vec()), ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let w = lobby();
    let mut a = sign_in(&w, &seat_ticket("Ana", "s-ana"));
    let mut b = sign_in(&w, &seat_ticket("Bia", "s-bia"));
    let c = sign_in(&w, &seat_ticket("Cid", "s-cid"));
    assert_eq!(w.core.listing(), lobby::Listing::default());
    search(&w, &mut a, "versus");
    search(&w, &mut b, "versus");
    let names = |m: &[lobby::ListedMember]| -> Vec<_> { m.iter().filter_map(|m| m.name.clone()).collect() };
    let l = w.core.listing();
    let mut named = [names(&l.searching), l.lobbies.iter().flat_map(|l| names(&l.members)).collect()].concat();
    named.sort();
    assert_eq!(named, ["Ana", "Bia"], "searching or gathering: each once, and not Cid in the menus");
    w.advance(11.0);
    create_room(&w, &c, "versus");
    let l = w.core.listing();
    assert!(l.searching.is_empty());
    assert_eq!(l.lobbies.iter().map(|l| l.kind).collect::<Vec<_>>(), ["race", "friend"], "oldest first; a room is a friend room");
    let member = |session: Option<&str>, name: &str| lobby::ListedMember { session: session.map(str::to_owned), name: Some(name.into()), players: 1 };
    assert_eq!((l.lobbies[0].state, l.lobbies[0].members.clone()), (State::Open, vec![member(Some("s-ana"), "Ana"), member(Some("s-bia"), "Bia")]));
    assert_eq!((l.lobbies[0].started_at, l.lobbies[0].ended_at, l.lobbies[0].course), (None, None, None));

    join_session(&w, &mut a);
    join_session(&w, &mut b);
    let started = w.clock.load(std::sync::atomic::Ordering::SeqCst);
    write(&w, &a, "docs/Match/start", Fields::new(), None);
    w.advance(90.0);
    let racing = w.core.listing().lobbies[0].clone();
    assert_eq!((racing.state, racing.started_at, racing.ended_at, racing.course), (State::InEvent, Some(started), None, Some(7)));
    write(&w, &a, "docs/Match/end", Fields::new(), None);
    w.advance(1.0);
    let over = w.core.listing().lobbies[0].clone();
    assert_eq!((over.state, over.started_at, over.ended_at, over.course), (State::Intermission, None, Some(started + 90_000), None));

    // A game that outlived a restart goes on with its token: no seat session here, but its name.
    let w2 = lobby();
    a.conn = w2.id();
    create_room(&w2, &a, "versus");
    assert_eq!(w2.core.listing().lobbies[0].members, [member(None, "Ana")]);
}

/// A game that outlived a restart of the lobby goes on with its token. The roster names its seat session, and from then
/// on it is a seat like any other: friends, room, and out of its lobby when the seat ends.
#[test]
fn the_roster_gives_a_game_that_outlived_a_restart_its_seat_session() {
    let lobby = || World::with_rules(CoreConfig { token_secret: Some(b"kept across restarts".to_vec()), ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let before = lobby();
    let mut a = sign_in(&before, &seat_ticket("Ana", "s-old"));
    assert_eq!((before.core.live_sessions(), before.core.unknown_sessions()), (vec!["s-old".to_string()], vec![]));
    // The seat server does not know that session (it restarted too): asked by name from now on.
    before.core.forget_sessions(&["s-old".into()]);
    assert_eq!((before.core.live_sessions(), before.core.unknown_sessions()), (vec![], vec!["Ana".to_string()]));

    let w = lobby();
    w.core.roster(Vec::new());
    a.conn = w.id();
    create_room(&w, &a, "versus");
    let (_, mut friends) = w.call(a.conn, "/nn.npln.friends.v1.Friends/SubscribeFriendUsers", Some(&a.token),
        Some(&Msg::new().bytes(1, "tenants/current/users/current").0), true);
    assert!(messages(&mut friends).is_empty(), "the game reads the first answer only: it waits for the roster");
    assert_eq!((w.core.live_sessions(), w.core.unknown_sessions()), (vec![], vec!["Ana".to_string()]));
    // Its launcher is not back yet: no word about it, and it stays.
    w.core.roster(Vec::new());
    w.advance(5.0);
    assert_eq!(w.core.counts()["versus"].players, 1);

    let entry = |alive: bool| lobby::RosterEntry { session_id: "s-new".into(), name: "Ana".into(), alive, friends: vec!["Bia".into()] };
    w.core.roster(vec![entry(true)]);
    let got = messages(&mut friends);
    assert_eq!(wire::repeated_bytes(&got[0], 1).unwrap().len(), 1, "Bia");
    assert_eq!((w.core.live_sessions(), w.core.unknown_sessions()), (vec!["s-new".to_string()], vec![]));
    assert_eq!(w.core.rooms().keys().collect::<Vec<_>>(), ["s-new"]);
    w.core.roster(vec![entry(false)]);
    assert!(w.core.counts().get("versus").map_or(true, |c| c.players == 0), "the seat ended: out of the room");
}

#[test]
fn two_players_match_play_and_leave() {
    let w = world(Policy::default());
    let mut a = sign_in(&w, "dev");
    let mut b = sign_in(&w, &lobby::users::second_local_token());
    assert_ne!(a.uid, b.uid);
    search(&w, &mut a, "versus");
    search(&w, &mut b, "versus");
    assert!(assignment(&mut a).is_none(), "gathering waits for more players");
    assert!(w.core.voice_room(&a.uid).is_none(), "no voice while gathering");
    w.advance(11.0);
    let (session_a, members) = assignment(&mut a).expect("assigned after the gather wait");
    let (session_b, _) = assignment(&mut b).unwrap();
    assert_eq!(session_a, session_b);
    assert_eq!(members, vec![a.user.clone(), b.user.clone()]);
    assert_eq!(w.core.counts()["versus"].players, 2);

    // Voice: none in a matchmade lobby, only in rooms.
    assert!(w.core.voice_room(&a.uid).is_none(), "no voice in matchmaking");
    assert!(w.core.voice_room("00000000-0000-4000-8000-000000000099").is_none());
    assert!(w.core.voice_user("not-a-ticket").is_none());

    // Own user session: __us/<uid> (st 2) + the lobby's __gs/f, then "current" + "done" ops.
    let got = join_session(&w, &mut a);
    let c = changes(&got);
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].2, format!("docs/__us/{}", a.uid));
    assert_eq!(c[0].3.get("st"), Some(&Value::Int(2)));
    assert_eq!(c[1].2, "docs/__gs/f");
    assert_eq!(c[1].3.get("mcn").and_then(Value::as_str), Some(a.uid.as_str()));
    assert_eq!(got.len(), 4);
    let ussid_a = ussid_of(&got);
    let ussid_b = ussid_of(&join_session(&w, &mut b));
    assert_ne!(ussid_a, ussid_b);

    // Member collection: one numeric-id document per member.
    let got = send_frame(&w, &mut a, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us")));
    let names: Vec<String> = changes(&got).into_iter().map(|c| c.2).collect();
    assert_eq!(names, vec![format!("docs/__us/{ussid_a}"), format!("docs/__us/{ussid_b}")]);

    // P2P join order: B's __pus listen waits until A (joined earlier) wrote its __pus.
    let pus = "docs/__pgn/All/__pus";
    let got = send_frame(&w, &mut b, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(3, true, pus)));
    assert!(got.is_empty(), "deferred");
    let got = send_frame(&w, &mut a, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(3, true, pus)));
    assert_eq!(got.len(), 2, "first member: empty snapshot + ops");
    write(&w, &a, &format!("{pus}/{}", a.uid), Fields::new().with("uid", Value::str(&a.uid)), None);
    let got = pushes(&mut b);
    assert_eq!(changes(&got)[0].2, format!("{pus}/{}", a.uid), "released with A's document");

    // Merge writes and listeners on Profile.
    let ps = format!("docs/Profile/{ussid_a}");
    send_frame(&w, &mut b, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(4, true, "docs/Profile")));
    write(&w, &a, &ps, Fields::new().with("p2p_sid", Value::Int(77)), Some(&["p2p_sid"]));
    write(&w, &a, &ps, Fields::new().with("level", Value::Int(5)), Some(&["level"]));
    let c = changes(&pushes(&mut b));
    assert_eq!((c[0].1, c[1].1), (ChangeKind::Added as u64, ChangeKind::Modified as u64));
    let doc = get(&w, &b, &ps).unwrap();
    assert_eq!(doc.get("p2p_sid"), Some(&Value::Int(77)));
    assert_eq!(doc.get("level"), Some(&Value::Int(5)));

    // Nobody writes another member's Profile (the name others see) nor the server's __us.
    write(&w, &b, &ps, Fields::new().with("name", Value::str("impostor")).with("p2p_sid", Value::Int(1)), None);
    let doc = get(&w, &b, &ps).unwrap();
    assert_eq!(doc.get("p2p_sid"), Some(&Value::Int(77)), "B's write to A's Profile is refused");
    assert!(doc.get("name").is_none());
    let us_a = format!("docs/__us/{ussid_a}");
    write(&w, &b, &us_a, Fields::new().with("uid", Value::str("forged")).with("st", Value::Int(0)), None);
    write(&w, &a, &us_a, Fields::new().with("uid", Value::str("forged")).with("st", Value::Int(0)), None);
    assert!(get(&w, &a, &us_a).and_then(|d| d.get("uid").and_then(Value::as_str).map(str::to_owned)).as_deref() != Some("forged"), "__us is the server's");
    assert!(changes(&pushes(&mut a)).iter().all(|c| c.2 != us_a), "a refused write publishes nothing");

    // The game's session rules: a match opens (the lobby takes nobody meanwhile) and ends; the result is the
    // server's document.
    send_frame(&w, &mut a, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(5, true, "docs/Result")));
    write(&w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(1)), None);
    let c = changes(&pushes(&mut a));
    assert_eq!(c.len(), 1, "one result per match");
    assert_eq!(c[0].2, "docs/Result/current");
    assert_eq!((c[0].3.get("status"), c[0].3.get("players")), (Some(&Value::Int(0)), Some(&Value::Int(2))));
    assert_eq!(w.core.counts()["versus"].in_event, 1);
    write(&w, &b, "docs/Match/end", Fields::new().with("round", Value::Int(1)), None);
    let c = changes(&pushes(&mut a));
    assert_eq!(c[0].3.get("status"), Some(&Value::Int(1)));
    assert_eq!(w.core.counts()["versus"].intermission, 1);

    // B's session ends: after the grace, A sees B's documents and member entry REMOVED.
    let (sid, _) = b.kus.take().unwrap();
    w.core.half_closed(b.gs_conn, sid);
    w.advance(1.0);
    assert!(pushes(&mut a).is_empty(), "a reconnect within the grace is not a leave");
    w.advance(5.0);
    let c = changes(&pushes(&mut a));
    assert!(c.iter().any(|c| c.1 == ChangeKind::Removed as u64 && c.2 == format!("docs/__us/{ussid_b}")), "{c:?}");
    assert_eq!(w.core.counts()["versus"].players, 1);

    // A leaves too: the lobby is gone.
    w.core.connection_closed(a.gs_conn);
    w.advance(6.0);
    assert!(w.core.counts().is_empty());
}

/// `host_by_connection`: at a matchmade lobby's first assignment the steadiest measured connection takes the first
/// join place (`upcsid` 1, the game's mesh host); switched off, the first arrival keeps it.
#[test]
fn the_steadiest_connection_hosts_when_the_server_chooses() {
    for choose in [false, true] {
        let w = world(Policy { host_by_connection: choose, ..Policy::default() });
        let mut a = sign_in(&w, "dev");
        let mut b = sign_in(&w, &lobby::users::second_local_token());
        search(&w, &mut a, "fill"); // A arrives first
        search(&w, &mut b, "fill");
        for (i, ms) in [10u64, 200, 10, 200].into_iter().enumerate() {
            w.core.rtt(a.conn, std::time::Duration::from_millis(ms)); // A: jitter 95 ms, never hosts
            w.core.rtt(b.conn, std::time::Duration::from_millis(50 + i as u64)); // B: steady
        }
        w.advance(11.0);
        assignment(&mut a).expect("assigned");
        assignment(&mut b).expect("assigned");
        let upcsid = |got: &[Vec<u8>]| changes(got)[0].3.get("upcsid").and_then(Value::as_int).unwrap();
        let a_us = join_session(&w, &mut a);
        let b_us = join_session(&w, &mut b);
        if choose {
            assert_eq!((upcsid(&b_us), upcsid(&a_us)), (1, 2), "B, the steady one, hosts");
        } else {
            assert_eq!((upcsid(&a_us), upcsid(&b_us)), (1, 2), "switched off: the first arrival hosts");
        }
    }
}

/// Relay notices come and go per address without upsetting the choice (the exclusion itself: quality::tests).
#[test]
fn relay_notices_come_and_go_without_upsetting_the_choice() {
    let w = world(Policy { host_by_connection: true, ..Policy::default() });
    let mut a = sign_in(&w, "dev");
    let mut b = sign_in(&w, &lobby::users::second_local_token());
    search(&w, &mut a, "fill");
    search(&w, &mut b, "fill");
    for _ in 0..3 {
        w.core.rtt(a.conn, std::time::Duration::from_millis(10)); // A: the best numbers, but relayed
        w.core.rtt(b.conn, std::time::Duration::from_millis(80));
    }
    // The test harness connects from 127.0.0.1: relaying that address makes both relayed, so nobody is fit and
    // the order stays; that is the "nobody fit" case. Then the allocation ends and B, steady, takes the lead.
    w.core.relay("127.0.0.1:5000".parse().unwrap(), true);
    w.core.relay("127.0.0.1:5000".parse().unwrap(), false);
    w.advance(11.0);
    assignment(&mut a).expect("assigned");
    assignment(&mut b).expect("assigned");
    let upcsid = |got: &[Vec<u8>]| changes(got)[0].3.get("upcsid").and_then(Value::as_int).unwrap();
    let a_us = join_session(&w, &mut a);
    let b_us = join_session(&w, &mut b);
    assert_eq!((upcsid(&a_us), upcsid(&b_us)), (1, 2), "no relay any more: both fit, A has the lower jitter-then-rtt");
}

/// The game's mesh host is the lowest `upcsid` it
/// sees in `__pus`; `upcsid` is the join order inside the lobby (the real `__upcsidn` counter), not the
/// global user number. B signs in second (higher global number) but is seated first: B hosts, A waits.
#[test]
fn pus_host_is_the_first_seated_member_whatever_the_global_numbers() {
    let w = world(Policy::default());
    let mut a = sign_in(&w, "dev");
    let mut b = sign_in(&w, &lobby::users::second_local_token());
    search(&w, &mut b, "versus"); // B is seated first
    search(&w, &mut a, "versus");
    w.advance(11.0);
    assignment(&mut a).expect("assigned");
    assignment(&mut b).expect("assigned");
    let a_us = join_session(&w, &mut a);
    let b_us = join_session(&w, &mut b);
    let upcsid = |got: &[Vec<u8>]| changes(got)[0].3.get("upcsid").and_then(Value::as_int).unwrap();
    assert_eq!((upcsid(&b_us), upcsid(&a_us)), (1, 2), "upcsid = join order in the lobby");
    let pus = "docs/__pgn/All/__pus";
    let got = send_frame(&w, &mut a, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(3, true, pus)));
    assert!(got.is_empty(), "the later member is deferred");
    let got = send_frame(&w, &mut b, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(3, true, pus)));
    assert_eq!(got.len(), 2, "the first member: answered at once (it hosts)");
    write(&w, &b, &format!("{pus}/{}", b.uid), Fields::new().with("uid", Value::str(&b.uid)), None);
    let got = pushes(&mut a);
    assert_eq!(changes(&got)[0].2, format!("{pus}/{}", b.uid), "released with the host's document");
}

#[test]
fn lobbies_are_isolated_and_unlimited() {
    let mut policy = Policy::default();
    policy.capacity.insert("versus".into(), 2);
    let w = world(policy);
    let mut ps: Vec<Player> = ["ana", "bia", "caio", "duda"]
        .iter()
        .map(|n| sign_in(&w, &dev_ticket(n)))
        .collect();
    for p in &mut ps {
        search(&w, p, "versus");
    }
    // Capacity 2: two full lobbies, assigned at once.
    let sessions: Vec<String> = ps.iter_mut().map(|p| assignment(p).expect("full lobby assigns").0).collect();
    assert_eq!(sessions[0], sessions[1]);
    assert_eq!(sessions[2], sessions[3]);
    assert_ne!(sessions[0], sessions[2]);
    assert_eq!(w.core.counts()["versus"].lobbies, 2);

    for p in &mut ps {
        join_session(&w, p);
    }
    // Same document path in both lobbies, different contents.
    write(&w, &ps[0], "docs/Global/Session", Fields::new().with("short_session_id", Value::str("A")), None);
    write(&w, &ps[2], "docs/Global/Session", Fields::new().with("short_session_id", Value::str("B")), None);
    assert_eq!(get(&w, &ps[1], "docs/Global/Session").unwrap().get("short_session_id"), Some(&Value::str("A")));
    assert_eq!(get(&w, &ps[3], "docs/Global/Session").unwrap().get("short_session_id"), Some(&Value::str("B")));
    // Different __gs/f per lobby.
    let gs = |p: &Player| get(&w, p, "docs/__gs/f").unwrap().get("gsid").cloned();
    assert_eq!(gs(&ps[0]), gs(&ps[1]));
    assert_ne!(gs(&ps[0]), gs(&ps[2]));

    // A fifth player opens a third lobby.
    let mut e = sign_in(&w, &dev_ticket("enzo"));
    search(&w, &mut e, "versus");
    assert_eq!(w.core.counts()["versus"].lobbies, 3);
    // ...and cancelling the search drops it again: the tracker gets the ticket as CANCELLED (state 6), then OK.
    w.unary(e.conn, CANCEL, Some(&e.token), &Msg::new().bytes(1, &e.ticket).0).unwrap();
    assert_cancelled(&mut e);
    assert_eq!(w.core.counts()["versus"].lobbies, 2);
}

/// The tracker got the ticket's final state CANCELLED and an OK end, and nothing else.
fn assert_cancelled(p: &mut Player) {
    let out = drain(p.track.as_mut().unwrap());
    let [Out::Message(m), end] = &out[..] else { panic!("{out:?}") };
    assert_eq!((wire::varint_field(m, 5).unwrap(), end), (Some(6), &Out::ok()));
    let id = p.ticket.rsplit('/').next().unwrap();
    assert!(wire::str_field(m, 1).unwrap().unwrap().ends_with(id));
    assert_eq!(wire::str_field(m, 2).unwrap().as_deref(), Some("tenants/t-test/matchmakingConfigs/versus"));
}

#[test]
fn a_search_another_one_replaces_ends_as_cancelled() {
    let w = world(Policy::default());
    let mut a = sign_in(&w, &dev_ticket("ana"));
    search(&w, &mut a, "versus");
    let (old_ticket, old_track) = (a.ticket.clone(), a.track.take());
    search(&w, &mut a, "race");
    (a.ticket, a.track) = (old_ticket, old_track);
    assert_cancelled(&mut a);
    assert_eq!(w.core.counts()["race"].players, 1);
}

/// A game that asks for a gRPC status gets that alone, for a cancelled search and for a replaced one.
#[test]
fn a_game_may_have_its_cancelled_searches_end_with_a_status() {
    struct Status;
    impl GameRules for Status {
        fn cancelled_search_status(&self) -> Option<u32> {
            Some(1)
        }
    }
    let w = World::with_rules(CoreConfig::default(), Policy::default(), Arc::new(Status));
    let ended = [Out::End { grpc_status: 1, message: None }];
    let mut a = sign_in(&w, &dev_ticket("ana"));
    search(&w, &mut a, "versus");
    let mut replaced = a.track.take().unwrap();
    search(&w, &mut a, "race");
    assert_eq!(drain(&mut replaced), ended);
    w.unary(a.conn, CANCEL, Some(&a.token), &Msg::new().bytes(1, &a.ticket).0).unwrap();
    assert_eq!(drain(a.track.as_mut().unwrap()), ended);
    assert!(w.core.counts().is_empty(), "{:?}", w.core.counts());
}

#[test]
fn launcher_names_replace_in_game_names() {
    let w = world(Policy::default());
    let mut a = sign_in(&w, &dev_ticket("Ana"));
    let mut b = sign_in(&w, &dev_ticket("Bia"));
    search(&w, &mut a, "race");
    search(&w, &mut b, "race");
    w.advance(11.0);
    let ussid = ussid_of(&join_session(&w, &mut a));
    join_session(&w, &mut b);
    let ps = format!("docs/Profile/{ussid}");
    // The game writes the launcher's name (its own spelling of it); others see the registered one.
    write(&w, &a, &ps, Fields::new().with("name", Value::str("ana")), Some(&["name"]));
    assert_eq!(get(&w, &b, &ps).unwrap().get("name"), Some(&Value::str("Ana")));
}

#[test]
fn production_requires_a_valid_seat_ticket() {
    let key = ticket::Issuer::new("k1", ed25519_dalek::SigningKey::from_bytes(&[9; 32]));
    let cfg = CoreConfig {
        require_ticket: true,
        ticket_keys: vec![format!("k1:{}", key.public_key_b64())],
        ..CoreConfig::default()
    };
    let core = Core::with_clock(cfg, Policy::default(), Arc::new(|| 1_800_000_000.0));
    let w = World::of(core, Arc::new(AtomicU64::new(0)));
    let sign = |token: &str| {
        let body = Msg::new().bytes(1, "tenants/t").msg(3, &Msg::new().bytes(1, token)).into_bytes();
        w.unary(w.id(), SIGN_IN, None, &body)
    };
    assert_eq!(sign("dev"), Err(16));
    assert_eq!(sign(&dev_ticket("ana")), Err(16), "unsigned ticket");
    let good = key.sign(ticket::Claims {
        v: 1, iss: "seat".into(), kid: String::new(), sid: "s1".into(), name: "Ana".into(),
        iat: 1_799_999_000, exp: 1_800_000_600,
    });
    let reply = sign(&good).unwrap();
    let user = wire::str_field(wire::bytes_field(&reply, 2).unwrap().unwrap(), 1).unwrap().unwrap();
    assert!(user.ends_with(&lobby::users::ticket_user_id("ana")));
    // The voice relay checks the same ticket the same way.
    assert_eq!(w.core.voice_user(&good), Some(lobby::users::ticket_user_id("ana")));
    assert_eq!(w.core.voice_user(&dev_ticket("ana")), None);
}

#[test]
fn room_create_room_id_and_join() {
    let w = world(Policy::default());
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let mut guest = sign_in(&w, &dev_ticket("Bia"));
    // Create (password "1234"), then track the creation ticket: state 2 + session.
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    let session = Msg::new().bytes(6, "1234").msg(11, &Msg::new().bytes(1, "attrs"));
    let ticket = Msg::new().bytes(2, "tenants/current/matchmakingConfigs/room").msg(3, &player).msg(6, &session);
    let reply = w.unary(host.conn, &format!("{GSS}CreateGameSessionCreationTicket"), Some(&host.token),
        &Msg::new().bytes(1, "tenants/current").msg(2, &ticket).0).unwrap();
    let ct = wire::str_field(&reply, 1).unwrap().unwrap();
    assert!(ct.contains("/gameSessionCreationTickets/"));
    let (_, mut rx) = w.call(host.conn, &format!("{GSS}TrackGameSessionCreationTicket"), Some(&host.token),
        Some(&Msg::new().bytes(1, &ct).0), true);
    let out = drain(&mut rx);
    assert!(out.contains(&Out::ok()));
    let Out::Message(created) = &out[0] else { panic!() };
    assert_eq!(wire::varint_field(created, 4).unwrap(), Some(2));
    let gs = wire::bytes_field(created, 6).unwrap().unwrap();
    let gs_name = wire::str_field(gs, 1).unwrap().unwrap();
    assert_eq!(wire::str_field(gs, 6).unwrap().as_deref(), Some("*"), "password masked");
    assert_eq!(wire::repeated_bytes(created, 5).unwrap().len(), 1);
    join_session(&w, &mut host);

    // Room ID: stable, six digits; resolvable by the guest.
    let alias_req = Msg::new().bytes(1, "tenants/current").msg(2, &Msg::new().bytes(2, &gs_name));
    let a1 = w.unary(host.gs_conn, &format!("{GSS}CreateGameSessionShortAlias"), Some(&host.token), &alias_req.0).unwrap();
    let a2 = w.unary(host.gs_conn, &format!("{GSS}CreateGameSessionShortAlias"), Some(&host.token), &alias_req.0).unwrap();
    let alias = wire::str_field(&a1, 1).unwrap().unwrap();
    assert_eq!(alias, wire::str_field(&a2, 1).unwrap().unwrap());
    let room_id = alias.rsplit('/').next().unwrap();
    assert_eq!(room_id.len(), 6);
    let got = w.unary(guest.conn, &format!("{GSS}GetGameSessionShortAlias"), Some(&guest.token),
        &Msg::new().bytes(1, format!("tenants/current/GameSessionShortAliases/{room_id}")).0).unwrap();
    assert_eq!(wire::str_field(&got, 2).unwrap().as_deref(), Some(gs_name.as_str()));
    assert_eq!(w.unary(guest.conn, &format!("{GSS}GetGameSessionShortAlias"), Some(&guest.token),
        &Msg::new().bytes(1, "tenants/current/GameSessionShortAliases/000000x").0), Err(5));

    // Join: wrong password refused; right one seats the guest and announces it to the host.
    let host_members = send_frame(&w, &mut host, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us")));
    assert_eq!(changes(&host_members).len(), 1);
    let join = |pw: &str| Msg::new().bytes(1, &gs_name).bytes(2, pw).msg(3, &player).into_bytes();
    assert_eq!(w.unary(guest.conn, &format!("{GSS}JoinGameSession"), Some(&guest.token), &join("0000")), Err(7));
    let joined = w.unary(guest.conn, &format!("{GSS}JoinGameSession"), Some(&guest.token), &join("1234")).unwrap();
    let mp = wire::bytes_field(&joined, 1).unwrap().unwrap();
    assert_eq!(wire::str_field(mp, 3).unwrap().as_deref(), Some(guest.uid.as_str()));
    let gs = wire::bytes_field(&joined, 2).unwrap().unwrap();
    assert_eq!(wire::repeated_bytes(gs, 12).unwrap().len(), 2);
    // The room's attributes are its creator's, as the game's rules show them (here: unchanged).
    assert_eq!(wire::bytes_field(gs, 11).unwrap(), Some(Msg::new().bytes(1, "attrs").0.as_slice()));
    let c = changes(&pushes(&mut host));
    assert_eq!(c[0].1, ChangeKind::Added as u64, "host sees the new member");
    // The guest's Gamesync session is the room's.
    join_session(&w, &mut guest);
    assert_eq!(get(&w, &guest, "docs/__gs/f").unwrap().get("gsid"), get(&w, &host, "docs/__gs/f").unwrap().get("gsid"));
    // Voice: a room is one voice room, members in seat order.
    let room = w.core.voice_room(&host.uid).expect("the host is in a voice room");
    assert_eq!(room.members, vec![host.uid.clone(), guest.uid.clone()]);
    assert_eq!(w.core.voice_room(&guest.uid), Some(room));
    // A dev lobby has no roster: everyone counts as a friend.
    assert!(w.core.voice_friends(&host.uid, &guest.uid));
    assert!(!w.core.voice_friends(&host.uid, &host.uid));
}

#[test]
fn presence_reaches_friends_and_offline_is_announced() {
    let w = world(Policy::default());
    let a = sign_in(&w, &dev_ticket("Ana"));
    let b = sign_in(&w, &dev_ticket("Bia"));
    // B subscribes to friend users and presences.
    let (_, mut friends) = w.call(b.conn, "/nn.npln.friends.v1.Friends/SubscribeFriendUsers", Some(&b.token),
        Some(&Msg::new().bytes(1, "tenants/current/users/current").0), true);
    let snap = messages(&mut friends);
    let group = wire::repeated_bytes(&snap[0], 1).unwrap()[0];
    let fu = wire::bytes_field(group, 2).unwrap().unwrap();
    assert_eq!(wire::str_field(fu, 2).unwrap().as_deref(), Some(a.user.as_str()));
    let (_, mut presences) = w.call(b.conn, "/nn.npln.friends.v1.PresenceService/SubscribePresences", Some(&b.token),
        Some(&Msg::new().bytes(1, "tenants/current/users/current").0), true);
    messages(&mut presences);
    // A opens KeepAlive (ack), then publishes SessionId.
    let (ka, mut acks) = w.call(a.conn, "/nn.npln.friends.v1.PresenceService/KeepAlive", Some(&a.token),
        Some(&Msg::new().msg(3, &Msg::new().bytes(1, "tenants/current/users/current")).0), false);
    assert!(wire::bytes_field(&messages(&mut acks)[0], 1).unwrap().is_some(), "ack");
    let p = Msg::new().bytes(1, format!("{}/presence", a.user))
        .msg(3, &Msg::new().bytes(1, "SessionId").msg(2, &Value::str("room-1").encode()));
    w.core.message(a.conn, ka, &Msg::new().msg(1, &Msg::new().msg(1, &p).msg(2, &Msg::new().bytes(1, "attributes.SessionId"))).0);
    let got = messages(&mut presences);
    let last = got.last().unwrap();
    let presence = wire::bytes_field(wire::bytes_field(last, 1).unwrap().unwrap(), 1).unwrap().unwrap();
    assert_eq!(wire::varint_field(presence, 2).unwrap(), Some(1));
    let attr = wire::bytes_field(presence, 3).unwrap().unwrap();
    assert_eq!(wire::str_field(attr, 1).unwrap().as_deref(), Some("SessionId"));
    // The stream is paced by the server: client frames (an update, then
    // heartbeats {2: {}}) are never answered — an answer makes the client send another heartbeat at
    // once (the ~220 frames/s loop); the timer sends one KeepAliveResponse per social refresh.
    for _ in 0..5 {
        w.core.message(a.conn, ka, &Msg::new().msg(2, &Msg::new()).0);
    }
    assert!(messages(&mut acks).is_empty(), "no answer per client frame");
    w.advance(21.0);
    w.core.tick();
    let pings = messages(&mut acks);
    assert_eq!(pings.len(), 1, "one paced KeepAliveResponse per refresh");
    assert!(wire::bytes_field(&pings[0], 1).unwrap().is_some());
    // A goes away: offline (state 2) reaches B. A stays in B's friend list: the list names friends,
    // presence says who is online.
    w.core.connection_closed(a.conn);
    let got = messages(&mut presences);
    let presence = wire::bytes_field(wire::bytes_field(got.last().unwrap(), 1).unwrap().unwrap(), 1).unwrap().unwrap();
    assert_eq!(wire::varint_field(presence, 2).unwrap(), Some(2));
    let snap = messages(&mut friends);
    assert_eq!(wire::repeated_bytes(snap.last().unwrap(), 1).unwrap().len(), 1);
}

/// The game maps the FIRST SubscribeFriendUsers message onto its system friend list and never
/// reads another: that message must name friends that are not signed in yet
/// and friends connected with a token of an earlier sign-in, and it must wait for the roster.
#[test]
fn first_friend_users_message_names_friends_before_they_sign_in() {
    const FRIENDS: &str = "/nn.npln.friends.v1.Friends/SubscribeFriendUsers";
    const PRESENCES: &str = "/nn.npln.friends.v1.PresenceService/SubscribePresences";
    const KEEPALIVE: &str = "/nn.npln.friends.v1.PresenceService/KeepAlive";
    let parent = Msg::new().bytes(1, "tenants/current/users/current").into_bytes();
    let users_of = |m: &Vec<u8>| -> Vec<String> {
        wire::repeated_bytes(m, 1).unwrap().into_iter()
            .map(|g| wire::str_field(wire::bytes_field(g, 2).unwrap().unwrap(), 2).unwrap().unwrap()).collect()
    };
    let e = |name: &str, sid: &str, friends: &[&str]| lobby::RosterEntry {
        session_id: sid.into(), name: name.into(), alive: true, friends: friends.iter().map(|s| s.to_string()).collect() };
    let ana = format!("tenants/t-test/users/{}", lobby::users::ticket_user_id("ana"));

    // Roster mode (a lobby with roster_url): Bia signs in first, Ana holds a seat but her game
    // has not signed in yet.
    let w = world(Policy::default());
    w.core.roster(Vec::new());
    let b = sign_in(&w, &seat_ticket("Bia", "s-bia"));
    let signal = w.core.roster_signal();
    let (_, mut friends) = w.call(b.conn, FRIENDS, Some(&b.token), Some(&parent), true);
    // the roster sync is woken at once (the game's sign-in waits on this answer), not at its next round
    let woken = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap()
        .block_on(async { tokio::time::timeout(std::time::Duration::from_millis(100), signal.notified()).await.is_ok() });
    assert!(woken, "a waiting first answer wakes the roster sync");
    w.advance(1.0);
    assert!(messages(&mut friends).is_empty(), "nothing before the roster names Bia's friends");
    w.core.roster(vec![e("Bia", "s-bia", &["Ana"])]);
    let first = messages(&mut friends);
    assert_eq!(users_of(&first[0]), vec![ana.clone()], "Ana is listed before she signs in");
    // Ana signs in, creates a room and publishes it: Bia's presence stream carries the SessionId.
    let (_, mut presences) = w.call(b.conn, PRESENCES, Some(&b.token), Some(&parent), true);
    messages(&mut presences);
    let a = sign_in(&w, &seat_ticket("Ana", "s-ana"));
    w.core.roster(vec![e("Bia", "s-bia", &["Ana"]), e("Ana", "s-ana", &["Bia"])]);
    let (ka, _acks) = w.call(a.conn, KEEPALIVE, Some(&a.token), Some(&Msg::new().msg(3, &Msg::new().bytes(1, "tenants/current/users/current")).0), false);
    let p = Msg::new().bytes(1, format!("{}/presence", a.user))
        .msg(3, &Msg::new().bytes(1, "SessionId").msg(2, &Value::str("room-1").encode()));
    w.core.message(a.conn, ka, &Msg::new().msg(1, &Msg::new().msg(1, &p).msg(2, &Msg::new().bytes(1, "attributes.SessionId"))).0);
    let got = messages(&mut presences);
    let presence = wire::bytes_field(wire::bytes_field(got.last().unwrap(), 1).unwrap().unwrap(), 1).unwrap().unwrap();
    assert_eq!(wire::str_field(presence, 1).unwrap().unwrap(), format!("{ana}/presence"), "same user id as the friend user");
    assert_eq!(wire::varint_field(presence, 2).unwrap(), Some(1));
    // A roster that never names the caller: answered at the deadline.
    let c = sign_in(&w, &seat_ticket("Cid", "s-cid"));
    let (_, mut late) = w.call(c.conn, FRIENDS, Some(&c.token), Some(&parent), true);
    w.advance(19.0);
    assert!(messages(&mut late).is_empty());
    w.advance(2.0);
    assert!(!messages(&mut late).is_empty());

    // Development (no roster): a player whose connection carries the token of an earlier sign-in
    // (the lobby restarted) is listed too.
    let w = world(Policy::default());
    let a = sign_in(&w, &dev_ticket("Ana"));
    w.core.connection_closed(a.conn);
    let (_ka, _acks) = w.call(w.id(), KEEPALIVE, Some(&a.token), Some(&Msg::new().msg(3, &Msg::new().bytes(1, "tenants/current/users/current")).0), false);
    let b = sign_in(&w, &dev_ticket("Bia"));
    let (_, mut friends) = w.call(b.conn, FRIENDS, Some(&b.token), Some(&parent), true);
    assert_eq!(users_of(&messages(&mut friends)[0]), vec![ana]);
}

#[test]
fn roster_limits_friends_to_mutual_and_ends_dead_seats() {
    let w = world(Policy::default());
    let a = sign_in(&w, &dev_ticket("Ana"));
    let _b = sign_in(&w, &dev_ticket("Bia"));
    let _c = sign_in(&w, &dev_ticket("Cid"));
    let (_, mut friends) = w.call(a.conn, "/nn.npln.friends.v1.Friends/SubscribeFriendUsers", Some(&a.token),
        Some(&Msg::new().bytes(1, "tenants/current/users/current").0), true);
    let count = |m: &Vec<u8>| wire::repeated_bytes(m, 1).unwrap().len();
    assert_eq!(count(&messages(&mut friends)[0]), 2, "dev: everyone online");
    let e = |name: &str, friends: &[&str]| lobby::RosterEntry {
        session_id: format!("s-{name}"), name: name.into(), alive: true, friends: friends.iter().map(|s| s.to_string()).collect() };
    w.core.roster(vec![e("Ana", &["Bia"]), e("Bia", &["Ana"]), e("Cid", &[])]);
    let got = messages(&mut friends);
    let last = got.last().unwrap();
    assert_eq!(count(last), 1, "only the mutual friend");
    let fu = wire::bytes_field(wire::repeated_bytes(last, 1).unwrap()[0], 2).unwrap().unwrap();
    assert!(wire::str_field(fu, 2).unwrap().unwrap().ends_with(&lobby::users::ticket_user_id("bia")));
}

#[test]
fn room_id_scanning_and_sign_in_floods_are_rate_limited() {
    let w = world(Policy::default());
    let p = sign_in(&w, &dev_ticket("Eve"));
    let lookup = |id: u32| w.unary(p.conn, &format!("{GSS}GetGameSessionShortAlias"), Some(&p.token),
        &Msg::new().bytes(1, format!("tenants/current/GameSessionShortAliases/{id:06}")).0);
    let results: Vec<_> = (0..20).map(lookup).collect();
    assert!(results[..10].iter().all(|r| *r == Err(5)), "unknown ids: NOT_FOUND");
    assert!(results[10..].iter().all(|r| *r == Err(8)), "then RESOURCE_EXHAUSTED");
    w.advance(60.0);
    assert_eq!(lookup(1), Err(5), "refills over time");

    // Sign-in is limited per IP before any user exists.
    let body = Msg::new().bytes(1, "tenants/t").msg(3, &Msg::new().bytes(1, "dev")).into_bytes();
    let got: Vec<_> = (0..45).map(|_| w.unary(w.id(), SIGN_IN, None, &body).map(|_| ())).collect();
    assert!(got[..39].iter().all(|r| r.is_ok()), "a LAN party behind one address signs in");
    assert!(got.contains(&Err(8)));
}

/// A Player of the example game's build `build`.
fn build_player(build: &str) -> Msg {
    Msg::new().bytes(1, "tenants/current/users/current").msg(2, &Fields::new().with("build", Value::str(build)).encode())
}

#[test]
fn builds_never_meet() {
    let mut policy = Policy::default();
    policy.capacity.insert("race".into(), 2);
    let w = world(policy);
    let mut ps: Vec<Player> = ["ana", "bia", "caio", "duda"].iter().map(|n| sign_in(&w, &dev_ticket(n))).collect();
    for (i, p) in ps.iter_mut().enumerate() {
        search_with(&w, p, "race", &build_player(if i % 2 == 1 { "b2" } else { "b1" })).unwrap(); // b1, b2, b1, b2
    }
    // Only the builds that read it get the session's size in their assignment.
    let sized: Vec<bool> = ps.iter_mut().map(|p| {
        let out = drain(p.track.as_mut().unwrap());
        let msg = out.iter().find_map(|o| if let Out::Message(m) = o { Some(m.clone()) } else { None }).expect("full lobby assigns");
        let session = wire::bytes_field(&msg, 7).unwrap().unwrap().to_vec();
        p.ticket = wire::str_field(&session, 1).unwrap().unwrap();
        wire::varint_field(&session, 2).unwrap().is_some()
    }).collect();
    assert_eq!(sized, vec![false, true, false, true]);
    let s: Vec<&str> = ps.iter().map(|p| p.ticket.as_str()).collect();
    assert_eq!(s[0], s[2], "the two b1 players");
    assert_eq!(s[1], s[3], "the two b2 players");
    assert_ne!(s[0], s[1]);

    // Modes the game's rules do not run are refused.
    let mut e = sign_in(&w, &dev_ticket("enzo"));
    assert_eq!(search_with(&w, &mut e, "Closed24", &build_player("b2")), Err(9));

    // The services only newer games call answer empty/OK.
    for path in lobby::STUBS {
        assert_eq!(w.unary(e.conn, path, Some(&e.token), b""), Ok(Vec::new()), "{path}");
    }

    // Stored documents are the game's, for the caller's build.
    let bulk = Msg::new().bytes(2, "docs/Stored/x").into_bytes();
    let stored = |p: &Player| {
        let r = w.unary(p.conn, "/nn.npln.ugcstore.v1.Ugcstore/BulkGetDocuments", Some(&p.token), &bulk).unwrap();
        let doc = wire::bytes_field(&r, 1).unwrap().unwrap();
        Fields::decode(wire::bytes_field(doc, 2).unwrap().unwrap()).unwrap()
    };
    assert_eq!(stored(&ps[0]), Fields::new().with("format", Value::Int(1)));
    assert_eq!(stored(&ps[1]), Fields::new().with("format", Value::Int(2)));
}

#[test]
fn rooms_stay_with_their_build() {
    let w = world(Policy::default());
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let old = sign_in(&w, &dev_ticket("Bia"));
    let new = sign_in(&w, &dev_ticket("Caio"));
    // A host on build b2 creates a room and a Room ID.
    let session = Msg::new().msg(11, &Fields::new().with("title", Value::str("x")).encode());
    let ticket = Msg::new().bytes(2, "tenants/current/matchmakingConfigs/room").msg(3, &build_player("b2")).msg(6, &session);
    let reply = w.unary(host.conn, &format!("{GSS}CreateGameSessionCreationTicket"), Some(&host.token),
        &Msg::new().bytes(1, "tenants/current").msg(2, &ticket).0).unwrap();
    let ct = wire::str_field(&reply, 1).unwrap().unwrap();
    let (_, mut rx) = w.call(host.conn, &format!("{GSS}TrackGameSessionCreationTicket"), Some(&host.token), Some(&Msg::new().bytes(1, &ct).0), true);
    let out = drain(&mut rx);
    let Out::Message(created) = &out[0] else { panic!() };
    let gs_name = wire::str_field(wire::bytes_field(created, 6).unwrap().unwrap(), 1).unwrap().unwrap();
    join_session(&w, &mut host);
    let a = w.unary(host.gs_conn, &format!("{GSS}CreateGameSessionShortAlias"), Some(&host.token),
        &Msg::new().bytes(1, "tenants/current").msg(2, &Msg::new().bytes(2, &gs_name)).0).unwrap();
    let room_id = wire::str_field(&a, 1).unwrap().unwrap().rsplit('/').next().unwrap().to_owned();

    // The b1 player (known from its search) finds it by its Room ID, but the join (its own Player) is refused; a
    // player of an unknown build gets in.
    let mut o = old;
    search_with(&w, &mut o, "race", &build_player("b1")).unwrap();
    let lookup = Msg::new().bytes(1, format!("tenants/current/GameSessionShortAliases/{room_id}")).into_bytes();
    let found = w.unary(o.conn, &format!("{GSS}GetGameSessionShortAlias"), Some(&o.token), &lookup).expect("another build's room id answers");
    assert_eq!(wire::str_field(&found, 2).unwrap().as_deref(), Some(gs_name.as_str()));
    let join = |p: &Player, build: &str| {
        w.unary(p.conn, &format!("{GSS}JoinGameSession"), Some(&p.token),
            &Msg::new().bytes(1, &gs_name).msg(3, &build_player(build)).into_bytes())
    };
    assert_eq!(join(&o, "b1"), Err(5), "the join refuses the other build");
    let batch = Msg::new().bytes(2, &gs_name).into_bytes();
    let listed = |p: &Player| wire::repeated_bytes(&w.unary(p.conn, &format!("{GSS}BatchGetGameSessions"), Some(&p.token), &batch).unwrap(), 1).unwrap().len();
    assert_eq!(listed(&o), 0, "a friend's other-build room is hidden");
    assert!(w.unary(new.conn, &format!("{GSS}GetGameSessionShortAlias"), Some(&new.token), &lookup).is_ok(), "unknown build: allowed");
    assert!(join(&new, "b2").is_ok());
    assert_eq!(listed(&new), 1);

    // The b1 game closes and the same player starts a b2 game: its old build is forgotten, the room is listed and
    // the join with the b2 Player gets in.
    w.core.connection_closed(o.conn);
    let o = sign_in(&w, &dev_ticket("Bia"));
    assert_eq!(listed(&o), 1, "the build of a game that went away is not held against the next one");
    assert!(join(&o, "b2").is_ok());
}

/// A user whose last session stream ends forgets its build too (its game may be gone before the connection is).
#[test]
fn the_build_of_a_finished_session_is_forgotten() {
    let w = world(Policy::default());
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let mut o = sign_in(&w, &dev_ticket("Bia"));
    let session = Msg::new().msg(11, &Fields::new().with("title", Value::str("x")).encode());
    let room = |p: &Player, build: &str| {
        let ticket = Msg::new().bytes(2, "tenants/current/matchmakingConfigs/room").msg(3, &build_player(build)).msg(6, &session);
        let reply = w.unary(p.conn, &format!("{GSS}CreateGameSessionCreationTicket"), Some(&p.token), &Msg::new().bytes(1, "tenants/current").msg(2, &ticket).0).unwrap();
        let ct = wire::str_field(&reply, 1).unwrap().unwrap();
        let (_, mut rx) = w.call(p.conn, &format!("{GSS}TrackGameSessionCreationTicket"), Some(&p.token), Some(&Msg::new().bytes(1, &ct).0), true);
        let Out::Message(created) = &drain(&mut rx)[0] else { panic!() };
        wire::str_field(wire::bytes_field(created, 6).unwrap().unwrap(), 1).unwrap().unwrap()
    };
    let b2_room = room(&host, "b2");
    join_session(&w, &mut host);
    // Bia plays a b1 room of her own: the b2 room is hidden from her.
    room(&o, "b1");
    join_session(&w, &mut o);
    let batch = Msg::new().bytes(2, &b2_room).into_bytes();
    let listed = |p: &Player| wire::repeated_bytes(&w.unary(p.conn, &format!("{GSS}BatchGetGameSessions"), Some(&p.token), &batch).unwrap(), 1).unwrap().len();
    assert_eq!(listed(&o), 0);
    // Her session ends (the stream half-closes): the build is no longer hers.
    let (sid, _) = o.kus.take().unwrap();
    w.core.half_closed(o.gs_conn, sid);
    assert_eq!(listed(&o), 1);
}

/// The game refreshes its NPLN token before it expires, on a new connection, and
/// aborts unless the answer's Token.user parses as "tenants/<t>/users/<u>".
#[test]
fn token_refresh_answers_a_token_for_the_same_user() {
    let w = world(Policy::default());
    let conn = w.id();
    let body = Msg::new().bytes(1, "tenants/t-test").msg(3, &Msg::new().bytes(1, dev_ticket("Ana"))).into_bytes();
    let reply = w.unary(conn, SIGN_IN, None, &body).unwrap();
    let token = wire::bytes_field(&reply, 2).unwrap().unwrap();
    let user = wire::str_field(token, 1).unwrap().unwrap();
    let refresh = wire::str_field(token, 3).unwrap().unwrap();
    assert!(!refresh.starts_with("npln-local-refresh-token"), "the refresh token proves the user");

    // 58 minutes later, a new connection, no bearer, the refresh token in the request.
    w.advance(58.0 * 60.0);
    let req = Msg::new().bytes(1, &user).bytes(2, &refresh).into_bytes();
    let reply = w.unary(w.id(), REFRESH, None, &req).expect("refreshed");
    let t = wire::bytes_field(&reply, 2).unwrap().expect("a Token in field 2");
    assert_eq!(wire::bytes_field(&reply, 1).unwrap(), Some(t), "and the same in field 1");
    assert_eq!(wire::str_field(t, 1).unwrap().unwrap(), user, "Token.user = tenants/<t>/users/<u>");
    let access = wire::str_field(t, 2).unwrap().unwrap();
    assert!(!access.is_empty() && !wire::str_field(t, 3).unwrap().unwrap().is_empty());

    // The new access token works as a bearer: a refresh proven by it alone.
    let reply = w.unary(w.id(), REFRESH, Some(&access), &[]).expect("bearer refresh");
    assert_eq!(wire::str_field(wire::bytes_field(&reply, 2).unwrap().unwrap(), 1).unwrap().unwrap(), user);

    // No proof, the old guessable token, or a forged one: refused, never an empty OK.
    assert_eq!(w.unary(w.id(), REFRESH, None, &[]), Err(16));
    let old = Msg::new().bytes(2, "npln-local-refresh-token-1").into_bytes();
    assert_eq!(w.unary(w.id(), REFRESH, None, &old), Err(16));
    let forged = Msg::new().bytes(2, format!("{refresh}x")).into_bytes();
    assert_eq!(w.unary(w.id(), REFRESH, None, &forged), Err(16));
}

#[test]
fn issue_token_answers_the_tickets_own_user_only() {
    let w = World::with_config(CoreConfig { token_ttl_secs: 120, ..CoreConfig::default() });
    let a = sign_in(&w, &dev_ticket("Ana"));
    let b = sign_in(&w, &dev_ticket("Bia"));
    let ask = |user: &str, ticket: &str| Msg::new().bytes(1, user).msg(2, &Msg::new().bytes(1, ticket)).into_bytes();

    // A new connection, no bearer: the Token is in field 1, with all four of its fields.
    let reply = w.unary(w.id(), ISSUE_TOKEN, None, &ask(&a.user, &dev_ticket("Ana"))).expect("issued");
    assert_eq!(wire::bytes_field(&reply, 2).unwrap(), None);
    let t = wire::bytes_field(&reply, 1).unwrap().expect("a Token in field 1");
    assert_eq!(wire::str_field(t, 1).unwrap().unwrap(), a.user);
    assert!(!wire::str_field(t, 3).unwrap().unwrap().is_empty());
    assert_eq!(wire::varint_field(wire::bytes_field(t, 4).unwrap().unwrap(), 1).unwrap(), Some(120));
    let access = wire::str_field(t, 2).unwrap().unwrap();
    w.unary(w.id(), REFRESH, Some(&access), &[]).expect("the new token is a bearer");

    // Another player's ticket, no credential, no full user name: refused, never an empty OK.
    assert_eq!(w.unary(w.id(), ISSUE_TOKEN, None, &ask(&b.user, &dev_ticket("Ana"))), Err(7));
    assert_eq!(w.unary(w.id(), ISSUE_TOKEN, None, &Msg::new().bytes(1, &a.user).0), Err(3));
    assert_eq!(w.unary(w.id(), ISSUE_TOKEN, None, &ask("current", &dev_ticket("Ana"))), Err(3));

    // Where tickets are required, one that doesn't verify is refused as at sign-in.
    let w = World::with_config(CoreConfig { require_ticket: true, ..CoreConfig::default() });
    assert_eq!(w.unary(w.id(), ISSUE_TOKEN, None, &ask(&a.user, &dev_ticket("Ana"))), Err(16));
}

#[test]
fn known_empty_calls_stay_ok_and_unknown_ones_are_unimplemented() {
    let w = world(Policy::default());
    let p = sign_in(&w, &dev_ticket("Bia"));
    assert_eq!(w.unary(p.conn, "/nn.npln.friends.v1.Friends/ActivateUser", Some(&p.token), &[]), Ok(Vec::new()));
    assert_eq!(w.unary(p.conn, "/nn.npln.auth.v1.Auth/ValidateToken", Some(&p.token), &[]), Ok(Vec::new()));
    assert_eq!(w.unary(p.conn, "/nn.npln.auth.v1.Auth/RefreshAnonymousUserToken", Some(&p.token), &[]), Err(12));
}

const DELEGATION: &str = "/nn.npln.matchmaking.v1.GameSessionService/IssueUserDelegationToken";
/// A follower's IssueUserDelegationToken: request {1 parent, 2 user, 3 user, 5 packed actions}.
fn delegate(w: &World, follower: &Player, leader_user: &str) -> Vec<u8> {
    let body = Msg::new()
        .bytes(1, "tenants/current")
        .bytes(2, &follower.user)
        .bytes(3, leader_user)
        .bytes(5, [1u8])
        .into_bytes();
    w.unary(follower.conn, DELEGATION, Some(&follower.token), &body).expect("delegation answered")
}

#[test]
fn delegation_reply_has_the_shape_the_game_parses() {
    let w = world(Policy::default());
    let ana = sign_in(&w, &dev_ticket("Ana"));
    let bia = sign_in(&w, &dev_ticket("Bia"));
    let reply = delegate(&w, &bia, &ana.user);
    let t = wire::bytes_field(&reply, 1).unwrap().expect("1: UserDelegationToken");
    assert_eq!(wire::str_field(t, 1).unwrap().as_deref(), Some(bia.user.as_str()), "echo of request 2");
    assert_eq!(wire::str_field(t, 2).unwrap().as_deref(), Some(ana.user.as_str()), "echo of request 3");
    assert_eq!(wire::bytes_field(t, 4).unwrap(), Some(&[1u8][..]), "packed actions [1]");
    assert!(wire::str_field(t, 5).unwrap().unwrap().starts_with("npln-delegation-"));
    let d = wire::bytes_field(t, 6).unwrap().unwrap();
    assert_eq!(wire::varint_field(d, 1).unwrap(), Some(12 * 3600));
    // A malformed user resource is never echoed (the game aborts on one).
    let body = Msg::new().bytes(2, "nonsense").bytes(3, &ana.user).into_bytes();
    let reply = w.unary(bia.conn, DELEGATION, Some(&bia.token), &body).unwrap();
    let t = wire::bytes_field(&reply, 1).unwrap().unwrap();
    assert_eq!(wire::str_field(t, 1).unwrap(), None);
    // Not signed in: refused, never an empty OK.
    assert_eq!(w.unary(w.id(), DELEGATION, None, &body), Err(16));
}

fn lobby_name(p: &mut Player) -> String {
    assignment(p).expect("assigned").0
}

#[test]
fn a_follower_lands_in_its_leaders_lobby_and_follows_it_to_the_next() {
    let mut policy = Policy::default();
    policy.min_start = 1;
    policy.gather_secs = 0.0;
    policy.join_window_secs = 600.0;
    let w = world(policy);
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let mut bia = sign_in(&w, &dev_ticket("Bia"));
    let token = delegation_token(&w, &bia, &ana.user); // Bia follows Ana, who agrees: her search carries the token
    search_carrying(&w, &mut ana, "race", &token);
    let first = lobby_name(&mut ana);
    search(&w, &mut bia, "race");
    assert_eq!(lobby_name(&mut bia), first, "the follower joins the leader's lobby");

    // The leader moves on: a new search ends the old seat; the follower follows to the new lobby.
    w.advance(1.0);
    search(&w, &mut ana, "versus");
    let second = lobby_name(&mut ana);
    assert_ne!(second, first);
    search(&w, &mut bia, "versus");
    assert_eq!(lobby_name(&mut bia), second, "the follower follows the leader");
}

/// Every member's team as `p` reads it in the member collection.
fn teams_seen(w: &World, p: &mut Player) -> std::collections::BTreeMap<String, Option<String>> {
    let got = send_frame(w, p, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us")));
    let text = |f: &Fields, k: &str| f.get(k).and_then(Value::as_str).map(str::to_owned);
    changes(&got).iter().map(|c| (text(&c.3, "uid").unwrap(), text(&c.3, "tn"))).collect()
}

#[test]
fn teams_keep_parties_together_and_never_change() {
    let w = world(Policy { join_window_secs: 60.0, ..Policy::default() });
    let [mut a, mut b, mut c, mut d] = ["ana", "bia", "cris", "dan"].map(|n| sign_in(&w, &dev_ticket(n)));
    delegate(&w, &c, &a.user); // Cris follows Ana, and searches after Bia
    for p in [&mut a, &mut b, &mut c] {
        search(&w, p, "teams");
    }
    w.advance(11.0);
    let own = |got: Vec<Vec<u8>>| changes(&got)[0].3.get("tn").and_then(Value::as_str).map(str::to_owned);
    let red = Some("red".to_owned());
    let blue = Some("blue".to_owned());
    assert_eq!(own(join_session(&w, &mut a)), red);
    assert_eq!(own(join_session(&w, &mut b)), blue);
    assert_eq!(own(join_session(&w, &mut c)), red, "her party's, whatever the order they searched in");
    let mut want = std::collections::BTreeMap::from([(a.uid.clone(), red.clone()), (b.uid.clone(), blue.clone()), (c.uid.clone(), red)]);
    assert_eq!(teams_seen(&w, &mut a), want);
    assert_eq!(teams_seen(&w, &mut b), want, "everyone reads the same");

    // A late join takes the smaller side, is announced with it, and moves nobody.
    search(&w, &mut d, "teams");
    let pushed = changes(&pushes(&mut a));
    assert!(pushed.iter().any(|c| c.3.get("uid").and_then(Value::as_str) == Some(&d.uid) && c.3.get("tn").and_then(Value::as_str) == Some("blue")));
    want.insert(d.uid.clone(), blue);
    join_session(&w, &mut d);
    assert_eq!(teams_seen(&w, &mut d), want);
}

/// Where a party is a main session its members keep while they search, that session is the party: not the bond an
/// invitation made, which outlives it.
#[test]
fn a_party_is_who_shares_the_main_session_now() {
    let w = world(Policy::default());
    let [mut a, mut b, mut c] = ["ana", "bia", "cris"].map(|n| sign_in(&w, &dev_ticket(n)));
    let (party, _) = create_room(&w, &a, "party");
    create_room(&w, &b, "party");
    create_room(&w, &c, "party");
    delegate(&w, &b, &a.user); // Bia accepts Ana's invitation and joins her party
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    w.unary(b.conn, &format!("{GSS}JoinGameSession"), Some(&b.token), &Msg::new().bytes(1, &party).msg(3, &player).0).unwrap();
    // Each searcher's team, in the order they search.
    let teams = |players: &mut [&mut Player]| -> Vec<String> {
        for p in players.iter_mut() {
            search(&w, p, "side-teams");
        }
        w.advance(11.0);
        players
            .iter_mut()
            .map(|p| {
                assignment(p).expect("assigned");
                let (_, _, _, mut rx) = open_gamesync(&w, p);
                changes(&messages(&mut rx))[0].3.get("tn").and_then(Value::as_str).unwrap().to_owned()
            })
            .collect()
    };
    assert_eq!(teams(&mut [&mut a, &mut c, &mut b]), ["red", "blue", "red"], "Ana and Bia together, Cris against them");
    // Bia goes back to a party of her own; the bond is still there. Both search alone and meet: on opposite sides.
    create_room(&w, &b, "party");
    assert_eq!(teams(&mut [&mut a, &mut b]), ["red", "blue"]);
}

#[test]
fn a_party_meets_in_the_lobby_one_of_it_searches_in() {
    let mut policy = Policy { min_start: 1, gather_secs: 0.0, join_window_secs: 600.0, ..Policy::default() };
    policy.capacity.insert("side".into(), 3);
    let w = world(policy);
    let [mut a, mut b, mut c, mut d, mut e, mut f] = ["ana", "bia", "cris", "dan", "eva", "fay"].map(|n| sign_in(&w, &dev_ticket(n)));
    let (party, _) = create_room(&w, &a, "party");
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    w.unary(b.conn, &format!("{GSS}JoinGameSession"), Some(&b.token), &Msg::new().bytes(1, &party).msg(3, &player).0).unwrap();
    // Ana's lobby fills up, the next two open another; then Ana is alone in hers, and the other is the fuller.
    for p in [&mut a, &mut c, &mut d, &mut e, &mut f] {
        search(&w, p, "side");
    }
    let (ana_s, eva_s) = (lobby_name(&mut a), lobby_name(&mut e));
    assert_ne!(ana_s, eva_s);
    search(&w, &mut c, "race");
    search(&w, &mut d, "race");
    search(&w, &mut b, "side");
    assert_eq!(lobby_name(&mut b), ana_s, "beside her party, not in the fuller lobby");
}

#[test]
fn a_game_without_teams_sends_no_team() {
    let w = world(Policy::default());
    let [mut a, mut b] = ["ana", "bia"].map(|n| sign_in(&w, &dev_ticket(n)));
    search(&w, &mut a, "versus");
    search(&w, &mut b, "versus");
    w.advance(11.0);
    assert_eq!(changes(&join_session(&w, &mut a))[0].3.get("tn"), None);
    assert!(teams_seen(&w, &mut a).values().all(Option::is_none));
}

#[test]
fn a_leaders_ticket_with_the_token_binds_the_follower() {
    let mut policy = Policy::default();
    policy.min_start = 1;
    policy.gather_secs = 0.0;
    policy.join_window_secs = 600.0;
    let w = world(policy);
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let mut bia = sign_in(&w, &dev_ticket("Bia"));
    // A delegation that names no leader binds nobody yet...
    let body = Msg::new().bytes(2, "tenants/current/users/current").bytes(5, [1u8]).into_bytes();
    let reply = w.unary(bia.conn, DELEGATION, Some(&bia.token), &body).unwrap();
    let token = wire::str_field(wire::bytes_field(&reply, 1).unwrap().unwrap(), 5).unwrap().unwrap();
    // ...until the leader's ticket carries it (CreateMatchmakingTicket field 3).
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, "tenants/current/matchmakingConfigs/race").msg(4, &player))
        .bytes(3, &token)
        .into_bytes();
    let reply = w.unary(ana.conn, CREATE, Some(&ana.token), &body).unwrap();
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    ana.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    let (_, rx) = w.call(ana.conn, TRACK, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.ticket).into_bytes()), true);
    ana.track = Some(rx);
    let first = lobby_name(&mut ana);
    search(&w, &mut bia, "race");
    assert_eq!(lobby_name(&mut bia), first);
}

/// The delegation token `follower` gets for that leader.
fn delegation_token(w: &World, follower: &Player, leader_user: &str) -> String {
    wire::str_field(wire::bytes_field(&delegate(w, follower, leader_user), 1).unwrap().unwrap(), 5).unwrap().unwrap()
}

/// Two players in one "party" room; Bia gave Ana her delegation token.
fn party_of_two(w: &World) -> (Player, Player, String) {
    let [a, b] = ["ana", "bia"].map(|n| sign_in(w, &dev_ticket(n)));
    let (party, _) = create_room(w, &a, "party");
    let token = delegation_token(w, &b, &a.user);
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    w.unary(b.conn, &format!("{GSS}JoinGameSession"), Some(&b.token), &Msg::new().bytes(1, &party).msg(3, &player).0).unwrap();
    (a, b, token)
}

/// The leader's ticket with a second Player that names `with`; both get its name, nobody tracks yet.
fn party_ticket(w: &World, lead: &mut Player, with: &mut Player, mode: &str, token: &str) {
    let player = |user: &str| Msg::new().bytes(1, user).bytes(2, "attrs");
    let ticket = Msg::new().bytes(2, format!("tenants/current/matchmakingConfigs/{mode}"))
        .msg(4, &player("tenants/current/users/current")).msg(4, &player(&with.user));
    let reply = w.unary(lead.conn, CREATE, Some(&lead.token), &Msg::new().msg(2, &ticket).bytes(3, token).0).unwrap();
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    lead.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    with.ticket = lead.ticket.clone();
}

fn track(w: &World, p: &mut Player) {
    p.track = Some(w.call(p.conn, TRACK, Some(&p.token), Some(&Msg::new().bytes(1, &p.ticket).0), true).1);
}

#[test]
fn a_leaders_ticket_seats_its_companion_beside_it() {
    for companion_first in [false, true] {
        let w = world(Policy::default());
        let (mut a, mut b, token) = party_of_two(&w);
        let mut c = sign_in(&w, &dev_ticket("cris"));
        party_ticket(&w, &mut a, &mut b, "side-teams", &token);
        // Nobody else may track it.
        c.ticket = a.ticket.clone();
        track(&w, &mut c);
        assert!(matches!(drain(c.track.as_mut().unwrap())[..], [Out::End { grpc_status: 5, .. }]));
        if companion_first {
            track(&w, &mut b);
            track(&w, &mut a);
        } else {
            track(&w, &mut a);
            track(&w, &mut b);
        }
        search(&w, &mut c, "side-teams");
        w.advance(11.0);
        let (session, members) = assignment(&mut a).expect("assigned");
        assert_eq!(members, [a.user.clone(), b.user.clone(), c.user.clone()]);
        assert_eq!(assignment(&mut b), Some((session.clone(), members.clone())));
        assert_eq!(assignment(&mut c), Some((session, members)));
        // A seat, a number and a team of its own; the party's main session is still there.
        let mut seen = Vec::new();
        for p in [&a, &b, &c] {
            let (_, _, _, mut rx) = open_gamesync(&w, p);
            let us = changes(&messages(&mut rx))[0].3.clone();
            seen.push((us.get("ussid").and_then(Value::as_int).unwrap(), us.get("tn").and_then(Value::as_str).unwrap().to_owned()));
        }
        assert_eq!([&seen[0].1, &seen[1].1, &seen[2].1], ["red", "red", "blue"]);
        assert_ne!(seen[0].0, seen[1].0);
        assert_eq!((w.core.counts()["party"].players, w.core.counts()["side-teams"].players), (2, 3));
    }
}

#[test]
fn a_companion_that_tracks_late_gets_its_assignment_then() {
    let w = world(Policy::default());
    let (mut a, mut b, token) = party_of_two(&w);
    party_ticket(&w, &mut a, &mut b, "side", &token);
    track(&w, &mut a);
    w.advance(11.0);
    let got = assignment(&mut a).expect("assigned");
    track(&w, &mut b);
    assert_eq!(assignment(&mut b), Some(got));
}

#[test]
fn the_end_of_a_party_search_reaches_everyone_in_it() {
    let cancelled = |p: &mut Player| matches!(&drain(p.track.as_mut().unwrap())[..], [Out::Message(m), Out::End { grpc_status: 0, .. }]
        if wire::varint_field(m, 5).unwrap() == Some(6) && wire::str_field(m, 1).unwrap().unwrap().ends_with(p.ticket.rsplit('/').next().unwrap()));
    let gone = |w: &World| !w.core.counts().contains_key("side") && w.core.counts()["party"].players == 2;

    // Cancelled by either of them, not by anyone else.
    for by_leader in [true, false] {
        let w = world(Policy::default());
        let (mut a, mut b, token) = party_of_two(&w);
        let c = sign_in(&w, &dev_ticket("cris"));
        party_ticket(&w, &mut a, &mut b, "side", &token);
        track(&w, &mut a);
        track(&w, &mut b);
        let name = Msg::new().bytes(1, &a.ticket).0;
        w.unary(c.conn, CANCEL, Some(&c.token), &name).unwrap();
        assert_eq!(w.core.counts()["side"].players, 2);
        let by = if by_leader { &a } else { &b };
        w.unary(by.conn, CANCEL, Some(&by.token), &name).unwrap();
        assert!(cancelled(&mut a) && cancelled(&mut b) && gone(&w));
    }

    // The leader's stream is lost: the companion's search ends. The companion's is lost: the leader goes on alone.
    let w = world(Policy::default());
    let (mut a, mut b, token) = party_of_two(&w);
    party_ticket(&w, &mut a, &mut b, "side", &token);
    let body = Msg::new().bytes(1, &a.ticket).0;
    let (stream, _rx) = w.call(a.conn, TRACK, Some(&a.token), Some(&body), true);
    track(&w, &mut b);
    w.core.reset(a.conn, stream);
    w.advance(1.0);
    assert!(cancelled(&mut b) && gone(&w));
    party_ticket(&w, &mut a, &mut b, "side", &token);
    track(&w, &mut a);
    let body = Msg::new().bytes(1, &b.ticket).0;
    let (stream, _rx) = w.call(b.conn, TRACK, Some(&b.token), Some(&body), true);
    w.core.reset(b.conn, stream);
    assert_eq!(w.core.counts()["side"].players, 1);
    assert!(drain(a.track.as_mut().unwrap()).is_empty());

    // The leader is banned while they search.
    let w = world(Policy::default());
    let (mut a, mut b, token) = party_of_two(&w);
    party_ticket(&w, &mut a, &mut b, "side", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    w.core.set_bans(&["ana".into()], &[]);
    assert!(cancelled(&mut b) && !w.core.counts().contains_key("side"));
}

#[test]
fn a_ticket_seats_nobody_who_did_not_agree() {
    let w = world(Policy::default());
    let (mut a, mut b, token) = party_of_two(&w);
    let mut c = sign_in(&w, &dev_ticket("cris"));
    let refused = |a: &mut Player, b: &mut Player, token: &str, why: &str| {
        party_ticket(&w, a, b, "side", token);
        track(&w, b);
        assert!(matches!(drain(b.track.as_mut().unwrap())[..], [Out::End { grpc_status: 5, .. }]), "{why}");
        w.unary(a.conn, CANCEL, Some(&a.token), &Msg::new().bytes(1, &a.ticket).0).unwrap();
    };
    refused(&mut a, &mut b, "made-up", "no token of ours");
    refused(&mut a, &mut c, &token, "another player's token");
    refused(&mut c, &mut b, &token, "a token given to someone else");
    let hers = delegation_token(&w, &c, &a.user);
    refused(&mut a, &mut c, &hers, "not in the party");
    create_room(&w, &b, "party");
    refused(&mut a, &mut b, &token, "left the party");
}

/// Search in `mode` with `strings` in the ticket's game-supplied list (CreateMatchmakingTicket field 3), and track it.
fn search_carrying(w: &World, p: &mut Player, mode: &str, token: &str) {
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, format!("tenants/current/matchmakingConfigs/{mode}")).msg(4, &player))
        .bytes(3, token)
        .into_bytes();
    let reply = w.unary(p.conn, CREATE, Some(&p.token), &body).unwrap();
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    p.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    track(w, p);
}

/// Ana alone in her "race" lobby, Eva and Fay in the fuller one: where Bia's search lands says whether she follows Ana.
/// `ana_carries`: the token Ana's search carries.
fn race_lobbies(w: &World, ana_carries: Option<&str>) -> (Player, String, String) {
    let [mut a, mut c, mut d, mut e, mut f] = ["ana", "cris", "dan", "eva", "fay"].map(|n| sign_in(w, &dev_ticket(n)));
    match ana_carries {
        Some(token) => search_carrying(w, &mut a, "race", token),
        None => search(w, &mut a, "race"),
    }
    for p in [&mut c, &mut d, &mut e, &mut f] {
        search(w, p, "race");
    }
    let (ana_s, eva_s) = (lobby_name(&mut a), lobby_name(&mut e));
    assert_ne!(ana_s, eva_s);
    search(w, &mut c, "versus");
    search(w, &mut d, "versus");
    (a, ana_s, eva_s)
}

fn race_policy() -> Policy {
    let mut policy = Policy { min_start: 1, gather_secs: 0.0, join_window_secs: 600.0, ..Policy::default() };
    policy.capacity.insert("race".into(), 3);
    policy
}

#[test]
fn naming_a_leader_binds_nobody_without_the_leaders_consent() {
    // Without a group, Bia's search takes the fuller lobby.
    let w = world(race_policy());
    let mut bia = sign_in(&w, &dev_ticket("bia"));
    let ana_user = format!("tenants/current/users/{}", lobby::users::ticket_user_id("ana"));
    delegation_token(&w, &bia, &ana_user); // Bia names Ana; Ana never presents the token
    write(&w, &bia, "docs/Party/2", Fields::new().with("leader", Value::str(&ana_user)), None);
    let (_ana, ana_s, eva_s) = race_lobbies(&w, None);
    search(&w, &mut bia, "race");
    let got = lobby_name(&mut bia);
    assert_eq!(got, eva_s, "not bound to Ana");
    assert_ne!(got, ana_s);

    // Ana's search carries Bia's token: Bia joins her.
    let w = world(race_policy());
    let mut bia = sign_in(&w, &dev_ticket("bia"));
    let token = delegation_token(&w, &bia, &ana_user);
    let (_ana, ana_s, _) = race_lobbies(&w, Some(&token));
    search(&w, &mut bia, "race");
    assert_eq!(lobby_name(&mut bia), ana_s, "bound by the leader's ticket");

    // A token that names Ana, presented by Cris: refused, Bia follows nobody.
    let w = world(race_policy());
    let (mut bia, mut cris) = (sign_in(&w, &dev_ticket("bia")), sign_in(&w, &dev_ticket("cris2")));
    let token = delegation_token(&w, &bia, &ana_user);
    search_carrying(&w, &mut cris, "versus", &token);
    let cris_s = lobby_name(&mut cris);
    let (_ana, _, eva_s) = race_lobbies(&w, None);
    search(&w, &mut bia, "race");
    let got = lobby_name(&mut bia);
    assert_eq!(got, eva_s);
    assert_ne!(got, cris_s);
}

#[test]
fn a_document_of_the_game_binds_and_unbinds_a_group() {
    let w = world(race_policy());
    let mut bia = sign_in(&w, &dev_ticket("bia"));
    let ana_user = format!("tenants/current/users/{}", lobby::users::ticket_user_id("ana"));
    let token = delegation_token(&w, &bia, &ana_user);
    let (_ana, ana_s, eva_s) = race_lobbies(&w, Some(&token)); // Ana agreed: her search carried Bia's token
    // No leader any more: the group is over (placement is normal again: the fuller lobby).
    write(&w, &bia, "docs/Party/2", Fields::new().with("leader", Value::str("")), None);
    search(&w, &mut bia, "race");
    assert_eq!(lobby_name(&mut bia), eva_s);
    // Bia's document names Ana again: Ana's consent still stands, they are a group again.
    write(&w, &bia, "docs/Party/2", Fields::new().with("leader", Value::str(&ana_user)), None);
    search(&w, &mut bia, "race");
    assert_eq!(lobby_name(&mut bia), ana_s);
}

// ---- deferments ------------------------------------------------------------------------------

use lobby::limits::caps;

/// One Update write of a WriteDocumentsRequest.
fn update(name: &str, fields: &Fields) -> Msg {
    Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().bytes(1, name).msg(2, &fields.encode())))
}

/// `p` registers the deferment `name`: `writes` run when its seat ends.
fn defer(w: &World, p: &Player, name: &str, writes: &[Msg]) {
    let def = writes.iter().fold(Msg::new().bytes(1, format!("userSessions/current/deferments/{name}")), |m, wr| m.msg(2, wr));
    let body = Msg::new().msg(2, &Msg::new().msg(1, &Msg::new().msg(1, &def))).into_bytes();
    w.unary(p.gs_conn, WRITE, Some(&p.token), &body).unwrap();
}

/// Ana and Bia matched and in their session; Bia's seat ends.
fn bia_leaves_after(setup: impl FnOnce(&World, &Player, &Player)) -> (World, Player) {
    let w = world(Policy::default());
    let [mut a, mut b] = ["ana", "bia"].map(|n| sign_in(&w, &dev_ticket(n)));
    search(&w, &mut a, "versus");
    search(&w, &mut b, "versus");
    w.advance(11.0);
    join_session(&w, &mut a);
    join_session(&w, &mut b);
    setup(&w, &a, &b);
    let (sid, _) = b.kus.take().unwrap();
    w.core.half_closed(b.gs_conn, sid);
    w.advance(6.0);
    assert_eq!(w.core.counts()["versus"].players, 1, "Bia's seat ended");
    (w, a)
}

#[test]
fn a_deferred_document_over_the_size_cap_is_dropped() {
    let big = Fields::new().with("blob", Value::Bytes(vec![7; caps::DOC_BYTES]));
    let small = Fields::new().with("left", Value::Int(1));
    let (w, a) = bia_leaves_after(|w, _, b| {
        defer(w, b, "Leave/2", &[update("docs/Big/2", &big), update("docs/Small/2", &small)]);
    });
    assert_eq!(get(&w, &a, "docs/Big/2"), None, "too big: dropped when registered");
    assert_eq!(get(&w, &a, "docs/Small/2"), Some(small), "the rest of the deferment runs");
}

#[test]
fn a_deferred_new_document_in_a_full_lobby_is_skipped() {
    let one = |n: i64| Fields::new().with("n", Value::Int(n));
    let (w, a) = bia_leaves_after(|w, a, b| {
        for chunk in (0..=caps::DOCS_PER_LOBBY as i64).collect::<Vec<_>>().chunks(caps::WRITES_PER_REQUEST) {
            let body = chunk.iter().fold(Msg::new(), |m, i| m.msg(1, &update(&format!("docs/Fill/{i}"), &one(*i))));
            w.unary(a.gs_conn, WRITE, Some(&a.token), &body.into_bytes()).unwrap();
        }
        assert!(get(w, a, &format!("docs/Fill/{}", caps::DOCS_PER_LOBBY)).is_none(), "the lobby is full");
        defer(w, b, "Leave/2", &[update("docs/Gone/2", &one(1)), update("docs/Fill/0", &one(-1))]);
    });
    assert_eq!(get(&w, &a, "docs/Gone/2"), None, "a new document: skipped");
    assert_eq!(get(&w, &a, "docs/Fill/0"), Some(one(-1)), "an existing one is still updated");
}

// ---- bans for name spoofing ------------------------------------------------------------------

const BANNED: u32 = lobby::code::PERMISSION_DENIED;

fn name_field(name: &str) -> Fields {
    Fields::new().with("name", Value::str(name)).with("badge", Value::Bytes(vec![7; 8]))
}

/// Two players matched and in their session, both listening to the member list and Profile.
fn matched(w: &World, a: &mut Player, b: &mut Player) -> (i64, i64) {
    search(w, a, "versus");
    search(w, b, "versus");
    w.advance(11.0);
    assignment(a).expect("assigned");
    assignment(b).expect("assigned");
    let (ua, ub) = (ussid_of(&join_session(w, a)), ussid_of(&join_session(w, b)));
    for p in [a, b] {
        send_frame(w, p, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us")));
        send_frame(w, p, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(4, true, "docs/Profile")));
    }
    (ua, ub)
}

#[test]
fn with_bans_off_a_claimed_name_is_only_logged_and_replaced() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, spoof_kick: false, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");
    pushes(&mut ana);
    try_write(&w, &bia, &ps, name_field("Ana")).expect("not refused");
    try_write(&w, &bia, &ps, name_field("Local")).expect("not refused");
    assert!(w.core.pending_bans().is_empty(), "nothing for the seat server");
    assert_eq!(get(&w, &ana, &ps).unwrap().get("name").and_then(Value::as_str), Some("Bia"), "others still see the ticket's name");
    let c = changes(&pushes(&mut ana));
    assert!(c.iter().all(|c| c.1 != ChangeKind::Removed as u64), "nobody leaves: {c:?}");
    assert_eq!(w.core.counts()["versus"].players, 2);
    assert!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).is_ok(), "name and address still sign in");
}

#[test]
fn with_bans_off_a_claimed_name_kicks_the_player_at_once_without_a_ban() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");
    pushes(&mut ana);
    try_write(&w, &bia, &ps, name_field("Bia")).expect("its own name is fine");
    assert_eq!(try_write(&w, &bia, &ps, name_field("Ana")), Err(BANNED), "another name: refused");
    let c = changes(&pushes(&mut ana));
    assert!(c.iter().any(|c| c.1 == ChangeKind::Removed as u64 && c.2 == format!("docs/__us/{ussid_b}")), "kicked out of the match: {c:?}");
    assert_eq!(w.core.counts()["versus"].players, 1);
    assert!(w.core.pending_bans().is_empty(), "a kick, not a ban: nothing for the seat server");
    assert!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).is_ok(), "name and address sign in again");
}

// ---- the rules' values in a member's write (MKWRecompMP's request, 2026-12-21: the server's VR) ------------------

#[test]
fn the_rules_rewrite_a_members_field_and_the_rest_stays_the_writers() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, spoof_kick: false, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");
    let vr = |f: &Fields| f.get("vr").and_then(Value::as_int);
    write(&w, &bia, &ps, name_field("Bia").with("vr", Value::Int(10_000)), None);
    pushes(&mut ana);
    // the game's merge of its rating alone (a two-field mask)
    write(&w, &bia, &ps, Fields::new().with("vr", Value::Int(9_999)).with("coef", Value::Int(3)), Some(&["vr", "coef"]));
    let shown: Vec<_> = changes(&pushes(&mut ana)).into_iter().filter(|c| c.2 == ps).collect();
    assert_eq!(shown.last().map(|c| vr(&c.3)), Some(Some(4_500)), "the others are told the server's value");
    let doc = get(&w, &ana, &ps).unwrap();
    assert_eq!(vr(&doc), Some(4_500));
    assert_eq!(doc.get("coef").and_then(Value::as_int), Some(3), "the mask's other field: the writer's");
    assert_eq!(doc.get("name").and_then(Value::as_str), Some("Bia"), "outside the mask: kept");
    assert!(doc.contains("badge"));
    assert!(!doc.contains("server"), "a field the rules add is dropped");
    assert_eq!(get(&w, &bia, &ps).and_then(|d| vr(&d)), Some(4_500), "the writer reads it rewritten too");
    // a write without the field: nothing to rewrite, nothing added
    write(&w, &bia, &ps, Fields::new().with("coef", Value::Int(4)), Some(&["coef"]));
    let doc = get(&w, &ana, &ps).unwrap();
    assert_eq!((vr(&doc), doc.get("coef").and_then(Value::as_int)), (Some(4_500), Some(4)));
    // still the writer's document: it goes when its writer leaves
    pushes(&mut ana);
    let (sid, _) = bia.kus.take().unwrap();
    w.core.half_closed(bia.gs_conn, sid);
    w.advance(6.0);
    let c = changes(&pushes(&mut ana));
    assert!(c.iter().any(|c| c.2 == ps && c.1 == ChangeKind::Removed as u64), "removed with its writer: {c:?}");
    assert_eq!(get(&w, &ana, &ps), None);
}

#[test]
fn a_deferred_write_is_rewritten_too() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, spoof_kick: false, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");
    defer(&w, &bia, "Leave/Profile", &[update(&ps, &Fields::new().with("vr", Value::Int(12_000)).with("coef", Value::Int(2)))]);
    pushes(&mut ana);
    let (sid, _) = bia.kus.take().unwrap();
    w.core.half_closed(bia.gs_conn, sid);
    w.advance(6.0);
    let shown: Vec<_> = changes(&pushes(&mut ana)).into_iter().filter(|c| c.2 == ps && c.1 != ChangeKind::Removed as u64).collect();
    assert_eq!(shown.len(), 1, "the deferment ran at the leave");
    assert_eq!(shown[0].3.get("vr").and_then(Value::as_int), Some(4_500), "the server's value, not the deferred one");
    assert_eq!(shown[0].3.get("coef").and_then(Value::as_int), Some(2));
    assert!(!shown[0].3.contains("server"));
}

#[test]
fn rules_that_rewrite_nothing_leave_writes_as_they_are() {
    // the same write in a mode the rules don't touch
    let w = world(Policy::default());
    let mut ana = sign_in(&w, &dev_ticket("ana"));
    let mut bia = sign_in(&w, &dev_ticket("bia"));
    search(&w, &mut ana, "party");
    search(&w, &mut bia, "party");
    w.advance(11.0);
    assignment(&mut ana).expect("assigned");
    assignment(&mut bia).expect("assigned");
    let ussid_b = ussid_of(&join_session(&w, &mut bia));
    join_session(&w, &mut ana);
    let ps = format!("docs/Profile/{ussid_b}");
    write(&w, &bia, &ps, Fields::new().with("vr", Value::Int(10_000)), None);
    assert_eq!(get(&w, &ana, &ps).and_then(|d| d.get("vr").and_then(Value::as_int)), Some(10_000));
}

// ---- flooding (Alex 2026-12-21) ---------------------------------------------------------------------

/// Bia writes 40 times a second for `secs` (a flood like 2026-12-20's): every answer, in order.
fn flood_writes(w: &World, bia: &Player, doc: &str, secs: f64) -> Vec<Result<Vec<u8>, u32>> {
    (0..(secs * 40.0) as usize)
        .map(|_| {
            w.advance(0.025);
            try_write(w, bia, doc, name_field("Bia"))
        })
        .collect()
}

#[test]
fn watching_floods_refuses_nothing() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, flood: lobby::Flood::Watch, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let answers = flood_writes(&w, &bia, &format!("docs/Profile/{ussid_b}"), 60.0);
    assert!(answers.iter().all(Result::is_ok), "watch only: every call answered");
    assert_eq!(w.core.counts()["versus"].players, 2);
}

#[test]
fn an_enforced_flood_is_slowed_then_kicked_and_timed_out() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, flood: lobby::Flood::Enforce, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    pushes(&mut ana);
    let answers = flood_writes(&w, &bia, &format!("docs/Profile/{ussid_b}"), 60.0);
    let first_refused = answers.iter().position(|a| *a == Err(8)).expect("over the budget: RESOURCE_EXHAUSTED");
    assert!((300..600).contains(&first_refused), "the first ~10 s pass (burst 300): refused from call {first_refused}");
    let kicked = answers.iter().position(|a| *a == Err(BANNED)).expect("kept up: kicked");
    assert!((1_400..2_000).contains(&kicked), "kicked ~30 s after the bucket ran dry: call {kicked}");
    assert!(answers[kicked..].iter().all(|a| *a == Err(BANNED)), "its connection gets nothing more");
    let c = changes(&pushes(&mut ana));
    assert!(c.iter().any(|c| c.1 == ChangeKind::Removed as u64 && c.2 == format!("docs/__us/{ussid_b}")), "out of the match: {c:?}");
    assert_eq!(w.core.counts()["versus"].players, 1);
    assert!(w.core.pending_bans().is_empty(), "a timeout, not a ban");
    assert!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).is_err(), "timed out: 10 minutes");
    w.advance(601.0);
    assert!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).is_ok(), "back after the timeout");
    assert!(sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).is_ok(), "others never affected");
}

#[test]
fn with_bans_off_a_deferred_claimed_name_is_replaced_too() {
    let w = World::with_rules(CoreConfig { ban_enforce: false, spoof_kick: false, ..CoreConfig::default() }, Policy::default(), Arc::new(Example));
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");
    defer(&w, &bia, "Leave/Profile", &[update(&ps, &name_field("Ana"))]);
    assert!(w.core.pending_bans().is_empty());
    pushes(&mut ana);
    let (sid, _) = bia.kus.take().unwrap();
    w.core.half_closed(bia.gs_conn, sid);
    w.advance(6.0);
    let shown: Vec<_> = changes(&pushes(&mut ana)).into_iter().filter(|c| c.2 == ps && c.1 != ChangeKind::Removed as u64).collect();
    assert_eq!(shown.len(), 1, "the deferment ran at the leave");
    assert_eq!(shown[0].3.get("name").and_then(Value::as_str), Some("Bia"), "the ticket's name, not the claimed one");
    assert_eq!(get(&w, &ana, &ps).unwrap().get("name").and_then(Value::as_str), Some("Bia"));
}

#[test]
fn a_game_claiming_another_name_is_banned_and_dropped_at_once() {
    let w = world(Policy::default());
    let mut ana = sign_in_from(&w, &dev_ticket("Ana"), Some("203.0.113.1")).unwrap();
    let mut bia = sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).unwrap();
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    let ps = format!("docs/Profile/{ussid_b}");

    // Its own name, as the unmodified game writes it: stored, nobody banned.
    try_write(&w, &bia, &ps, name_field("Bia")).unwrap();
    assert_eq!(get(&w, &ana, &ps).unwrap().get("name").and_then(Value::as_str), Some("Bia"));
    assert!(w.core.pending_bans().is_empty());
    pushes(&mut ana);

    // Another name: refused, banned, and gone from the lobby without the reconnect grace.
    assert_eq!(try_write(&w, &bia, &ps, name_field("Ana")), Err(BANNED));
    let c = changes(&pushes(&mut ana));
    let removed = |name: &str| c.iter().any(|c| c.1 == ChangeKind::Removed as u64 && c.2 == name);
    assert!(removed(&format!("docs/__us/{ussid_b}")) && removed(&ps), "the others see the member and its documents removed: {c:?}");
    assert!(c.iter().all(|c| c.3.get("name").and_then(Value::as_str) != Some("Ana")), "the claimed name reached nobody");
    assert_eq!(w.core.counts()["versus"].players, 1);
    assert!(get(&w, &ana, &ps).is_none());
    // Its streams ended, its tokens are dead, the name and the address can't sign in.
    let ended = drain(&mut bia.kus.as_mut().unwrap().1);
    assert!(ended.iter().any(|o| matches!(o, Out::End { grpc_status: BANNED, message: Some(m) } if *m == lobby::ban_message())), "{ended:?}");
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let ticket = Msg::new().msg(2, &Msg::new().bytes(2, "tenants/current/matchmakingConfigs/versus").msg(4, &player)).into_bytes();
    assert_eq!(w.unary(bia.conn, CREATE, Some(&bia.token), &ticket), Err(BANNED));
    assert_eq!(w.unary(w.id(), CREATE, Some(&bia.token), &ticket), Err(BANNED), "on a new connection too");
    assert!(w.core.voice_user(&dev_ticket("Bia")).is_none());
    assert_eq!(sign_in_from(&w, &dev_ticket("bia"), Some("198.51.100.9")).err(), Some(BANNED), "the name, from anywhere");
    assert_eq!(sign_in_from(&w, &dev_ticket("Cid"), Some("203.0.113.2")).err(), Some(BANNED), "the address, under any name");
    assert!(sign_in_from(&w, &dev_ticket("Cid"), Some("203.0.113.3")).is_ok());

    // What the seat server is told, once.
    let pending = w.core.pending_bans();
    assert_eq!(pending.len(), 1);
    assert_eq!((pending[0].name.as_str(), pending[0].ip.as_deref(), pending[0].reason.as_str()), ("Bia", Some("203.0.113.2"), "name spoofing"));
    assert!(pending[0].detail.contains("\"Ana\""), "{}", pending[0].detail);

    w.core.bans_delivered(&pending);
    assert!(w.core.pending_bans().is_empty());
    assert_eq!(sign_in_from(&w, &dev_ticket("Bia"), Some("198.51.100.9")).err(), Some(BANNED), "delivered: still enforced here");

    // The seat server's list is what holds from then on: the address for 14 days, the name for good.
    let at = pending[0].at;
    w.core.set_bans(&["bia".into()], &[("203.0.113.2".into(), at + 14 * 86_400)]);
    assert_eq!(sign_in_from(&w, &dev_ticket("Bia"), Some("198.51.100.9")).err(), Some(BANNED));
    w.advance(14.0 * 86_400.0 - 60.0);
    assert_eq!(sign_in_from(&w, &dev_ticket("Cid"), Some("203.0.113.2")).err(), Some(BANNED), "day 13: still banned");
    w.advance(120.0);
    assert!(sign_in_from(&w, &dev_ticket("Cid"), Some("203.0.113.2")).is_ok(), "the address ban ended");
    assert_eq!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).err(), Some(BANNED), "the name ban never ends");
    // ...until the admin lifts it.
    w.core.set_bans(&[], &[]);
    assert!(sign_in_from(&w, &dev_ticket("Bia"), Some("203.0.113.2")).is_ok());
}

#[test]
fn a_ban_from_the_seat_server_drops_a_connected_player() {
    let w = world(Policy::default());
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let mut bia = sign_in(&w, &dev_ticket("Bia"));
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    pushes(&mut ana);
    w.core.set_bans(&["BIA".into()], &[]);
    let c = changes(&pushes(&mut ana));
    assert!(c.iter().any(|c| c.1 == ChangeKind::Removed as u64 && c.2 == format!("docs/__us/{ussid_b}")), "{c:?}");
    assert!(drain(&mut bia.kus.as_mut().unwrap().1).iter().any(|o| matches!(o, Out::End { grpc_status: BANNED, .. })));
    assert!(w.core.pending_bans().is_empty(), "nothing to report back");
    let ask = Msg::new().bytes(1, &bia.user).msg(2, &Msg::new().bytes(1, dev_ticket("Bia"))).into_bytes();
    assert_eq!(w.unary(w.id(), ISSUE_TOKEN, None, &ask), Err(BANNED), "no new token either");
}

#[test]
fn own_names_legacy_users_and_refused_documents_ban_nobody() {
    let w = world(Policy::default());
    let mut dev = sign_in(&w, "dev"); // a local test user: no ticket, no registered name
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let (ussid_d, ussid_a) = matched(&w, &mut dev, &mut ana);
    assert_ne!(ussid_a, ussid_d);
    let (ps_a, ps_d) = (format!("docs/Profile/{ussid_a}"), format!("docs/Profile/{ussid_d}"));
    for own in ["Ana", "ana", "ANA", "  Ana ", ""] {
        try_write(&w, &ana, &ps_a, name_field(own)).unwrap();
        assert_eq!(get(&w, &dev, &ps_a).unwrap().get("name").and_then(Value::as_str), Some("Ana"), "claimed {own:?}");
    }
    // Without a name in it, and in other documents: nothing to compare.
    try_write(&w, &ana, &ps_a, Fields::new().with("p2p_sid", Value::Int(7))).unwrap();
    try_write(&w, &ana, &format!("docs/Other/{ussid_a}"), Fields::new().with("name", Value::str("Zed"))).unwrap();
    // Another member's Profile: refused as before (may_write), not a name claimed for oneself.
    try_write(&w, &ana, &ps_d, name_field("Zed")).unwrap();
    assert!(get(&w, &ana, &ps_d).is_none());
    // A user without a ticket name writes whatever its console says.
    try_write(&w, &dev, &ps_d, name_field("Local")).unwrap();
    assert_eq!(get(&w, &ana, &ps_d).unwrap().get("name").and_then(Value::as_str), Some("Local"));
    assert!(w.core.pending_bans().is_empty());
    assert_eq!(w.core.counts()["versus"].players, 2);
}

/// Split screen: one console with two local players is ONE user, one ussid and
/// one seat whose ticket carries two Players; both local players write the registered name into
/// the seat's one Profile. Never a ban.
#[test]
fn a_split_screen_seat_writes_its_one_name_for_both_local_players() {
    let mut policy = Policy::default();
    policy.min_start = 1;
    policy.gather_secs = 0.0;
    let w = world(policy);
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, "tenants/current/matchmakingConfigs/versus").msg(4, &player).msg(4, &player))
        .into_bytes();
    let reply = w.unary(ana.conn, CREATE, Some(&ana.token), &body).unwrap();
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    ana.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    let (_, rx) = w.call(ana.conn, TRACK, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.ticket).into_bytes()), true);
    ana.track = Some(rx);
    w.advance(1.0);
    assignment(&mut ana).expect("assigned");
    assert_eq!(w.core.counts()["versus"].players, 2, "one seat, two players");
    let ussid = ussid_of(&join_session(&w, &mut ana));
    let ps = format!("docs/Profile/{ussid}");
    for lid in [0, 1] {
        try_write(&w, &ana, &ps, Fields::new().with("p2p_sid", Value::Int(77)).with("p2p_lid", Value::Int(lid))).unwrap();
        try_write(&w, &ana, &ps, name_field("Ana")).unwrap();
    }
    // A second document for the second local player (the game writes none today): not this seat's
    // own, so refused and never compared.
    try_write(&w, &ana, &format!("docs/Profile/{}", ussid + 1), name_field("Guest")).unwrap();
    assert!(w.core.pending_bans().is_empty());
    assert_eq!(w.core.counts()["versus"].players, 2);
    assert_eq!(get(&w, &ana, &ps).unwrap().get("name").and_then(Value::as_str), Some("Ana"));
}

/// A split-screen seat that writes another name is only logged, never kicked (what its second local player
/// writes is not proven yet).
#[test]
fn with_bans_off_a_split_screen_seat_claiming_another_name_is_not_kicked() {
    let mut policy = Policy::default();
    policy.min_start = 1;
    policy.gather_secs = 0.0;
    let w = World::with_rules(CoreConfig { ban_enforce: false, ..CoreConfig::default() }, policy, Arc::new(Example));
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, "tenants/current/matchmakingConfigs/versus").msg(4, &player).msg(4, &player))
        .into_bytes();
    let reply = w.unary(ana.conn, CREATE, Some(&ana.token), &body).unwrap();
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    ana.ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    let (_, rx) = w.call(ana.conn, TRACK, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.ticket).into_bytes()), true);
    ana.track = Some(rx);
    w.advance(1.0);
    assignment(&mut ana).expect("assigned");
    let ussid = ussid_of(&join_session(&w, &mut ana));
    let ps = format!("docs/Profile/{ussid}");
    try_write(&w, &ana, &ps, name_field("Player 2 Guest")).expect("not kicked");
    assert!(w.core.pending_bans().is_empty());
    assert_eq!(w.core.counts()["versus"].players, 2, "still seated");
    assert_eq!(get(&w, &ana, &ps).unwrap().get("name").and_then(Value::as_str), Some("Ana"), "the ticket's name is kept");
}

#[test]
fn a_spoofer_on_this_machine_loses_the_name_not_the_address() {
    let w = world(Policy::default());
    let mut ana = sign_in(&w, &dev_ticket("Ana"));
    let mut bia = sign_in(&w, &dev_ticket("Bia"));
    let (_, ussid_b) = matched(&w, &mut ana, &mut bia);
    assert_eq!(try_write(&w, &bia, &format!("docs/Profile/{ussid_b}"), name_field("Nintendo")), Err(BANNED));
    let pending = w.core.pending_bans();
    assert_eq!((pending[0].name.as_str(), pending[0].ip.as_deref()), ("Bia", None), "loopback is never banned");
    assert_eq!(sign_in_from(&w, &dev_ticket("Bia"), None).err(), Some(BANNED));
    assert!(sign_in_from(&w, &dev_ticket("Cid"), None).is_ok());
    // Queued again by a restarted lobby (its queue file): enforced and still to deliver.
    let w2 = world(Policy::default());
    w2.core.requeue_bans(pending.clone());
    assert_eq!(sign_in_from(&w2, &dev_ticket("Bia"), None).err(), Some(BANNED));
    assert_eq!(w2.core.pending_bans(), pending);
}

// ---- two sessions at once: a main session and a side session beside it --------------------------------------

#[test]
fn members_of_a_main_session_also_sit_in_its_side_session() {
    let w = world(Policy::default());
    let ana = sign_in(&w, &dev_ticket("Ana"));
    let bia = sign_in(&w, &dev_ticket("Bia"));
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    let join = |p: &Player, session: &str| {
        w.unary(p.conn, &format!("{GSS}JoinGameSession"), Some(&p.token), &Msg::new().bytes(1, session).msg(3, &player).0).unwrap()
    };
    let id = |name: &str| name.rsplit('/').next().unwrap().to_owned();

    // Each has its own party (8 players, the game's number); Bia then joins Ana's and leaves her own.
    let (party, gs) = create_room(&w, &ana, "party");
    assert_eq!(wire::varint_field(&gs, 2).unwrap(), Some(8));
    let (ana_party_conn, ana_party_token, ..) = open_gamesync(&w, &ana);
    create_room(&w, &bia, "party");
    assert_eq!(w.core.counts()["party"].lobbies, 2);
    join(&bia, &party);
    let (bia_party_conn, bia_party_token, ..) = open_gamesync(&w, &bia);
    assert_eq!((w.core.counts()["party"].lobbies, w.core.counts()["party"].players), (1, 2));

    // Ana creates the side session and stays in the party.
    let (side, _) = create_room(&w, &ana, "side");
    assert_eq!(w.core.counts()["party"].players, 2, "the party seat is kept");
    assert_eq!(w.core.counts()["side"].players, 1);
    // Its Gamesync connection is the side session's; the party's connection still is the party's.
    let (ana_side_conn, ana_side_token, ana_side_stream, mut ana_side_rx) = open_gamesync(&w, &ana);
    assert_eq!(gsid(&w, ana_side_conn, &ana_side_token), format!("gs-{}", id(&side)));
    assert_eq!(gsid(&w, ana_party_conn, &ana_party_token), format!("gs-{}", id(&party)));
    // The voice room and the roster's room stay the party's.
    assert_eq!(w.core.voice_room(&ana.uid).map(|r| r.lobby.to_string()), Some(id(&party)));

    // Bia follows into it, and stays in the party too.
    let joined = join(&bia, &side);
    assert_eq!(wire::repeated_bytes(wire::bytes_field(&joined, 2).unwrap().unwrap(), 12).unwrap().len(), 2);
    assert_eq!((w.core.counts()["party"].players, w.core.counts()["side"].players), (2, 2));
    let (bia_side_conn, bia_side_token, ..) = open_gamesync(&w, &bia);
    assert_eq!(gsid(&w, bia_side_conn, &bia_side_token), format!("gs-{}", id(&side)));
    assert_eq!(gsid(&w, bia_party_conn, &bia_party_token), format!("gs-{}", id(&party)));
    // Joining again changes nothing (a game may repeat the call).
    join(&bia, &side);
    assert_eq!((w.core.counts()["party"].players, w.core.counts()["side"].players), (2, 2));

    // A document of the side session reaches its listeners there, not the party.
    let _ = messages(&mut ana_side_rx);
    w.core.message(ana_side_conn, ana_side_stream, &Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/col")).0);
    let _ = messages(&mut ana_side_rx);
    let doc = Msg::new().bytes(1, "docs/col/key").msg(2, &Fields::new().with("key", Value::str("k")).encode());
    let body = Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().msg(1, &doc))).into_bytes();
    w.unary(bia_side_conn, WRITE, Some(&bia_side_token), &body).unwrap();
    let c = changes(&messages(&mut ana_side_rx));
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].2, "docs/col/key");
    let read = |conn: u64, token: &str| w.unary(conn, GET, Some(token), &Msg::new().bytes(1, "docs/col/key").0).unwrap();
    assert!(!read(ana_side_conn, &ana_side_token).is_empty());
    assert!(read(ana_party_conn, &ana_party_token).is_empty(), "the party has its own documents");
    // The documents of a collection are listed; an empty collection is an empty answer, not a refusal.
    let list = |c: &str| w.unary(ana_side_conn, LIST, Some(&ana_side_token), &Msg::new().bytes(1, c).varint(2, 20).0).unwrap();
    assert_eq!(wire::repeated_bytes(&list("docs/col"), 1).unwrap().len(), 1);
    assert!(list("docs/none").is_empty());

    // The side session ends for Bia when its connection closes; her party seat stays.
    w.core.connection_closed(bia_side_conn);
    w.advance(6.0);
    assert_eq!((w.core.counts()["party"].players, w.core.counts()["side"].players), (2, 1));
    // Moving to another party leaves the old party only.
    let (other, _) = create_room(&w, &bia, "party");
    assert_ne!(other, party);
    assert_eq!((w.core.counts()["party"].lobbies, w.core.counts()["party"].players), (2, 2));
}

/// The players' own connection to each other may belong to the side session they sit in: a search leaves it alone, and
/// it ends only once they are in the session they were matched into.
#[test]
fn a_search_keeps_the_side_session_until_the_match_is_joined() {
    // Modes hold 3, so a match starts as soon as a third player comes; a lobby takes players for 10 minutes.
    let mut policy = Policy { join_window_secs: 600.0, ..Policy::default() };
    policy.capacity.insert("side-teams".into(), 3);
    let w = world(policy);
    let (mut a, mut b, token) = party_of_two(&w);
    let _party = (open_gamesync(&w, &a), open_gamesync(&w, &b));
    w.advance(1.0);
    let (side, _) = create_room(&w, &a, "side");
    let player = Msg::new().bytes(1, "tenants/current/users/current");
    w.unary(b.conn, &format!("{GSS}JoinGameSession"), Some(&b.token), &Msg::new().bytes(1, &side).msg(3, &player).0).unwrap();
    let (mut ana_side, mut bia_side) = (open_gamesync(&w, &a), open_gamesync(&w, &b));
    for s in [&mut ana_side, &mut bia_side] {
        let all = Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us"));
        w.core.message(s.0, s.2, &all.0);
    }
    let quiet = |s: &mut (u64, String, u64, tokio::sync::mpsc::UnboundedReceiver<Out>)| drain(&mut s.3).is_empty();
    let removed = |s: &mut (u64, String, u64, tokio::sync::mpsc::UnboundedReceiver<Out>)| changes(&messages(&mut s.3)).iter().filter(|c| c.1 == ChangeKind::Removed as u64).count();
    let _ = (drain(&mut ana_side.3), drain(&mut bia_side.3));

    // Searching, and giving the search up: nobody in the side session hears of it.
    party_ticket(&w, &mut a, &mut b, "side-teams", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    assert_eq!((w.core.counts()["side"].players, w.core.counts()["side-teams"].players), (2, 2));
    // A connection opened now is for a session they are in, not for the search.
    let again = w.id();
    w.unary(again, ISSUE, None, &Msg::new().bytes(1, format!("userSessions/{}", a.uid)).bytes(2, &a.uid).0).unwrap();
    assert_eq!(gsid(&w, again, &a.token), gsid(&w, ana_side.0, &ana_side.1));
    w.unary(b.conn, CANCEL, Some(&b.token), &Msg::new().bytes(1, &a.ticket).0).unwrap();
    w.advance(30.0);
    assert!(quiet(&mut ana_side) && quiet(&mut bia_side));
    assert_eq!((w.core.counts()["side"].players, w.core.counts().contains_key("side-teams")), (2, false));

    // Matched: the side session is still there, also when only one of them has arrived.
    let mut c = sign_in(&w, &dev_ticket("cris"));
    party_ticket(&w, &mut a, &mut b, "side-teams", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    search(&w, &mut c, "side-teams");
    let (first, _) = assignment(&mut a).expect("matched");
    assert_eq!(assignment(&mut b).expect("matched").0, first);
    let ana_match = open_gamesync(&w, &a);
    assert_eq!(gsid(&w, ana_match.0, &ana_match.1), format!("gs-{}", first.rsplit('/').next().unwrap()));
    assert_eq!(gsid(&w, ana_side.0, &ana_side.1), format!("gs-{}", side.rsplit('/').next().unwrap()), "each connection keeps its session");
    w.advance(20.0);
    assert!(quiet(&mut ana_side) && quiet(&mut bia_side), "Bia is still on her way");
    // Both are there: the old one ends after the grace, the party stays.
    let bia_match = open_gamesync(&w, &b);
    assert_eq!(gsid(&w, bia_match.0, &bia_match.1), gsid(&w, ana_match.0, &ana_match.1));
    assert!(quiet(&mut bia_side));
    w.advance(6.0);
    assert!(removed(&mut bia_side) >= 1);
    assert!(!w.core.counts().contains_key("side"));
    assert_eq!((w.core.counts()["party"].players, w.core.counts()["side-teams"].players), (2, 3));

    // The next match, in the same mode: another lobby, not the one they still sit in though it takes players.
    party_ticket(&w, &mut a, &mut b, "side-teams", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    search(&w, &mut c, "side-teams");
    let (second, _) = assignment(&mut a).expect("matched again");
    assert_eq!(assignment(&mut b).expect("matched again").0, second);
    assert_ne!(second, first);
}

#[test]
fn a_party_alone_waits_for_opponents() {
    let w = world(Policy::default());
    let (mut a, mut b, token) = party_of_two(&w);
    let _party = (open_gamesync(&w, &a), open_gamesync(&w, &b));
    let [mut c, mut d] = ["cris", "dan"].map(|n| sign_in(&w, &dev_ticket(n)));
    party_ticket(&w, &mut a, &mut b, "side-teams", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    let waits = |p: &mut Player| drain(p.track.as_mut().unwrap()).is_empty();
    w.advance(11.0);
    w.advance(600.0);
    assert!(waits(&mut a) && waits(&mut b), "no match and no error, however long");

    // An opponent comes and goes before the start: they wait again.
    search(&w, &mut c, "side-teams");
    w.advance(5.0);
    w.unary(c.conn, CANCEL, Some(&c.token), &Msg::new().bytes(1, &c.ticket).0).unwrap();
    w.advance(60.0);
    assert!(waits(&mut a) && waits(&mut b));

    // The next one stays: the gather time runs from its arrival, then all three are matched, the party on one side.
    search(&w, &mut d, "side-teams");
    w.advance(9.0);
    assert!(waits(&mut a) && waits(&mut d));
    w.advance(2.0);
    let teams = [&mut a, &mut b, &mut d].map(|p| {
        assert_eq!(assignment(p).expect("matched").1.len(), 3);
        let (_, _, _, mut rx) = open_gamesync(&w, p);
        changes(&messages(&mut rx))[0].3.get("tn").and_then(Value::as_str).unwrap().to_owned()
    });
    assert_eq!(teams, ["red", "red", "blue"]);

    // Without teams a party is enough by itself.
    party_ticket(&w, &mut a, &mut b, "side", &token);
    track(&w, &mut a);
    track(&w, &mut b);
    w.advance(11.0);
    assert!(assignment(&mut a).is_some() && assignment(&mut b).is_some());
}

#[test]
fn searches_of_one_queue_meet_whatever_their_mode() {
    for party_first in [true, false] {
        let w = world(Policy::default());
        let (mut a, mut b, token) = party_of_two(&w);
        let [mut c, mut d] = ["cris", "dan"].map(|n| sign_in(&w, &dev_ticket(n)));
        if !party_first {
            search(&w, &mut c, "side-teams-new");
        }
        party_ticket(&w, &mut a, &mut b, "side-teams", &token);
        track(&w, &mut a);
        track(&w, &mut b);
        if party_first {
            search(&w, &mut c, "side-teams-new");
        }
        search(&w, &mut d, "side"); // a queue of its own
        w.advance(11.0);
        // Each is told of the mode it searched, and of the same session.
        let got = [&mut a, &mut b, &mut c].map(|p| {
            let out = drain(p.track.as_mut().unwrap());
            let Out::Message(m) = &out[0] else { panic!("{out:?}") };
            let session = wire::str_field(wire::bytes_field(m, 7).unwrap().unwrap(), 1).unwrap().unwrap();
            (wire::str_field(m, 2).unwrap().unwrap().rsplit('/').next().unwrap().to_owned(), session)
        });
        assert_eq!([&got[0].0, &got[1].0, &got[2].0], ["side-teams", "side-teams", "side-teams-new"]);
        assert!(got.iter().all(|g| g.1 == got[0].1));
        assert!(drain(d.track.as_mut().unwrap()).is_empty());
    }
}

/// A game that keeps fewer characters of a user id: its players sign in under the start it keeps, and are the
/// seat-ticket player everywhere (the roster's friends, messages, external ids).
#[test]
fn a_game_with_short_user_ids_keeps_its_players() {
    const FRIENDS: &str = "/nn.npln.friends.v1.Friends/SubscribeFriendUsers";
    const RECV: &str = "/nn.npln.messaging.v1.Messaging/RecvMessage";
    const SEND: &str = "/nn.npln.messaging.v1.Messaging/SendMessage";
    const QUERY: &str = "/nn.npln.auth.v1.UserService/QueryUserExternalIds";
    struct Short;
    impl GameRules for Short {
        fn user_id(&self, _tenant: &str, id: &str) -> String {
            id[..28].to_owned()
        }
    }
    let w = World::with_rules(CoreConfig::default(), Policy::default(), Arc::new(Short));
    let ana = sign_in(&w, &dev_ticket("Ana"));
    let bia = sign_in(&w, &dev_ticket("Bia"));
    assert_eq!((ana.uid.len(), bia.uid.len()), (28, 28));
    assert!(lobby::users::ticket_user_id("Ana").starts_with(&ana.uid));

    // The seat roster's friends (by name) are found for the short id, and named in the short form.
    let entry = |name: &str, friend: &str| lobby::RosterEntry { session_id: String::new(), name: name.into(), alive: true, friends: vec![friend.into()] };
    w.core.roster(vec![entry("Ana", "Bia"), entry("Bia", "Ana")]);
    let (_, mut rx) = w.call(ana.conn, FRIENDS, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.user).0), true);
    let first = messages(&mut rx).into_iter().next().expect("the friend list");
    let groups = wire::repeated_bytes(&first, 1).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(wire::str_field(wire::bytes_field(groups[0], 2).unwrap().unwrap(), 2).unwrap().unwrap(), bia.user);

    // A message reaches the inbox of the user whose id starts with the recipient's.
    let (_, mut inbox) = w.call(ana.conn, RECV, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.user).0), true);
    let _ = messages(&mut inbox);
    let send = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, format!("tenants/current/users/{}", ana.uid)).msg(3, &Msg::new().bytes(1, "hello")).bytes(4, "r1");
    w.unary(bia.conn, SEND, Some(&bia.token), &send.0).unwrap();
    let got = messages(&mut inbox);
    assert_eq!(got.len(), 1);
    assert!(got[0].windows(bia.user.len()).any(|x| x == bia.user.as_bytes()), "the sender, by the id its sessions carry");

    // External ids: the account id of the gamertag, the user echoed as asked; an unknown user is left out.
    let asked = format!("tenants/current/users/{}", bia.uid);
    let ask = Msg::new().bytes(1, &asked).bytes(1, "tenants/current/users/00000000-1111-2222-3333-444444444444").bytes(2, [1u8]);
    let reply = w.unary(ana.conn, QUERY, Some(&ana.token), &Msg::new().bytes(1, "tenants/current").msg(3, &ask).0).unwrap();
    let entries = wire::repeated_bytes(&reply, 1).unwrap();
    assert_eq!(entries.len(), 1);
    let ext = wire::bytes_field(entries[0], 3).unwrap().unwrap();
    assert_eq!(wire::str_field(entries[0], 2).unwrap().unwrap(), asked);
    assert_eq!(wire::str_field(ext, 2).unwrap().unwrap(), format!("{:016x}", lobby::ticket_account_id("BIA")));
    assert_eq!(lobby::ticket_account_id("Bia"), lobby::account_id(&bia.uid));

    // A seat that is no longer alive leaves its session, whichever form it sits under.
    create_room(&w, &bia, "room");
    assert_eq!(w.core.counts()["room"].players, 1);
    w.core.roster(vec![lobby::RosterEntry { session_id: String::new(), name: "Bia".into(), alive: false, friends: vec![] }]);
    assert!(w.core.counts().is_empty());
}

/// The inbox opens with the message the game waits for, and is refreshed before its 60 s read deadline.
/// Without the first, Mario Tennis Fever signed in and made no other call; without the second, it ended the stream
/// after 60 s with an error (2026-12-16).
#[test]
fn an_inbox_opens_with_its_deadline_and_is_kept_alive() {
    const RECV: &str = "/nn.npln.messaging.v1.Messaging/RecvMessage";
    let w = world(Policy::default());
    let ana = sign_in(&w, &dev_ticket("Ana"));
    let (_, mut inbox) = w.call(ana.conn, RECV, Some(&ana.token), Some(&Msg::new().bytes(1, &ana.user).0), true);
    let got = messages(&mut inbox);
    assert_eq!(got.len(), 1);
    let opening = wire::bytes_field(&got[0], 3).unwrap().expect("the opening");
    assert_eq!(wire::bytes_field(opening, 1).unwrap().unwrap(), wire::seconds(60).0);
    for _ in 0..4 {
        w.advance(21.0);
        w.core.tick();
        assert!(!messages(&mut inbox).is_empty(), "silent for more than a third of the deadline");
    }
}

/// 2026-12-11: an unauthenticated WriteDocuments of 2.4 MB, a value nested ~2 300 levels deep, overflowed a worker's
/// stack three times at peak and took the lobby down with everyone in it. Now: no signed-in user, refused before it
/// is read; signed in, the deep value is INVALID_ARGUMENT; too large, RESOURCE_EXHAUSTED; and the lobby goes on.
#[test]
fn a_deeply_nested_write_is_refused_and_the_lobby_goes_on() {
    let w = world(Policy::default());
    let mut value = Value::Int(1).encode();
    for _ in 0..3_000 {
        value = Msg::new().msg(9, &Msg::new().msg(1, &value));
    }
    let doc = Msg::new().bytes(1, "docs/x/y").msg(2, &Msg::new().msg(1, &Msg::new().bytes(1, "k").msg(2, &value)));
    let attack = Msg::new().msg(1, &Msg::new().msg(1, &doc)).into_bytes();

    assert_eq!(w.unary(w.id(), WRITE, None, &attack), Err(16), "no signed-in user: UNAUTHENTICATED");
    let p = sign_in(&w, &dev_ticket("ana"));
    assert_eq!(w.unary(p.conn, WRITE, Some(&p.token), &attack), Err(3), "signed in: INVALID_ARGUMENT");
    let huge = vec![0u8; lobby::limits::caps::WRITE_REQUEST_BYTES + 1];
    assert_eq!(w.unary(p.conn, WRITE, Some(&p.token), &huge), Err(8), "too large: RESOURCE_EXHAUSTED");
    // the lobby still answers
    let b = sign_in(&w, &dev_ticket("bia"));
    assert_ne!(b.token, p.token);
}

/// A server that lets newcomers in only in the first 15 s between two matches.
fn windowed() -> Policy {
    Policy { rejoin_window_secs: Some(15.0), ..Policy::default() }
}

/// Without a window (the default), a lobby between events takes newcomers all the time.
#[test]
fn without_a_window_a_lobby_between_events_takes_newcomers() {
    let w = world(Policy::default());
    let (_a, _b, session) = after_a_match(&w);
    w.advance(100.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill");
    assert_eq!(assigned_to(&mut c), Some(session));
}

/// A game's own window holds when the server sets none, and a server's setting wins over it.
#[test]
fn a_games_own_window_holds_unless_the_server_sets_one() {
    let w = world(Policy::default());
    let (_a, _b, _) = after_a_match_of(&w, "fill-ten");
    w.advance(12.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill-ten");
    assert_eq!(assigned_to(&mut c), None, "past the game's 10 s");
    assert_eq!(w.core.counts()["fill-ten"].lobbies, 1);

    let w = world(windowed());
    let (_a, _b, session) = after_a_match_of(&w, "fill-ten");
    w.advance(12.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill-ten");
    assert_eq!(assigned_to(&mut c), Some(session), "the server's 15 s");
}

/// Two players of a `fill` lobby whose first match just ended: (players, session name).
fn after_a_match(w: &World) -> (Player, Player, String) {
    after_a_match_of(w, "fill")
}

fn after_a_match_of(w: &World, mode: &str) -> (Player, Player, String) {
    let (mut a, mut b) = (sign_in(w, &dev_ticket("Ana")), sign_in(w, &dev_ticket("Bia")));
    search(w, &mut a, mode);
    search(w, &mut b, mode);
    w.advance(11.0);
    let session = assigned_to(&mut a).expect("assigned");
    assert_eq!(assigned_to(&mut b).as_deref(), Some(session.as_str()));
    join_session(w, &mut a);
    join_session(w, &mut b);
    write(w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(1)), None);
    write(w, &b, "docs/Match/end", Fields::new().with("round", Value::Int(1)), None);
    assert_eq!(w.core.counts()[mode].intermission, 1);
    (a, b, session)
}

/// The session a search was assigned to, if its tracker got the assignment (messages that only say it goes on are
/// skipped).
fn assigned_to(p: &mut Player) -> Option<String> {
    let out = drain(p.track.as_mut().unwrap());
    out.iter().find_map(|o| match o {
        Out::Message(m) if wire::varint_field(m, 5).unwrap() == Some(3) => {
            Some(wire::str_field(wire::bytes_field(m, 7).unwrap().unwrap(), 1).unwrap().unwrap())
        }
        _ => None,
    })
}

#[test]
fn a_search_right_after_a_verdict_joins_the_lobby() {
    let w = world(windowed());
    let (_a, _b, session) = after_a_match(&w);
    w.advance(5.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill");
    assert_eq!(assigned_to(&mut c), Some(session));
    let n = w.core.counts()["fill"];
    assert_eq!((n.lobbies, n.players), (1, 3));
}

/// Live 2026-12-12 (suspected): newcomers seated during the vote or the loading of the next race brought whole
/// lobbies down. A search after the first seconds between two matches waits, in the same lobby, and is seated as soon
/// as the next match starts (the game shows it its own "a race is on" note), never after that match.
#[test]
fn a_search_past_the_window_is_seated_when_the_next_match_starts() {
    let w = world(windowed());
    let (a, _b, session) = after_a_match(&w);
    w.advance(20.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill");
    assert_eq!(assigned_to(&mut c), None, "not during the vote");
    let mut d = sign_in(&w, &dev_ticket("Duda"));
    search(&w, &mut d, "fill");
    w.advance(30.0);
    assert_eq!(assigned_to(&mut c), None, "nor while the next match loads");
    assert_eq!(w.core.counts()["fill"].lobbies, 1, "no second lobby for them");
    write(&w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(2)), None);
    w.advance(0.5);
    assert_eq!(assigned_to(&mut c).as_deref(), Some(session.as_str()), "seated as the match starts");
    assert_eq!(assigned_to(&mut d).as_deref(), Some(session.as_str()), "everyone waiting, in their order");
    let n = w.core.counts()["fill"];
    assert_eq!((n.lobbies, n.players, n.in_event), (1, 4, 1));
}

/// A search that finds the lobby in a match waits, its seat kept, and is seated when the match ends (a newcomer in a
/// race broke it for the racers); one in a stuck match opens a lobby.
#[test]
fn a_search_during_a_match_is_seated_when_it_ends() {
    let w = world(windowed());
    let (a, _b, session) = after_a_match(&w);
    w.advance(5.0);
    write(&w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(2)), None);
    w.advance(90.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "fill");
    assert_eq!(assigned_to(&mut c), None, "not into the race being played");
    assert_eq!(w.core.counts()["fill"].lobbies, 1, "no second lobby for it");
    write(&w, &a, "docs/Match/end", Fields::new().with("round", Value::Int(2)), None);
    w.advance(0.5);
    assert_eq!(assigned_to(&mut c).as_deref(), Some(session.as_str()), "seated as the match ends");
    join_session(&w, &mut c);
    let n = w.core.counts()["fill"];
    assert_eq!((n.lobbies, n.players), (1, 3));
    write(&w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(3)), None);
    // a match running past STUCK_MATCH_SECS takes nobody: a lobby of its own
    w.advance(lobby::lobbies::STUCK_MATCH_SECS);
    let mut d = sign_in(&w, &dev_ticket("Duda"));
    search(&w, &mut d, "fill");
    assert_eq!(assigned_to(&mut d), None);
    assert_eq!(w.core.counts()["fill"].lobbies, 2);
}

/// A game that doesn't fill its lobbies keeps a search out of a match: a lobby of its own.
#[test]
fn a_game_that_doesnt_fill_its_lobbies_takes_nobody_during_a_match() {
    let w = world(Policy::default());
    let (a, _b, _) = after_a_match_of(&w, "versus");
    write(&w, &a, "docs/Match/start", Fields::new().with("round", Value::Int(2)), None);
    w.advance(30.0);
    let mut c = sign_in(&w, &dev_ticket("Caio"));
    search(&w, &mut c, "versus");
    assert_eq!(assigned_to(&mut c), None);
    assert_eq!(w.core.counts()["versus"].lobbies, 2);
}

#[test]
fn a_room_takes_players_by_id_only_right_after_a_verdict() {
    let w = world(windowed());
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let (gs_name, _) = create_room(&w, &host, "room");
    join_session(&w, &mut host);
    let join = |p: &Player| {
        let player = Msg::new().bytes(1, "tenants/current/users/current");
        w.unary(p.conn, &format!("{GSS}JoinGameSession"), Some(&p.token), &Msg::new().bytes(1, &gs_name).msg(3, &player).into_bytes())
    };
    write(&w, &host, "docs/Match/start", Fields::new().with("round", Value::Int(1)), None);
    let early = sign_in(&w, &dev_ticket("Bia"));
    assert_eq!(join(&early), Err(9), "not during a match");
    write(&w, &host, "docs/Match/end", Fields::new().with("round", Value::Int(1)), None);
    w.advance(5.0);
    assert!(join(&early).is_ok(), "right after the verdict");
    w.advance(15.0);
    let late = sign_in(&w, &dev_ticket("Caio"));
    assert_eq!(join(&late), Err(9), "the vote has begun");
    assert_eq!(w.core.counts()["room"].players, 2);
}

/// A room of a game that fills its lobbies takes a player by its id at a match's start too, not later in it, nor in
/// the vote.
#[test]
fn a_room_of_a_game_that_fills_its_lobbies_takes_players_at_a_matchs_start() {
    let w = world(windowed());
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let (gs_name, _) = create_room(&w, &host, "fill-room");
    join_session(&w, &mut host);
    let join = |p: &Player| {
        let player = Msg::new().bytes(1, "tenants/current/users/current");
        w.unary(p.conn, &format!("{GSS}JoinGameSession"), Some(&p.token), &Msg::new().bytes(1, &gs_name).msg(3, &player).into_bytes())
    };
    write(&w, &host, "docs/Match/start", Fields::new().with("round", Value::Int(1)), None);
    w.advance(1.0);
    assert!(join(&sign_in(&w, &dev_ticket("Bia"))).is_ok(), "at the match's start");
    w.advance(60.0);
    assert_eq!(join(&sign_in(&w, &dev_ticket("Dani"))), Err(9), "not later in the match");
    write(&w, &host, "docs/Match/end", Fields::new().with("round", Value::Int(1)), None);
    w.advance(20.0);
    assert_eq!(join(&sign_in(&w, &dev_ticket("Caio"))), Err(9), "the vote has begun");
    assert_eq!(w.core.counts()["fill-room"].players, 2);
}

/// A game that keeps its rooms' settings in documents, lists its members by user and waits for receipts.
struct Settled;

impl GameRules for Settled {
    fn own_messages_return(&self) -> bool {
        true
    }
    fn latency_region(&self) -> Option<&str> {
        Some("here")
    }
    fn search_finds(&self, _config: &str, wanted: &Fields, room: &Fields, _players: usize) -> bool {
        wanted.0.iter().all(|(k, v)| room.get(k) == Some(v))
    }
    fn room_capacity(&self, _mode: &str, attributes: &Fields) -> Option<usize> {
        attributes.get("size")?.as_int().map(|n| n as usize)
    }
    fn members_by_user(&self, _mode: &str) -> bool {
        true
    }
    fn room_properties(&self, _mode: &str) -> bool {
        true
    }
    fn room_open(&self, _mode: &str, meta: &Fields) -> bool {
        meta.get("open") != Some(&Value::Bool(false))
    }
    fn room_kind(&self, _mode: &str, attributes: &Fields) -> &'static str {
        if attributes.get("public") == Some(&Value::Int(1)) { "room-public" } else { "room-private" }
    }
}

fn settled() -> World {
    World::with_rules(CoreConfig::default(), Policy::default(), Arc::new(Settled))
}

const SEND: &str = "/nn.npln.messaging.v1.Messaging/SendMessage";
const ACK: &str = "/nn.npln.messaging.v1.Messaging/SendAck";

fn message_to(p: &Player, id: &str) -> Msg {
    Msg::new().bytes(1, &p.user).bytes(2, &p.user).msg(3, &Msg::new().bytes(1, id).bytes(4, "DeviceId")).bytes(4, "r1")
}

#[test]
fn a_message_to_oneself_returns_only_where_the_game_wants_it() {
    for (w, returns) in [(settled(), true), (world(Policy::default()), false)] {
        let a = sign_in(&w, &dev_ticket("Ana"));
        let mut inbox = open_inbox(&w, &a);
        w.unary(a.conn, SEND, Some(&a.token), &message_to(&a, "m1").0).unwrap();
        let got = messages(&mut inbox);
        assert_eq!(got.len(), usize::from(returns));
        if let Some(m) = got.first() {
            let received = wire::bytes_field(m, 1).unwrap().unwrap();
            let message = wire::bytes_field(received, 1).unwrap().unwrap();
            assert_eq!(wire::str_field(message, 1).unwrap().as_deref(), Some("m1"));
        }
    }
}

#[test]
fn a_receipt_reaches_the_messages_sender_with_the_messages_id() {
    let w = settled();
    let a = sign_in(&w, &dev_ticket("Ana"));
    let mut inbox = open_inbox(&w, &a);
    let ack = Msg::new().bytes(1, "m1").bytes(2, &a.user);
    w.unary(a.conn, ACK, Some(&a.token), &Msg::new().bytes(1, &a.user).msg(2, &ack).bytes(3, "r2").0).unwrap();
    let got = messages(&mut inbox);
    let received = wire::bytes_field(&got[0], 2).unwrap().expect("a receipt");
    assert_eq!(wire::bytes_field(received, 1).unwrap(), Some(ack.0.as_slice()));
    assert_eq!(wire::str_field(received, 2).unwrap().as_deref(), Some(a.user.as_str()));
    assert_eq!(wire::str_field(received, 3).unwrap().as_deref(), Some("r2"));
}

#[test]
fn receipts_and_messages_do_not_reach_strangers() {
    let w = settled();
    let a = sign_in(&w, &seat_ticket("Ana", "s1"));
    let b = sign_in(&w, &seat_ticket("Bia", "s2"));
    let entry = |name: &str, id: &str| lobby::RosterEntry { session_id: id.into(), name: name.into(), alive: true, friends: Vec::new() };
    w.core.roster(vec![entry("Ana", "s1"), entry("Bia", "s2")]);
    let mut inbox = open_inbox(&w, &b);
    let ack = Msg::new().bytes(1, "m1").bytes(2, &b.user);
    w.unary(a.conn, ACK, Some(&a.token), &Msg::new().bytes(1, &a.user).msg(2, &ack).bytes(3, "r").0).unwrap();
    w.unary(a.conn, SEND, Some(&a.token), &Msg::new().bytes(1, &a.user).bytes(2, &b.user).msg(3, &Msg::new().bytes(1, "m")).bytes(4, "r").0).unwrap();
    assert!(messages(&mut inbox).is_empty());
}

#[test]
fn rooms_are_found_by_their_settings_while_they_take_players() {
    let w = settled();
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let guest = sign_in(&w, &dev_ticket("Bia"));
    let third = sign_in(&w, &dev_ticket("Caio"));
    let settings = |public: i64| Fields::new().with("public", Value::Int(public)).with("size", Value::Int(2));
    let (name, gs) = create_room_with(&w, &host, "room", &settings(1));
    assert_eq!(wire::varint_field(&gs, 2).unwrap(), Some(2), "the size its creator gave it");
    join_session(&w, &mut host);
    let public = Fields::new().with("public", Value::Int(1));
    assert_eq!(find_rooms(&w, &guest, "rooms", &public), [name.clone()]);
    assert!(find_rooms(&w, &guest, "rooms", &Fields::new().with("public", Value::Int(0))).is_empty());

    // New settings: the server's copy follows, and the search with it.
    send_frame(&w, &mut host, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, false, "docs/__gs/s")));
    write(&w, &host, "docs/__gs/m", Fields::new().with("prp", Value::Map(settings(0))), Some(&["prp"]));
    let copy = changes(&pushes(&mut host)).into_iter().find(|c| c.2 == "docs/__gs/s").expect("the copy is published");
    assert_eq!(copy.3.get("prp"), Some(&Value::Map(settings(0))));
    assert!(find_rooms(&w, &guest, "rooms", &public).is_empty());
    write(&w, &host, "docs/__gs/m", Fields::new().with("prp", Value::Map(settings(1))), Some(&["prp"]));

    // The copy is the server's alone.
    let _ = try_write(&w, &host, "docs/__gs/s", Fields::new().with("prp", Value::Int(1)));
    assert_eq!(get(&w, &host, "docs/__gs/s").unwrap().get("prp"), Some(&Value::Map(settings(1))));

    // Shut by the game, then open again, then full.
    write(&w, &host, "docs/__gs/m", Fields::new().with("open", Value::Bool(false)), Some(&["open"]));
    assert!(find_rooms(&w, &guest, "rooms", &public).is_empty());
    assert_eq!(join_room(&w, &guest, &name), Err(9));
    write(&w, &host, "docs/__gs/m", Fields::new().with("open", Value::Bool(true)), Some(&["open"]));
    join_room(&w, &guest, &name).unwrap();
    assert!(find_rooms(&w, &third, "rooms", &public).is_empty());
    assert_eq!(join_room(&w, &third, &name), Err(9));
}

#[test]
fn a_member_gives_its_own_document_attributes_and_nothing_else() {
    let w = settled();
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let mut guest = sign_in(&w, &dev_ticket("Bia"));
    let (name, _) = create_room(&w, &host, "room");
    join_session(&w, &mut host);
    join_room(&w, &guest, &name).unwrap();
    join_session(&w, &mut guest);
    send_frame(&w, &mut host, Msg::new().bytes(1, "userSessions/current").msg(3, &listen(2, true, "docs/__us")));
    let own = format!("docs/__us/{}", guest.uid);
    let att = Value::Map(Fields::new().with("mainuser", Value::str("x")));
    write(&w, &guest, &own, Fields::new().with("att", att.clone()).with("uid", Value::str("someone")), None);
    let seen = changes(&pushes(&mut host)).into_iter().find(|c| c.2 == own).expect("the others see it");
    assert_eq!(seen.3.get("att"), Some(&att));
    assert_eq!(seen.3.get("uid"), Some(&Value::str(guest.uid.as_str())), "the rest is the server's");
    // Nobody else's.
    let _ = try_write(&w, &host, &own, Fields::new().with("att", Value::Int(1)));
    assert_eq!(get(&w, &host, &own).unwrap().get("att"), Some(&att));
}

#[test]
fn the_latency_server_is_this_one_in_the_games_region() {
    let w = settled();
    let a = sign_in(&w, &dev_ticket("Ana"));
    let path = "/nn.npln.matchmaking.v1.GameSessionService/ListLatencyMeasurementServers";
    let reply = w.unary(a.conn, path, Some(&a.token), &Msg::new().bytes(1, "tenants/current").0).unwrap();
    let server = wire::bytes_field(&reply, 1).unwrap().expect("one server");
    assert_eq!(wire::str_field(server, 2).unwrap().as_deref(), Some("here"));
    assert!(wire::varint_field(server, 4).unwrap().is_some_and(|port| port > 0));
    let plain = world(Policy::default());
    let b = sign_in(&plain, &dev_ticket("Bia"));
    assert!(plain.unary(b.conn, path, Some(&b.token), &Msg::new().bytes(1, "tenants/current").0).unwrap().is_empty());
}

#[test]
fn the_listing_shows_a_rooms_kind_and_its_matches_by_the_games_word() {
    let w = settled();
    let mut host = sign_in(&w, &dev_ticket("Ana"));
    let public = |n: i64| Fields::new().with("public", Value::Int(n));
    create_room_with(&w, &host, "room", &public(1));
    join_session(&w, &mut host);
    let row = || w.core.listing().lobbies[0].clone();
    let open = |yes: bool| write(&w, &host, "docs/__gs/m", Fields::new().with("open", Value::Bool(yes)), Some(&["open"]));
    open(true);
    assert_eq!((row().kind, row().state.as_str(), row().started_at, row().ended_at), ("room-public", "open", None, None));
    open(false);
    let started = row().started_at;
    assert!(row().state.as_str() == "in_event" && started.is_some() && row().ended_at.is_none());
    w.advance(60.0);
    open(false);
    assert_eq!(row().started_at, started, "the same match");
    open(true);
    assert!(row().state.as_str() == "intermission" && row().started_at.is_none() && row().ended_at > started);
    write(&w, &host, "docs/__gs/m", Fields::new().with("prp", Value::Map(public(0))), Some(&["prp"]));
    assert_eq!(row().kind, "room-private");
}

/// A game whose searches say whom they meet, that has rounds, and that answers the leaderboard's calls.
#[derive(Debug)]
struct Grouped;
impl GameRules for Grouped {
    fn match_group(&self, _mode: &str, attributes: &Fields) -> Option<lobby::rules::MatchGroup> {
        let players = attributes.get("n")?.as_int()? as usize;
        Some(lobby::rules::MatchGroup { key: format!("{players}"), players })
    }
    fn search_over(&self, _mode: &str, s: &lobby::Search) -> bool {
        s.waited >= if s.moves == Some(true) { 5.0 } else { 20.0 }
    }
    fn session(&self, _lobby: &str, _mode: &str, _build: Option<&'static str>) -> Box<dyn SessionRules> {
        Box::new(Rounds)
    }
    fn call(&self, path: &str, user: &str, _name: Option<&str>, _body: &[u8], _now: f64) -> Option<Result<Vec<u8>, (u32, String)>> {
        matches!(path, lobby::leaderboard::GET_SEASON | lobby::leaderboard::ISSUE_UPLOAD).then(|| Ok(user.as_bytes().to_vec()))
    }
}
#[derive(Debug)]
struct Rounds;
impl SessionRules for Rounds {
    fn create_round(&mut self, round: &lobby::rules::Round, members: &[(u32, String)], now: f64) -> Option<(String, Vec<Document>)> {
        assert_eq!((members.len(), round.config.as_str(), round.scope.as_str()), (2, "c", "s"));
        Some(("rounds/c".into(), vec![Document::new("docs/__rs/c", Fields::new().with("status", Value::Int(1)), now as u64)]))
    }
}

fn search_for(w: &World, p: &mut Player, n: i64) {
    let player = Msg::new().bytes(1, "tenants/current/users/current").msg(2, &Fields::new().with("n", Value::Int(n)).encode());
    search_with(w, p, "play", &player).unwrap();
}

/// The state a search ended with, if it did.
fn search_end(p: &mut Player) -> Option<u64> {
    drain(p.track.as_mut().unwrap()).iter().find_map(|o| if let Out::Message(m) = o { wire::varint_field(m, 5).unwrap() } else { None })
}

#[test]
fn searches_that_want_the_same_meet_and_the_others_time_out() {
    let w = World::with_rules(CoreConfig::default(), Policy::default(), Arc::new(Grouped));
    let (mut a, mut b) = (sign_in(&w, &dev_ticket("Ana")), sign_in(&w, &dev_ticket("Bia")));
    search_for(&w, &mut a, 4);
    search_for(&w, &mut b, 2);
    w.advance(19.0);
    assert_eq!((search_end(&mut a), search_end(&mut b)), (None, None));
    w.advance(2.0);
    assert_eq!((search_end(&mut a), search_end(&mut b)), (Some(4), Some(4)));
    // at once for something else: it goes through the game's modes
    search_for(&w, &mut a, 3);
    w.advance(6.0);
    assert_eq!(search_end(&mut a), Some(4));
    // a search for something else replaces one that was not ended
    search_for(&w, &mut a, 4);
    search_for(&w, &mut a, 2);
    search_for(&w, &mut b, 2);
    assert!(assignment(&mut a).is_some() || assignment(&mut b).is_some());
    join_session(&w, &mut a);
    join_session(&w, &mut b);

    let round = |users: &[&str]| {
        let m = Msg::new().bytes(2, "roundConfigs/c").bytes(3, "tenants/current/gameRecordScopes/s");
        Msg::new().msg(1, &users.iter().fold(m, |m, u| m.bytes(4, format!("tenants/current/users/{u}")))).into_bytes()
    };
    let create = "/nn.npln.gamesync.v1.Gamesync/CreateRound";
    let made = w.unary(a.gs_conn, create, Some(&a.token), &round(&[&a.uid, &b.uid])).unwrap();
    assert_eq!(wire::str_field(&made, 1).unwrap().as_deref(), Some("rounds/c"));
    assert_eq!(get(&w, &b, "docs/__rs/c").unwrap().get("status"), Some(&Value::Int(1)));
    assert!(w.unary(a.gs_conn, create, Some(&a.token), &round(&[&a.uid, "someone-else"])).is_err());

    let season = w.unary(a.conn, lobby::leaderboard::GET_SEASON, Some(&a.token), &[]).unwrap();
    assert_eq!(season, a.uid.as_bytes(), "asked with the caller's id");
    assert!(w.unary(a.conn, lobby::leaderboard::GET_HOLDER, Some(&a.token), &[]).is_err(), "what the rules leave stays unimplemented");
    // a ghost upload goes to the rules too; a download they leave stays unimplemented
    let upload = w.unary(a.conn, lobby::leaderboard::ISSUE_UPLOAD, Some(&a.token), &[]).unwrap();
    assert_eq!(upload, a.uid.as_bytes());
    assert!(w.unary(a.conn, lobby::leaderboard::ISSUE_ATTACHMENT, Some(&a.token), &[]).is_err());
}
