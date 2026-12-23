// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Sign in with Discord (identity::oauth) through the Identity Provider's router, with a Discord that answers from
//! memory: a new player confirms a suggested gamertag, a second device gets a new PIN, the old one signs out, and the
//! refusals (cancelled, banned, too new, a name taken, a confirmation that isn't one).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use identity::discord::DiscordLinks;
use identity::http::{Accounts, NoSeats};
use identity::oauth::{BoxFut, DiscordApi, DiscordUser, OAuth, RulesPage};
use identity::provider::{router, Provider};
use identity::registry::Registry;
use identity::token::Issuer;
use serde_json::{json, Value};
use tower::ServiceExt;

const ISS: &str = "https://id.example.net";
const NOW_MS: u64 = 1_800_000_000_000;
const GUILD: &str = "1561214669320880210";
const MEMBER: &str = "1561214669320880999";
/// Where the bot tells of ties.
const EVENTS: &str = "1561214669320880555";
/// A Discord account made in 2016.
const OLD: &str = "175928847299117063";

/// Discord, from memory: an authorization code is the user it logs in.
#[derive(Default)]
struct FakeDiscord {
    users: Mutex<Vec<(String, DiscordUser)>>,
    joins: Mutex<Vec<(String, String, Vec<String>)>>,
    refuse_join: Mutex<bool>,
    posts: Mutex<Vec<(String, String)>>,
}

impl FakeDiscord {
    fn login(&self, code: &str, id: &str, username: &str, global: Option<&str>) {
        let u = DiscordUser { id: id.into(), username: username.into(), global_name: global.map(str::to_string), avatar: Some("1269e74af4df7417b13759eae50c83dc".into()) };
        self.users.lock().unwrap().push((code.into(), u));
    }
}

/// What the Identity Provider holds; the test keeps the other handle.
struct Fake(Arc<FakeDiscord>);

impl DiscordApi for Fake {
    fn exchange(&self, code: &str, redirect_uri: &str) -> BoxFut<Result<String, String>> {
        assert_eq!(redirect_uri, "https://id.example.net/discord/callback");
        let known = self.0.users.lock().unwrap().iter().any(|(c, _)| c == code);
        let token = format!("access-{code}");
        Box::pin(async move { if known { Ok(token) } else { Err("bad code".into()) } })
    }
    fn me(&self, access_token: &str) -> BoxFut<Result<DiscordUser, String>> {
        let code = access_token.trim_start_matches("access-").to_string();
        let u = self.0.users.lock().unwrap().iter().find(|(c, _)| *c == code).map(|(_, u)| u.clone());
        Box::pin(async move { u.ok_or_else(|| "no user".into()) })
    }
    fn join(&self, guild: &str, user: &str, access_token: &str, roles: &[String]) -> BoxFut<Result<(), String>> {
        assert!(access_token.starts_with("access-"));
        let refuse = *self.0.refuse_join.lock().unwrap();
        if !refuse {
            self.0.joins.lock().unwrap().push((guild.into(), user.into(), roles.to_vec()));
        }
        Box::pin(async move { if refuse { Err("HTTP 403".into()) } else { Ok(()) } })
    }
    fn post(&self, channel: &str, content: &str) -> BoxFut<Result<(), String>> {
        self.0.posts.lock().unwrap().push((channel.into(), content.into()));
        Box::pin(async { Ok(()) })
    }
}

/// What the bot posted in the events channel, once the background posts ran.
async fn posted(t: &Idp) -> Vec<String> {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    t.discord.posts.lock().unwrap().iter().map(|(c, m)| format!("{c}: {m}")).collect()
}

struct Idp {
    app: Router,
    registry: Arc<Registry>,
    discord: Arc<FakeDiscord>,
    clock: Arc<AtomicU64>,
}

/// The Identity Provider's name before it moved (`[identity] also_issuer`).
const OLD_NAME: &str = "https://id.old.example.org";

fn idp(agreement: Vec<String>) -> Idp {
    idp_with(agreement, false)
}

fn idp_with(agreement: Vec<String>, own_pictures: bool) -> Idp {
    let clock = Arc::new(AtomicU64::new(NOW_MS));
    let c = clock.clone();
    let links = DiscordLinks {
        token: "a-long-random-link-token-for-the-bot-0123456789".into(),
        invite_url: None,
        min_account_age_days: 7,
        required: true,
        delete_untied_after_hours: 24,
        custom_message: None,
        own_pictures,
        ..DiscordLinks::default()
    };
    let discord = Arc::new(FakeDiscord::default());
    let oauth = OAuth::new("1561214669320880001", ISS, Some(GUILD.into()), vec![MEMBER.into()], agreement, Arc::new(Fake(discord.clone())))
        .with_rules_page(RulesPage { intro: Some("Read the rules.".into()), rules: vec!["No piracy & no keys.".into()], url: Some("https://discord.com/channels/1/2".into()) })
        .with_events_channel(Some(EVENTS.into()))
        .also_names(&[OLD_NAME.into()]);
    let accounts = Accounts::new(Registry::open(None, &["admin".into()], 365).unwrap(), None, Arc::new(move || c.load(Ordering::SeqCst)), Arc::new(NoSeats))
        .with_discord(Some(Arc::new(links)))
        .with_oauth(Some(Arc::new(oauth)));
    let registry = accounts.registry().clone();
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    let app = router(Provider::new(accounts, issuer, "Infinity Official")).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    Idp { app, registry, discord, clock }
}

struct Got {
    status: StatusCode,
    location: Option<String>,
    /// Where the page's forms may lead.
    forms: String,
    text: String,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

async fn send(app: &Router, method: &str, uri: &str, ctype: &str, body: String) -> Got {
    let r = Request::builder().method(method).uri(uri).header("content-type", ctype).body(Body::from(body)).unwrap();
    let res = app.clone().oneshot(r).await.unwrap();
    let status = res.status();
    let location = res.headers().get("location").map(|v| v.to_str().unwrap().to_string());
    let rules = res.headers().get("content-security-policy").map(|v| v.to_str().unwrap()).unwrap_or_default();
    let forms = rules.split("; ").find_map(|r| r.strip_prefix("form-action ")).unwrap_or_default().to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Got { status, location, forms, text: String::from_utf8_lossy(&bytes).into_owned() }
}

async fn post(app: &Router, uri: &str, body: Value) -> Got {
    send(app, "POST", uri, "application/json", body.to_string()).await
}

async fn get(app: &Router, uri: &str) -> Got {
    send(app, "GET", uri, "text/plain", String::new()).await
}

/// The query parameter `key` of a URL.
fn param(url: &str, key: &str) -> String {
    let q = url.split_once('?').map_or("", |(_, q)| q);
    q.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}="))).unwrap_or_default().to_string()
}

/// The confirmation page's form token.
fn form_token(html: &str) -> String {
    let at = html.find("name=form value='").expect("a confirmation form") + "name=form value='".len();
    html[at..].split('\'').next().unwrap().to_string()
}

/// A sign-in up to the confirmation page: (pollToken, the page).
async fn to_confirmation(t: &Idp, discord_code: &str, device: &str) -> (String, Got) {
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"device": device})).await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.text);
    let v = b.json();
    let (code, poll) = (v["code"].as_str().unwrap().to_string(), v["pollToken"].as_str().unwrap().to_string());
    assert_eq!(v["url"], format!("{ISS}/link?code={code}"));
    assert_eq!(v["shownCode"].as_str().unwrap().len(), 9);
    assert_eq!(post(&t.app, "/identity/v1/discord/oauth/poll", json!({"pollToken": poll})).await.json()["state"], "waiting");
    // the QR code's address: on to Discord, with a state
    let l = get(&t.app, &format!("/link?code={}", code.to_lowercase())).await;
    assert_eq!(l.status, StatusCode::FOUND, "{}", l.text);
    let to = l.location.unwrap();
    assert!(to.starts_with("https://discord.com/oauth2/authorize?"), "{to}");
    assert_eq!(param(&to, "scope"), "identify+guilds.join");
    let first = param(&to, "state");
    // opened again (a reload, the QR code scanned twice): a new state, and the first is gone
    let to = get(&t.app, &format!("/link?code={code}")).await.location.unwrap();
    let state = param(&to, "state");
    assert_ne!(state, first);
    assert_eq!(get(&t.app, &format!("/discord/callback?code={discord_code}&state={first}")).await.status, StatusCode::NOT_FOUND);
    let page = get(&t.app, &format!("/discord/callback?code={discord_code}&state={state}")).await;
    // the state is single use
    assert_eq!(get(&t.app, &format!("/discord/callback?code={discord_code}&state={state}")).await.status, StatusCode::NOT_FOUND);
    (poll, page)
}

async fn confirm(t: &Idp, page: &Got, agree: usize) -> Got {
    let mut body = format!("form={}", form_token(&page.text));
    for i in 1..=agree {
        body.push_str(&format!("&agree={i}"));
    }
    send(&t.app, "POST", "/discord/confirm", "application/x-www-form-urlencoded", body).await
}

async fn poll(t: &Idp, token: &str) -> Got {
    post(&t.app, "/identity/v1/discord/oauth/poll", json!({"pollToken": token})).await
}

#[tokio::test]
async fn a_new_player_signs_in_with_discord_and_picks_a_gamertag() {
    let t = idp(vec![]);
    let s = get(&t.app, "/identity/v1/status").await.json();
    assert_eq!(s["discordSignIn"], true);

    t.discord.login("c1", OLD, "anarqz", Some("Anarqz"));
    let (token, page) = to_confirmation(&t, "c1", "PC").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text.contains("Anarqz") && page.text.contains("@anarqz"), "{}", page.text);
    assert!(page.text.contains("pick your gamertag in the game"));
    assert_eq!(poll(&t, &token).await.json()["state"], "confirming");

    let done = confirm(&t, &page, 0).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text);
    assert_eq!(t.discord.joins.lock().unwrap().as_slice(), &[(GUILD.to_string(), OLD.to_string(), vec![MEMBER.to_string()])]);
    let v = poll(&t, &token).await.json();
    assert_eq!(v["state"], "choose", "{v}");
    assert_eq!(v["suggested"], "anarqz"); // the handle, not the display name
    assert_eq!(v["discordName"], "Anarqz");
    assert!(v["avatarUrl"].as_str().unwrap().starts_with("https://cdn.discordapp.com/avatars/"));

    // a taken name: still choosing
    let p = post(&t.app, "/identity/v1/profiles", json!({"name": "Taken_1"})).await;
    assert_eq!(p.status, StatusCode::CREATED);
    let f = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "taken_1"})).await;
    assert_eq!((f.status, f.json()["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("NAME_REGISTERED")));
    let f = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "a b"})).await;
    assert_eq!(f.json()["error"]["code"], "NAME_INVALID");
    assert_eq!(poll(&t, &token).await.json()["state"], "choose");

    // the player changed it
    let f = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "Anarqz"})).await;
    assert_eq!(f.status, StatusCode::OK, "{}", f.text);
    let v = f.json();
    assert_eq!((v["state"].as_str(), v["name"].as_str(), v["created"].as_bool()), (Some("done"), Some("Anarqz"), Some(true)));
    assert!(v["deviceKey"].is_null(), "the device that made it keeps the PIN");
    let pin = v["pin"].as_str().unwrap().to_string();
    assert_eq!(pin.len(), 6);
    assert_eq!(t.registry.name_of_discord(OLD).as_deref(), Some("Anarqz"));
    assert_eq!(posted(&t).await, vec![format!("{EVENTS}: npln tied {OLD} Anarqz signin")], "the server's bot is told");
    assert!(t.registry.rules_of("Anarqz").is_none()); // no agreement configured: nothing recorded
    assert!(t.registry.face_of("Anarqz").unwrap().avatar.is_some());
    // over: the sign-in is gone
    assert_eq!(poll(&t, &token).await.status, StatusCode::NOT_FOUND);
    // the game signs in with the PIN, as ever (tied: the gate lets it in)
    let p = post(&t.app, "/identity/v1/presence", json!({"name": "Anarqz", "pin": pin})).await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.text);
    assert!(t.registry.devices("Anarqz").is_empty());
}

async fn bearer_get(t: &Idp, uri: &str, token: &str) -> Got {
    let r = Request::builder().uri(uri).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
    let res = t.app.clone().oneshot(r).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Got { status, location: None, forms: String::new(), text: String::from_utf8_lossy(&bytes).into_owned() }
}

#[tokio::test]
async fn a_second_device_signs_in_beside_the_first() {
    let t = idp(vec![]);
    t.discord.login("c1", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "c1", "Windows PC").await;
    confirm(&t, &page, 0).await;
    let f = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "anarqz"})).await;
    let first_pin = f.json()["pin"].as_str().unwrap().to_string();
    let first = post(&t.app, "/identity/v1/presence", json!({"name": "anarqz", "pin": first_pin})).await.json();
    let first_token = first["token"].as_str().unwrap().to_string();
    // a laptop signs in the same way: a key of its own
    t.discord.login("c3", OLD, "anarqz", None);
    let (token3, page) = to_confirmation(&t, "c3", "Windows PC").await;
    confirm(&t, &page, 0).await;
    let first_key = poll(&t, &token3).await.json()["deviceKey"].as_str().unwrap().to_string();
    let laptop = post(&t.app, "/identity/v1/presence", json!({"name": "anarqz", "pin": first_key})).await.json();
    let laptop_token = laptop["token"].as_str().unwrap().to_string();

    t.discord.login("c2", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "c2", "Steam Deck").await;
    assert!(page.text.contains("Your gamertag <b>anarqz</b> signs in there too"), "{}", page.text);
    let done = confirm(&t, &page, 0).await;
    assert!(done.text.contains("Welcome back"), "{}", done.text);
    let v = poll(&t, &token).await.json();
    assert_eq!((v["state"].as_str(), v["name"].as_str(), v["created"].as_bool()), (Some("done"), Some("anarqz"), Some(false)));
    assert!(v["pin"].is_null(), "an existing gamertag's PIN is never sent again");
    let second_key = v["deviceKey"].as_str().unwrap().to_string();
    assert_ne!(second_key, first_key);
    let second = post(&t.app, "/identity/v1/presence", json!({"name": "anarqz", "pin": second_key})).await.json();
    let second_token = second["token"].as_str().unwrap().to_string();
    // the others are still signed in
    assert_eq!(bearer_get(&t, "/identity/v1/friends", &first_token).await.status, StatusCode::OK);
    assert_eq!(bearer_get(&t, "/identity/v1/friends", &laptop_token).await.status, StatusCode::OK);

    // both are listed, the asking one marked; removing the first signs it out
    let list = bearer_get(&t, "/identity/v1/devices", &second_token).await.json();
    let devices = list["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{list}");
    let desk = devices.iter().find(|d| d["label"] == "Windows PC").unwrap();
    assert_eq!(desk["current"], false);
    assert_eq!(devices.iter().find(|d| d["label"] == "Steam Deck").unwrap()["current"], true);
    let id = desk["id"].as_str().unwrap();
    let r = Request::builder().method("DELETE").uri(format!("/identity/v1/devices/{id}")).header("authorization", format!("Bearer {second_token}")).body(Body::empty()).unwrap();
    assert_eq!(t.app.clone().oneshot(r).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(bearer_get(&t, "/identity/v1/friends", &laptop_token).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(post(&t.app, "/identity/v1/presence", json!({"name": "anarqz", "pin": first_key})).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bearer_get(&t, "/identity/v1/friends", &second_token).await.status, StatusCode::OK);
    assert_eq!(bearer_get(&t, "/identity/v1/friends", &first_token).await.status, StatusCode::OK, "the PIN device stays");
    // a key with one digit changed: a wrong PIN
    let mut bad = second_key.clone();
    bad.replace_range(42.., if second_key.ends_with('0') { "1" } else { "0" });
    assert_eq!(post(&t.app, "/identity/v1/presence", json!({"name": "anarqz", "pin": bad})).await.status, StatusCode::UNAUTHORIZED);
    // signing in where it was tied already ties nothing new: one post, from the start
    assert_eq!(posted(&t).await.len(), 1, "{:?}", posted(&t).await);
}
#[tokio::test]
async fn refusals_end_the_sign_in_with_a_reason() {
    let t = idp(vec![]);
    // cancelled at Discord
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({})).await.json();
    let to = get(&t.app, &format!("/link?code={}", b["code"].as_str().unwrap())).await.location.unwrap();
    let c = get(&t.app, &format!("/discord/callback?error=access_denied&state={}", param(&to, "state"))).await;
    assert!(c.text.contains("Cancelled"));
    let v = poll(&t, b["pollToken"].as_str().unwrap()).await.json();
    assert_eq!((v["state"].as_str(), v["code"].as_str()), (Some("failed"), Some("CANCELLED")));

    // a Discord account a day old
    let young = (((NOW_MS - 86_400_000) - 1_420_070_400_000) << 22).to_string();
    t.discord.login("y", &young, "newbie", None);
    let (token, page) = to_confirmation(&t, "y", "PC").await;
    assert_eq!(confirm(&t, &page, 0).await.status, StatusCode::FORBIDDEN);
    assert_eq!(poll(&t, &token).await.json()["code"], "DISCORD_TOO_NEW");

    // a banned one
    t.registry.ban_discord(OLD, "test", "", NOW_MS / 1000).unwrap();
    t.discord.login("b", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "b", "PC").await;
    confirm(&t, &page, 0).await;
    assert_eq!(poll(&t, &token).await.json()["code"], "BANNED");

    // the server couldn't be joined
    let other = "275928847299117063";
    *t.discord.refuse_join.lock().unwrap() = true;
    t.discord.login("j", other, "someone", None);
    let (token, page) = to_confirmation(&t, "j", "PC").await;
    confirm(&t, &page, 0).await;
    assert_eq!(poll(&t, &token).await.json()["code"], "NOT_JOINED");
    assert!(t.registry.name_of_discord(other).is_none());

    // a code Discord doesn't know: Discord didn't answer
    let (token, page) = to_confirmation(&t, "unknown", "PC").await;
    assert_eq!(page.status, StatusCode::BAD_GATEWAY);
    assert_eq!(poll(&t, &token).await.json()["code"], "DISCORD_UNREACHABLE");
}

#[tokio::test]
async fn a_confirmation_needs_its_token_and_the_agreement() {
    let t = idp(vec!["I won't use pirated copies.".into(), "I'll be kind.".into()]);
    t.discord.login("c1", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "c1", "PC").await;
    assert_eq!(page.text.matches("name=agree value=").count(), 2);
    assert!(page.text.contains("<li>No piracy &amp; no keys.</li>") && page.text.contains("href='https://discord.com/channels/1/2'"), "{}", page.text);
    // the same box twice is not both
    let twice = format!("form={}&agree=1&agree=1", form_token(&page.text));
    assert_eq!(send(&t.app, "POST", "/discord/confirm", "application/x-www-form-urlencoded", twice).await.status, StatusCode::BAD_REQUEST);
    // a forged or replayed form: nothing
    let forged = send(&t.app, "POST", "/discord/confirm", "application/x-www-form-urlencoded", "form=0123".into()).await;
    assert_eq!(forged.status, StatusCode::NOT_FOUND);
    // one box of two
    assert_eq!(confirm(&t, &page, 1).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(poll(&t, &token).await.json()["state"], "confirming");
    assert_eq!(confirm(&t, &page, 2).await.status, StatusCode::OK);
    assert_eq!(poll(&t, &token).await.json()["state"], "choose");
    // the same form again: used
    assert_eq!(confirm(&t, &page, 2).await.status, StatusCode::NOT_FOUND);
    // the agreement is kept on the gamertag, with its version
    post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "anarqz"})).await;
    let (version, at) = t.registry.rules_of("anarqz").expect("agreed");
    assert_eq!(version.len(), 64);
    assert_eq!(at, NOW_MS / 1000);
}

#[tokio::test]
async fn codes_last_ten_minutes_and_finish_only_when_choosing() {
    let t = idp(vec![]);
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({})).await.json();
    let (code, token) = (b["code"].as_str().unwrap().to_string(), b["pollToken"].as_str().unwrap().to_string());
    let f = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "anarqz"})).await;
    assert_eq!(f.json()["error"]["code"], "SIGN_IN_STATE");
    t.clock.fetch_add(10 * 60_000 + 1, Ordering::SeqCst);
    let over = get(&t.app, &format!("/link?code={code}")).await;
    assert!(over.status == StatusCode::NOT_FOUND && over.text.contains("name=code"));
    assert_eq!(poll(&t, &token).await.status, StatusCode::NOT_FOUND);
    // the page without a code: a box for it
    let p = get(&t.app, "/link").await;
    assert!(p.status == StatusCode::OK && p.text.contains("name=code"));
    assert!(!p.text.contains("<script"));
    // which goes on to Discord, and a browser asks the page's rule about that too
    assert_eq!((p.forms.as_str(), over.forms.as_str()), ("'self' https://discord.com", "'self' https://discord.com"));
}

/// `[discord] own_pictures`: a sign-in tells no game Discord's address of a picture, which holds the player's id.
#[tokio::test]
async fn a_sign_in_tells_no_id_once_all_can_do_without() {
    let t = idp_with(vec![], true);
    let ours = |v: &Value| v["avatarUrl"].as_str().unwrap().starts_with(&format!("{ISS}/identity/v1/pictures/")) && !v.to_string().contains(OLD);
    t.discord.login("c1", OLD, "anarqz", Some("Anarqz"));
    let (token, page) = to_confirmation(&t, "c1", "PC").await;
    confirm(&t, &page, 0).await;
    let v = poll(&t, &token).await.json();
    assert!(v["state"] == "choose" && v["avatarUrl"].is_null(), "{v}");
    let v = post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "Anarqz"})).await.json();
    assert!(v["state"] == "done" && ours(&v), "{v}");
    t.discord.login("c2", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "c2", "Steam Deck").await;
    confirm(&t, &page, 0).await;
    let v = poll(&t, &token).await.json();
    assert!(v["deviceKey"].is_string() && ours(&v), "{v}");

    let t = idp_with(vec![], true);
    let pin = post(&t.app, "/identity/v1/profiles", json!({"name": "Teste"})).await.json()["pin"].as_str().unwrap().to_string();
    t.discord.login("l1", OLD, "anarqz", None);
    let (token, page) = link_to_confirmation(&t, "teste", &pin, "l1").await;
    confirm(&t, &page, 0).await;
    let v = poll(&t, &token).await.json();
    assert!(v["linked"] == true && ours(&v), "{v}");
}

/// Link Discord: a gamertag made with a PIN, tied through the same browser flow.
async fn link_to_confirmation(t: &Idp, name: &str, pin: &str, discord_code: &str) -> (String, Got) {
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"device": "PC", "mode": "link", "name": name, "pin": pin})).await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.text);
    let v = b.json();
    let (code, poll) = (v["code"].as_str().unwrap().to_string(), v["pollToken"].as_str().unwrap().to_string());
    let to = get(&t.app, &format!("/link?code={code}")).await.location.unwrap();
    let page = get(&t.app, &format!("/discord/callback?code={discord_code}&state={}", param(&to, "state"))).await;
    (poll, page)
}

#[tokio::test]
async fn link_discord_ties_a_gamertag_made_with_a_pin() {
    let t = idp(vec!["I'll be kind.".into()]);
    let made = post(&t.app, "/identity/v1/profiles", json!({"name": "Teste"})).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
    let pin = made.json()["pin"].as_str().unwrap().to_string();

    // a wrong PIN: refused before any browser, counted
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"mode": "link", "name": "Teste", "pin": wrong})).await;
    assert_eq!((b.status, b.json()["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("PIN_WRONG")), "{}", b.text);
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"mode": "link", "name": "Nobody", "pin": pin})).await;
    assert_eq!(b.status, StatusCode::NOT_FOUND, "{}", b.text);
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"mode": "steal", "name": "Teste", "pin": pin})).await;
    assert_eq!(b.json()["error"]["code"], "BAD_MODE");

    // the page says what is linked to whom; confirmed, it is tied
    t.discord.login("l1", OLD, "anarqz", Some("Anarqz"));
    let (token, page) = link_to_confirmation(&t, "teste", &pin, "l1").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text);
    assert!(page.text.contains("Link <b>Teste</b> to @anarqz"), "{}", page.text);
    assert!(page.text.contains("<button>Link</button>") && page.text.contains("name=agree value=1"));
    let done = confirm(&t, &page, 1).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text);
    let v = poll(&t, &token).await.json();
    assert_eq!((v["state"].as_str(), v["name"].as_str(), v["linked"].as_bool()), (Some("done"), Some("Teste"), Some(true)), "{v}");
    assert!(v["deviceKey"].is_null() && v["pin"].is_null(), "the game keeps the PIN it has");
    assert_eq!(t.registry.name_of_discord(OLD).as_deref(), Some("Teste"));
    assert_eq!(posted(&t).await, vec![format!("{EVENTS}: npln tied {OLD} Teste link")]);
    assert!(t.registry.rules_of("Teste").is_some());
    assert_eq!(t.discord.joins.lock().unwrap().len(), 1, "joined the server too");
    // the PIN still signs in
    assert_eq!(post(&t.app, "/identity/v1/presence", json!({"name": "Teste", "pin": pin})).await.status, StatusCode::OK);
    // tied: no second link
    let b = post(&t.app, "/identity/v1/discord/oauth/begin", json!({"mode": "link", "name": "Teste", "pin": pin})).await;
    assert_eq!(b.json()["error"]["code"], "GAMERTAG_HAS_DISCORD");
}

#[tokio::test]
async fn link_discord_refuses_a_discord_account_that_has_a_gamertag() {
    let t = idp(vec![]);
    // Anarqz, made with Discord sign-in
    t.discord.login("c1", OLD, "anarqz", None);
    let (token, page) = to_confirmation(&t, "c1", "PC").await;
    confirm(&t, &page, 0).await;
    post(&t.app, "/identity/v1/discord/oauth/finish", json!({"pollToken": token, "name": "Anarqz"})).await;
    // Teste, made with a PIN, linked to the same Discord account: said at once, nothing tied
    let pin = post(&t.app, "/identity/v1/profiles", json!({"name": "Teste"})).await.json()["pin"].as_str().unwrap().to_string();
    t.discord.login("l1", OLD, "anarqz", None);
    let (token, page) = link_to_confirmation(&t, "Teste", &pin, "l1").await;
    assert_eq!(page.status, StatusCode::CONFLICT, "{}", page.text);
    assert!(page.text.contains("already has a gamertag: Anarqz"), "{}", page.text);
    assert!(!page.text.contains("name=form"), "no confirmation to send");
    let v = poll(&t, &token).await.json();
    assert_eq!((v["state"].as_str(), v["code"].as_str(), v["gamertag"].as_str()), (Some("failed"), Some("DISCORD_HAS_GAMERTAG"), Some("Anarqz")), "{v}");
    assert!(v["message"].as_str().unwrap().contains("Anarqz"));
    assert_eq!(t.registry.name_of_discord(OLD).as_deref(), Some("Anarqz"));
    assert!(t.registry.discord_of("Teste").is_none());
}
/// A mod takes only a link page on the address it called: a sign-in begun on the Identity Provider's old name shows
/// the page there (the flow is the same: the page then goes on to Discord with the registered callback).
#[tokio::test]
async fn a_sign_in_begun_on_the_old_name_shows_the_page_on_the_old_name() {
    let t = idp(vec![]);
    let begin = |host: Option<&'static str>| {
        let app = t.app.clone();
        async move {
            let mut r = Request::builder().method("POST").uri("/identity/v1/discord/oauth/begin").header("content-type", "application/json");
            if let Some(h) = host {
                r = r.header("host", h);
            }
            let res = app.oneshot(r.body(Body::from(json!({"device": "Deck"}).to_string())).unwrap()).await.unwrap();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let v = begin(Some("id.old.example.org")).await;
    assert_eq!(v["url"], format!("{OLD_NAME}/link?code={}", v["code"].as_str().unwrap()));
    // Its page sends the browser to Discord with the callback on the old name too (the one registered for the app).
    let r = Request::builder().uri(format!("/link?code={}", v["code"].as_str().unwrap())).header("host", "id.old.example.org").body(Body::empty()).unwrap();
    let to = t.app.clone().oneshot(r).await.unwrap().headers()["location"].to_str().unwrap().to_string();
    assert_eq!(param(&to, "redirect_uri"), "https%3A%2F%2Fid.old.example.org%2Fdiscord%2Fcallback", "{to}");
    let v = begin(Some("ID.OLD.EXAMPLE.ORG:443")).await;
    assert!(v["url"].as_str().unwrap().starts_with(&format!("{OLD_NAME}/link?code=")), "{v}");
    for host in [Some("id.example.net"), Some("elsewhere.example.com"), None] {
        let v = begin(host).await;
        assert_eq!(v["url"], format!("{ISS}/link?code={}", v["code"].as_str().unwrap()), "{host:?}");
    }
}