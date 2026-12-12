//! `[discord]` through the Identity Provider's router: the Discord bot ties and unties gamertags
//! (`/identity/v1/discord/*`), and the gate on sign-ins and identity tokens.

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

const ISS: &str = "https://id.example.net";
const AUD: &str = "https://play.example.net:8000";
const NOW_MS: u64 = 1_800_000_000_000;
const DAY_MS: u64 = 86_400_000;
const BOT: &str = "a-long-random-link-token-for-the-bot-0123456789";
/// A Discord account made in 2016.
const OLD: &str = "175928847299117063";

/// A Discord id made `days_ago` before NOW_MS.
fn made(days_ago: u64) -> String {
    (((NOW_MS - days_ago * DAY_MS) - 1_420_070_400_000) << 22).to_string()
}

fn idp(required: bool) -> (Router, Arc<Registry>) {
    let links = DiscordLinks { token: BOT.into(), invite_url: Some("https://discord.gg/example".into()), min_account_age_days: 7, required };
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats))
        .with_discord(Some(Arc::new(links)));
    let registry = accounts.registry().clone();
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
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

async fn register(app: &Router, name: &str) -> String {
    let (st, r) = call(app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    r["pin"].as_str().unwrap().to_string()
}

async fn sign_in(app: &Router, name: &str, pin: &str) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await
}

async fn link(app: &Router, id: &str, name: &str, pin: &str) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/discord/link", Some(BOT), Some(json!({"discordId": id, "name": name, "pin": pin}))).await
}

#[tokio::test]
async fn a_gamertag_plays_once_the_bot_ties_it() {
    let (app, registry) = idp(true);
    // Registering in the game is as before.
    let pin = register(&app, "Ana").await;
    // Not tied: refused, and told where to go.
    let (st, r) = sign_in(&app, "Ana", &pin).await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "DISCORD_REQUIRED"), "{r}");
    let msg = r["error"]["message"].as_str().unwrap();
    assert!(msg.contains("/link") && msg.contains("https://discord.gg/example") && msg.len() < 200, "{msg}");
    // The player's /link: the bot ties it.
    let (st, r) = link(&app, OLD, "ana", &pin).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(r["name"], "Ana");
    assert_eq!(registry.discord_of("Ana").as_deref(), Some(OLD));
    let (st, r) = sign_in(&app, "Ana", &pin).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let presence = r["token"].as_str().unwrap().to_string();
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&presence), Some(json!({"aud": AUD}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    // The bot lists the links.
    let (st, r) = call(&app, "GET", "/identity/v1/discord/links", Some(BOT), None).await;
    assert_eq!((st, r["links"].clone()), (StatusCode::OK, json!([OLD])));

    // It left the server: the bot unties it, its sign-in ends, and the next one is refused.
    let (st, r) = call(&app, "POST", "/identity/v1/discord/unlink", Some(BOT), Some(json!({"discordId": OLD}))).await;
    assert_eq!((st, r["name"].as_str()), (StatusCode::OK, Some("Ana")));
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&presence), Some(json!({"aud": AUD}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "the sign-in ended: {r}");
    assert_eq!(code(&sign_in(&app, "Ana", &pin).await.1), "DISCORD_REQUIRED");
    let (st, r) = call(&app, "POST", "/identity/v1/discord/unlink", Some(BOT), Some(json!({"discordId": OLD}))).await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"));
}

#[tokio::test]
async fn only_the_bot_ties_and_only_what_is_fit() {
    let (app, registry) = idp(true);
    let pin = register(&app, "Bia").await;
    let body = json!({"discordId": OLD, "name": "Bia", "pin": pin});
    // Not the bot.
    for t in [None, Some("wrong"), Some(&BOT[..BOT.len() - 1])] {
        let (st, _) = call(&app, "POST", "/identity/v1/discord/link", t, Some(body.clone())).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&app, "GET", "/identity/v1/discord/links", t, None).await.0, StatusCode::UNAUTHORIZED);
    }
    // Not a Discord id; too new (told from when).
    assert_eq!(link(&app, "12ab", "Bia", &pin).await.0, StatusCode::BAD_REQUEST);
    let young = made(6);
    let (st, r) = link(&app, &young, "Bia", &pin).await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "DISCORD_TOO_NEW"), "{r}");
    assert_eq!(r["error"]["from"].as_u64(), Some((NOW_MS + DAY_MS) / 1000));
    assert!(link(&app, &made(7), "Bia", &pin).await.0 == StatusCode::OK);
    registry.unlink_discord("Bia").unwrap();
    // Wrong PIN, unknown gamertag.
    let wrong = if pin == "000000" { "000001" } else { "000000" };
    assert_eq!(code(&link(&app, OLD, "Bia", wrong).await.1), "PIN_WRONG");
    assert_eq!(code(&link(&app, OLD, "Nobody", &pin).await.1), "PROFILE_NOT_FOUND");
    // One gamertag per Discord account, and one Discord account per gamertag.
    assert_eq!(link(&app, OLD, "Bia", &pin).await.0, StatusCode::OK);
    let cyd = register(&app, "Cyd").await;
    let (st, r) = link(&app, OLD, "Cyd", &cyd).await;
    assert_eq!((st, code(&r)), (StatusCode::CONFLICT, "DISCORD_HAS_GAMERTAG"));
    assert_eq!(code(&link(&app, &made(30), "Bia", &pin).await.1), "GAMERTAG_HAS_DISCORD");
}

#[tokio::test]
async fn wrong_pins_and_tries_are_limited_per_discord_account() {
    let (app, _) = idp(true);
    let pin = register(&app, "Dee").await;
    let wrong = if pin == "000000" { "000001" } else { "000000" };
    let mut last = StatusCode::OK;
    for _ in 0..11 {
        last = link(&app, OLD, "Dee", wrong).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    // Another Discord account is not held back by those (only the gamertag's own wrong-PIN count is shared).
    assert_eq!(link(&app, &made(100), "Dee", &pin).await.0, StatusCode::TOO_MANY_REQUESTS, "the gamertag's 10 wrong PINs");
    let pin2 = register(&app, "Eli").await;
    assert_eq!(link(&app, &made(100), "Eli", &pin2).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_banned_discord_account_ties_nothing_and_plays_nowhere() {
    let (app, registry) = idp(false);
    let pin = register(&app, "Fay").await;
    assert_eq!(link(&app, OLD, "Fay", &pin).await.0, StatusCode::OK);
    registry.ban_name("Fay", "cheating", "", NOW_MS / 1000).unwrap();
    // A new gamertag for the same Discord account: refused at the link.
    let pin2 = register(&app, "Gus").await;
    assert_eq!(code(&link(&app, OLD, "Gus", &pin2).await.1), "BANNED");
    // The ban outlives the banned gamertag.
    registry.release("Fay").unwrap();
    assert_eq!(code(&link(&app, OLD, "Gus", &pin2).await.1), "BANNED");
}

#[tokio::test]
async fn not_required_yet_untied_gamertags_still_play() {
    let (app, registry) = idp(false);
    let pin = register(&app, "Hal").await;
    assert_eq!(sign_in(&app, "Hal", &pin).await.0, StatusCode::OK);
    // Tied, then banned: refused (the name ban, and its Discord account's).
    assert_eq!(link(&app, OLD, "Hal", &pin).await.0, StatusCode::OK);
    registry.ban_name("Hal", "x", "", NOW_MS / 1000).unwrap();
    assert_eq!(code(&sign_in(&app, "Hal", &pin).await.1), "BANNED");
}

#[tokio::test]
async fn without_discord_the_routes_are_not_there() {
    let accounts = Accounts::new(Registry::open(None, &[], 30).unwrap(), None, Arc::new(|| NOW_MS), Arc::new(NoSeats));
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    let app = router(Provider::new(accounts, issuer, "x")).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    let (st, _) = call(&app, "GET", "/identity/v1/discord/links", Some(BOT), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let pin = register(&app, "Ivy").await;
    assert_eq!(sign_in(&app, "Ivy", &pin).await.0, StatusCode::OK);
}
