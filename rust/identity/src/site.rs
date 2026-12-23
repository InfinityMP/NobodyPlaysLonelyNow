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
//! configuration, and moderators those whom Discord says have the role. What can't be taken back, or gives power away,
//! needs `accessToken` too, from a Discord sign-in just made, and Discord is asked whose it is. So the site's token alone
//! approves nothing, bans nobody and gives nobody a server's key.
//!
//! - `GET|POST authorize`: an app's sign-in ([`crate::oauth`]) as its player reads it, and their answer.
//! - `GET connected`, `POST connected/end`: the apps a player signed in to, and those they test.
//! - `GET|POST apps`, `GET|POST apps/<id>`, `PUT apps/<id>/image`, `POST apps/<id>/{keys, keys/end, servers, servers/end,
//!   test-link, testers/end, act}`: a developer's apps.
//! - `GET|POST test/<code>`: a test link.
//! - `POST appeals`, `POST appeals/<id>`, `GET review`, `POST developers`: appeals and moderation.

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

use crate::apps::{tests_only, Act, Actor, App, Apps, Fields, Role, MAX_IMAGE};
use crate::http::{client_ip, error, no_store, registry_error, too_many, Accounts};
use crate::oauth::{make_gamertag, shown_code, suggest, Asking, DiscordUser, OAuth, Stage};
use crate::registry::{clean_text, RegistryError};
use crate::{discord, limits};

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
        .route(&s("test/:code"), get(test_shown).post(test_join))
        .route(&s("appeals"), post(appeal))
        .route(&s("appeals/:id"), post(decide))
        .route(&s("review"), get(review))
        .route(&s("developers"), post(developer))
        .with_state(accounts)
}

/// The one with a body of its own size.
pub fn upload_router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.apps().is_none() {
        return Router::new();
    }
    Router::new()
        .route(&format!("{prefix}/site/apps/:id/image"), put(image_set))
        .layer(DefaultBodyLimit::max(MAX_IMAGE + 1024))
        .with_state(accounts)
}

fn apps_of(a: &Accounts) -> &Arc<Apps> {
    a.apps().expect("routed only with apps")
}

/// The caller is the site, for this person.
fn from_site(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<(), Response> {
    if !discord::sent(h, &apps_of(a).token) {
        return Err(error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "the site's token only"));
    }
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
        Role::Moderator => apps_of(a).moderates(a, discord).await,
        Role::Operator => apps_of(a).operates(discord),
    };
    if !may {
        return Err(error(StatusCode::FORBIDDEN, "NOT_YOURS_TO_DO", "that is not yours to do"));
    }
    Ok(Actor { discord: discord.into(), uid: uid.unwrap_or_default(), role })
}

/// Who changes an app: an operator, or its developer.
async fn editor(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<Actor, Response> {
    from_site(a, h, discord)?;
    actor(a, discord, if apps_of(a).operates(discord) { Role::Operator } else { Role::Developer }).await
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

async fn public_list(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>, h: HeaderMap) -> Answer {
    a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, a.now()).map_err(too_many)?;
    let r = a.registry();
    let mut list = Vec::new();
    for app in r.apps()? {
        list.push(app.told(&r.app_servers(&app.id)?));
    }
    let mut r = Json(json!({"apps": list})).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, "public, max-age=60".parse().unwrap());
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    Ok(r)
}

async fn image(State(a): State<Accounts>, Path(id): Path<String>, h: HeaderMap) -> Answer {
    let none = || error(StatusCode::NOT_FOUND, "IMAGE_NOT_FOUND", "no such picture");
    let app = a.registry().app(&id)?.ok_or_else(none)?;
    // Nobody has looked at the picture of one that was never approved.
    let open = app.public.is_some() && app.state() != "banned";
    if !open && !discord::sent(&h, &apps_of(&a).token) {
        return Err(none());
    }
    let (kind, bytes) = a.registry().app_image(&id).ok_or_else(none)?;
    let headers = [
        (header::CONTENT_TYPE, kind.as_str()),
        (header::CACHE_CONTROL, if open { "public, max-age=3600" } else { "no-store" }),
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
}

fn over() -> Response {
    error(StatusCode::NOT_FOUND, "SIGN_IN_NOT_FOUND", "this sign-in is over or past its 10 minutes; start again in the game")
}

/// Why this person can't sign in to this app, whatever they answer: a code, and a sentence.
fn refusal(a: &Accounts, app: &App, discord: &str) -> Option<(&'static str, String)> {
    let r = a.registry();
    let name = r.name_of_discord(discord);
    if r.banned_discord(discord) || name.as_deref().is_some_and(|n| r.banned_name(n)) {
        return Some(("BANNED", crate::registry::ban_message()));
    }
    let days = a.discord().map_or(0, |d| d.min_account_age_days);
    let from = discord::created_ms(discord).unwrap_or(u64::MAX).saturating_add(days * 86_400_000);
    if a.now() < from {
        return Some(("DISCORD_TOO_NEW", format!("A Discord account must be {days} days old to play here.")));
    }
    let tests = name.and_then(|n| r.uid(&n)).is_some_and(|uid| r.is_tester(app, &uid));
    if app.state() == "test" && !tests {
        let no = tests_only(app);
        return Some((no.code, no.message));
    }
    None
}

/// The statements this gamertag has yet to agree to.
fn agrees(a: &Accounts, o: &OAuth, name: Option<&str>) -> bool {
    o.rules_version.is_none() || name.and_then(|n| a.registry().rules_of(n)).is_some_and(|(v, _)| Some(v) == o.rules_version)
}

fn read_privacy(a: &Accounts, name: Option<&str>) -> bool {
    !a.privacy().enforce || name.is_some_and(|n| a.privacy_accepted(n))
}

/// An app's sign-in, for its player to read: `{"app": {"id", "name", "kind", "description", "image", "developer", "state",
/// "source"}, "device", "shownCode", "player", "suggested", "refused": {"code", "message"}, "privacy": {"version", "accepted"},
/// "agreement": {"agreed", "intro", "rules", "url", "statements"}}`. `player`: null for one with no gamertag yet, who then
/// picks one there, `suggested` for a start. 404 `SIGN_IN_NOT_FOUND`.
async fn asked(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<AskedQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let o = a.oauth().ok_or_else(over)?;
    let now = a.now();
    let asking = o.asking(&q.code, false, now).ok_or_else(over)?;
    let app = a.registry().app(&asking.app)?.ok_or_else(over)?;
    let player = a.registry().name_of_discord(&q.discord_id);
    let suggested = player.is_none().then(|| {
        let user = DiscordUser { id: q.discord_id.clone(), username: q.username.clone(), ..DiscordUser::default() };
        suggest(&user, |n| a.registry().exists(n, now / 1000) || a.registry().is_reserved(n) || a.registry().banned_name(n))
    });
    let page = &o.rules_page;
    Ok(no_store(json!({
        "app": {
            "id": app.id, "name": app.name, "kind": app.kind, "description": app.description, "image": app.image, "developer": app.developer,
            "state": app.state(), "source": app.game_source,
        },
        "device": clean_text(&asking.device, 40),
        "shownCode": shown_code(&asking.code),
        "player": player,
        "suggested": suggested,
        "refused": refusal(&a, &app, &q.discord_id).map(|(code, message)| json!({"code": code, "message": message})),
        "privacy": {"version": a.privacy().version, "accepted": read_privacy(&a, player.as_deref())},
        "agreement": {
            "agreed": agrees(&a, o, player.as_deref()), "intro": page.intro, "rules": page.rules, "url": page.url, "statements": o.agreement,
        },
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnsweredBody {
    code: String,
    discord_id: String,
    allow: bool,
    /// They agreed to every statement.
    #[serde(default)]
    agree: bool,
    /// The version of the privacy policy they accepted there.
    #[serde(default)]
    privacy: Option<String>,
    /// A new player's gamertag, and their access token (`identify guilds.join`), to join the Discord server with.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

/// The player's answer: `{"allowed", "player"}`, and the game hears it with its next poll. A refusal that holds whatever they
/// answer ends the sign-in, and the game says why. What they can put right leaves it waiting: 400 `AGREEMENT_REQUIRED`,
/// `PRIVACY_REQUIRED`, `NAME_INVALID`, 409 `NAME_REGISTERED`, 403 `NAME_RESERVED`, `SIGN_IN_AGAIN`, `NOT_JOINED`, 429.
async fn answered(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<AnsweredBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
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
    if let Some((code, message)) = refusal(&a, &app, &b.discord_id) {
        end(code, message.clone());
        return Err(error(StatusCode::FORBIDDEN, code, message));
    }
    if !b.allow {
        end("CANCELLED", "the sign-in was cancelled".into());
        return Ok(no_store(json!({"allowed": false})));
    }
    match let_in(&a, &o, &app, &asking, &b, now).await {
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
}

async fn let_in(a: &Accounts, o: &OAuth, app: &App, asking: &Asking, b: &AnsweredBody, now: u64) -> Result<(String, Stage), Response> {
    let has = a.registry().name_of_discord(&b.discord_id);
    if !b.agree && !agrees(a, o, has.as_deref()) {
        return Err(error(StatusCode::BAD_REQUEST, "AGREEMENT_REQUIRED", "agree to the rules first"));
    }
    if b.privacy.as_deref() != Some(a.privacy().version.as_str()) && !read_privacy(a, has.as_deref()) {
        return Err(error(StatusCode::BAD_REQUEST, "PRIVACY_REQUIRED", "accept the privacy policy first"));
    }
    let created = has.is_none();
    let name = match has {
        Some(name) => {
            a.limiter().lock().unwrap().take(&format!("oauthsignin:{}", b.discord_id), limits::SIGN_IN_PER_DISCORD, now).map_err(too_many)?;
            name
        }
        None => {
            let name = b.name.as_deref().unwrap_or_default().trim().to_string();
            crate::names::validate(&name).map_err(|e| error(StatusCode::BAD_REQUEST, "NAME_INVALID", e))?;
            let user = proven(a, &b.discord_id, b.access_token.as_deref()).await?;
            if let Some(guild) = &o.guild_id {
                o.api.join(guild, &user.id, b.access_token.as_deref().unwrap_or_default(), &o.join_roles).await.map_err(|e| {
                    eprintln!("identity: a sign-in on the site: {e}");
                    error(StatusCode::FORBIDDEN, "NOT_JOINED", "you couldn't be added to our Discord server; try again")
                })?;
            }
            make_gamertag(a, &user, &name, now).await?; // its PIN: the site gives a new one to whoever wants one
            name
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
    let game = (!app.is_launcher()).then_some(app.id.as_str());
    let (_, play_key) = a.registry().add_app_key(&name, &app.id, game, &asking.device, now / 1000).map_err(registry_error)?;
    let avatar = a.registry().discord_avatar_of(&name).and_then(|(_, v)| v);
    let avatar_url = discord::avatar_url(&b.discord_id, avatar.as_deref());
    Ok((name.clone(), Stage::Plays { name, play_key, avatar_url, created }))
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
/// "lastSeen"}], "tests": [{"app", "name", "code"}]}`.
async fn connected(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let (name, uid) = player(&a, &q.discord_id)?;
    let r = a.registry();
    let mut list = Vec::new();
    for k in r.play_keys(&name) {
        if let Some(id) = &k.app {
            let title = r.app(id)?.map_or_else(|| id.clone(), |a| a.name);
            list.push(json!({"key": k.id, "app": id, "name": title, "device": k.label, "created": k.created, "lastSeen": k.last_seen}));
        }
    }
    let tests: Vec<Value> = r.apps_tested_by(&uid)?.iter().map(|t| json!({"app": t.id, "name": t.name})).collect();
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
        "moderator": apps.moderates(&a, &q.discord_id).await,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MakeBody {
    discord_id: String,
    id: String,
    kind: String,
    fields: Fields,
}

/// `201 {"app", "appKey"}`.
async fn make(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<MakeBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id).await?;
    player(&a, &b.discord_id)?; // an operator has one too: an app is somebody's
    let (app, key) = a.registry().make_app(&b.id, &b.kind, &b.fields, &by, apps_of(&a).per_developer, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {} made by {}", app.id, app.developer.as_deref().unwrap_or("?"));
    Ok((StatusCode::CREATED, no_store(json!({"app": shown(&app), "appKey": key}))).into_response())
}

/// One app whole, for its developer, a moderator or an operator: `{"app", "mine", "keys": [{"key", "created"}], "serverList",
/// "testers": [{"name", "added"}], "most", "testCode", "history", "appeals"}`; keys and test link for its developer and
/// operators alone.
async fn whole(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let (r, apps) = (a.registry(), apps_of(&a));
    let none = || error(StatusCode::NOT_FOUND, "APP_NOT_FOUND", "there is no such app");
    let app = r.app(&id)?.ok_or_else(none)?;
    let mine = player(&a, &q.discord_id).is_ok_and(|(_, uid)| uid == app.owner);
    let operator = apps.operates(&q.discord_id);
    if !mine && !operator && !apps.moderates(&a, &q.discord_id).await {
        return Err(none());
    }
    let testers: Vec<Value> = r.testers(&id)?.into_iter().map(|(name, added)| json!({"name": name, "added": added})).collect();
    let appeals: Vec<_> = r.appeals(Some(&app.owner))?.into_iter().filter(|x| x.app.as_deref() == Some(id.as_str())).collect();
    let mut v = json!({
        "app": shown(&app), "mine": mine, "serverList": r.app_servers(&id)?, "testers": testers, "most": apps.testers,
        "history": r.app_history(&id, "")?, "appeals": appeals,
    });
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
    fields: Fields,
}

async fn change(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ChangeBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id).await?;
    let app = a.registry().change_app(&id, &b.fields, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    Ok(no_store(json!({"app": shown(&app)})))
}

async fn image_set(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<WhoQuery>, bytes: Bytes) -> Answer {
    let by = editor(&a, &h, &q.discord_id).await?;
    let app = a.registry().set_app_image(&id, &bytes, &by, a.now() / 1000)?;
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
    let by = editor(&a, &h, &b.discord_id).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    let key = a.registry().add_app_id_key(&id, &by, a.now() / 1000)?;
    Ok((StatusCode::CREATED, no_store(json!({"appKey": key}))).into_response())
}

async fn key_end(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<KeyBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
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
    let by = editor(&a, &h, &b.discord_id).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    let (server, secret) = a.registry().add_app_server(&id, &b.name, &b.address, b.public_key.as_deref(), &by, a.now() / 1000)?;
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
    let by = editor(&a, &h, &b.discord_id).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    a.registry().end_app_server(&id, b.server, &by, a.now() / 1000)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn test_link(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<WhoBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id).await?;
    let code = a.registry().new_test_code(&id, &by, a.now() / 1000)?;
    Ok(no_store(json!({"testCode": code})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TesterBody {
    discord_id: String,
    name: String,
}

async fn tester_end(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<TesterBody>) -> Answer {
    let by = editor(&a, &h, &b.discord_id).await?;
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
}

async fn act(State(a): State<Accounts>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ActBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let what = Act::read(&b.what).ok_or_else(|| error(StatusCode::BAD_REQUEST, "BAD_ACTION", "there is no such thing to do"))?;
    let by = actor(&a, &b.discord_id, b.r#as).await?;
    if matches!(what, Act::Approve | Act::Ban | Act::Unban | Act::Delete) {
        proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    }
    let app = a.registry().act_on_app(&id, what, &b.reason, &by, a.now() / 1000)?;
    apps_of(&a).changed();
    eprintln!("identity: app {id}: {} by its {}", b.what, by.role.word());
    Ok(no_store(json!({"app": shown(&app)})))
}

// ---- a test link

async fn test_shown(State(a): State<Accounts>, h: HeaderMap, Path(code): Path<String>, Query(q): Query<WhoQuery>) -> Answer {
    from_site(&a, &h, &q.discord_id)?;
    let app = a.registry().app_of_test_code(&code)?;
    let me = player(&a, &q.discord_id).ok();
    Ok(no_store(json!({
        "app": {"id": app.id, "name": app.name, "kind": app.kind, "description": app.description, "image": app.image, "developer": app.developer, "state": app.state()},
        "player": me.as_ref().map(|(name, _)| name),
        "tests": me.is_some_and(|(_, uid)| a.registry().is_tester(&app, &uid)),
    })))
}

async fn test_join(State(a): State<Accounts>, h: HeaderMap, Path(code): Path<String>, Json(b): Json<WhoBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let by = actor(&a, &b.discord_id, Role::Developer).await?; // a player in good standing
    let app = a.registry().join_test(&code, &by.uid, apps_of(&a).testers, a.now() / 1000)?;
    Ok(no_store(json!({"app": app.id, "name": app.name})))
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
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `{"apps": [...], "appeals": [...], "developers": [{"developer", "at", "reason"}], "operator"}`: what is asked, held or
/// changed, and everything else.
async fn review(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<WhoQuery>) -> Answer {
    let by = keeper(&a, &h, &q.discord_id).await?;
    let r = a.registry();
    let developers: Vec<Value> = r.banned_developers()?.into_iter().map(|(name, at, why)| json!({"developer": name, "at": at, "reason": why})).collect();
    Ok(no_store(json!({
        "apps": r.apps()?.iter().map(shown).collect::<Vec<_>>(),
        "appeals": r.appeals(None)?,
        "developers": developers,
        "operator": by.role == Role::Operator,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeveloperBody {
    discord_id: String,
    #[serde(default)]
    access_token: Option<String>,
    /// The developer's gamertag.
    name: String,
    ban: bool,
    #[serde(default)]
    reason: String,
}

async fn developer(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<DeveloperBody>) -> Answer {
    from_site(&a, &h, &b.discord_id)?;
    let by = actor(&a, &b.discord_id, Role::Operator).await?;
    proven(&a, &b.discord_id, b.access_token.as_deref()).await?;
    let uid = a.registry().uid(&b.name).ok_or_else(|| registry_error(RegistryError::NotFound))?;
    let now = a.now() / 1000;
    match b.ban {
        true => a.registry().ban_developer(&uid, &b.reason, &by, now)?,
        false => a.registry().unban_developer(&uid, &b.reason, &by, now)?,
    }
    eprintln!("identity: developer {} {}", b.name, if b.ban { "banned" } else { "no longer banned" });
    Ok(StatusCode::NO_CONTENT.into_response())
}
