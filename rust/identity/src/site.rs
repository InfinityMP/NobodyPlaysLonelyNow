// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What the network's site asks of the Identity Provider about apps ([`crate::apps`]), and what anybody may read of them.
//!
//! Public:
//!
//! - `GET /identity/v1/apps`: `{"apps": [{"id", "kind", "state", "rooms", "servers", "serverKeys", ...}]}`: what a directory
//!   of servers and a launcher go by. One in test, or one that never was public, has neither name nor picture there.
//! - `GET /identity/v1/apps/<id>/image`: an approved app's picture; the site's token opens the others' too.
//!
//! The site's, under `/identity/v1/site`, with its own token (`[apps] site_token_file`) and `discordId`, whoever is signed in
//! there. The site says who asks; what they may do is decided here: an app is its developer's, operators are those in the
//! configuration, and moderators those whom Discord says have the role. Whoever gives something away or changes an app needs
//! `accessToken` too, from a Discord sign-in just made, and Discord is asked whose it is: a player who lets an app play as
//! them, a developer who makes or changes one, a moderator, an operator. So with the site's token alone somebody reads what
//! is there, signs a player out of an app, puts them among an app's testers, appeals, and asks for an app's approval,
//! pauses it or ends such a pause as its developer. Nothing more.
//!
//! - `GET|POST authorize`: an app's sign-in ([`crate::oauth`]) as its player reads it, and their answer.
//! - `GET|POST gamertag`: a gamertag for a Discord account that has none, with no app about.
//! - `GET connected`, `POST connected/end`: the apps a player signed in to, and those they test.
//! - `GET|POST apps`, `GET|POST apps/<id>`, `PUT apps/<id>/image`, `POST apps/<id>/{keys, keys/end, servers, servers/end,
//!   test-link, testers/end, act}`: a developer's apps.
//! - `POST apps/<id>/{patches, patches/act, crossplay}`: its patches for a console and its files for the PC ([`crate::crossplay`]).
//! - `GET|POST test/<code>`: a test link.
//! - `GET builds`, `GET builds/<app>/<SHA-256>.json`: every app with an approved version for the PC, now or before, and its
//!   `infinity.json`. About nobody, so without a `discordId`.
//! - `POST appeals`, `POST appeals/<id>`, `GET review`, `POST developers`: appeals and moderation, and who is verified.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::apps::{alike, tests_only, Act, Actor, App, Apps, Fields, Role, MAX_IMAGE, ROLE_MS, ROLE_SHOWN_MS};
use crate::http::{client_ip, error, no_store, registry_error, too_many, Accounts};
use crate::oauth::{make_gamertag, shown_code, suggest, Asking, DiscordUser, OAuth, Stage};
use crate::registry::{clean_text, RegistryError};
use crate::{crossplay, discord, limits};

type Answer = Result<Response, Response>;

/// The routes, under `prefix`; none without `[apps]`.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.apps().is_none() {
        return Router::new();
    }
    let s = |path: &str| format!("{prefix}/site/{path}");
    Router::new()
        .route(&format!("{prefix}/apps"), get(public_list))
        .route(&format!("{prefix}/apps/:id/image"), get(image))
        .route(&s("authorize"), get(asked).post(answered))
        .route(&s("gamertag"), get(gamertag_asked).post(gamertag_made))
        .route(&s("connected"), get(connected))
        .route(&s("connected/end"), post(disconnect))
        .route(&s("apps"), get(mine).post(make))
        .route(&s("apps/:id"), get(whole).post(change))
        .route(&s("apps/:id/keys"), post(key_make))
        .route(&s("apps/:id/keys/end"), post(key_end))
        .route(&s("apps/:id/servers"), post(server_add))
        .route(&s("apps/:id/servers/end"), post(server_end))
        .route(&s("apps/:id/test-link"), post(test_link))
        .route(&s("apps/:id/testers/end"), post(tester_end))
        .route(&s("apps/:id/act"), post(act))
        .route(&s("apps/:id/patches/act"), post(patch_act))
        .route(&s("apps/:id/crossplay"), post(crossplay_set))
        .route(&s("builds"), get(builds))
        .route(&s("builds/:app/:file"), get(manifest))
        .route(&s("test/:code"), get(test_shown).post(test_join))
        .route(&s("appeals"), post(appeal))
        .route(&s("appeals/:id"), post(decide))
        .route(&s("review"), get(review))
        .route(&s("developers"), post(developer))
        .with_state(accounts)
}

/// Those with a body of their own size: a picture, and a version with its infinity.json, whose quotes and line ends take
/// two bytes each in the JSON around it.
pub fn upload_router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.apps().is_none() {
        return Router::new();
    }
    Router::new()
        .route(&format!("{prefix}/site/apps/:id/image"), put(image_set))
        .layer(DefaultBodyLimit::max(MAX_IMAGE + 1024))
        .merge(Router::new().route(&format!("{prefix}/site/apps/:id/patches"), post(patch_add)).layer(DefaultBodyLimit::max(2 * crossplay::MAX_MANIFEST + 16 * 1024)))
        .with_state(accounts)
}

fn apps_of(a: &Accounts) -> &Arc<Apps> {
    a.apps().expect("routed only with apps")
}

fn the_site(a: &Accounts, h: &HeaderMap) -> Result<(), Response> {
    if discord::sent(h, &apps_of(a).token) { Ok(()) } else { Err(error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "the site's token only")) }
}

/// The caller is the site, for this person.
fn from_site(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<(), Response> {
    the_site(a, h)?;
    discord::discord_id(discord)?;
    a.limiter().lock().unwrap().take(&format!("site:{discord}"), limits::SITE_PER_DISCORD, a.now()).map_err(too_many)
}

/// This person, if they may act as `role`.
async fn actor(a: &Accounts, discord: &str, role: Role) -> Result<Actor, Response> {
    let r = a.registry();
    let name = r.name_of_discord(discord);
    if r.banned_discord(discord) || name.as_deref().is_some_and(|n| r.banned_name(n)) {
        return Err(registry_error(RegistryError::Banned));
    }
    let uid = name.and_then(|n| r.uid(&n));
    let may = match role {
        Role::Developer if uid.is_none() => return Err(error(StatusCode::CONFLICT, "NO_GAMERTAG", "make a gamertag first")),
        Role::Developer => true,
        Role::Moderator => apps_of(a).moderates(a, discord, ROLE_MS).await,
        Role::Operator => apps_of(a).operates(discord),
    };
    if !may {
        return Err(error(StatusCode::FORBIDDEN, "NOT_YOURS_TO_DO", "that is not yours to do"));
    }
    Ok(Actor { discord: discord.into(), uid: uid.unwrap_or_default(), role })
}

/// Who changes an app: an operator, or its developer. `access`: from the Discord sign-in they just made.
async fn editor(a: &Accounts, h: &HeaderMap, discord: &str, access: Option<&str>) -> Result<Actor, Response> {
    from_site(a, h, discord)?;
    let by = actor(a, discord, if apps_of(a).operates(discord) { Role::Operator } else { Role::Developer }).await?;
    proven(a, discord, access).await?;
    a.registry().seen(&by.uid, a.now() / 1000); // whoever works on an app uses the account
    Ok(by)
}

/// `access` is from a sign-in of this very person with this network's Discord application.
async fn proven(a: &Accounts, discord: &str, access: Option<&str>) -> Result<DiscordUser, Response> {
    let again = || error(StatusCode::FORBIDDEN, "SIGN_IN_AGAIN", "sign in with Discord again to do this");
    let (Some(access), Some(o)) = (access.filter(|t| !t.is_empty()), a.oauth()) else { return Err(again()) };
    match o.api.whose(access).await {
        Ok(user) if user.id == discord => Ok(user),
        Ok(_) => Err(again()),
        Err(e) => {
            eprintln!("identity: the site's Discord sign-in: {e}");
            Err(again())
        }
    }
}

// ---- public

/// How long the public list is kept: a change to an app makes it anew at once, a change of an account's does by then.
const LIST_MS: u64 = 30_000;

async fn public_list(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>, h: HeaderMap) -> Answer {
    let now = a.now();
    a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, now).map_err(too_many)?;
    let kept = apps_of(&a).list.lock().unwrap().clone().filter(|(at, _)| now.saturating_sub(*at) < LIST_MS);
    let text = match kept {
        Some((_, text)) => text,
        None => {
            let r = a.registry();
            let list = r.apps()?.iter().map(|app| Ok(app.told(&r.app_servers(&app.id)?))).collect::<Result<Vec<_>, crate::apps::Refused>>()?;
            let text = Bytes::from(json!({"apps": list}).to_string());
            *apps_of(&a).list.lock().unwrap() = Some((now, text.clone()));
            text
        }
    };
    let headers = [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "public, max-age=60"), (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")];
    Ok((headers, text).into_response())
}

#[derive(Deserialize)]
struct ImageQuery {
    /// The one it has now, looked at or not: with the site's token.
    #[serde(default)]
    now: Option<String>,
}

/// The picture players see; to the site also that of an app which isn't public, and the one that waits to be looked at.
async fn image(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>, Path(id): Path<String>, Query(q): Query<ImageQuery>, h: HeaderMap) -> Answer {
    let site = discord::sent(&h, &apps_of(&a).token);
    if !site {
        a.limiter().lock().unwrap().take(&format!("image:{}", client_ip(peer, &h)), limits::READS_PER_IP, a.now()).map_err(too_many)?;
    }
    let none = || error(StatusCode::NOT_FOUND, "IMAGE_NOT_FOUND", "no such picture");
    let app = a.registry().app(&id)?.ok_or_else(none)?;
    let open = app.public.is_some() && app.state() != "banned";
    if !open && !site {
        return Err(none());
    }
    let hash = if site && q.now.is_some() { app.image.as_str() } else { app.face()[2] };
    let (kind, bytes) = a.registry().app_image(&id, hash).ok_or_else(none)?;
    let headers = [
        (header::CONTENT_TYPE, kind.as_str()),
        (header::CACHE_CONTROL, if open && q.now.is_none() { "public, max-age=3600" } else { "no-store" }),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
    ];
    Ok((headers, bytes).into_response())
}
// ---- a player signs in to an app

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AskedQuery {
    code: String,
    discord_id: String,
    /// The Discord handle, for a gamertag to suggest.
    #[serde(default)]
    username: String,
    /// The address their browser is at.
    #[serde(default)]
    ip: String,
}

fn over() -> Response {
    error(StatusCode::NOT_FOUND, "SIGN_IN_NOT_FOUND", "this sign-in is over or past its 10 minutes; start again in the game")
}

/// Why this person can't sign in to this app, whatever they answer: a code, and a sentence. No app: why they get no gamertag.
fn refusal(a: &Accounts, app: Option<&App>, discord: &str, ip: &str) -> Option<(&'static str, String)> {
    let r = a.registry();
    let name = r.name_of_discord(discord);
    if r.banned_discord(discord) || name.as_deref().is_some_and(|n| r.banned_name(n)) || r.banned_ip(ip, a.now() / 1000) {
        return Some(("BANNED", crate::registry::ban_message()));
    }
    let days = a.discord().map_or(0, |d| d.min_account_age_days);
    let from = discord::created_ms(discord).unwrap_or(u64::MAX).saturating_add(days * 86_400_000);
    if a.now() < from {
        return Some(("DISCORD_TOO_NEW", format!("A Discord account must be {days} days old to play here.")));
    }
    let app = app.filter(|app| app.state() == "test")?;
    let tests = name.and_then(|n| r.uid(&n)).is_some_and(|uid| r.is_tester(app, &uid));
    (!tests).then(|| tests_only(app)).map(|no| (no.code, no.message))
}

/// Whether two addresses are one home's: the same, or in the same IPv6 network.
fn near(a: &str, b: &str) -> bool {
    use std::net::IpAddr;
    match (a.trim().parse::<IpAddr>().map(|a| a.to_canonical()), b.trim().parse::<IpAddr>().map(|b| b.to_canonical())) {
        (Ok(IpAddr::V4(a)), Ok(IpAddr::V4(b))) => a == b,
        (Ok(IpAddr::V6(a)), Ok(IpAddr::V6(b))) => a.segments()[..4] == b.segments()[..4],
        _ => false,
    }
}
/// The statements this gamertag has yet to agree to.
fn agrees(a: &Accounts, o: &OAuth, name: Option<&str>) -> bool {
    o.rules_version.is_none() || name.and_then(|n| a.registry().rules_of(n)).is_some_and(|(v, _)| Some(v) == o.rules_version)
}

fn read_privacy(a: &Accounts, name: Option<&str>) -> bool {
    !a.privacy().enforce || name.is_some_and(|n| a.privacy_accepted(n))
}

/// What a player has yet to agree to: `"privacy"` and `"agreement"`, and `"suggested"`, a gamertag for one without.
fn terms(a: &Accounts, o: &OAuth, player: Option<&str>, discord: &str, username: &str) -> Value {
    let now = a.now();
    let suggested = player.is_none().then(|| {
        let user = DiscordUser { id: discord.into(), username: username.into(), ..DiscordUser::default() };
        suggest(&user, |n| a.registry().exists(n, now / 1000) || a.registry().is_reserved(n) || a.registry().banned_name(n))
    });
    let page = &o.rules_page;
    json!({
        "player": player,
        "suggested": suggested,
        "privacy": {"version": a.privacy().version, "accepted": read_privacy(a, player)},
        "agreement": {
            "agreed": agrees(a, o, player), "intro": page.intro, "rules": page.rules, "url": page.url, "statements": o.agreement,
        },
    })
}

fn told_no(no: Option<(&'static str, String)>) -> Value {
    json!(no.map(|(code, message)| json!({"code": code, "message": message})))
}

/// An app's sign-in, for its player to read: `{"app": {"id", "name", "kind", "description", "image", "developer", "state",
/// "source"}, "device", "shownCode", "near", "player", "suggested", "refused": {"code", "message"}, "privacy": {"version",
/// "accepted"}, "agreement": {"agreed", "intro", "rules", "url", "statements"}}`. `player`: null for one with no gamertag yet,
/// who then picks one there, `suggested` for a start. `near`: it was begun from the address they are at (`ip`); one that
/// wasn't may be somebody else's, who sent them its link: the site then asks for the code the game shows. 404
/// `SIGN_IN_NOT_FOUND`.
async fn asked(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<AskedQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let o = a.oauth().ok_or_else(over)?;
    let asking = o.asking(&q.code, false, a.now()).ok_or_else(over)?;
    let app = a.registry().app(&asking.app)?.ok_or_else(over)?;
    let player = a.registry().name_of_discord(&q.discord_id);
    let [name, description, image] = app.face();
    let mut v = terms(&a, o, player.as_deref(), &q.discord_id, &q.username);
    v["app"] = json!({
        "id": app.id, "name": name, "kind": app.kind, "description": description, "image": image, "developer": app.developer,
        "verified": app.verified(), "state": app.state(), "source": app.shown().game_source,
    });
    v["device"] = json!(clean_text(&asking.device, 40));
    v["shownCode"] = json!(shown_code(&asking.code));
    v["near"] = json!(near(&asking.ip, &q.ip));
    v["refused"] = told_no(refusal(&a, Some(&app), &q.discord_id, &q.ip));
    Ok(no_store(v))
}
/// What a player says yes to.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Yes {
    discord_id: String,
    /// From the Discord sign-in they just made (`identify`; `identify guilds.join` for a new player, who joins the Discord
    /// server with it).
    #[serde(default)]
    access_token: Option<String>,
    /// They agreed to every statement.
    #[serde(default)]
    agree: bool,
    /// The version of the privacy policy they accepted there.
    #[serde(default)]
    privacy: Option<String>,
    /// A new player's gamertag.
    #[serde(default)]
    name: Option<String>,
    /// The address their browser is at.
    #[serde(default)]
    ip: String,
}

#[derive(Deserialize)]
struct AnsweredBody {
    code: String,
    allow: bool,
    #[serde(flatten)]
    yes: Yes,
}

/// The player's answer: `{"allowed", "player"}`, and the game hears it with its next poll. A refusal that holds whatever they
/// answer ends the sign-in, and the game says why. What they can put right leaves it waiting: 400 `AGREEMENT_REQUIRED`,
/// `PRIVACY_REQUIRED`, `NAME_INVALID`, 409 `NAME_REGISTERED`, 403 `NAME_RESERVED`, `SIGN_IN_AGAIN`, `NOT_JOINED`, 429.
async fn answered(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<AnsweredBody>) -> Answer {
    from_site(&a, &h, &b.yes.discord_id)?;
    let o = a.oauth().ok_or_else(over)?.clone();
    let now = a.now();
    let asking = o.asking(&b.code, true, now).ok_or_else(over)?;
    let end = |code: &'static str, message: String| o.settle(&asking, Stage::Failed { code, message, gamertag: None }, now);
    let app = match a.registry().app_of_id_open(&asking.app) {
        Ok(app) => app,
        Err(no) => {
            end(no.code, no.message.clone());
            return Err(no.into());
        }
    };
    if let Some((code, message)) = refusal(&a, Some(&app), &b.yes.discord_id, &b.yes.ip) {
        end(code, message.clone());
        return Err(error(StatusCode::FORBIDDEN, code, message));
    }
    if !b.allow {
        end("CANCELLED", "the sign-in was cancelled".into());
        return Ok(no_store(json!({"allowed": false})));
    }
    // By itself: a browser that goes away while Discord is asked leaves no sign-in that nobody can settle.
    let settled = tokio::spawn(async move {
        match let_in(&a, &o, &app, &asking, &b.yes, now).await {
            Ok((player, stage)) => {
                o.settle(&asking, stage, now);
                eprintln!("identity: {player} signed in to {} on the site", app.id);
                Ok(no_store(json!({"allowed": true, "player": player})))
            }
            Err(r) => {
                o.settle(&asking, Stage::Waiting, now); // it can be put right
                Err(r)
            }
        }
    });
    settled.await.unwrap_or_else(|_| Err(error(StatusCode::INTERNAL_SERVER_ERROR, "REGISTRY_ERROR", "that didn't work; start again in the game")))
}

async fn let_in(a: &Accounts, o: &OAuth, app: &App, asking: &Asking, b: &Yes, now: u64) -> Result<(String, Stage), Response> {
    let (name, pin) = welcome(a, o, b, now).await?; // a new one's PIN: the site gives another to whoever wants one
    let game = (!app.is_launcher()).then_some(app.id.as_str());
    let (_, play_key) = a.registry().add_app_key(&name, &app.id, game, &asking.device, now / 1000).map_err(registry_error)?;
    let avatar_url = a.registry().face_of(&name).and_then(|f| a.picture_url(&f)).unwrap_or_default();
    Ok((name.clone(), Stage::Plays { name, play_key, avatar_url, created: pin.is_some() }))
}

/// Who this is, proven by Discord, with all that is asked agreed to: their gamertag, made now if they had none, and then its
/// PIN.
async fn welcome(a: &Accounts, o: &OAuth, b: &Yes, now: u64) -> Result<(String, Option<String>), Response> {
    let has = a.registry().name_of_discord(&b.discord_id);
    if !b.agree && !agrees(a, o, has.as_deref()) {
        return Err(error(StatusCode::BAD_REQUEST, "AGREEMENT_REQUIRED", "agree to the rules first"));
    }
    if b.privacy.as_deref() != Some(a.privacy().version.as_str()) && !read_privacy(a, has.as_deref()) {
        return Err(error(StatusCode::BAD_REQUEST, "PRIVACY_REQUIRED", "accept the privacy policy first"));
    }
    let new = b.name.as_deref().unwrap_or_default().trim().to_string();
    if has.is_none() {
        crate::names::validate(&new).map_err(|e| error(StatusCode::BAD_REQUEST, "NAME_INVALID", e))?;
    }
    let user = proven(a, &b.discord_id, b.access_token.as_deref()).await?;
    let (name, pin) = match has {
        Some(name) => {
            a.limiter().lock().unwrap().take(&format!("oauthsignin:{}", b.discord_id), limits::SIGN_IN_PER_DISCORD, now).map_err(too_many)?;
            (name, None)
        }
        None => {
            if let Some(guild) = &o.guild_id {
                o.api.join(guild, &user.id, b.access_token.as_deref().unwrap_or_default(), &o.join_roles).await.map_err(|e| {
                    eprintln!("identity: a sign-in on the site: {e}");
                    error(StatusCode::FORBIDDEN, "NOT_JOINED", "you couldn't be added to our Discord server; try again")
                })?;
            }
            let pin = make_gamertag(a, &user, &new, now).await?;
            (new, Some(pin))
        }
    };
    if b.agree {
        if let Some(v) = &o.rules_version {
            a.registry().set_rules(&name, v, now / 1000).map_err(registry_error)?;
        }
    }
    if b.privacy.as_deref() == Some(a.privacy().version.as_str()) {
        a.registry().set_privacy(&name, b.privacy.as_deref(), now / 1000).map_err(registry_error)?;
    }
    Ok((name, pin))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GamertagQuery {
    discord_id: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    ip: String,
}

/// What a Discord account agrees to for a gamertag: [`asked`]'s answer without the app.
async fn gamertag_asked(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<GamertagQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let o = a.oauth().ok_or_else(over)?;
    let player = a.registry().name_of_discord(&q.discord_id);
    let mut v = terms(&a, o, player.as_deref(), &q.discord_id, &q.username);
    v["refused"] = told_no(refusal(&a, None, &q.discord_id, &q.ip));
    Ok(no_store(v))
}

/// `201 {"player", "pin"}`: the PIN, for games that ask for one, is told once. 409 `DISCORD_HAS_GAMERTAG`.
/// Without a `name`, somebody who has a gamertag accepts what is new since: `200 {"player", "pin": null}`.
async fn gamertag_made(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<Yes>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let o = a.oauth().ok_or_else(over)?.clone();
    if let Some((code, message)) = refusal(&a, None, &b.discord_id, &b.ip) {
        return Err(error(StatusCode::FORBIDDEN, code, message));
    }
    if let (Some(name), Some(_)) = (a.registry().name_of_discord(&b.discord_id), &b.name) {
        return Err(error(StatusCode::CONFLICT, "DISCORD_HAS_GAMERTAG", format!("you have a gamertag already: {name}")));
    }
    let now = a.now();
    let made = tokio::spawn(async move { welcome(&a, &o, &b, now).await });
    let (player, pin) = made.await.unwrap_or_else(|_| Err(error(StatusCode::INTERNAL_SERVER_ERROR, "REGISTRY_ERROR", "that didn't work; try again")))?;
    let status = if pin.is_some() { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, no_store(json!({"player": player, "pin": pin}))).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WhoQuery {
    discord_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WhoBody {
    discord_id: String,
}

/// This person's gamertag and account id.
fn player(a: &Accounts, discord: &str) -> Result<(String, String), Response> {
    let name = a.registry().name_of_discord(discord);
    name.and_then(|n| a.registry().uid(&n).map(|uid| (n, uid))).ok_or_else(|| error(StatusCode::CONFLICT, "NO_GAMERTAG", "make a gamertag first"))
}

/// The apps a player signed in to on the site, and those they test: `{"apps": [{"key", "app", "name", "device", "created",
/// "lastSeen"}], "tests": [{"app", "name", "code"}]}`. The keys a launcher made for its games are that launcher's: they end with it,
/// and it was seen when one of them was.
async fn connected(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let (name, uid) = player(&a, &q.discord_id)?;
    let r = a.registry();
    let mut list = Vec::new();
    let keys = r.play_keys(&name);
    for k in keys.iter().filter(|k| k.parent.is_none()) {
        if let Some(id) = &k.app {
            let title = r.app(id)?.map_or_else(|| id.clone(), |a| a.title().to_string());
            let seen = keys.iter().filter(|c| c.parent.as_ref() == Some(&k.id)).map(|c| c.last_seen).fold(k.last_seen, u64::max);
            list.push(json!({"key": k.id, "app": id, "name": title, "device": k.label, "created": k.created, "lastSeen": seen}));
        }
    }
    let tests: Vec<Value> = r.apps_tested_by(&uid)?.iter().map(|t| json!({"app": t.id, "name": t.title()})).collect();
    Ok(no_store(json!({"apps": list, "tests": tests})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DisconnectBody {
    discord_id: String,
    /// A sign-in to end; or
    #[serde(default)]
    key: Option<String>,
    /// the app they test no more.
    #[serde(default)]
    test: Option<String>,
}

async fn disconnect(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<DisconnectBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let (name, uid) = player(&a, &b.discord_id)?;
    if let Some(key) = &b.key {
        a.registry().remove_play_key(&name, key).map_err(|_| error(StatusCode::NOT_FOUND, "KEY_NOT_FOUND", "that app is signed out already"))?;
        a.friends_changed();
    }
    if let Some(app) = &b.test {
        a.registry().end_tester(app, &uid)?;
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---- a developer's apps

/// An app as those who look after it read it.
fn shown(app: &App) -> Value {
    let mut v = json!(app);
    v["state"] = json!(app.state());
    v["changedSince"] = json!(app.public.is_some() && app.changed > app.looked);
    v
}

/// `{"player", "apps": [...], "most", "ban": {"at", "reason"}, "appeals": [...], "operator", "moderator"}`.
async fn mine(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let (r, apps) = (a.registry(), apps_of(&a));
    let me = player(&a, &q.discord_id).ok();
    let uid = me.as_ref().map(|(_, uid)| uid.as_str()).unwrap_or_default();
    let list: Vec<Value> = r.apps_of(uid)?.iter().map(shown).collect();
    Ok(no_store(json!({
        "player": me.as_ref().map(|(name, _)| name),
        "apps": list,
        "most": apps.per_developer,
        "ban": r.developer_ban(uid)?.map(|(at, reason)| json!({"at": at, "reason": reason})),
        "appeals": r.appeals(Some(uid))?,
        "operator": apps.operates(&q.discord_id),
        "moderator": apps.moderates(&a, &q.discord_id, ROLE_SHOWN_MS).await,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MakeBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    id: String,
    kind: String,
    fields: Fields,
}

/// The games the operator named are the network's: nobody else takes the id or the name of one.
fn ours(a: &Accounts, by: &Actor, id: &str, name: Option<&str>) -> Result<(), Response> {
    if by.role == Role::Operator {
        return Ok(());
    }
    if apps_of(a).incomplete.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(error(StatusCode::SERVICE_UNAVAILABLE, "APPS_NOT_READY", "new names can't be taken at the moment: try again later"));
    }
    if a.games().contains_key(id) || a.game_aliases().contains_key(id) {
        return Err(error(StatusCode::CONFLICT, "APP_ID_TAKEN", format!("the id {id} is taken")));
    }
    let name = name.map(alike);
    match a.games().values().find(|n| name.as_deref() == Some(alike(n).as_str())) {
        Some(n) => Err(error(StatusCode::CONFLICT, "APP_NAME_TAKEN", format!("there is a game called {n} already"))),
        None => Ok(()),
    }
}

/// `201 {"app", "appKey"}`.
async fn make(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<MakeBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    player(&a, &b.discord_id)?; // an operator has one too: an app is somebody's
    ours(&a, &by, &b.id, b.fields.name.as_deref())?;
    let (app, key) = a.registry().make_app(&b.id, &b.kind, &b.fields, &by, apps_of(&a).per_developer, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {} made by {}", app.id, app.developer.as_deref().unwrap_or("?"));
    Ok((StatusCode::CREATED, no_store(json!({"app": shown(&app), "appKey": key}))).into_response())
}

/// One app whole, for its developer, a moderator or an operator: `{"app", "mine", "keys": [{"key", "created"}], "serverList",
/// "testers": [{"name", "added"}], "most", "testCode", "history", "appeals", "patches", "platformsOn", "signedElsewhere",
/// "releasedElsewhere", "gameElsewhere"}`; keys and test link for its developer and operators alone, and `signedElsewhere`, the apps of others with a
/// patch by the same signer, `releasedElsewhere`, with files of the same repository, and `gameElsewhere`, for the same game, for whoever looks after it.
async fn whole(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let (r, apps) = (a.registry(), apps_of(&a));
    let none = || error(StatusCode::NOT_FOUND, "APP_NOT_FOUND", "there is no such app");
    let app = r.app(&id)?.ok_or_else(none)?;
    let mine = player(&a, &q.discord_id).is_ok_and(|(_, uid)| uid == app.owner);
    let operator = apps.operates(&q.discord_id);
    if !mine && !operator && !apps.moderates(&a, &q.discord_id, ROLE_MS).await {
        return Err(none());
    }
    let testers: Vec<Value> = r.testers(&id)?.into_iter().map(|(name, added)| json!({"name": name, "added": added})).collect();
    let appeals: Vec<_> = r.appeals(Some(&app.owner))?.into_iter().filter(|x| x.app.as_deref() == Some(id.as_str())).collect();
    let mut v = json!({
        "app": shown(&app), "mine": mine, "serverList": r.app_servers(&id)?, "testers": testers, "most": apps.testers,
        "history": r.app_history(&id, "")?, "appeals": appeals, "patches": r.patches(&id)?, "platformsOn": r.platforms_of(&id)?,
    });
    if !mine || operator {
        v["signedElsewhere"] = json!(r.signed_elsewhere(&app)?);
        v["releasedElsewhere"] = json!(r.released_elsewhere(&app)?);
        v["gameElsewhere"] = json!(r.game_elsewhere(&app)?);
    }
    if mine || operator {
        v["keys"] = r.app_keys(&id)?.into_iter().map(|(key, created)| json!({"key": key, "created": created})).collect();
        v["testCode"] = json!(app.test_code);
    }
    Ok(no_store(v))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChangeBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    fields: Fields,
}

async fn change(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ChangeBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let named = b.fields.name.as_deref().filter(|n| a.registry().app(&id).ok().flatten().is_none_or(|app| app.name != *n));
    if named.is_some() {
        ours(&a, &by, "", named)?;
    }
    let app = a.registry().change_app(&id, &b.fields, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(no_store(json!({"app": shown(&app)})))
}

/// The body is the picture, so the access token is in a header: `X-Access-Token`.
async fn image_set(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<WhoQuery>, bytes: Bytes) -> Answer {
    let access = h.get("x-access-token").and_then(|v| v.to_str().ok());
    let by = editor(&a, &h, &q.discord_id, access).await?;
    let app = a.registry().set_app_image(&id, &bytes, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(no_store(json!({"app": shown(&app)})))
}

/// What needs a Discord sign-in just made.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KeyBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    /// The app key to end.
    #[serde(default)]
    key: Option<String>,
}

async fn key_make(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<KeyBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let key = a.registry().add_app_id_key(&id, &by, a.now() / 1000)?;
    Ok((StatusCode::CREATED, no_store(json!({"appKey": key}))).into_response())
}

async fn key_end(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<KeyBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().end_app_id_key(&id, b.key.as_deref().unwrap_or_default(), &by, a.now() / 1000)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ServerBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    name: String,
    address: String,
    /// The public half of a key the server has already; without it a new secret key is made.
    #[serde(default)]
    public_key: Option<String>,
}

/// `201 {"server", "secretKey"}`: the secret key once, null for a server that brought its own.
async fn server_add(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ServerBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let (server, secret) = a.registry().add_app_server(&id, &b.name, &b.address, b.public_key.as_deref(), &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok((StatusCode::CREATED, no_store(json!({"server": server, "secretKey": secret}))).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ServerEndBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    server: i64,
}

async fn server_end(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ServerEndBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().end_app_server(&id, b.server, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn test_link(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<KeyBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let code = a.registry().new_test_code(&id, &by, a.now() / 1000)?;
    Ok(no_store(json!({"testCode": code})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TesterBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    name: String,
}

async fn tester_end(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<TesterBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let app = a.registry().app(&id)?.filter(|x| x.owner == by.uid || by.role == Role::Operator);
    let app = app.ok_or_else(|| error(StatusCode::NOT_FOUND, "APP_NOT_FOUND", "there is no such app"))?;
    let uid = a.registry().uid(&b.name).unwrap_or_default();
    a.registry().end_tester(&app.id, &uid)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    /// As what: developer | moderator | operator.
    r#as: Role,
    /// ask | take-back | pause | resume | approve | refuse | ban | unban | looked | delete.
    what: String,
    #[serde(default)]
    reason: String,
    /// The app's `changed` as whoever approves it or looks at it saw it: 409 `APP_CHANGED` when it isn't any more.
    #[serde(default)]
    changed: Option<u64>,
}

async fn act(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ActBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let what = Act::read(&b.what).ok_or_else(|| error(StatusCode::BAD_REQUEST, "BAD_ACTION", "there is no such thing to do"))?;
    let by = actor(&a, &b.discord_id, b.r#as).await?;
    if by.role != Role::Developer || what == Act::Delete {
        proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    }
    let app = a.registry().act_on_app(&id, what, &b.reason, &by, b.changed, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {id}: {} by its {}", b.what, by.role.word());
    Ok(no_store(json!({"app": shown(&app)})))
}

// ---- its patches for a console, and its files for the PC

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PatchBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    platform: String,
    /// What the site read in the zip, or in the release.
    patch: crossplay::Content,
}

/// `201 {"patch"}`: it waits for an operator.
async fn patch_add(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<PatchBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    let patch = a.registry().add_patch(&id, &b.platform, b.patch, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {id}: a patch waits for {}, version {}", patch.platform, patch.facts.version());
    Ok((StatusCode::CREATED, no_store(json!({"patch": patch}))).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PatchActBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    /// As what: developer | moderator | operator.
    r#as: Role,
    patch: i64,
    /// approve | refuse | take-back | withdraw.
    what: String,
    /// Of a withdrawn one, for players.
    #[serde(default)]
    reason: String,
    /// With the one that is withdrawn also every version before it.
    #[serde(default)]
    earlier: bool,
}

async fn patch_act(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<PatchActBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let what = crossplay::Act::read(&b.what).ok_or_else(|| error(StatusCode::BAD_REQUEST, "BAD_ACTION", "there is no such thing to do"))?;
    let by = actor(&a, &b.discord_id, b.r#as).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().act_on_patch(&id, b.patch, what, &b.reason, b.earlier, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {id}: patch {}: {} by its {}", b.patch, b.what, by.role.word());
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CrossplayBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    platform: String,
    on: bool,
}

async fn crossplay_set(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<CrossplayBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().set_crossplay(&id, &b.platform, b.on, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `{"builds": [{"app", "repo", "files"}]}`, in the order of the launcher's list.
async fn builds(State(a): State<Accounts>, h: HeaderMap) -> Answer {
    the_site(&a, &h)?;
    Ok(no_store(json!({"builds": a.registry().been_there()?})))
}

async fn manifest(State(a): State<Accounts>, h: HeaderMap, Path((app, file)): Path<(String, String)>) -> Answer {
    the_site(&a, &h)?;
    let text = a.registry().manifest(&app, file.strip_suffix(".json").unwrap_or_default(), true)?;
    let text = text.ok_or_else(|| error(StatusCode::NOT_FOUND, "MANIFEST_NOT_FOUND", "no version of it has such a file"))?;
    Ok(([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], text).into_response())
}

// ---- a test link

async fn test_shown(State(a): State<Accounts>, h: HeaderMap, Path(code): Path<String>, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let app = a.registry().app_of_test_code(&code)?;
    let me = player(&a, &q.discord_id).ok();
    let [name, description, image] = app.face();
    Ok(no_store(json!({
        "app": {"id": app.id, "name": name, "kind": app.kind, "description": description, "image": image, "developer": app.developer, "state": app.state()},
        "player": me.as_ref().map(|(name, _)| name),
        "tests": me.is_some_and(|(_, uid)| a.registry().is_tester(&app, &uid)),
    })))
}

async fn test_join(State(a): State<Accounts>, h: HeaderMap, Path(code): Path<String>, Json(b): Json<WhoBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let by = actor(&a, &b.discord_id, Role::Developer).await?; // a player in good standing
    let app = a.registry().join_test(&code, &by.uid, apps_of(&a).testers, a.now() / 1000)?;
    Ok(no_store(json!({"app": app.id, "name": app.title()})))
}

// ---- appeals and moderation

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppealBody {
    discord_id: String,
    /// None: of their own ban as a developer.
    #[serde(default)]
    app: Option<String>,
    text: String,
}

async fn appeal(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<AppealBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let by = actor(&a, &b.discord_id, Role::Developer).await?;
    a.registry().appeal(b.app.as_deref().unwrap_or_default(), &b.text, &by, a.now() / 1000)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Whoever looks after the apps: an operator, else a moderator.
async fn keeper(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<Actor, Response> {
    from_site(a, h, discord)?;
    actor(a, discord, if apps_of(a).operates(discord) { Role::Operator } else { Role::Moderator }).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecideBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    lift: bool,
    answer: String,
}

async fn decide(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<i64>, Json(b): Json<DecideBody>) -> Answer {
    let by = keeper(&a, &h, &b.discord_id).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().decide(id, b.lift, &b.answer, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `{"apps": [...], "appeals": [...], "developers": [{"developer", "app", "at", "reason"}], "operator"}`: what is asked, held
/// or changed, and everything else. Of a banned developer, their gamertag (null: they have none now) and one of their apps.
async fn review(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<WhoQuery>) -> Answer {
    let by = keeper(&a, &h, &q.discord_id).await?;
    let r = a.registry();

    Ok(no_store(json!({
        "apps": r.apps()?.iter().map(shown).collect::<Vec<_>>(),
        "appeals": r.appeals(None)?,
        "developers": r.banned_developers()?,
        "operator": by.role == Role::Operator,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeveloperBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    /// The developer's gamertag; or
    #[serde(default)]
    name: Option<String>,
    /// an app of theirs, whether they still have an account or not.
    #[serde(default)]
    app: Option<String>,
    /// Banned, or no longer; or
    #[serde(default)]
    ban: Option<bool>,
    /// verified, or no longer.
    #[serde(default)]
    verified: Option<bool>,
    #[serde(default)]
    reason: String,
}

async fn developer(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<DeveloperBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let by = actor(&a, &b.discord_id, Role::Operator).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    let uid = match (&b.app, &b.name) {
        (Some(app), _) => a.registry().developer_of(app)?,
        (None, name) => a.registry().uid(name.as_deref().unwrap_or_default()),
    };
    let uid = uid.ok_or_else(|| registry_error(RegistryError::NotFound))?;
    let now = a.now() / 1000;
    let done = match (b.ban, b.verified) {
        (Some(true), None) => a.registry().ban_developer(&uid, &b.reason, &by, now).map(|_| "banned")?,
        (Some(false), None) => a.registry().unban_developer(&uid, &b.reason, &by, now).map(|_| "no longer banned")?,
        (None, Some(yes)) => a.registry().verify_developer(&uid, yes, &by, now).map(|_| if yes { "verified" } else { "no longer verified" })?,
        _ => return Err(error(StatusCode::BAD_REQUEST, "BAD_ACTION", "ban or verified, one of them")),
    };
    apps_of(&a).changed();
    let who = b.name.as_deref().or(b.app.as_deref()).unwrap_or_default();
    eprintln!("identity: developer {who} {done}");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::near;

    #[test]
    fn one_home_s_addresses_are_near() {
        for (a, b, yes) in [
            ("203.0.113.7", "203.0.113.7", true),
            ("::ffff:203.0.113.7", " 203.0.113.7", true),
            ("203.0.113.7", "203.0.113.8", false),
            ("2001:db8:1:2::a", "2001:db8:1:2:ffff::b", true), // a PC and a phone at home
            ("2001:db8:1:2::a", "2001:db8:1:3::a", false),
            ("2001:db8:1:2::a", "203.0.113.7", false),
            ("", "", false),
        ] {
            assert_eq!(near(a, b), yes, "{a} {b}");
        }
    }
}