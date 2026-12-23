// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! `[discord]` through the Identity Provider's router: the Discord bot ties and unties gamertags
//! (`/identity/v1/discord/*`), and the gate on sign-ins and identity tokens.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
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
    idp_at(required, Arc::new(AtomicU64::new(NOW_MS)))
}

/// With a clock the test moves.
fn idp_at(required: bool, clock: Arc<AtomicU64>) -> (Router, Arc<Registry>) {
    let links = DiscordLinks {
        token: BOT.into(),
        invite_url: Some("https://discord.gg/example".into()),
        min_account_age_days: 7,
        required,
        delete_untied_after_hours: 24,
        custom_message: None,
        ..DiscordLinks::default()
    };
    let accounts = Accounts::new(Registry::open(None, &[], 365).unwrap(), None, Arc::new(move || clock.load(Ordering::SeqCst)), Arc::new(NoSeats))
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
    registry.unlink_discord("Bia", NOW_MS / 1000).unwrap();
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
    // Three free tries, each telling what is left; then a wait.
    for left in [19, 18, 17] {
        let (st, r) = link(&app, OLD, "Dee", wrong).await;
        assert_eq!((st, code(&r), r["error"]["triesLeft"].as_u64()), (StatusCode::UNAUTHORIZED, "PIN_WRONG", Some(left)), "{r}");
    }
    let (st, r) = link(&app, OLD, "Dee", &pin).await;
    assert_eq!((st, code(&r), r["error"]["retryAfter"].as_u64()), (StatusCode::TOO_MANY_REQUESTS, "PIN_WAIT", Some(60)), "{r}");
    // The gamertag's own 10 wrong PINs an hour hold every Discord account back, the right PIN too.
    for i in 0..7 {
        link(&app, &made(100 + i), "Dee", wrong).await;
    }
    assert_eq!(code(&link(&app, &made(200), "Dee", &pin).await.1), "RATE_LIMITED", "the gamertag's 10 wrong PINs");
    let pin2 = register(&app, "Eli").await;
    assert_eq!(link(&app, &made(200), "Eli", &pin2).await.0, StatusCode::OK);
}

#[tokio::test]
async fn twenty_wrong_pins_in_two_days_ban_the_discord_account() {
    let clock = Arc::new(AtomicU64::new(NOW_MS));
    let (app, registry) = idp_at(true, clock.clone());
    // A guesser at many gamertags, waiting each time as long as it is told to.
    for n in 0..30 {
        registry.register_with(&format!("Tag{n}"), Some("123456"), NOW_MS / 1000, false).unwrap();
    }
    let mut last = Value::Null;
    for n in 0..20 {
        let (st, r) = link(&app, OLD, &format!("Tag{n}"), "654321").await;
        assert_ne!(st, StatusCode::TOO_MANY_REQUESTS, "try {n}: {r}");
        clock.fetch_add(r["error"]["retryAfter"].as_u64().unwrap_or(0) * 1000, Ordering::SeqCst);
        last = r;
    }
    assert_eq!(code(&last), "PIN_GUESSING_BANNED", "{last}");
    assert!(clock.load(Ordering::SeqCst) - NOW_MS < 2 * DAY_MS);
    assert!(registry.banned_discord(OLD));
    // For good: the right PIN of a free gamertag, days later.
    clock.fetch_add(5 * DAY_MS, Ordering::SeqCst);
    assert_eq!(code(&link(&app, OLD, "Tag25", "123456").await.1), "BANNED");
}

#[tokio::test]
async fn a_tied_gamertag_is_refused_before_its_pin_is_checked() {
    let (app, _) = idp(true);
    let pin = register(&app, "Ivy").await;
    assert_eq!(link(&app, OLD, "Ivy", &pin).await.0, StatusCode::OK);
    let wrong = if pin == "000000" { "000001" } else { "000000" };
    // Right or wrong, the same answer: /link says nothing of a tied gamertag's PIN, and counts no try.
    for p in [wrong, pin.as_str()] {
        assert_eq!(code(&link(&app, &made(100), "Ivy", p).await.1), "GAMERTAG_HAS_DISCORD");
    }
    assert_eq!(sign_in(&app, "Ivy", &pin).await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_address_guessing_at_five_gamertags_is_banned() {
    let (app, registry) = idp(false);
    for n in ["Pa", "Pb", "Pc", "Pd", "Pe", "Mine"].map(|n| format!("{n}x")) {
        registry.register_with(&n, Some("123456"), NOW_MS / 1000, false).unwrap();
    }
    // Typos on one gamertag are not guessing.
    for _ in 0..3 {
        assert_eq!(code(&sign_in(&app, "Minex", "000000").await.1), "PIN_WRONG");
    }
    for n in ["Pax", "Pbx", "Pcx"] {
        assert_eq!(code(&sign_in(&app, n, "000000").await.1), "PIN_WRONG");
    }
    assert!(!registry.banned_ip("198.51.100.7", NOW_MS / 1000));
    assert_eq!(code(&sign_in(&app, "Pdx", "000000").await.1), "PIN_WRONG", "the fifth gamertag");
    assert!(registry.banned_ip("198.51.100.7", NOW_MS / 1000));
    // From that address nothing signs in now, not even with the right PIN.
    assert_eq!(code(&sign_in(&app, "Minex", "123456").await.1), "BANNED");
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

async fn seats_check(app: &Router, tokens: &[&str]) -> Value {
    let (st, r) = call(app, "POST", "/identity/v1/seats/check", None, Some(json!({"aud": AUD, "tokens": tokens}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r["gone"].clone()
}

/// Untied while seated (left the Discord server): the game server's next seat check hears it, and the seat ends;
/// tied again, the player is back. A banned Discord account is gone too. Not required: untied still play.
#[tokio::test]
async fn a_seated_player_untied_from_discord_is_gone_at_the_seat_check() {
    let (app, registry) = idp(true);
    let pin = register(&app, "Ana").await;
    assert_eq!(link(&app, OLD, "Ana", &pin).await.0, StatusCode::OK);
    let (_, r) = sign_in(&app, "Ana", &pin).await;
    let presence = r["token"].as_str().unwrap().to_string();
    let (_, r) = call(&app, "POST", "/identity/v1/tokens", Some(&presence), Some(json!({"aud": AUD}))).await;
    let token = r["token"].as_str().unwrap().to_string();
    assert_eq!(seats_check(&app, &[&token]).await, json!([]));

    call(&app, "POST", "/identity/v1/discord/unlink", Some(BOT), Some(json!({"discordId": OLD}))).await;
    assert_eq!(seats_check(&app, &[&token]).await, json!([{"index": 0, "name": "Ana", "reason": "DISCORD_REQUIRED"}]));
    assert_eq!(link(&app, OLD, "Ana", &pin).await.0, StatusCode::OK);
    assert_eq!(seats_check(&app, &[&token]).await, json!([]));

    registry.ban_discord(OLD, "cheating", "", NOW_MS / 1000).unwrap();
    assert_eq!(seats_check(&app, &[&token]).await, json!([{"index": 0, "name": "Ana", "reason": "BANNED"}]));

    let (open, _) = idp(false);
    let pin = register(&open, "Bia").await;
    let (_, r) = sign_in(&open, "Bia", &pin).await;
    let (_, r) = call(&open, "POST", "/identity/v1/tokens", Some(r["token"].as_str().unwrap()), Some(json!({"aud": AUD}))).await;
    assert_eq!(seats_check(&open, &[r["token"].as_str().unwrap()]).await, json!([]));
}

async fn reset_pin(app: &Router, id: &str, name: &str) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/discord/reset-pin", Some(BOT), Some(json!({"discordId": id, "name": name}))).await
}

/// Forgot the PIN: the Discord account the gamertag is tied to gets a new one from the bot (`/reset-pin gamertag`).
/// The old PIN and its sign-ins stop working; a typo or an untied account resets nothing; one reset per 30 minutes.
#[tokio::test]
async fn a_tied_player_resets_a_forgotten_pin_through_the_bot() {
    let clock = Arc::new(AtomicU64::new(NOW_MS));
    let (app, registry) = idp_at(true, clock.clone());
    let old_pin = register(&app, "Ana").await;
    assert_eq!(link(&app, OLD, "Ana", &old_pin).await.0, StatusCode::OK);
    let (_, r) = sign_in(&app, "Ana", &old_pin).await;
    let presence = r["token"].as_str().unwrap().to_string();

    // Only the bot; only for a tied Discord account; only the gamertag tied to it.
    let (st, _) = call(&app, "POST", "/identity/v1/discord/reset-pin", Some("nope"), Some(json!({"discordId": OLD, "name": "Ana"}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, r) = reset_pin(&app, &made(30), "Ana").await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"), "{r}");
    let (st, r) = reset_pin(&app, OLD, "Bia").await;
    assert_eq!((st, code(&r), r["error"]["name"].as_str()), (StatusCode::CONFLICT, "GAMERTAG_MISMATCH", Some("Ana")), "{r}");

    let (st, r) = reset_pin(&app, OLD, "ana").await;
    assert_eq!((st, r["name"].as_str()), (StatusCode::OK, Some("Ana")), "{r}");
    let new_pin = r["pin"].as_str().unwrap().to_string();
    assert!(new_pin.len() == 6 && new_pin.bytes().all(|b| b.is_ascii_digit()) && new_pin != old_pin);
    // The old PIN's sign-in ended; the old PIN is wrong; the new one signs in.
    let (st, _) = call(&app, "POST", "/identity/v1/tokens", Some(&presence), Some(json!({"aud": AUD}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(code(&sign_in(&app, "Ana", &old_pin).await.1), "PIN_WRONG");
    assert_eq!(sign_in(&app, "Ana", &new_pin).await.0, StatusCode::OK);
    assert_eq!(registry.discord_of("Ana").as_deref(), Some(OLD), "still tied");

    // One reset per 30 minutes (the typo above did not count).
    let (st, r) = reset_pin(&app, OLD, "Ana").await;
    assert_eq!((st, code(&r)), (StatusCode::TOO_MANY_REQUESTS, "PIN_RESET_WAIT"), "{r}");
    assert!(r["error"]["retryAfter"].as_u64().is_some_and(|s| s > 0 && s <= 1_800));
    clock.store(NOW_MS + 30 * 60_000 + 1_000, Ordering::SeqCst);
    assert_eq!(reset_pin(&app, OLD, "Ana").await.0, StatusCode::OK);

    // A banned Discord account resets nothing.
    let (app, registry) = idp(true);
    let pin = register(&app, "Bia").await;
    assert_eq!(link(&app, OLD, "Bia", &pin).await.0, StatusCode::OK);
    registry.ban_discord(OLD, "cheating", "", NOW_MS / 1000).unwrap();
    let (st, r) = reset_pin(&app, OLD, "Bia").await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "BANNED"), "{r}");
}

async fn account(app: &Router, id: &str) -> Value {
    let (st, v) = call(app, "GET", &format!("/identity/v1/discord/account?discordId={id}"), Some(BOT), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn make(app: &Router, id: &str, name: &str) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/discord/register", Some(BOT), Some(json!({"discordId": id, "name": name}))).await
}

async fn delete(app: &Router, id: &str, name: &str) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/discord/delete", Some(BOT), Some(json!({"discordId": id, "name": name}))).await
}

/// The bot's account wizard: a member with no gamertag makes one in Discord, tied at once, and plays with its PIN. One
/// per Discord account; deleting it (or untying it) means 30 minutes before the next.
#[tokio::test]
async fn a_member_makes_a_gamertag_in_discord_deletes_it_and_waits_for_the_next() {
    let clock = Arc::new(AtomicU64::new(NOW_MS));
    let (app, registry) = idp_at(true, clock.clone());
    let me = made(30);
    let v = account(&app, &me).await;
    assert_eq!((&v["name"], &v["createAfter"], &v["tieFrom"], &v["banned"]), (&Value::Null, &Value::Null, &Value::Null, &json!(false)));
    assert_eq!(v["deleteUntiedHours"], 24);
    let (st, _) = call(&app, "GET", &format!("/identity/v1/discord/account?discordId={me}"), Some("nope"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&app, "POST", "/identity/v1/discord/register", Some("nope"), Some(json!({"discordId": me, "name": "Cora"}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Made and tied at once: its PIN signs in although Discord is required.
    let (st, r) = make(&app, &me, " Cora ").await;
    assert_eq!((st, r["name"].as_str()), (StatusCode::OK, Some("Cora")), "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    assert!(pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(registry.discord_of("Cora").as_deref(), Some(me.as_str()));
    assert_eq!(sign_in(&app, "Cora", &pin).await.0, StatusCode::OK);
    assert_eq!(account(&app, &me).await["name"], "Cora");

    // One gamertag per Discord account; a taken or bad name; a young or banned account.
    let (st, r) = make(&app, &me, "Dora").await;
    assert_eq!((st, code(&r)), (StatusCode::CONFLICT, "DISCORD_HAS_GAMERTAG"), "{r}");
    register(&app, "Edu").await;
    let (st, r) = make(&app, &made(40), "edu").await;
    assert_eq!((st, code(&r)), (StatusCode::CONFLICT, "NAME_REGISTERED"), "{r}");
    let (st, r) = make(&app, &made(40), "no spaces").await;
    assert_eq!((st, code(&r)), (StatusCode::BAD_REQUEST, "NAME_INVALID"), "{r}");
    let young = made(2);
    let (st, r) = make(&app, &young, "Fifi").await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "DISCORD_TOO_NEW"), "{r}");
    assert!(account(&app, &young).await["tieFrom"].as_u64().is_some_and(|t| t > NOW_MS / 1000));
    registry.ban_discord(&made(50), "cheating", "", NOW_MS / 1000).unwrap();
    let (st, r) = make(&app, &made(50), "Gus").await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "BANNED"), "{r}");

    // Deleting: only the tied gamertag, typed again. The account is put away: its PIN signs in no more (ACCOUNT_DELETED),
    // and the same Discord account gets it back.
    let (st, r) = delete(&app, &me, "Dora").await;
    assert_eq!((st, code(&r), r["error"]["name"].as_str()), (StatusCode::CONFLICT, "GAMERTAG_MISMATCH", Some("Cora")), "{r}");
    let (st, r) = delete(&app, &me, "cora").await;
    assert_eq!((st, r["name"].as_str()), (StatusCode::OK, Some("Cora")), "{r}");
    assert_eq!(r["createAfter"].as_u64(), Some((NOW_MS + 30 * 60_000) / 1000));
    assert!(!registry.exists("Cora", NOW_MS / 1000));
    let (st, r) = sign_in(&app, "Cora", &pin).await;
    assert_eq!((st, code(&r)), (StatusCode::FORBIDDEN, "ACCOUNT_DELETED"), "{r}");
    let (st, r) = delete(&app, &me, "Cora").await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"), "{r}");

    // 30 minutes before the next one.
    let (st, r) = make(&app, &me, "Cora").await;
    assert_eq!((st, code(&r)), (StatusCode::TOO_MANY_REQUESTS, "CREATE_WAIT"), "{r}");
    assert!(r["error"]["retryAfter"].as_u64().is_some_and(|s| s > 0 && s <= 1_800));
    assert!(account(&app, &me).await["createAfter"].as_u64().is_some());
    clock.store(NOW_MS + 30 * 60_000 + 1_000, Ordering::SeqCst);
    assert_eq!(make(&app, &me, "Cora").await.0, StatusCode::OK);

    // Untying counts as giving it up too.
    let (st, _) = call(&app, "POST", "/identity/v1/discord/unlink", Some(BOT), Some(json!({"discordId": me}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, r) = make(&app, &me, "Hal").await;
    assert_eq!((st, code(&r)), (StatusCode::TOO_MANY_REQUESTS, "CREATE_WAIT"), "{r}");
}

async fn avatars(app: &Router, list: Value) -> (StatusCode, Value) {
    call(app, "POST", "/identity/v1/discord/avatars", Some(BOT), Some(json!({"avatars": list}))).await
}

async fn friends_of(app: &Router, token: &str) -> Value {
    let (st, r) = call(app, "GET", "/identity/v1/friends", Some(token), None).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r
}

#[tokio::test]
async fn friends_see_each_others_discord_avatar_from_discord() {
    const HASH: &str = "1269e74af4df7417b13759eae50c83dc";
    let (app, registry) = idp(true);
    let bia_id = made(30);
    let (ana_pin, bia_pin) = (register(&app, "Ana").await, register(&app, "Bia").await);
    assert_eq!(link(&app, OLD, "Ana", &ana_pin).await.0, StatusCode::OK);
    assert_eq!(link(&app, &bia_id, "Bia", &bia_pin).await.0, StatusCode::OK);
    let ana = sign_in(&app, "Ana", &ana_pin).await.1["token"].as_str().unwrap().to_string();
    let bia = sign_in(&app, "Bia", &bia_pin).await.1["token"].as_str().unwrap().to_string();
    assert_eq!(call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": "Bia"}))).await.0, StatusCode::OK);
    // A request isn't a friendship: no avatar for it.
    let r = friends_of(&app, &bia).await;
    assert_eq!(r["incoming"][0].get("avatarUrl"), None, "{r}");
    assert_eq!(call(&app, "POST", "/identity/v1/friends/Ana/accept", Some(&bia), None).await.0, StatusCode::NO_CONTENT);

    // Tied, no avatar sent yet: Discord's default picture for the id.
    let default = format!("https://cdn.discordapp.com/embed/avatars/{}.png", (OLD.parse::<u64>().unwrap() >> 22) % 6);
    let r = friends_of(&app, &bia).await;
    assert_eq!(r["friends"][0]["avatarUrl"], default.as_str(), "{r}");
    let cursor = r["cursor"].as_u64().unwrap();

    // The bot sends Ana's avatar (and one for an account with no gamertag, ignored): the lists wake and link to it.
    let (st, r) = avatars(&app, json!([{"discordId": OLD, "avatar": HASH}, {"discordId": made(40), "avatar": HASH}])).await;
    assert_eq!((st, r["changed"].as_u64()), (StatusCode::OK, Some(1)), "{r}");
    let r = friends_of(&app, &bia).await;
    assert_ne!(r["cursor"].as_u64().unwrap(), cursor, "{r}");
    assert_eq!(r["friends"][0]["avatarUrl"], format!("https://cdn.discordapp.com/avatars/{OLD}/{HASH}.png?size=64"));
    // The same again changes nothing; a server avatar wins when the bot sends one.
    assert_eq!(avatars(&app, json!([{"discordId": OLD, "avatar": HASH}])).await.1["changed"], 0);
    let server = format!("1561214669320880210/a_{HASH}");
    assert_eq!(avatars(&app, json!([{"discordId": OLD, "avatar": server}])).await.1["changed"], 1);
    let r = friends_of(&app, &bia).await;
    assert_eq!(
        r["friends"][0]["avatarUrl"],
        format!("https://cdn.discordapp.com/guilds/1561214669320880210/users/{OLD}/avatars/a_{HASH}.png?size=64")
    );
    // Bia sees Ana's; Ana sees Bia's default.
    let r = friends_of(&app, &ana).await;
    assert!(r["friends"][0]["avatarUrl"].as_str().unwrap().starts_with("https://cdn.discordapp.com/embed/avatars/"), "{r}");
    // Each sees their own under its own key.
    assert_eq!(
        r["myAvatarUrl"],
        format!("https://cdn.discordapp.com/guilds/1561214669320880210/users/{OLD}/avatars/a_{HASH}.png?size=64")
    );
    assert!(friends_of(&app, &bia).await["myAvatarUrl"].as_str().unwrap().starts_with("https://cdn.discordapp.com/embed/avatars/"));

    // Only the bot, only hashes, and never too many at once.
    let (st, _) = call(&app, "POST", "/identity/v1/discord/avatars", Some(&ana), Some(json!({"avatars": []}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    for bad in [json!({"discordId": OLD, "avatar": "https://evil.example/a.png"}), json!({"discordId": "12", "avatar": HASH})] {
        let (st, r) = avatars(&app, json!([bad])).await;
        assert_eq!((st, code(&r)), (StatusCode::BAD_REQUEST, "REQUEST_INVALID"), "{r}");
    }
    let many: Vec<Value> = (0..101).map(|_| json!({"discordId": OLD, "avatar": null})).collect();
    assert_eq!(avatars(&app, json!(many)).await.0, StatusCode::BAD_REQUEST);

    // Untied: the hash goes with the tie, so tied again it starts from the default picture.
    assert_eq!(call(&app, "POST", "/identity/v1/discord/unlink", Some(BOT), Some(json!({"discordId": OLD}))).await.0, StatusCode::OK);
    let r = friends_of(&app, &bia).await;
    assert_eq!(r["friends"][0].get("avatarUrl"), None);
    assert!(r.get("myAvatarUrl").is_some(), "Bia is still tied");
    assert_eq!(link(&app, OLD, "Ana", &ana_pin).await.0, StatusCode::OK);
    assert_eq!(friends_of(&app, &bia).await["friends"][0]["avatarUrl"], default.as_str());
    assert!(registry.discord_of("Ana").is_some());
}

/// The portal's calls: a player signed in there with Discord manages friends; anyone sees a public profile.
#[tokio::test]
async fn the_portal_manages_friends_for_a_discord_account() {
    let (app, _) = idp(true);
    let other = made(30);
    for (id, name) in [(OLD, "Ana"), (other.as_str(), "Bia")] {
        let (st, r) = call(&app, "POST", "/identity/v1/discord/register", Some(BOT), Some(json!({"discordId": id, "name": name}))).await;
        assert_eq!(st, StatusCode::OK, "{r}");
    }
    let (st, _) = call(&app, "GET", &format!("/identity/v1/web/friends?discordId={OLD}"), Some("wrong-token-wrong-token-wrong-token-x"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, r) = call(&app, "POST", "/identity/v1/web/friends", Some(BOT), Some(json!({"discordId": OLD, "name": "bia"}))).await;
    assert_eq!((st, r["state"].as_str()), (StatusCode::OK, Some("pending")), "{r}");
    let (_, r) = call(&app, "GET", &format!("/identity/v1/web/friends?discordId={other}"), Some(BOT), None).await;
    assert_eq!((r["name"].as_str(), r["incoming"][0]["name"].as_str()), (Some("Bia"), Some("Ana")), "{r}");
    let (st, _) = call(&app, "POST", "/identity/v1/web/friends/accept", Some(BOT), Some(json!({"discordId": other, "name": "Ana"}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, r) = call(&app, "GET", "/identity/v1/web/profile?name=ana", Some(BOT), None).await;
    assert_eq!((st, r["name"].as_str(), r["friends"][0]["name"].as_str()), (StatusCode::OK, Some("Ana"), Some("Bia")), "{r}");
    assert!(r["avatarUrl"].as_str().unwrap().starts_with("https://cdn.discordapp.com/") && r["friends"][0].get("state").is_none());
    let (st, _) = call(&app, "POST", "/identity/v1/web/friends/remove", Some(BOT), Some(json!({"discordId": OLD, "name": "Bia"}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/web/profile?name=Bia", Some(BOT), None).await;
    assert_eq!(r["friends"], json!([]));
    let (st, r) = call(&app, "GET", "/identity/v1/web/profile?name=Nobody", Some(BOT), None).await;
    assert_eq!((st, code(&r)), (StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND"));
}
