// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The Identity Provider through its router: accounts, activity, tokens a game server checks with the published keys,
//! friend names by token, consent.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use identity::http::{Accounts, NoSeats};
use identity::privacy::Policy;
use identity::provider::{router, Provider};
use identity::registry::Registry;
use identity::token::{Issuer, TokenError, Verifier};
use serde_json::{json, Value};
use tower::ServiceExt;

const ISS: &str = "https://id.example.net";
const MKW: &str = "https://play.example.net:8000";
const SF: &str = "https://play.example.net:8001";
const NOW_MS: u64 = 1_800_000_000_000;

fn app(policy: Policy) -> Router {
    app_for(policy, vec![])
}

/// An Identity Provider that signs tokens only for `audiences` (empty: any server).
fn app_for(policy: Policy, audiences: Vec<String>) -> Router {
    let registry = Registry::open(None, &[], 30).unwrap();
    let accounts = Accounts::new(registry, None, Arc::new(|| NOW_MS), Arc::new(NoSeats))
        .with_privacy(policy)
        .with_games([("starfoxmp", "Star Fox"), ("mkwmp", "MKW")].map(|(k, v)| (k.into(), v.into())).into())
        .with_game_aliases([("spaceanimalsmp".to_string(), "starfoxmp".to_string())].into());
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    router(Provider::new(accounts, issuer, "Infinity Official").with_audiences(audiences))
        .layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()))
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut r = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(t) = token {
        r = r.header("authorization", format!("Bearer {t}"));
    }
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    let res = app.clone().oneshot(r.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Registers `name` and signs it in: its presence token.
async fn sign_up(app: &Router, name: &str) -> String {
    let (st, r) = call(app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (st, r) = call(app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r["token"].as_str().unwrap().to_string()
}

async fn befriend(app: &Router, a: &str, b: &str, b_name: &str, a_name: &str) {
    let (st, _) = call(app, "POST", "/identity/v1/friends", Some(a), Some(json!({"name": b_name}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(app, "POST", &format!("/identity/v1/friends/{a_name}/accept"), Some(b), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn status_and_keys_say_who_signs() {
    let app = app(Policy::default());
    let (st, s) = call(&app, "GET", "/identity/v1/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!((s["kind"].as_str(), s["name"].as_str(), s["issuer"].as_str()), (Some("identity"), Some("Infinity Official"), Some(ISS)));
    let (_, k) = call(&app, "GET", "/identity/v1/keys", None, None).await;
    assert_eq!((k["issuer"].as_str(), k["keys"][0]["kid"].as_str()), (Some(ISS), Some("id1")));
}

#[tokio::test]
async fn a_token_seats_its_player_at_one_server_and_lists_its_friends_there() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;

    // Ana asks for a token for the StarFoxMP server.
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!((r["name"].as_str(), r["aud"].as_str(), r["expiresAt"].as_u64()), (Some("Ana"), Some(SF), Some(NOW_MS / 1000 + 600)));
    let token = r["token"].as_str().unwrap();

    // The server checks it with the published keys: good for itself, not for the MKWMP server.
    let (_, keys) = call(&app, "GET", "/identity/v1/keys", None, None).await;
    let mut v = Verifier::new(keys["issuer"].as_str().unwrap());
    for k in keys["keys"].as_array().unwrap() {
        v.add(k["kid"].as_str().unwrap(), k["publicKey"].as_str().unwrap()).unwrap();
    }
    let claims = v.verify(token, Some(SF), NOW_MS / 1000).unwrap();
    assert_eq!((claims.sub.as_str(), claims.name.as_str()), ("ana", "Ana"));
    let ana_uid = claims.uid.unwrap();
    let (_, r) = call(&app, "POST", "/identity/v1/tokens", Some(&bia), Some(json!({"aud": MKW}))).await;
    let bia_uid = v.verify(r["token"].as_str().unwrap(), Some(MKW), NOW_MS / 1000).unwrap().uid.unwrap();
    assert_eq!(v.verify(token, Some(MKW), NOW_MS / 1000), Err(TokenError::WrongAudience));

    // With the token, the server learns Ana's friends.
    let (st, r) = call(&app, "GET", "/identity/v1/friends/names", Some(token), None).await;
    let want = json!({"name": "Ana", "uid": ana_uid, "friends": ["Bia"], "friendAccounts": [{"name": "Bia", "uid": bia_uid}]});
    assert_eq!((st, r), (StatusCode::OK, want));
    // A presence token is not an identity token, and nothing else is either.
    assert_eq!(call(&app, "GET", "/identity/v1/friends/names", Some(&ana), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/identity/v1/friends/names", None, None).await.0, StatusCode::UNAUTHORIZED);

    // A token needs a signed-in launcher and a server's address.
    assert_eq!(call(&app, "POST", "/identity/v1/tokens", None, Some(json!({"aud": SF}))).await.0, StatusCode::UNAUTHORIZED);
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": "play.example.net"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("AUDIENCE_INVALID")));
}

#[tokio::test]
async fn friends_see_what_a_friend_plays_and_where() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;

    // A name the player sends is not taken.
    let playing = json!({"game": "starfoxmp", "gameName": "Not Star Fox", "server": SF, "joinable": true});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(playing)).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "playing", "game": "starfoxmp", "gameName": "Star Fox", "server": SF, "joinable": true}]));

    // A game the Identity Provider has no name for: its id alone.
    let other = json!({"game": "forzamp", "server": SF});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(other)).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "playing", "game": "forzamp", "server": SF, "joinable": false}]));

    // Back at the menu: online again.
    assert_eq!(call(&app, "DELETE", "/identity/v1/presence/activity", Some(&ana), None).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "online"}]));

    let bad = json!({"game": "Star Fox", "server": SF});
    let (st, r) = call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(bad)).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("ACTIVITY_INVALID")));
}

#[tokio::test]
async fn a_friend_who_changes_games_ends_the_wait_for_a_change() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    let play = |game: &'static str, server: &'static str| {
        let (app, ana) = (&app, &ana);
        async move {
            let body = json!({"game": game, "server": server});
            assert_eq!(call(app, "PUT", "/identity/v1/presence/activity", Some(ana), Some(body)).await.0, StatusCode::NO_CONTENT);
        }
    };
    play("starfoxmp", SF).await;
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    let uri = format!("/identity/v1/friends?since={}", r["cursor"]);

    // The clock stands still here, so only a change can answer.
    let held = tokio::spawn({
        let (app, bia) = (app.clone(), bia.clone());
        async move { call(&app, "GET", &uri, Some(&bia), None).await.1 }
    });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert!(!held.is_finished(), "nothing changed yet");
    play("mkwmp", MKW).await;
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), held).await.expect("the change answers").unwrap();
    assert_eq!((r["friends"][0]["game"].as_str(), r["friends"][0]["gameName"].as_str()), (Some("mkwmp"), Some("MKW")));
}

/// A friend's invitation ends the wait too, once; one to somebody else does not.
#[tokio::test]
async fn an_invitation_ends_the_wait_for_a_change() {
    let app = app(Policy::default());
    let (ana, bia, cid) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await, sign_up(&app, "Cid").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    befriend(&app, &ana, &cid, "Cid", "Ana").await;
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    let wait = |cursor: u64| {
        let (app, bia, uri) = (app.clone(), bia.clone(), format!("/identity/v1/friends?since={cursor}"));
        tokio::spawn(async move { call(&app, "GET", &uri, Some(&bia), None).await.1 })
    };
    let invite = async |to: &str| {
        let body = json!({"to": [to], "data": "01", "game": "starfoxmp"});
        assert_eq!(call(&app, "POST", "/identity/v1/invites", Some(&ana), Some(body)).await.1, json!({"sent": [to]}));
    };
    let held = wait(r["cursor"].as_u64().unwrap());
    invite("Cid").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert!(!held.is_finished(), "that one is Cid's");
    invite("Bia").await;
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), held).await.expect("the invitation answers").unwrap();
    assert!(r["invited"].is_u64() && r["friends"][0]["name"] == "Ana", "{r}");
    let held = wait(r["cursor"].as_u64().unwrap());
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert!(!held.is_finished(), "told once");
    held.abort();
}

/// The wait ends for a change to the player's own list only: strangers signing in, playing and befriending each other
/// elsewhere on the server keep it waiting (every device used to ask again on each of those).
#[tokio::test]
async fn a_stranger_s_change_never_ends_the_wait() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    let cursor = r["cursor"].as_u64().unwrap();
    assert!(cursor < 1 << 53, "a number every client reads exactly");
    let (_, again) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(again["cursor"].as_u64(), Some(cursor), "the same list, the same cursor");
    let uri = format!("/identity/v1/friends?since={cursor}");
    let held = tokio::spawn({
        let (app, bia) = (app.clone(), bia.clone());
        async move { call(&app, "GET", &uri, Some(&bia), None).await.1 }
    });
    // strangers: a sign-in, a game, a friendship between them
    let (cid, dee) = (sign_up(&app, "Cid").await, sign_up(&app, "Dee").await);
    let body = json!({"game": "starfoxmp", "server": SF});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&cid), Some(body)).await.0, StatusCode::NO_CONTENT);
    befriend(&app, &cid, &dee, "Dee", "Cid").await;
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    assert!(!held.is_finished(), "nothing of Bia's changed");
    // her friend plays: that answers
    let body = json!({"game": "mkwmp", "server": MKW});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(body)).await.0, StatusCode::NO_CONTENT);
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), held).await.expect("the change answers").unwrap();
    assert_eq!(r["friends"][0]["game"].as_str(), Some("mkwmp"));
    assert_ne!(r["cursor"].as_u64(), Some(cursor));
}

/// Invitations have their own count, and a refused request (an unknown name) is no request sent: neither uses up
/// "Add a friend". Refused tries still have a ceiling of their own.
#[tokio::test]
async fn invitations_and_refused_requests_leave_add_a_friend_free() {
    let app = app(Policy::default());
    let (ana, bia, cid) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await, sign_up(&app, "Cid").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    for i in 0..25 {
        let (st, r) = call(&app, "POST", "/identity/v1/invites", Some(&ana), Some(json!({"data": "01", "game": "mkwmp"}))).await;
        assert_eq!(st, StatusCode::OK, "invite {i}: {r}");
    }
    for i in 0..30 {
        let (st, _) = call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": format!("Nobody{i}")}))).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "try {i}");
    }
    let (st, r) = call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": "Cid"}))).await;
    assert_eq!((st, r["state"].as_str()), (StatusCode::OK, Some("pending")), "{r}");
    let _ = cid;
    // 1 + 30 + 1 tries so far: the 61st try in the hour is refused
    for i in 32..60 {
        assert_eq!(call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": format!("Nobody{i}")}))).await.0, StatusCode::NOT_FOUND);
    }
    let (st, r) = call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": "Nobody60"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("RATE_LIMITED")), "{r}");
}

/// A token lasts a few minutes past its profile: it never opens the next owner of the name's friends.
#[tokio::test]
async fn a_deleted_profile_s_token_is_not_the_next_owner_s() {
    let app = app(Policy::default());
    let (_, r) = call(&app, "POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    let pin = r["pin"].clone();
    let (_, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
    let old = r["token"].as_str().unwrap().to_string();
    let (_, r) = call(&app, "POST", "/identity/v1/tokens", Some(&old), Some(json!({"aud": SF}))).await;
    let token = r["token"].as_str().unwrap().to_string();
    assert_eq!(call(&app, "DELETE", "/identity/v1/profiles/Ana", None, Some(json!({"pin": pin}))).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&app, "GET", "/identity/v1/friends/names", Some(&token), None).await.0, StatusCode::UNAUTHORIZED);
    // A deleted account's name is held for it (60 days), so no next owner yet; and its PIN says why.
    let (st, r) = call(&app, "POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("NAME_REGISTERED")), "{r}");
    let (st, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("ACCOUNT_DELETED")), "{r}");
}

/// A rename moves the account to the new name: friends follow, the old sign-in ends, the next rename waits 60 days.
#[tokio::test]
async fn a_rename_moves_the_account_and_waits_60_days_for_the_next() {
    let app = app(Policy::default());
    let (_, r) = call(&app, "POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    let pin = r["pin"].clone();
    let (_, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
    let ana = r["token"].as_str().unwrap().to_string();
    let bia = sign_up(&app, "Bia").await;
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    let (st, r) = call(&app, "GET", "/identity/v1/players/me", Some(&ana), None).await;
    assert_eq!((st, &r["nextRenameAt"]), (StatusCode::OK, &Value::Null), "{r}");
    let (st, r) = call(&app, "PUT", "/identity/v1/players/me/name", Some(&ana), Some(json!({"name": "Bia"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("NAME_REGISTERED")), "{r}");
    let (st, r) = call(&app, "PUT", "/identity/v1/players/me/name", Some(&ana), Some(json!({"name": "Anna"}))).await;
    assert_eq!((st, r["name"].as_str(), r["previousName"].as_str()), (StatusCode::OK, Some("Anna"), Some("Ana")), "{r}");
    let next = r["nextRenameAt"].as_u64().unwrap();
    assert_eq!(next, NOW_MS / 1000 + 60 * 86_400);
    assert_eq!(call(&app, "GET", "/identity/v1/players/me", Some(&ana), None).await.0, StatusCode::UNAUTHORIZED, "signed out");
    // A computer that has not heard signs in by the old name, and hears. No other account's secret does.
    let (st, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "ana", "pin": pin}))).await;
    assert_eq!((st, r["name"].as_str()), (StatusCode::OK, Some("Anna")), "{r}");
    let anna = r["token"].as_str().unwrap().to_string();
    let (st, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": "not it"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("PIN_WRONG")), "{r}");
    let (_, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Anna", "pin": pin}))).await;
    assert_eq!(r["name"].as_str(), Some("Anna"));
    let (_, r) = call(&app, "GET", "/identity/v1/players/me", Some(&anna), None).await;
    assert_eq!(r["nextRenameAt"].as_u64(), Some(next));
    let (_, r) = call(&app, "GET", "/identity/v1/players/me", Some(&bia), None).await;
    assert_eq!(r["friends"][0]["name"].as_str(), Some("Anna"), "{r}");
    let (st, r) = call(&app, "PUT", "/identity/v1/players/me/name", Some(&anna), Some(json!({"name": "Anita"}))).await;
    assert_eq!((st, r["error"]["code"].as_str(), r["error"]["nextRenameAt"].as_u64()), (StatusCode::TOO_MANY_REQUESTS, Some("RENAME_TOO_SOON"), Some(next)));
}

#[tokio::test]
async fn an_invitation_waits_for_its_own_game() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;
    let send = |body: Value| call(&app, "POST", "/identity/v1/invites", Some(&ana), Some(body));
    for body in [
        json!({"data": "01", "game": "starfoxmp"}),
        json!({"data": "02", "game": "mkwmp"}),
        json!({"data": "03"}),
        json!({"data": "04", "game": "starfoxmp"}), // replaces the first, not the other games'
    ] {
        assert_eq!(send(body).await, (StatusCode::OK, json!({"sent": ["Bia"]})));
    }
    let take = |query: &'static str| {
        let (app, bia) = (&app, &bia);
        async move {
            let (st, r) = call(app, "GET", &format!("/identity/v1/invites{query}"), Some(bia), None).await;
            assert_eq!(st, StatusCode::OK);
            r["invites"].as_array().unwrap().iter().map(|i| i["data"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        }
    };
    assert_eq!(take("?game=starfoxmp").await, ["04"]);
    assert_eq!(take("?game=starfoxmp").await, [""; 0], "given once");
    assert_eq!(take("").await, ["03"], "a client that names no game takes only those that name none");
    assert_eq!(take("?game=mkwmp").await, ["02"]);

    let (st, r) = send(json!({"data": "01", "game": "Star Fox"})).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("GAME_INVALID")));
}

#[tokio::test]
async fn a_game_s_two_ids_are_one_game() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;

    let playing = json!({"game": "spaceanimalsmp", "server": SF, "joinable": true});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(playing)).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "playing", "game": "starfoxmp", "gameName": "Star Fox", "server": SF, "joinable": true}]));

    // sent under one id, taken under the other, both ways
    for (sent, asked) in [("spaceanimalsmp", "starfoxmp"), ("starfoxmp", "spaceanimalsmp")] {
        for data in ["01", "02"] {   // the second replaces the first
            let game = if data == "01" { asked } else { sent };
            assert_eq!(call(&app, "POST", "/identity/v1/invites", Some(&ana), Some(json!({"data": data, "game": game}))).await.0, StatusCode::OK);
        }
        let (_, r) = call(&app, "GET", "/identity/v1/invites?game=mkwmp", Some(&bia), None).await;
        assert_eq!(r["invites"], json!([]));
        let (_, r) = call(&app, "GET", &format!("/identity/v1/invites?game={asked}"), Some(&bia), None).await;
        assert_eq!(r["invites"].as_array().unwrap().iter().map(|i| i["data"].as_str().unwrap()).collect::<Vec<_>>(), ["02"]);
    }
}

#[tokio::test]
async fn enforced_consent_comes_before_a_token() {
    let policy = Policy::new("# Policy", true);
    let version = policy.version.clone();
    let app = app(policy);
    let ana = sign_up(&app, "Ana").await;
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("PRIVACY_REQUIRED")));
    let (st, _) = call(&app, "PUT", "/identity/v1/privacy", Some(&ana), Some(json!({"accepted": true, "version": version}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn with_audiences_only_its_own_servers_get_tokens() {
    let only = app_for(Policy::default(), vec![MKW.to_string(), SF.to_string()]);
    let ana = sign_up(&only, "Ana").await;
    for aud in [MKW, SF] {
        let (st, r) = call(&only, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": aud}))).await;
        assert_eq!((st, r["aud"].as_str()), (StatusCode::OK, Some(aud)));
    }
    // A community server, another port of the same host, or the same address spelled otherwise: no token.
    for aud in ["https://community.example.org:7000", "https://play.example.net:8002", "http://play.example.net:8000"] {
        let (st, r) = call(&only, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": aud}))).await;
        assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("AUDIENCE_NOT_ALLOWED")), "{aud}");
    }
    // Without the list, any server does.
    let open = app(Policy::default());
    let bia = sign_up(&open, "Bia").await;
    let (st, _) = call(&open, "POST", "/identity/v1/tokens", Some(&bia), Some(json!({"aud": "https://community.example.org:7000"}))).await;
    assert_eq!(st, StatusCode::OK);
}

/// An Identity Provider and its accounts, for what only an admin does (bans).
fn app_and_accounts(audiences: Vec<String>) -> (Router, Accounts) {
    let registry = Registry::open(None, &[], 30).unwrap();
    let accounts = Accounts::new(registry, None, Arc::new(|| NOW_MS), Arc::new(NoSeats));
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    let app = router(Provider::new(accounts.clone(), issuer, "Infinity Official").with_audiences(audiences))
        .layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    (app, accounts)
}

/// A game server asks which of its seated players no longer play, with the tokens they sat down with: a banned or
/// deleted account is gone, an old token still counts, and a token for another server (or none of this Identity
/// Provider's) tells nothing.
#[tokio::test]
async fn a_server_learns_which_of_its_seated_players_no_longer_play() {
    let (app, accounts) = app_and_accounts(vec![MKW.to_string(), SF.to_string()]);
    let mut tokens = vec![];
    let mut pins = vec![];
    for name in ["Ana", "Bia", "Cia"] {
        let (_, r) = call(&app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
        pins.push(r["pin"].clone());
        let (_, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": r["pin"]}))).await;
        let signed_in = r["token"].as_str().unwrap().to_string();
        let (_, r) = call(&app, "POST", "/identity/v1/tokens", Some(&signed_in), Some(json!({"aud": MKW}))).await;
        tokens.push(r["token"].as_str().unwrap().to_string());
    }
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    let ana = issuer.verifier().verify(&tokens[0], Some(MKW), NOW_MS / 1000).unwrap();
    // Ana's token from a day ago: long expired, still hers.
    let old = issuer.sign(&ana.sub, ana.uid.as_deref().unwrap(), &ana.name, MKW, NOW_MS / 1000 - 86_400);
    let for_sf = issuer.sign(&ana.sub, ana.uid.as_deref().unwrap(), &ana.name, SF, NOW_MS / 1000);
    accounts.apply_ban("Bia", None, "cheating", "").unwrap();
    assert_eq!(call(&app, "DELETE", "/identity/v1/profiles/Cia", None, Some(json!({"pin": pins[2]}))).await.0, StatusCode::NO_CONTENT);

    let sent = json!({"aud": MKW, "tokens": [tokens[0], tokens[1], tokens[2], old, for_sf, "nplnid1.junk.junk"]});
    let (st, r) = call(&app, "POST", "/identity/v1/seats/check", None, Some(sent)).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(
        r,
        json!({"gone": [{"index": 1, "name": "Bia", "reason": "BANNED"}, {"index": 2, "name": "Cia", "reason": "PROFILE_NOT_FOUND"}], "unread": [4, 5]})
    );

    // Unbanned: Bia plays again.
    accounts.registry().unban("Bia").unwrap();
    let (_, r) = call(&app, "POST", "/identity/v1/seats/check", None, Some(json!({"aud": MKW, "tokens": [tokens[1]]}))).await;
    assert_eq!(r["gone"], json!([]));

    // Only its own servers ask, and only so many at once.
    let (st, r) = call(&app, "POST", "/identity/v1/seats/check", None, Some(json!({"aud": "https://community.example.org:7000", "tokens": []}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("AUDIENCE_NOT_ALLOWED")));
    let many = vec![tokens[0].clone(); identity::provider::MAX_SEAT_CHECK + 1];
    let (st, r) = call(&app, "POST", "/identity/v1/seats/check", None, Some(json!({"aud": MKW, "tokens": many}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("TOO_MANY_TOKENS")));
}

/// An Identity Provider that moved (public_url the new name, also_issuer the old one) answers as the name it was
/// reached by: a server or launcher that knows only the old name sees only it, in the keys, the status and its tokens.
#[tokio::test]
async fn a_moved_identity_provider_answers_as_the_name_it_was_reached_by() {
    const NEW: &str = "https://id.example.org";
    let registry = Registry::open(None, &[], 30).unwrap();
    let accounts = Accounts::new(registry, None, Arc::new(|| NOW_MS), Arc::new(NoSeats));
    let issuer = Issuer::new(NEW, "id1", SigningKey::from_bytes(&[7; 32]), 600).also_issuers(&[ISS.into()]);
    let app = router(Provider::new(accounts, issuer, "Infinity Official")).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    let ana = sign_up(&app, "Ana").await;
    let at = |host: &'static str, method: &'static str, uri: &'static str, body: Option<Value>| {
        let (app, ana) = (app.clone(), ana.clone());
        async move {
            let mut r = Request::builder().method(method).uri(uri).header("content-type", "application/json").header("host", host);
            r = r.header("authorization", format!("Bearer {ana}"));
            let res = app.oneshot(r.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap()).await.unwrap();
            serde_json::from_slice::<Value>(&res.into_body().collect().await.unwrap().to_bytes()).unwrap()
        }
    };
    for (host, name) in [("id.example.net", ISS), ("id.example.org", NEW), ("127.0.0.1:7999", NEW)] {
        assert_eq!(at(host, "GET", "/identity/v1/keys", None).await["issuer"], name, "{host}");
        assert_eq!(at(host, "GET", "/identity/v1/status", None).await["issuer"], name, "{host}");
        let t = at(host, "POST", "/identity/v1/tokens", Some(json!({"aud": SF}))).await;
        // A server on that one name reads it; the Identity Provider reads both (its friends lookup).
        let mut only = Verifier::new(name);
        let k = at(host, "GET", "/identity/v1/keys", None).await;
        only.add("id1", k["keys"][0]["publicKey"].as_str().unwrap()).unwrap();
        let tok = t["token"].as_str().unwrap();
        assert_eq!(only.verify(tok, Some(SF), NOW_MS / 1000).unwrap().iss, name, "{host}");
        let (st, _) = call(&app, "GET", "/identity/v1/friends/names", Some(tok), None).await;
        assert_eq!(st, StatusCode::OK, "{host}");
    }
}