// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Players' profiles through the Identity Provider's router (`/identity/v1/players/*`), and who sees a friends list,
//! set by the player in the launcher or on the website (`/identity/v1/web/friends-visibility`).

use std::collections::BTreeMap;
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
use identity::token::Issuer;
use serde_json::{json, Value};
use tower::ServiceExt;

const NOW_MS: u64 = 1_800_000_000_000;
const BOT: &str = "a-long-random-link-token-for-the-bot-0123456789";
/// A Discord account made in 2016.
const OLD: &str = "175928847299117063";

fn idp() -> (Router, Arc<Registry>) {
    let links = DiscordLinks {
        token: BOT.into(),
        invite_url: None,
        min_account_age_days: 7,
        required: false,
        delete_untied_after_hours: 24,
        custom_message: None,
        ..DiscordLinks::default()
    };
    let games = BTreeMap::from([("mkwmp".to_string(), "Mario Kart World".to_string())]);
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats))
        .with_discord(Some(Arc::new(links)))
        .with_games(games);
    let registry = accounts.registry().clone();
    let issuer = Issuer::new("https://id.example.net", "id1", SigningKey::from_bytes(&[7; 32]), 600);
    let app = router(Provider::new(accounts, issuer, "Infinity Official"))
        .layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    (app, registry)
}

async fn call(app: &Router, method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut r = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(t) = bearer {
        r = r.header("authorization", format!("Bearer {t}"));
    }
    let res = app.clone().oneshot(r.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

/// A new gamertag, signed in: its presence token.
async fn player(app: &Router, name: &str) -> String {
    let (st, r) = call(app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (st, r) = call(app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r["token"].as_str().unwrap().to_string()
}

async fn befriend(app: &Router, a: (&str, &str), b: (&str, &str)) {
    let (st, r) = call(app, "POST", "/identity/v1/friends", Some(a.1), Some(json!({"name": b.0}))).await;
    assert!(st.is_success(), "{r}");
    let (st, r) = call(app, "POST", &format!("/identity/v1/friends/{}/accept", a.0), Some(b.1), None).await;
    assert!(st.is_success(), "{r}");
}

async fn profile(app: &Router, who: &str, of: &str) -> (StatusCode, Value) {
    call(app, "GET", &format!("/identity/v1/players/{of}"), Some(who), None).await
}

#[tokio::test]
async fn a_profile_shows_presence_to_friends_and_the_friends_list_by_its_owners_choice() {
    let (app, _) = idp();
    let (ana, bo, cy) = (player(&app, "Ana").await, player(&app, "Bia").await, player(&app, "Cora").await);
    befriend(&app, ("Ana", &ana), ("Bia", &bo)).await;
    let (st, _) = call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana),
        Some(json!({"game": "mkwmp", "server": "https://play.example.net:7000", "joinable": true}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // A friend: presence and the list.
    let (st, v) = profile(&app, &bo, "ana").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["name"].as_str(), v["relation"].as_str(), v["online"].as_bool()), (Some("Ana"), Some("friend"), Some(true)));
    assert_eq!(v["playing"], json!({"game": "mkwmp", "title": "Mario Kart World", "inLobby": false, "kind": null, "kindName": null,
        "state": null, "stateName": null, "course": null}));
    assert_eq!((v["friendsVisibility"].as_str(), v["friends"].clone()), (Some("members"), json!([{"name": "Bia", "avatarUrl": null}])));
    assert!(v["playing"].get("server").is_none(), "where they play stays in the friends list");

    // Anyone else signed in: the list (members), no presence.
    let (_, v) = profile(&app, &cy, "ANA").await;
    assert_eq!((v["relation"].as_str(), v["online"].clone(), v["playing"].clone()), (Some("member"), Value::Null, Value::Null));
    assert_eq!(v["friends"][0]["name"], "Bia");

    // The owner: their own list says what each friend does.
    let (st, v) = call(&app, "GET", "/identity/v1/players/me", Some(&ana), None).await;
    assert_eq!((st, v["relation"].as_str(), v["online"].as_bool()), (StatusCode::OK, Some("owner"), Some(true)));
    assert_eq!(v["friends"], json!([{"name": "Bia", "avatarUrl": null, "state": "online", "game": null, "gameName": null}]));
    let (_, v) = call(&app, "GET", "/identity/v1/players/me", Some(&bo), None).await;
    assert_eq!(v["friends"], json!([{"name": "Ana", "avatarUrl": null, "state": "playing", "game": "mkwmp", "gameName": "Mario Kart World"}]));

    // Only me: nobody else sees the list, the owner still does.
    let (st, v) = call(&app, "PUT", "/identity/v1/players/me/friends-visibility", Some(&ana), Some(json!({"friendsVisibility": "me"}))).await;
    assert_eq!((st, v), (StatusCode::OK, json!({"friendsVisibility": "me"})));
    for who in [&bo, &cy] {
        let (_, v) = profile(&app, who, "Ana").await;
        assert_eq!((v["friendsVisibility"].as_str(), v["friends"].clone()), (Some("me"), Value::Null));
    }
    assert_eq!(profile(&app, &ana, "ana").await.1["friends"][0]["name"], "Bia");
    let (st, v) = call(&app, "PUT", "/identity/v1/players/me/friends-visibility", Some(&ana), Some(json!({"friendsVisibility": "friends"}))).await;
    assert_eq!((st, code(&v)), (StatusCode::BAD_REQUEST, "VISIBILITY_INVALID"));
}

#[tokio::test]
async fn profiles_need_a_sign_in_and_a_real_gamertag() {
    let (app, _) = idp();
    let ana = player(&app, "Ana").await;
    let (st, v) = call(&app, "GET", "/identity/v1/players/Ana", None, None).await;
    assert_eq!((st, code(&v)), (StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND"));
    let (st, v) = call(&app, "GET", "/identity/v1/players/me", Some("not-a-token"), None).await;
    assert_eq!((st, code(&v)), (StatusCode::UNAUTHORIZED, "PRESENCE_NOT_FOUND"));
    let (st, v) = profile(&app, &ana, "Nobody").await;
    assert_eq!((st, code(&v)), (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"));
    let (st, _) = call(&app, "PUT", "/identity/v1/players/me/friends-visibility", None, Some(json!({"friendsVisibility": "me"}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn looking_up_others_is_slow_and_your_own_profile_is_not_counted() {
    let (app, _) = idp();
    let (ana, _bo) = (player(&app, "Ana").await, player(&app, "Bia").await);
    for i in 0..20 {
        assert_eq!(profile(&app, &ana, "Bia").await.0, StatusCode::OK, "{i}");
    }
    let (st, v) = profile(&app, &ana, "Bia").await;
    assert_eq!((st, code(&v)), (StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED"));
    assert_eq!(profile(&app, &ana, "ana").await.0, StatusCode::OK, "your own profile is another budget");
}

#[tokio::test]
async fn the_website_reads_and_sets_the_same_choice() {
    let (app, registry) = idp();
    let (st, r) = call(&app, "POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (st, r) = call(&app, "POST", "/identity/v1/discord/link", Some(BOT), Some(json!({"discordId": OLD, "name": "Ana", "pin": pin}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let (_, r) = call(&app, "POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
    let ana = r["token"].as_str().unwrap().to_string();
    let (st, v) = call(&app, "GET", "/identity/v1/web/profile?name=ana", Some(BOT), None).await;
    assert_eq!((st, v["friendsVisibility"].as_str()), (StatusCode::OK, Some("members")), "{v}");
    let body = json!({"discordId": OLD, "friendsVisibility": "everyone"});
    let (st, v) = call(&app, "POST", "/identity/v1/web/friends-visibility", Some(BOT), Some(body.clone())).await;
    assert_eq!((st, v), (StatusCode::OK, json!({"friendsVisibility": "everyone"})));
    assert_eq!(call(&app, "GET", "/identity/v1/players/me", Some(&ana), None).await.1["friendsVisibility"], "everyone");
    assert_eq!(registry.friends_visible("ANA"), "everyone");
    // Only the bot's token.
    let (st, _) = call(&app, "POST", "/identity/v1/web/friends-visibility", Some(&ana), Some(body)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, v) = call(&app, "POST", "/identity/v1/web/friends-visibility", Some(BOT), Some(json!({"discordId": OLD, "friendsVisibility": "all"}))).await;
    assert_eq!((st, code(&v)), (StatusCode::BAD_REQUEST, "VISIBILITY_INVALID"));
}
