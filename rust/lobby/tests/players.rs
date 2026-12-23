// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! A server program that knows its players itself (`lobby::players`): they are known by their account, whatever they
//! are called.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use lobby::testkit::*;
use lobby::value::{Fields, Value};
use lobby::wire::{self, Msg};
use lobby::{users, Core, CoreConfig, GameRules, Known, NoRules, Players, RosterEntry};

const FRIENDS: &str = "/nn.npln.friends.v1.Friends/SubscribeFriendUsers";
const QUERY: &str = "/nn.npln.auth.v1.UserService/QueryUserExternalIds";

/// Tokens and whose they are: (account, name).
#[derive(Default)]
struct Accounts {
    tokens: Mutex<HashMap<String, (String, String)>>,
    asked_from: Mutex<Vec<Option<IpAddr>>>,
}

impl Accounts {
    fn put(&self, token: &str, account: &str, name: &str) {
        self.tokens.lock().unwrap().insert(token.into(), (account.into(), name.into()));
    }
}

impl Players for Accounts {
    fn sign_in(&self, token: &str, peer: Option<IpAddr>) -> Result<Known, String> {
        self.asked_from.lock().unwrap().push(peer);
        let known = self.tokens.lock().unwrap().get(token).cloned();
        let (key, name) = known.ok_or("this account can't play here")?;
        Ok(Known { key, name })
    }
}

fn accounts() -> Arc<Accounts> {
    let accounts = Accounts::default();
    accounts.put("t-ana", "acc-1", "Ana");
    accounts.put("t-bia", "acc-2", "Bia");
    Arc::new(accounts)
}

fn entry(key: &str, friends: &[&str]) -> RosterEntry {
    RosterEntry { session_id: key.into(), name: key.into(), alive: true, friends: friends.iter().map(|f| f.to_string()).collect() }
}

/// The users a friend list names.
fn friends(w: &World, p: &Player) -> Option<Vec<String>> {
    let (_, mut rx) = w.call(p.conn, FRIENDS, Some(&p.token), Some(&Msg::new().bytes(1, &p.user).0), true);
    let first = messages(&mut rx).into_iter().next()?;
    let user = |group: &[u8]| wire::str_field(wire::bytes_field(group, 2).unwrap().unwrap(), 2).unwrap().unwrap();
    Some(wire::repeated_bytes(&first, 1).unwrap().into_iter().map(user).collect())
}

#[test]
fn the_program_says_who_plays() {
    let accounts = accounts();
    // Nobody plays without signing in, though the config does not ask for it.
    let w = World::with_players(CoreConfig::default(), Arc::new(NoRules), accounts.clone());
    let ana = sign_in_from(&w, "t-ana", Some("203.0.113.4")).unwrap();
    assert_eq!(ana.uid, users::ticket_user_id("acc-1"), "by its account, not its name");
    assert_eq!(accounts.asked_from.lock().unwrap().as_slice(), [Some("203.0.113.4".parse().unwrap())]);
    for token in ["t-cid", "dev", &dev_ticket("Ana")] {
        assert_eq!(sign_in_from(&w, token, None).err(), Some(16), "{token}");
    }
    accounts.put("t-nobody", "", "Nobody");
    accounts.put("t-blank", "acc-9", "\u{200B}");
    assert!(sign_in_from(&w, "t-nobody", None).is_err() && sign_in_from(&w, "t-blank", None).is_err());

    // The voice relay asks the same.
    assert_eq!(w.core.voice_user("t-ana"), Some(ana.uid.clone()));
    assert_eq!(w.core.voice_user("t-cid"), None);

    // What a mod works a player's external id out from is the account too.
    let bia = sign_in(&w, "t-bia");
    let ask = Msg::new().bytes(1, format!("tenants/current/users/{}", ana.uid)).bytes(2, [1u8]);
    let reply = w.unary(bia.conn, QUERY, Some(&bia.token), &Msg::new().bytes(1, "tenants/current").msg(3, &ask).0).unwrap();
    let ext = wire::bytes_field(wire::repeated_bytes(&reply, 1).unwrap()[0], 3).unwrap().unwrap();
    assert_eq!(wire::str_field(ext, 2).unwrap().unwrap(), format!("{:016x}", lobby::ticket_account_id("acc-1")));
}

#[test]
fn a_new_name_is_the_same_player() {
    let accounts = accounts();
    let w = World::with_players(CoreConfig::default(), Arc::new(NoRules), accounts.clone());
    let before = sign_in(&w, "t-ana");
    accounts.put("t-ana", "acc-1", "Anabel");
    accounts.put("t-new", "acc-3", "Ana");
    let after = sign_in(&w, "t-ana");
    assert_eq!(before.uid, after.uid);
    assert_ne!(sign_in(&w, "t-new").uid, after.uid, "who takes the old name is somebody else");
}

#[test]
fn friends_and_ended_players_are_told_by_account() {
    let accounts = accounts();
    let w = World::with_players(CoreConfig::default(), Arc::new(NoRules), accounts.clone());
    let (ana, bia) = (sign_in(&w, "t-ana"), sign_in(&w, "t-bia"));
    let mut here = w.core.live_sessions();
    here.sort();
    assert_eq!(here, ["acc-1", "acc-2"]);
    assert!(friends(&w, &ana).is_none(), "the list waits for the program's word: nobody is a friend by default");
    w.core.roster(vec![entry("acc-1", &["acc-2"]), entry("acc-2", &["acc-1"])]);
    assert_eq!(friends(&w, &ana).unwrap(), [bia.user.as_str()]);
    assert!(w.core.voice_friends(&ana.uid, &bia.uid));

    let mut bia = bia;
    search(&w, &mut bia, "race");
    w.advance(11.0);
    assert_eq!(w.core.counts()["race"].players, 1);
    w.core.roster(vec![RosterEntry { alive: false, ..entry("acc-2", &[]) }]);
    w.advance(120.0);
    assert!(w.core.counts().get("race").is_none_or(|c| c.players == 0), "who plays no longer leaves its lobby");
}

/// A running game shows its token to a lobby that started since, and nothing else.
#[test]
fn a_restarted_lobby_still_knows_the_account() {
    let cfg = || CoreConfig { token_secret: Some(vec![7; 32]), ..CoreConfig::default() };
    let accounts = accounts();
    let w = World::with_players(cfg(), Arc::new(NoRules), accounts.clone());
    let ana = sign_in(&w, "t-ana");
    let refreshed = {
        let reply = w.unary(ana.conn, REFRESH, Some(&ana.token), &Msg::new().bytes(1, &ana.token).0).unwrap();
        let token = wire::bytes_field(&reply, 1).unwrap().map(<[u8]>::to_vec).unwrap_or(reply);
        lobby::msgs::texts(&token).into_iter().find(|t| t.matches('.').count() == 2).expect("a token")
    };
    for token in [ana.token.clone(), refreshed] {
        let again = World::with_players(cfg(), Arc::new(NoRules), accounts.clone());
        let back = Player { conn: again.id(), gs_conn: again.id(), token, track: None, kus: None, ticket: String::new(), user: ana.user.clone(), uid: ana.uid.clone() };
        let (_, _keep) = again.call(back.conn, FRIENDS, Some(&back.token), Some(&Msg::new().bytes(1, &back.user).0), true);
        assert_eq!(again.core.unknown_sessions(), ["acc-1"], "asked about by account");
        again.core.roster(vec![entry("acc-1", &[])]);
        assert_eq!(again.core.live_sessions(), ["acc-1"]);
    }
}

/// A game that writes another name than its player's: `docs/Profile/<user id>` is its own.
struct Profiles;
impl GameRules for Profiles {
    fn name_field(&self, name: &str, writer: &str, _ussid: u32) -> Option<&'static str> {
        (name.strip_prefix("docs/Profile/")? == writer).then_some("name")
    }
}

#[test]
fn bans_go_by_account() {
    let accounts = accounts();
    let w = World::with_players(CoreConfig::default(), Arc::new(Profiles), accounts.clone());
    let ana = sign_in(&w, "t-ana");
    let doc = Msg::new().bytes(1, format!("docs/Profile/{}", ana.uid)).msg(2, &Fields::new().with("name", Value::str("Bia")).encode());
    let write = Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().msg(1, &doc))).into_bytes();
    assert_eq!(w.unary(w.id(), WRITE, Some(&ana.token), &write), Err(7));
    let bans = w.core.pending_bans();
    assert_eq!((bans.len(), bans[0].name.as_str()), (1, "acc-1"));
    accounts.put("t-ana", "acc-1", "Anabel");
    assert_eq!(sign_in_from(&w, "t-ana", None).err(), Some(7), "another name does not lift it");

    w.core.bans_delivered(&bans);
    w.core.set_bans(&["acc-2".into()], &[]);
    assert!(sign_in_from(&w, "t-ana", None).is_ok(), "the program lifted it");
    assert_eq!(sign_in_from(&w, "t-bia", None).err(), Some(7));
    assert_eq!(w.core.voice_user("t-bia"), None);
}

/// A game that keeps the start of a user id only.
#[test]
fn short_user_ids_lead_to_the_account() {
    struct Short;
    impl GameRules for Short {
        fn user_id(&self, _tenant: &str, id: &str) -> String {
            id[..28].to_owned()
        }
    }
    let w = World::with_players(CoreConfig::default(), Arc::new(Short), accounts());
    let (ana, bia) = (sign_in(&w, "t-ana"), sign_in(&w, "t-bia"));
    assert!(users::ticket_user_id("acc-1").starts_with(&ana.uid) && ana.uid.len() == 28);
    w.core.roster(vec![entry("acc-1", &["acc-2"]), entry("acc-2", &["acc-1"])]);
    assert_eq!(friends(&w, &ana).unwrap(), [bia.user.as_str()]);
}

/// Seat tickets go on as they were: their tokens carry nothing new.
#[test]
fn a_seat_ticket_has_no_key_of_its_own() {
    use base64::Engine;
    let claims = |w: &World, token: &str| {
        let p = sign_in(w, token);
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.token.split('.').nth(1).unwrap()).unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let core = Core::with_clock(CoreConfig::default(), Default::default(), Arc::new(|| 1_800_000_000.0));
    let seats = claims(&World::of(core, Arc::default()), &dev_ticket("Ana"));
    assert!(seats["name"] == "Ana" && seats.get("key").is_none());
    let own = claims(&World::with_players(CoreConfig::default(), Arc::new(NoRules), accounts()), "t-ana");
    assert!(own["name"] == "Ana" && own["key"] == "acc-1");
}