// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What a game is given to sign its player in with: a key that plays that game, and can't be used to take the account
//! away from its player. And, beside it, the changes to an account that are made in the Discord server alone.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use identity::discord::DiscordLinks;
use identity::http::{Accounts, NoSeats};
use identity::provider::{router, Provider};
use identity::registry::Registry;
use identity::token::{Issuer, TokenError, Verifier};
use serde_json::{json, Value};
use tower::ServiceExt;

const ISS: &str = "https://id.example.net";
const SF: &str = "https://play.example.net:8001";
const NOW_MS: u64 = 1_800_000_000_000;
const NOW: u64 = NOW_MS / 1000;
const BOT: &str = "a-long-random-link-token-for-the-bot-0123456789";
const STATS: &str = "a-stats-token";
/// Discord accounts made years ago.
const ANA: &str = "175928847299117063";
const BIA: &str = "175928847299117064";

struct Idp {
    app: Router,
    accounts: Accounts,
}

fn issuer() -> Issuer {
    Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600)
}

/// An Identity Provider with Discord required; `only_there`: accounts change on the site alone.
fn idp(only_there: bool, change: impl FnOnce(Provider) -> Provider) -> Idp {
    let links = DiscordLinks {
        token: BOT.into(),
        invite_url: Some("https://discord.gg/example".into()),
        min_account_age_days: 7,
        required: true,
        changes_only_here: only_there,
        ..DiscordLinks::default()
    };
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats))
        .with_games([("starfoxmp", "Star Fox"), ("mkwmp", "MKW")].map(|(k, v)| (k.into(), v.into())).into())
        .with_game_aliases([("spaceanimalsmp".to_string(), "starfoxmp".to_string())].into())
        .with_stats_token(Some(STATS.into()))
        .with_discord(Some(Arc::new(links)));
    let provider = change(Provider::new(accounts.clone(), issuer(), "Infinity Official"));
    let app = router(provider).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    Idp { app, accounts }
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

impl Idp {
    async fn call(&self, method: &str, path: &str, bearer: &str, body: Value) -> (StatusCode, Value) {
        let mut r = Request::builder().method(method).uri(format!("/identity/v1{path}")).header("content-type", "application/json");
        if !bearer.is_empty() {
            r = r.header("authorization", format!("Bearer {bearer}"));
        }
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let res = self.app.clone().oneshot(r.body(body).unwrap()).await.unwrap();
        let status = res.status();
        (status, serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
    }

    /// A gamertag tied to `discord`, with a device key on this device: (its PIN, the key).
    fn player(&self, name: &str, discord: &str) -> (String, String) {
        let r = self.accounts.registry();
        (r.register_discord(name, discord, NOW).unwrap(), r.add_device(name, "Windows PC", NOW).unwrap())
    }

    async fn sign_in(&self, name: &str, secret: &str) -> Result<String, String> {
        let (st, r) = self.call("POST", "/presence", "", json!({"name": name, "pin": secret})).await;
        if st == StatusCode::OK { Ok(r["token"].as_str().unwrap().into()) } else { Err(code(&r).into()) }
    }

    /// A play key for `game` ("": every game), asked for with the sign-in `t`: (its id, the key).
    async fn play_key(&self, t: &str, game: &str) -> (String, String) {
        let body = if game.is_empty() { json!({}) } else { json!({"game": game}) };
        let (st, r) = self.call("POST", "/play-keys", t, body).await;
        assert_eq!(st, StatusCode::CREATED, "{r}");
        (r["id"].as_str().unwrap().into(), r["key"].as_str().unwrap().into())
    }

    fn befriend(&self, a: &str, b: &str) {
        let r = self.accounts.registry();
        r.request_friend(a, b, NOW).unwrap();
        r.accept_friend(b, a, NOW).unwrap();
    }

    fn uid(&self, name: &str) -> String {
        self.accounts.registry().uid(name).unwrap()
    }
}

/// With its key a game plays as the player: signs in, takes a pass for any server, sees friends, says what is played.
#[tokio::test]
async fn a_play_key_plays_its_game() {
    let i = idp(false, |p| p);
    let (_, key) = i.player("Ana", ANA);
    i.player("Bia", BIA);
    i.befriend("Ana", "Bia");
    let launcher = i.sign_in("Ana", &key).await.unwrap();
    // Asked for by the game's other id: one game.
    let (id, play) = i.play_key(&launcher, "spaceanimalsmp").await;
    // What every released game takes for a device key: "d.", 8 hex digits, ".", 32 hex digits.
    let hex = |t: &str| t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let parts: Vec<&str> = play.split('.').collect();
    assert!(matches!(parts[..], ["d", a, b] if a == id && a.len() == 8 && b.len() == 32 && hex(a) && hex(b)), "{play}");

    let (st, r) = i.call("POST", "/presence", "", json!({"name": "ana", "pin": play})).await;
    assert_eq!((st, &r["name"], &r["onlyGame"], &r["uid"]), (StatusCode::OK, &json!("Ana"), &json!("starfoxmp"), &json!(i.uid("Ana"))), "{r}");
    let game = r["token"].as_str().unwrap();
    // A pass says which game it is for, whether or not the game thought of it, and no other game's server takes it.
    for body in [json!({"aud": SF}), json!({"aud": SF, "game": "starfoxmp"}), json!({"aud": SF, "game": "spaceanimalsmp"})] {
        let (st, r) = i.call("POST", "/tokens", game, body).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        let claims = issuer().verifier().verify(r["token"].as_str().unwrap(), Some(SF), NOW).unwrap();
        assert_eq!((claims.uid, claims.game.as_deref()), (Some(i.uid("Ana")), Some("starfoxmp")));
    }
    let (st, r) = i.call("GET", "/friends", game, Value::Null).await;
    assert_eq!((st, &r["friends"][0]["name"]), (StatusCode::OK, &json!("Bia")));
    let (st, _) = i.call("PUT", "/presence/activity", game, json!({"game": "spaceanimalsmp", "server": SF})).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, r) = i.call("POST", "/invites", game, json!({"data": "01", "game": "starfoxmp"})).await;
    assert_eq!((st, &r["sent"]), (StatusCode::OK, &json!(["Bia"])));
    // The launcher's own sign-in goes on beside it.
    assert_eq!(i.call("GET", "/friends", &launcher, Value::Null).await.0, StatusCode::OK);
}

/// One key for every game on the computer: what the games of one account file share. A pass names the game it was asked for.
#[tokio::test]
async fn one_play_key_plays_every_game() {
    let i = idp(false, |p| p);
    let (_, key) = i.player("Ana", ANA);
    let launcher = i.sign_in("Ana", &key).await.unwrap();
    let (id, play) = i.play_key(&launcher, "").await;
    let (st, r) = i.call("POST", "/presence", "", json!({"name": "Ana", "pin": play})).await;
    assert_eq!((st, &r["onlyPlays"], &r["onlyGame"]), (StatusCode::OK, &json!(true), &Value::Null), "{r}");
    let games = r["token"].as_str().unwrap();
    for game in [None, Some("starfoxmp"), Some("mkwmp")] {
        let (st, r) = i.call("POST", "/tokens", games, json!({"aud": SF, "game": game})).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        assert_eq!(issuer().verifier().verify(r["token"].as_str().unwrap(), Some(SF), NOW).unwrap().game.as_deref(), game);
    }
    for game in ["starfoxmp", "mkwmp"] {
        let (st, r) = i.call("PUT", "/presence/activity", games, json!({"game": game, "server": SF})).await;
        assert_eq!(st, StatusCode::NO_CONTENT, "{r}");
    }
    let listed = i.call("GET", "/play-keys", &launcher, Value::Null).await.1;
    assert_eq!((&listed["playKeys"][0]["id"], &listed["playKeys"][0]["game"]), (&json!(id), &Value::Null), "{listed}");
    let (st, r) = i.call("POST", "/play-keys", &launcher, json!({"game": "*"})).await;
    assert_eq!((st, code(&r)), (StatusCode::BAD_REQUEST, "GAME_INVALID"));
    // The player's own sign-in says nothing of the kind.
    let own = i.call("POST", "/presence", "", json!({"name": "Ana", "pin": key})).await.1;
    assert!(own.get("onlyPlays").is_none() && own.get("onlyGame").is_none(), "{own}");
}
/// Nothing a game does with its key takes the account from its player, shows where else they are signed in, or speaks for
/// another game.
#[tokio::test]
async fn a_play_key_changes_nothing_of_the_account() {
    let i = idp(false, |p| p);
    let (pin, key) = i.player("Ana", ANA);
    i.player("Bia", BIA);
    i.befriend("Ana", "Bia");
    let launcher = i.sign_in("Ana", &key).await.unwrap();
    let device = i.call("GET", "/devices", &launcher, Value::Null).await.1["devices"][0]["id"].as_str().unwrap().to_string();
    let (_, play) = i.play_key(&launcher, "starfoxmp").await;
    let (other, _) = i.play_key(&launcher, "mkwmp").await;
    let (_, every) = i.play_key(&launcher, "").await;
    let game = i.sign_in("Ana", &play).await.unwrap();
    let none = Value::Null;
    let mut tries = vec![];
    for (key, signed_in) in [(&play, game.clone()), (&every, i.sign_in("Ana", &every).await.unwrap())] {
        tries.extend([
            ("DELETE", "/profiles/Ana".to_string(), String::new(), json!({"pin": key})),
            ("PUT", "/players/me/name".into(), signed_in.clone(), json!({"name": "Stolen"})),
            ("PUT", "/players/me/friends-visibility".into(), signed_in.clone(), json!({"friendsVisibility": "everyone"})),
            ("GET", "/devices".into(), signed_in.clone(), none.clone()),
            ("DELETE", format!("/devices/{device}"), signed_in.clone(), none.clone()),
            ("POST", "/play-keys".into(), signed_in.clone(), json!({"game": "starfoxmp"})),
            ("POST", "/play-keys".into(), signed_in.clone(), json!({})),
            ("GET", "/play-keys".into(), signed_in.clone(), none.clone()),
            ("DELETE", "/friends/Bia".into(), signed_in.clone(), none.clone()),
            ("DELETE", format!("/play-keys/{other}"), signed_in, none.clone()),
        ]);
    }
    tries.extend([
        // another game's
        ("POST", "/tokens".into(), game.clone(), json!({"aud": SF, "game": "mkwmp"})),
        ("PUT", "/presence/activity".into(), game.clone(), json!({"game": "mkwmp", "server": SF})),
        ("POST", "/invites".into(), game.clone(), json!({"data": "01", "game": "mkwmp"})),
        ("GET", "/invites?game=mkwmp".into(), game, none),
    ]);
    for (method, path, bearer, body) in tries {
        let (st, r) = i.call(method, &path, &bearer, body).await;
        assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "KEY_LIMITED"), "{method} {path}: {r}");
        assert!(r["error"]["message"].as_str().unwrap().len() < 200);
    }
    // Nor does it tie an untied gamertag to someone else's Discord account.
    i.accounts.registry().unlink_discord("Ana", NOW).unwrap();
    let (st, r) = i.call("POST", "/discord/link", BOT, json!({"discordId": "175928847299117070", "name": "Ana", "pin": play})).await;
    assert_eq!((st, code(&r)), (StatusCode::UNAUTHORIZED, "PIN_WRONG"));
    i.accounts.registry().link_discord("Ana", &pin, ANA, NOW).unwrap();
    // All of it still stands, and a game's tries never counted as guesses at the PIN.
    assert_eq!(i.call("GET", "/friends", &launcher, Value::Null).await.1["friends"][0]["name"], "Bia");
    assert!(i.sign_in("Ana", &pin).await.is_ok() && i.sign_in("Ana", &key).await.is_ok());
    assert_eq!(i.call("GET", "/play-keys", &launcher, Value::Null).await.1["playKeys"].as_array().unwrap().len(), 3);
}

/// A game asks for friends, accepts them, and says no to a request or takes its own back. The end of a friendship is the
/// player's: with what they signed in with themselves.
#[tokio::test]
async fn a_game_ends_no_friendship() {
    let i = idp(false, |p| p);
    let ((_, key), (_, bias)) = (i.player("Ana", ANA), i.player("Bia", BIA));
    let (ana, bia) = (i.sign_in("Ana", &key).await.unwrap(), i.sign_in("Bia", &bias).await.unwrap());
    let (_, play) = i.play_key(&ana, "starfoxmp").await;
    let signed = i.call("POST", "/presence", "", json!({"name": "Ana", "pin": play})).await.1;
    assert_eq!(signed["keepsFriends"], true, "{signed}");
    assert!(i.call("POST", "/presence", "", json!({"name": "Ana", "pin": key})).await.1.get("keepsFriends").is_none());
    let game = signed["token"].as_str().unwrap();
    let ask = async |who: &str, name: &str| i.call("POST", "/friends", who, json!({"name": name})).await.0;
    let drop = async |who: &str, name: &str| i.call("DELETE", &format!("/friends/{name}"), who, Value::Null).await;
    // Its own request, and somebody's.
    assert!(ask(game, "Bia").await.is_success());
    assert_eq!(drop(game, "Bia").await.0, StatusCode::NO_CONTENT);
    assert!(ask(&bia, "Ana").await.is_success());
    assert_eq!(drop(game, "Bia").await.0, StatusCode::NO_CONTENT);
    let (st, r) = drop(game, "Bia").await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "REQUEST_NOT_FOUND"));
    // Friends now, by the game's yes: from there on it is not the game's to end.
    assert!(ask(&bia, "Ana").await.is_success());
    assert_eq!(i.call("POST", "/friends/Bia/accept", game, Value::Null).await.0, StatusCode::NO_CONTENT);
    let (st, r) = drop(game, "Bia").await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "KEY_LIMITED"));
    assert!(r["error"]["message"].as_str().unwrap().contains("launcher"), "{r}");
    assert_eq!(drop(&ana, "Bia").await.0, StatusCode::NO_CONTENT);
}

/// A play key ends with the device it was made on, or, made with the PIN, with that PIN. Its sign-ins end at once.
#[tokio::test]
async fn a_play_key_ends_with_what_made_it() {
    let i = idp(false, |p| p);
    let (pin, key) = i.player("Ana", ANA);
    let (by_key, by_pin) = (i.sign_in("Ana", &key).await.unwrap(), i.sign_in("Ana", &pin).await.unwrap());
    let ((_, a), (b_id, b)) = (i.play_key(&by_key, "starfoxmp").await, i.play_key(&by_pin, "starfoxmp").await);
    let (in_a, in_b) = (i.sign_in("Ana", &a).await.unwrap(), i.sign_in("Ana", &b).await.unwrap());
    let playing = async |t: &str| i.call("POST", "/tokens", t, json!({"aud": SF})).await.0 == StatusCode::OK;
    assert!(playing(&in_a).await && playing(&in_b).await);

    // A new PIN: what the old one made is over, what the device made is not.
    let new_pin = i.accounts.registry().reset_pin("Ana").unwrap();
    assert!(playing(&in_a).await && !playing(&in_b).await);
    assert_eq!(i.sign_in("Ana", &b).await, Err("PIN_WRONG".into()));
    // The device signs out: its game too.
    let device = Registry::device_of_cred(&i.accounts.registry().login_cred("Ana", &key, NOW).unwrap().1).unwrap().to_string();
    assert_eq!(i.call("DELETE", &format!("/devices/{device}"), &by_key, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert!(!playing(&in_a).await);
    assert_eq!(i.sign_in("Ana", &a).await, Err("PIN_WRONG".into()));
    // A game that signs out ends its own key, and the launcher ends any.
    let launcher = i.sign_in("Ana", &new_pin).await.unwrap();
    let ((c_id, c), (d_id, _)) = (i.play_key(&launcher, "starfoxmp").await, i.play_key(&launcher, "mkwmp").await);
    let in_c = i.sign_in("Ana", &c).await.unwrap();
    assert_eq!(i.call("DELETE", &format!("/play-keys/{c_id}"), &in_c, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert!(!playing(&in_c).await);
    assert_eq!(i.call("DELETE", &format!("/play-keys/{d_id}"), &launcher, Value::Null).await.0, StatusCode::NO_CONTENT);
    let (st, r) = i.call("DELETE", &format!("/play-keys/{b_id}"), &launcher, Value::Null).await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "KEY_NOT_FOUND"));
}

/// A server that isn't among those the network trusts learns no friend's account id, and still tells who of its own
/// players are friends.
#[tokio::test]
async fn a_server_learns_only_of_friends_who_are_there() {
    const OTHER: &str = "https://community.example.org:7000";
    let i = idp(false, |p| p.with_friend_ids_for(Some(vec![SF.into()])));
    let (pin, _) = i.player("Ana", ANA);
    for (n, name) in ["Bia", "Cid", "Dee"].into_iter().enumerate() {
        i.player(name, &format!("17592884729911710{n}"));
    }
    i.befriend("Ana", "Bia");
    i.befriend("Ana", "Cid");
    let ana = i.sign_in("Ana", &pin).await.unwrap();
    let pass = async |aud: &str| i.call("POST", "/tokens", &ana, json!({"aud": aud})).await.1["token"].as_str().unwrap().to_string();
    let (here, there) = (pass(SF).await, pass(OTHER).await);
    let (_, r) = i.call("GET", "/friends/names", &here, Value::Null).await;
    assert_eq!(r["friendAccounts"], json!([{"name": "Bia", "uid": i.uid("Bia")}, {"name": "Cid", "uid": i.uid("Cid")}]));
    let (st, r) = i.call("GET", "/friends/names", &there, Value::Null).await;
    assert_eq!((st, &r["friends"], r.get("friendAccounts")), (StatusCode::OK, &json!(["Bia", "Cid"]), None));

    // Bia and Dee play there. Cid doesn't, and isn't told of.
    let among = json!([i.uid("Bia"), i.uid("Dee"), "0".repeat(32)]);
    let (st, r) = i.call("POST", "/seats/friends", "", json!({"token": there, "among": among})).await;
    assert_eq!((st, r), (StatusCode::OK, json!({"uid": i.uid("Ana"), "friends": [i.uid("Bia")]})));
    let (st, r) = i.call("POST", "/seats/friends", "", json!({"token": "nplnid1.junk.junk", "among": []})).await;
    assert_eq!((st, code(&r)), (StatusCode::UNAUTHORIZED, "TOKEN_INVALID"));
    let many = vec!["0".repeat(32); identity::provider::MAX_AMONG];
    assert_eq!(i.call("POST", "/seats/friends", "", json!({"token": there, "among": many})).await.0, StatusCode::OK, "as many as it says fit");
    let many = vec![""; identity::provider::MAX_AMONG + 1];
    assert_eq!(code(&i.call("POST", "/seats/friends", "", json!({"token": there, "among": many})).await.1), "TOO_MANY");

    // The player's own game knows its friends' accounts, when it asks; one that doesn't ask reads what it always did.
    let (_, r) = i.call("GET", "/friends?accounts=1", &ana, Value::Null).await;
    assert_eq!(r["friends"][0]["uid"], json!(i.uid("Bia")));
    let (_, r) = i.call("GET", "/friends", &ana, Value::Null).await;
    assert_eq!(r["friends"][0].get("uid"), None);
}

/// Whoever keeps something about players learns whose account is no more, and of nobody else.
#[tokio::test]
async fn a_service_learns_whose_account_is_gone() {
    let i = idp(false, |p| p);
    for (n, name) in ["Ana", "Bia", "Cid"].into_iter().enumerate() {
        i.player(name, &format!("17592884729911720{n}"));
    }
    let r = i.accounts.registry();
    let (ana, bia, cid) = (i.uid("Ana"), i.uid("Bia"), i.uid("Cid"));
    let gone = async |accounts: Value| i.call("POST", "/accounts/gone", "", json!({"accounts": accounts})).await;
    assert_eq!(gone(json!([ana, bia, cid])).await, (StatusCode::OK, json!({"gone": []})));
    r.ban_name("Bia", "cheating", "test", NOW).unwrap();
    r.rename("Cid", "Cyd", NOW).unwrap();
    r.delete_discord("175928847299117200", "Ana", NOW).unwrap();
    assert_eq!(gone(json!([ana, bia, cid])).await.1, json!({"gone": [ana]}), "a ban or a new gamertag ends no account");
    assert_eq!(gone(json!([])).await.1, json!({"gone": []}));
    let many = |n: usize| json!(vec!["0".repeat(32); n]);
    assert_eq!(gone(many(identity::provider::MAX_AMONG)).await.0, StatusCode::OK, "as many as it says fit");
    let (st, r) = i.call("POST", "/accounts/gone", "", json!({"accounts": vec![""; identity::provider::MAX_AMONG + 1]})).await;
    assert_eq!((st, code(&r)), (StatusCode::BAD_REQUEST, "TOO_MANY"));
}

/// Accounts that change on the network's site alone: refused everywhere else, whatever key asks and before the PIN is
/// looked at, and done through the calls of the site and the bot.
#[tokio::test]
async fn an_account_changes_on_the_site_alone() {
    let i = idp(true, |p| p);
    let (pin, key) = i.player("Ana", ANA);
    let r = i.accounts.registry();
    let deck = r.add_device("Ana", "Steam Deck", NOW - 5).unwrap();
    let id = |key: &str| key.split('.').nth(1).unwrap().to_string();
    let launcher = i.sign_in("Ana", &key).await.unwrap();
    for (method, path, bearer, body) in [
        ("DELETE", "/profiles/Ana".to_string(), "", json!({"pin": pin})),
        ("DELETE", "/profiles/Ana".into(), "", json!({"pin": "000000"})),
        ("DELETE", "/profiles/Nobody".into(), "", json!({"pin": "000000"})),
        ("PUT", "/players/me/name".into(), &launcher[..], json!({"name": "Anna"})),
        ("DELETE", format!("/devices/{}", id(&deck)), &launcher, Value::Null),
    ] {
        let (st, r) = i.call(method, &path, bearer, body).await;
        assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "SITE_ONLY"), "{method} {path}: {r}");
        assert!(r["error"]["message"].as_str().unwrap().contains("website"));
    }

    // On the site: where Ana is signed in, by device and game.
    let by_pin = i.sign_in("Ana", &pin).await.unwrap();
    i.play_key(&launcher, "starfoxmp").await;
    i.play_key(&launcher, "mkwmp").await;
    let (_, on_pin) = i.play_key(&by_pin, "some-other-game").await;
    let devices = format!("/discord/devices?discordId={ANA}");
    let (st, r) = i.call("GET", &devices, BOT, Value::Null).await;
    let one = |key: &str, label: &str, at: u64, games: Value| json!({"id": id(key), "label": label, "created": at, "lastSeen": at, "games": games});
    let want = json!({"name": "Ana", "games": ["some-other-game"], "devices": [
        one(&key, "Windows PC", NOW, json!(["MKW", "Star Fox"])), one(&deck, "Steam Deck", NOW - 5, json!([]))]});
    assert_eq!((st, r), (StatusCode::OK, want));
    // One signs out, then all; the PIN still signs in.
    let remove = "/discord/devices/remove";
    let (_, r) = i.call("POST", remove, BOT, json!({"discordId": ANA, "id": id(&deck)})).await;
    assert_eq!(r, json!({"name": "Ana", "removed": 1}));
    let (st, r) = i.call("POST", remove, BOT, json!({"discordId": ANA, "id": id(&deck)})).await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "DEVICE_NOT_FOUND"));
    let (_, r) = i.call("POST", remove, BOT, json!({"discordId": ANA})).await;
    assert_eq!(r, json!({"name": "Ana", "removed": 4}));
    assert_eq!(i.sign_in("Ana", &key).await, Err("PIN_WRONG".into()));
    assert_eq!(i.sign_in("Ana", &on_pin).await, Err("PIN_WRONG".into()));
    // Renamed there, once every 60 days, and only the gamertag that is theirs.
    let rename = async |name: &str, new: &str| i.call("POST", "/discord/rename", BOT, json!({"discordId": ANA, "name": name, "newName": new})).await;
    assert_eq!(code(&rename("Bia", "Anna").await.1), "GAMERTAG_MISMATCH");
    let may = async || i.call("GET", &format!("/discord/account?discordId={ANA}"), BOT, Value::Null).await.1.get("renameAfter").cloned();
    assert_eq!(may().await, Some(Value::Null));
    let (st, r) = rename("ana", "Anna").await;
    assert_eq!((st, r), (StatusCode::OK, json!({"name": "Anna", "previousName": "Ana", "nextRenameAt": NOW + 60 * 86_400})));
    assert_eq!(may().await, Some(json!(NOW + 60 * 86_400)));
    assert_eq!(code(&rename("Anna", "Annika").await.1), "RENAME_TOO_SOON");
    assert!(i.sign_in("Anna", &pin).await.is_ok());
    // Not for whoever isn't the bot, nor for a Discord account without a gamertag.
    for (method, path, body) in [("GET", devices.as_str(), Value::Null), ("POST", remove, json!({"discordId": ANA})), ("POST", "/discord/rename", json!({"discordId": ANA, "name": "Anna", "newName": "Mine"}))] {
        assert_eq!(i.call(method, path, "", body).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(code(&i.call("GET", &format!("/discord/devices?discordId={BIA}"), BOT, Value::Null).await.1), "PROFILE_NOT_FOUND");

    // A device still signs itself out.
    let key = r_add(&i, "Anna");
    let here = i.sign_in("Anna", &key).await.unwrap();
    assert_eq!(i.call("DELETE", &format!("/devices/{}", id(&key)), &here, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(i.sign_in("Anna", &key).await, Err("PIN_WRONG".into()));
}

fn r_add(i: &Idp, name: &str) -> String {
    i.accounts.registry().add_device(name, "Windows PC", NOW).unwrap()
}

/// A launcher shows who invites its player to what, and the game still finds the invitation there.
#[tokio::test]
async fn a_launcher_sees_invitations_without_taking_them() {
    let i = idp(false, |p| p);
    let ((ana, _), (bia, _)) = (i.player("Ana", ANA), i.player("Bia", BIA));
    i.befriend("Ana", "Bia");
    let (ana, bia) = (i.sign_in("Ana", &ana).await.unwrap(), i.sign_in("Bia", &bia).await.unwrap());
    for body in [json!({"data": "01", "game": "starfoxmp"}), json!({"data": "02", "game": "unnamed-game"}), json!({"data": "03"})] {
        assert_eq!(i.call("POST", "/invites", &ana, body).await.0, StatusCode::OK);
    }
    // The friends list says when the latest came, so one that comes ends the wait for a change of it.
    let invited = async |t: &str| i.call("GET", "/friends", t, Value::Null).await.1.get("invited").cloned();
    assert_eq!((invited(&bia).await, invited(&ana).await), (Some(json!(NOW_MS)), None));
    let waiting = async |t: &str| {
        let (st, r) = i.call("GET", "/invites/waiting", t, Value::Null).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        r["invites"].clone()
    };
    let star_fox = json!({"from": "Ana", "game": "starfoxmp", "gameName": "Star Fox", "at": NOW_MS});
    let want = json!([star_fox, {"from": "Ana", "game": "unnamed-game", "gameName": null, "at": NOW_MS}]);
    assert_eq!((waiting(&bia).await, waiting(&bia).await), (want.clone(), want), "they stay");
    assert_eq!(waiting(&ana).await, json!([]));
    // A game's own key shows it its own.
    let (_, play) = i.play_key(&bia, "starfoxmp").await;
    let game = i.sign_in("Bia", &play).await.unwrap();
    assert_eq!(waiting(&game).await, json!([star_fox]));
    let (_, r) = i.call("GET", "/invites?game=starfoxmp", &game, Value::Null).await;
    assert_eq!(r["invites"][0]["data"], "01");
    assert_eq!(waiting(&game).await, json!([]));
}

/// A signing key about to be used, or just retired, is published, and tokens it signed are taken.
#[tokio::test]
async fn a_second_signing_key_is_published_and_taken() {
    let next = Issuer::new(ISS, "id2", SigningKey::from_bytes(&[8; 32]), 600);
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats));
    let pin = accounts.registry().register("Ana", NOW, false).unwrap();
    let uid = accounts.registry().uid("Ana").unwrap();
    let i = issuer().also_key("id2", &next.public_key_b64()).unwrap();
    let app = router(Provider::new(accounts.clone(), i, "Infinity Official")).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    let i = Idp { app, accounts };
    let (_, keys) = i.call("GET", "/keys", "", Value::Null).await;
    assert_eq!(keys["keys"].as_array().unwrap().iter().map(|k| k["kid"].as_str().unwrap()).collect::<Vec<_>>(), ["id1", "id2"]);
    let mut server = Verifier::new(ISS);
    for k in keys["keys"].as_array().unwrap() {
        server.add(k["kid"].as_str().unwrap(), k["publicKey"].as_str().unwrap()).unwrap();
    }
    // Signed by the first one now, and by the next one some day: a server that knows both needs nothing more.
    let t = i.sign_in("Ana", &pin).await.unwrap();
    let (_, r) = i.call("POST", "/tokens", &t, json!({"aud": SF})).await;
    assert_eq!(server.verify(r["token"].as_str().unwrap(), Some(SF), NOW).unwrap().kid, "id1");
    let later = next.sign("ana", &uid, "Ana", SF, NOW);
    assert_eq!(server.verify(&later, Some(SF), NOW).unwrap().kid, "id2");
    assert_eq!(issuer().verifier().verify(&later, Some(SF), NOW), Err(TokenError::UnknownKey));
    let (_, r) = i.call("POST", "/seats/check", "", json!({"aud": SF, "tokens": [later]})).await;
    assert_eq!((&r["gone"], &r["unread"]), (&json!([]), &json!([])));
}

/// The operator reads who still comes by the old name; nobody else does.
#[tokio::test]
async fn the_old_name_s_use_is_counted_for_the_operator() {
    const OLD: &str = "https://id.example.org";
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats)).with_stats_token(Some(STATS.into()));
    let issuer = issuer().also_issuers(&[OLD.into()]);
    let app = router(Provider::new(accounts, issuer, "Infinity Official"));
    let get = async |peer: &str, host: &str, path: &str, agent: &str, bearer: &str| {
        let r = Request::builder().uri(format!("/identity/v1{path}")).header("host", host).header("user-agent", agent).header("authorization", format!("Bearer {bearer}"));
        let app = app.clone().layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let res = app.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
        (res.status(), serde_json::from_slice::<Value>(&res.into_body().collect().await.unwrap().to_bytes()).unwrap_or_default())
    };
    let away = "198.51.100.7:4000";
    get(away, "id.example.org", "/keys", "mkwmp", "").await;
    get(away, "id.example.org", "/status", "mkwmp", "").await;
    get(away, "id.example.net", "/keys", "infinity-launcher/2.1.0", "").await;
    assert_eq!(get(away, "id.example.net", "/admin/usage", "x", STATS).await.0, StatusCode::FORBIDDEN, "from this machine only");
    assert_eq!(get("127.0.0.1:9", "127.0.0.1:7999", "/admin/usage", "x", "wrong").await.0, StatusCode::FORBIDDEN);
    let (st, r) = get("127.0.0.1:9", "127.0.0.1:7999", "/admin/usage", "x", STATS).await;
    assert_eq!((st, &r["today"][OLD]), (StatusCode::OK, &json!({"mkwmp": 2})));
    assert_eq!(r["today"][ISS]["infinity-launcher/2.1.0"], json!(1));
}