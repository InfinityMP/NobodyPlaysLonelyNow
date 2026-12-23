// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Discord links (`[discord]`, docs/identity-provider.md "Discord links"): a gamertag plays only once it is tied to a
//! Discord account that is in the network's Discord server. The Identity Provider never calls Discord. The network's
//! Discord bot calls it, with the link token (`Authorization: Bearer <token>`):
//!
//! - `POST /identity/v1/discord/link {"discordId", "name", "pin"}`: a player's `/link` in the Discord server. The bot
//!   has checked the account is a member with the server's role; the Identity Provider checks its age (from the id),
//!   that it is not banned, and the gamertag's PIN, and ties them: one gamertag per Discord account.
//! - `POST /identity/v1/discord/unlink {"discordId"}`: the account left the server, lost the role, or asked (`/unlink`).
//!   Its gamertag's sign-ins end now.
//! - `GET /identity/v1/discord/links`: every Discord account tied to a gamertag, so the bot can untie those that are no
//!   longer in the server (after it was away).
//! - `POST /identity/v1/discord/reset-pin {"discordId", "name"}`: a player who forgot their PIN types `/reset-pin
//!   gamertag` in the Discord server; the gamertag tied to that Discord account gets a new PIN, shown to them only.
//! - `POST /identity/v1/discord/avatars {"avatars": [{"discordId", "avatar"}]}`: Discord accounts' avatars, after a tie,
//!   when one changes, and in the bot's sweep. Only the hash is kept, never a picture: friends lists give each friend
//!   tied to Discord an `avatarUrl` on Discord's own CDN ([`avatar_url`]), which the mod loads from there.
//! - `GET /identity/v1/discord/account?discordId=`: what the bot's account wizard shows a member: their gamertag, if
//!   any, and when they may make one, reset its PIN or tie one.
//! - `POST /identity/v1/discord/register {"discordId", "name"}`: a member with no gamertag makes one in the Discord
//!   server; it is tied to their Discord account at once, and its PIN shown to them only.
//! - `POST /identity/v1/discord/delete {"discordId", "name"}`: a member deletes their gamertag; the name becomes free.
//! - `POST /identity/v1/discord/rename {"discordId", "name", "newName"}`: a member renames their gamertag, once every 60
//!   days, as `PUT /players/me/name` does.
//! - `GET /identity/v1/discord/devices?discordId=`: where a member is signed in: their devices, and the games each one
//!   started.
//! - `POST /identity/v1/discord/devices/remove {"discordId", "id"}`: signs one of them out; without `id`, all of them.
//!
//! The network's site makes the same calls, with the same token, for a player who signed in there with Discord. With
//! `changes_on_site_only`, deleting, renaming and signing out another device work through these alone: a game or a
//! launcher holds a key that signs its player in, and could otherwise do all three with it.
//!
//! After a delete or an untie, that Discord account makes no new gamertag for 30 minutes; one PIN reset per 30 minutes.
//! While links are `required`, a gamertag left untied for `delete_untied_after_hours` is deleted (`crate::serve`).
//!
//! In the game nothing changes: the mod signs in with gamertag and PIN, and [`Accounts::discord_gate`] refuses a
//! gamertag that is not tied (while `required`), or whose Discord account is banned.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::http::{bearer, error, no_store, registry_error, too_many, Accounts};
use crate::{guessing, limits};
use crate::registry::RegistryError;

/// Discord's epoch (2015-01-01), in ms: a Discord id holds its creation time past it, in its top 42 bits.
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const DAY_MS: u64 = 86_400_000;

/// `[discord]`, its token read.
#[derive(Default)]
pub struct DiscordLinks {
    /// What the bot sends.
    pub token: String,
    pub invite_url: Option<String>,
    pub min_account_age_days: u64,
    pub required: bool,
    /// While `required`: a gamertag untied this long is deleted (0: never).
    pub delete_untied_after_hours: u64,
    /// What an untied gamertag reads in the game; `None`: the built-in text.
    pub custom_message: Option<String>,
    /// While `required`: accounts are deleted and renamed, and other devices signed out, through these calls alone.
    pub changes_only_here: bool,
    /// What a player who tries it elsewhere reads; `None`: the built-in text.
    pub changes_message: Option<String>,
    /// No answer has a picture's address on Discord's CDN, which holds its owner's Discord id (`crate::pictures`).
    pub own_pictures: bool,
}

impl DiscordLinks {
    pub fn from_config(cfg: &config::DiscordCfg) -> Result<Self, String> {
        let p = &cfg.link_token_file;
        let token = std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?.trim().to_string();
        if token.len() < 32 {
            return Err(format!("{}: the link token must be at least 32 characters", p.display()));
        }
        Ok(Self {
            token,
            invite_url: cfg.invite_url.clone(),
            min_account_age_days: cfg.min_account_age_days,
            required: cfg.required,
            delete_untied_after_hours: cfg.delete_untied_after_hours,
            custom_message: cfg.required_message.clone(),
            changes_only_here: cfg.changes_on_site_only,
            changes_message: cfg.changes_message.clone(),
            own_pictures: cfg.own_pictures,
        })
    }

    /// The refusal of a change to the account that is made on the network's site alone (fits the mods' 200
    /// characters); `None`: it may be made anywhere.
    pub fn changes_refusal(&self) -> Option<String> {
        let built_in = || "To keep your account safe, this is done on our website.".to_string();
        (self.required && self.changes_only_here).then(|| self.changes_message.clone().unwrap_or_else(built_in))
    }

    /// The refusal a gamertag not tied to Discord gets (fits the mods' 200 characters).
    pub fn required_message(&self) -> String {
        if let Some(m) = &self.custom_message {
            return m.clone();
        }
        match &self.invite_url {
            Some(i) => format!("To play, tie this gamertag to Discord: type /link in our Discord server ({i})."),
            None => "To play, tie this gamertag to Discord: type /link in our Discord server.".to_string(),
        }
    }
}

/// When a Discord account was made (ms), from its id. `None`: not a Discord id.
pub fn created_ms(id: &str) -> Option<u64> {
    config::snowflake(id).then(|| id.parse::<u64>().ok()).flatten().map(|n| (n >> 22) + DISCORD_EPOCH_MS)
}

/// The routes, under `prefix`; none without `[discord]`.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.discord().is_none() {
        return Router::new();
    }
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route(&p("/discord/link"), post(link))
        .route(&p("/discord/unlink"), post(unlink))
        .route(&p("/discord/links"), get(links))
        .route(&p("/discord/reset-pin"), post(reset_pin))
        .route(&p("/discord/avatars"), post(avatars))
        .route(&p("/discord/account"), get(account))
        .route(&p("/discord/register"), post(register))
        .route(&p("/discord/delete"), post(delete))
        .route(&p("/discord/rename"), post(rename))
        .route(&p("/discord/devices"), get(devices))
        .route(&p("/discord/devices/remove"), post(devices_remove))
        .with_state(accounts)
}

/// The caller is the bot: its token, compared in constant time.
#[allow(clippy::result_large_err)]
pub(crate) fn the_bot(a: &Accounts, h: &HeaderMap) -> Result<Arc<DiscordLinks>, Response> {
    let d = a.discord().cloned().ok_or_else(|| error(StatusCode::NOT_FOUND, "NOT_FOUND", "no Discord links here"))?;
    if !sent(h, &d.token) {
        return Err(error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "the Discord bot's link token only"));
    }
    Ok(d)
}

/// Whether the request carries `want` as its bearer token, compared in constant time.
pub(crate) fn sent(h: &HeaderMap, want: &str) -> bool {
    let (sent, want) = (bearer(h).unwrap_or("").as_bytes(), want.as_bytes());
    sent.len() == want.len() && sent.iter().zip(want).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[allow(clippy::result_large_err)]
pub(crate) fn discord_id(id: &str) -> Result<(), Response> {
    if config::snowflake(id) {
        Ok(())
    } else {
        Err(error(StatusCode::BAD_REQUEST, "REQUEST_INVALID", "discordId: a Discord id"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkBody {
    discord_id: String,
    name: String,
    pin: String,
}

async fn link(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<LinkBody>) -> Response {
    let d = match the_bot(&a, &h) {
        Ok(d) => d,
        Err(r) => return r,
    };
    if let Err(r) = discord_id(&b.discord_id) {
        return r;
    }
    let now = a.now();
    // Tries per Discord account; wrong PINs per account and per gamertag, as a sign-in counts them per address.
    let who = format!("discord:{}", b.discord_id);
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("link:{}", b.discord_id), limits::LINK_PER_DISCORD, now) {
        return too_many(w);
    }
    if let Err(r) = a.pin_wait(&who, &b.name, now) {
        return r;
    }
    let wait = a.guesses().lock().unwrap().discord_wait(&b.discord_id, now);
    if wait > 0 {
        return pin_wait(wait);
    }
    if let Some(r) = too_new(&d, &b.discord_id, now) {
        return r;
    }
    let (name, pin, id) = (b.name.trim().to_string(), b.pin.trim().to_string(), b.discord_id.clone());
    match a.hashing(move |r| r.link_discord(&name, &pin, &id, now / 1000)).await {
        Ok(spelling) => {
            eprintln!("identity: {spelling} tied to a Discord account");
            no_store(json!({"name": spelling}))
        }
        Err(RegistryError::WrongPin) => {
            a.pin_failed(&who, &b.name, now);
            let f = a.guesses().lock().unwrap().discord_failed(&b.discord_id, now);
            if !f.ban {
                let body = json!({"error": {
                    "code": "PIN_WRONG",
                    "message": "wrong PIN",
                    "triesLeft": guessing::BAN_AFTER - f.count,
                    "retryAfter": f.wait_ms.div_ceil(1000),
                }});
                return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
            }
            let detail = format!("{} wrong PINs with /link within 48 h", guessing::BAN_AFTER);
            if let Err(e) = a.registry().ban_discord(&b.discord_id, "pin-guessing", &detail, now / 1000) {
                eprintln!("identity: could not ban a Discord account: {e}");
            }
            eprintln!("identity: banned a Discord account ({detail})");
            let body = json!({"error": {
                "code": "PIN_GUESSING_BANNED",
                "message": format!("{detail}: this Discord account is banned and can't tie a gamertag"),
            }});
            (StatusCode::FORBIDDEN, Json(body)).into_response()
        }
        Err(e) => registry_error(e),
    }
}

/// When a Discord account is old enough to tie or make a gamertag (ms).
fn tie_from_ms(d: &DiscordLinks, id: &str) -> u64 {
    created_ms(id).unwrap_or(u64::MAX).saturating_add(d.min_account_age_days * DAY_MS)
}

/// 403 `DISCORD_TOO_NEW` (`from`: Unix seconds) for an account younger than `min_account_age_days`.
pub(crate) fn too_new(d: &DiscordLinks, id: &str, now: u64) -> Option<Response> {
    let from_ms = tie_from_ms(d, id);
    (now < from_ms).then(|| {
        let body = json!({"error": {
            "code": "DISCORD_TOO_NEW",
            "message": format!("a Discord account must be {} days old to tie a gamertag", d.min_account_age_days),
            "from": from_ms / 1000,
        }});
        (StatusCode::FORBIDDEN, Json(body)).into_response()
    })
}

/// 429 with `code` and the seconds to wait, in the body and in Retry-After.
pub(crate) fn wait(code: &str, message: &str, wait_ms: u64) -> Response {
    let secs = wait_ms.div_ceil(1000).max(1);
    let body = json!({"error": {"code": code, "message": message, "retryAfter": secs}});
    let mut r = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
    r.headers_mut().insert(axum::http::header::RETRY_AFTER, secs.to_string().parse().unwrap());
    r
}

/// 409 `GAMERTAG_MISMATCH`: the name sent is not the gamertag tied to the account (`name`: the one that is).
fn mismatch(tied: &str) -> Response {
    let body = json!({"error": {
        "code": "GAMERTAG_MISMATCH",
        "message": format!("this Discord account is tied to {tied}"),
        "name": tied,
    }});
    (StatusCode::CONFLICT, Json(body)).into_response()
}

/// A Discord account still waiting after wrong PINs: 429, with the seconds in the body for the bot.
fn pin_wait(wait_ms: u64) -> Response {
    let secs = wait_ms.div_ceil(1000).max(1);
    let body = json!({"error": {
        "code": "PIN_WAIT",
        "message": format!("wrong PINs: wait {} min before the next try", secs.div_ceil(60)),
        "retryAfter": secs,
    }});
    let mut r = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
    r.headers_mut().insert(axum::http::header::RETRY_AFTER, secs.to_string().parse().unwrap());
    r
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UnlinkBody {
    discord_id: String,
}

async fn unlink(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<UnlinkBody>) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    if let Err(r) = discord_id(&b.discord_id) {
        return r;
    }
    let now = a.now();
    match a.registry().unlink_discord_id(&b.discord_id, now / 1000) {
        Ok(name) => {
            // No new gamertag at once in its place (names aren't collected by tying and untying).
            a.limiter().lock().unwrap().record(&format!("create:{}", b.discord_id), limits::CREATE_AFTER_DROP, now);
            // Its launchers sign in again, and the gate turns them away (while Discord is required).
            a.presence().lock().unwrap().end_name(&name);
            a.friends_changed();
            eprintln!("identity: {name} untied from its Discord account");
            no_store(json!({"name": name}))
        }
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResetPinBody {
    discord_id: String,
    /// The gamertag the player means: it must be the one tied to their Discord account (a typo resets nothing).
    name: String,
}

/// A new PIN for the gamertag tied to this Discord account: whoever holds the Discord account owns the gamertag, so a
/// forgotten PIN needs no moderator. `{"name", "pin"}`, the PIN shown once (only its hash is kept). The old PIN stops
/// working: its sign-ins end, and its wrong tries no longer hold the new one back. Refused: 404 `PROFILE_NOT_FOUND`
/// (no gamertag tied), 409 `GAMERTAG_MISMATCH` (`name`: the one tied), 403 `BANNED`, 429 `PIN_RESET_WAIT`
/// (`retryAfter`; [`limits::PIN_RESET_PER_DISCORD`]).
async fn reset_pin(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<ResetPinBody>) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    if let Err(r) = discord_id(&b.discord_id) {
        return r;
    }
    let now = a.now();
    let key = format!("pinreset:{}", b.discord_id);
    let w = a.limiter().lock().unwrap().wait_ms(&key, limits::PIN_RESET_PER_DISCORD, now);
    if w > 0 {
        return wait("PIN_RESET_WAIT", "one PIN reset every 30 minutes", w);
    }
    if a.registry().banned_discord(&b.discord_id) {
        return registry_error(RegistryError::Banned);
    }
    let Some(tied) = a.registry().name_of_discord(&b.discord_id) else {
        return error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "this Discord account has no gamertag tied");
    };
    if crate::names::key(&tied) != crate::names::key(b.name.trim()) {
        return mismatch(&tied);
    }
    if a.registry().banned_name(&tied) {
        return registry_error(RegistryError::Banned);
    }
    let name = tied.clone();
    match a.hashing(move |r| r.reset_pin(&name)).await {
        Ok(pin) => {
            a.limiter().lock().unwrap().record(&key, limits::PIN_RESET_PER_DISCORD, now);
            a.pin_failures_forget(&tied);
            a.presence().lock().unwrap().end_name(&tied);
            a.friends_changed();
            eprintln!("identity: {tied}'s PIN reset by its Discord account");
            no_store(json!({"name": tied, "pin": pin}))
        }
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountQuery {
    discord_id: String,
}

/// What the bot's account wizard shows a member: `{"name"}` (their gamertag, or null), `banned`, and as Unix seconds
/// when they may next `createAfter` (make a gamertag), `resetAfter` (reset its PIN) and `tieFrom` (tie or make one at
/// all: the account's age) and `renameAfter` (rename it); null when they may now. `deleteUntiedHours`: how long an untied gamertag lasts (0: always).
async fn account(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<AccountQuery>) -> Response {
    let d = match the_bot(&a, &h) {
        Ok(d) => d,
        Err(r) => return r,
    };
    if let Err(r) = discord_id(&q.discord_id) {
        return r;
    }
    let now = a.now();
    let (create, reset) = {
        let mut l = a.limiter().lock().unwrap();
        (
            l.wait_ms(&format!("create:{}", q.discord_id), limits::CREATE_AFTER_DROP, now),
            l.wait_ms(&format!("pinreset:{}", q.discord_id), limits::PIN_RESET_PER_DISCORD, now),
        )
    };
    let at = |w: u64| (w > 0).then(|| (now + w).div_ceil(1000));
    let tie_from = tie_from_ms(&d, &q.discord_id);
    let name = a.registry().name_of_discord(&q.discord_id);
    no_store(json!({
        "renameAfter": name.as_ref().and_then(|n| a.registry().next_rename_at(n, now / 1000)),
        "name": name,
        "banned": a.registry().banned_discord(&q.discord_id),
        "createAfter": at(create),
        "resetAfter": at(reset),
        "tieFrom": (now < tie_from).then_some(tie_from / 1000),
        "deleteUntiedHours": if d.required { d.delete_untied_after_hours } else { 0 },
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegisterBody {
    discord_id: String,
    name: String,
}

/// A gamertag made for a Discord account that has none, tied to it at once: `{"name", "pin"}`, the PIN shown once
/// (only its hash is kept). Refused: 403 `DISCORD_TOO_NEW` (`from`), 403 `BANNED` (the account, or a banned name), 409
/// `DISCORD_HAS_GAMERTAG`, 409 `NAME_REGISTERED`, 403 `NAME_RESERVED`, 400 `NAME_INVALID`, 429 `CREATE_WAIT`
/// (`retryAfter`: 30 minutes after a delete or untie), 429 `RATE_LIMITED` ([`limits::REGISTER_PER_DISCORD`]).
async fn register(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<RegisterBody>) -> Response {
    let d = match the_bot(&a, &h) {
        Ok(d) => d,
        Err(r) => return r,
    };
    if let Err(r) = discord_id(&b.discord_id) {
        return r;
    }
    let now = a.now();
    if let Some(r) = too_new(&d, &b.discord_id, now) {
        return r;
    }
    {
        let mut l = a.limiter().lock().unwrap();
        let w = l.wait_ms(&format!("create:{}", b.discord_id), limits::CREATE_AFTER_DROP, now);
        if w > 0 {
            return wait("CREATE_WAIT", "a new gamertag 30 minutes after deleting or untying one", w);
        }
        if let Err(w) = l.take(&format!("register:{}", b.discord_id), limits::REGISTER_PER_DISCORD, now) {
            return too_many(w);
        }
    }
    let (name, id) = (b.name.trim().to_string(), b.discord_id.clone());
    let spelling = name.clone();
    match a.hashing(move |r| r.register_discord(&name, &id, now / 1000)).await {
        Ok(pin) => {
            eprintln!("identity: {spelling} made through the Discord bot, tied to its Discord account");
            no_store(json!({"name": spelling, "pin": pin}))
        }
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteBody {
    discord_id: String,
    /// The gamertag, typed again: it must be the one tied to the account.
    name: String,
}

/// The gamertag tied to this Discord account, deleted: the name becomes free, its friends and sign-ins go, and the
/// account makes no new gamertag for 30 minutes (`createAfter`, Unix seconds). Refused: 404 `PROFILE_NOT_FOUND`, 409
/// `GAMERTAG_MISMATCH` (`name`), 403 `BANNED` (a banned gamertag or account stays, for the moderators).
async fn delete(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<DeleteBody>) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    if let Err(r) = discord_id(&b.discord_id) {
        return r;
    }
    let now = a.now();
    if a.registry().banned_discord(&b.discord_id) {
        return registry_error(RegistryError::Banned);
    }
    let Some(tied) = a.registry().name_of_discord(&b.discord_id) else {
        return error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "this Discord account has no gamertag tied");
    };
    if crate::names::key(&tied) != crate::names::key(b.name.trim()) {
        return mismatch(&tied);
    }
    if a.registry().banned_name(&tied) {
        return registry_error(RegistryError::Banned);
    }
    match a.registry().delete_discord(&b.discord_id, &tied, now / 1000) {
        Ok(spelling) => {
            a.limiter().lock().unwrap().record(&format!("create:{}", b.discord_id), limits::CREATE_AFTER_DROP, now);
            a.pin_failures_forget(&spelling);
            a.presence().lock().unwrap().end_name(&spelling);
            a.friends_changed();
            eprintln!("identity: {spelling} deleted by its Discord account");
            no_store(json!({"name": spelling, "createAfter": (now + limits::CREATE_AFTER_DROP.window_ms).div_ceil(1000)}))
        }
        Err(e) => registry_error(e),
    }
}

/// The gamertag tied to a Discord account that may change it: neither is banned.
#[allow(clippy::result_large_err)]
fn owned(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<String, Response> {
    the_bot(a, h)?;
    discord_id(discord)?;
    if a.registry().banned_discord(discord) {
        return Err(registry_error(RegistryError::Banned));
    }
    let tied = a.registry().name_of_discord(discord);
    let tied = tied.ok_or_else(|| error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "this Discord account has no gamertag tied"))?;
    if a.registry().banned_name(&tied) {
        return Err(registry_error(RegistryError::Banned));
    }
    Ok(tied)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenameBody {
    discord_id: String,
    /// The gamertag as it is, typed again: it must be the one tied to the account.
    name: String,
    new_name: String,
}

/// The gamertag tied to this Discord account, renamed ([`crate::registry::Registry::rename`]): `{"name", "previousName",
/// "nextRenameAt"}`. Its sign-ins end; its devices sign in again under the new name. Refused as `PUT /players/me/name`
/// refuses, and 404 `PROFILE_NOT_FOUND`, 409 `GAMERTAG_MISMATCH` (`name`), 403 `BANNED`.
async fn rename(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<RenameBody>) -> Response {
    let tied = match owned(&a, &h, &b.discord_id) {
        Ok(t) => t,
        Err(r) => return r,
    };
    if crate::names::key(&tied) != crate::names::key(b.name.trim()) {
        return mismatch(&tied);
    }
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("rename:{}", b.discord_id), limits::REGISTER_PER_DISCORD, now) {
        return too_many(w);
    }
    crate::players::renamed(&a, &tied, b.new_name.trim(), now)
}

/// Where this Discord account's gamertag is signed in: `{"name", "devices": [{"id", "label", "created", "lastSeen",
/// "games": [name]}], "games": [name]}`, the latest used first. `games`: those a device started, by the operator's names
/// (an id it named no game for: the id), where each has a key of its own; the outer ones, on a device signed in with
/// the PIN, which has no key.
async fn devices(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<AccountQuery>) -> Response {
    let tied = match owned(&a, &h, &q.discord_id) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let keys = a.registry().play_keys(&tied);
    let games = |device: Option<&str>| {
        let ids: std::collections::BTreeSet<&str> = keys.iter().filter(|k| k.device.as_deref() == device).filter_map(|k| k.game.as_deref()).collect();
        ids.into_iter().map(|id| a.game_name(id).unwrap_or_else(|| id.to_string())).collect::<Vec<_>>()
    };
    let list: Vec<_> = a
        .registry()
        .devices(&tied)
        .into_iter()
        .map(|d| json!({"id": d.id, "label": d.label, "created": d.created, "lastSeen": d.last_seen, "games": games(Some(&d.id))}))
        .collect();
    no_store(json!({"name": tied, "devices": list, "games": games(None)}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DevicesRemoveBody {
    discord_id: String,
    /// The device; without one, every device and game.
    #[serde(default)]
    id: Option<String>,
}

/// Signs a device of this Discord account's gamertag out for good, with the games it started; without `id`, all of them,
/// and only the PIN still signs in (`/discord/reset-pin` ends that too). `{"name", "removed"}`; 404 `DEVICE_NOT_FOUND`.
async fn devices_remove(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<DevicesRemoveBody>) -> Response {
    let tied = match owned(&a, &h, &b.discord_id) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let removed = match &b.id {
        Some(id) => a.registry().remove_device(&tied, id).map(|_| 1),
        None => a.registry().remove_all_devices(&tied),
    };
    match removed {
        Ok(n) => {
            // Their sign-ins fail from now on; the friends lists learn at once.
            a.friends_changed();
            no_store(json!({"name": tied, "removed": n}))
        }
        Err(RegistryError::NotFound) => error(StatusCode::NOT_FOUND, "DEVICE_NOT_FOUND", "that device is not signed in"),
        Err(e) => registry_error(e),
    }
}

/// The most avatars one call carries (the bot sends its sweep in parts): 100 of the longest kind fit the 16 KiB body
/// limit.
pub const AVATARS_PER_CALL: usize = 100;

/// An avatar as the bot sends it: a user's avatar hash (`a_` first when animated), or `<guild id>/<hash>` for the
/// avatar a member set for that server only.
pub fn avatar_valid(v: &str) -> bool {
    let hash = |h: &str| {
        let h = h.strip_prefix("a_").unwrap_or(h);
        h.len() == 32 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    match v.split_once('/') {
        Some((guild, h)) => config::snowflake(guild) && hash(h),
        None => hash(v),
    }
}

/// Where a Discord account's avatar is, on Discord's CDN, as a 64-pixel PNG (an animated one's first frame). With no
/// avatar, Discord's default picture for the id.
pub fn avatar_url(discord_id: &str, avatar: Option<&str>) -> String {
    const CDN: &str = "https://cdn.discordapp.com";
    match avatar.map(|v| v.split_once('/')) {
        Some(Some((guild, h))) => format!("{CDN}/guilds/{guild}/users/{discord_id}/avatars/{h}.png?size=64"),
        Some(None) => format!("{CDN}/avatars/{discord_id}/{}.png?size=64", avatar.unwrap_or_default()),
        None => {
            let n = discord_id.parse::<u64>().map_or(0, |id| (id >> 22) % 6);
            format!("{CDN}/embed/avatars/{n}.png")
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvatarEntry {
    discord_id: String,
    /// `None`: Discord's default picture.
    avatar: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AvatarsBody {
    avatars: Vec<AvatarEntry>,
}

/// Discord accounts' avatars: kept for the gamertags tied to them, ignored for the rest. `{"changed"}`: how many
/// gamertags' avatars changed; any change wakes the friends lists. Refused whole: 400 `REQUEST_INVALID` (a bad id or
/// avatar, or more than [`AVATARS_PER_CALL`]).
async fn avatars(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<AvatarsBody>) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    if b.avatars.len() > AVATARS_PER_CALL {
        return error(StatusCode::BAD_REQUEST, "REQUEST_INVALID", format!("at most {AVATARS_PER_CALL} avatars a call"));
    }
    let mut list = Vec::with_capacity(b.avatars.len());
    for (i, e) in b.avatars.into_iter().enumerate() {
        if !config::snowflake(&e.discord_id) || e.avatar.as_deref().is_some_and(|v| !avatar_valid(v)) {
            return error(StatusCode::BAD_REQUEST, "REQUEST_INVALID", format!("avatars[{i}]: a Discord id and an avatar hash"));
        }
        list.push((e.discord_id, e.avatar));
    }
    match a.registry().set_discord_avatars(&list) {
        Ok(changed) => {
            if changed > 0 {
                a.friends_changed();
            }
            no_store(json!({"changed": changed}))
        }
        Err(e) => registry_error(e),
    }
}

async fn links(State(a): State<Accounts>, h: HeaderMap) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    match a.registry().linked_discord_ids() {
        Ok(ids) => no_store(json!({"links": ids})),
        Err(e) => registry_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_tells_when_its_account_was_made() {
        // Discord's own example: 175928847299117063 was made 2016-04-30 11:18:25.796 UTC.
        assert_eq!(created_ms("175928847299117063"), Some(1_462_015_105_796));
        assert_eq!(created_ms("12ab"), None);
        assert_eq!(created_ms("1"), None);
    }

    #[test]
    fn avatars_are_hashes_and_links_point_at_discord() {
        let h = "1269e74af4df7417b13759eae50c83dc";
        assert!(avatar_valid(h) && avatar_valid(&format!("a_{h}")) && avatar_valid(&format!("1561214669320880210/{h}")));
        for bad in ["", "x", &h.to_uppercase(), &format!("{h}0"), &format!("../{h}"), &format!("123/{h}"), "https://evil/x.png"] {
            assert!(!avatar_valid(bad), "{bad}");
        }
        let id = "175928847299117063";
        assert_eq!(avatar_url(id, Some(h)), format!("https://cdn.discordapp.com/avatars/{id}/{h}.png?size=64"));
        assert_eq!(
            avatar_url(id, Some(&format!("1561214669320880210/{h}"))),
            format!("https://cdn.discordapp.com/guilds/1561214669320880210/users/{id}/avatars/{h}.png?size=64")
        );
        assert_eq!(avatar_url(id, None), format!("https://cdn.discordapp.com/embed/avatars/{}.png", (175928847299117063u64 >> 22) % 6));
    }

    #[test]
    fn the_refusal_fits_a_mod() {
        let mut d = DiscordLinks {
            token: String::new(),
            invite_url: Some("https://discord.gg/abcdefgh".into()),
            min_account_age_days: 7,
            required: true,
            delete_untied_after_hours: 24,
            custom_message: None,
            changes_only_here: false,
            changes_message: None,
            own_pictures: false,
        };
        assert_eq!(d.changes_refusal(), None);
        d.changes_only_here = true;
        let m = d.changes_refusal().unwrap();
        assert!(m.contains("website") && m.len() < 200, "{m}");
        d.changes_message = Some("Do that at play.example.net/me".into());
        assert_eq!(d.changes_refusal().as_deref(), Some("Do that at play.example.net/me"));
        let m = d.required_message();
        assert!(m.contains("/link") && m.contains("https://discord.gg/abcdefgh") && m.len() < 200, "{m}");
        d.custom_message = Some("Press Start in #my-account".into());
        assert_eq!(d.required_message(), "Press Start in #my-account");
    }
}
