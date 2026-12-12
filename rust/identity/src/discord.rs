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
//! - `GET /identity/v1/discord/account?discordId=`: what the bot's account wizard shows a member: their gamertag, if
//!   any, and when they may make one, reset its PIN or tie one.
//! - `POST /identity/v1/discord/register {"discordId", "name"}`: a member with no gamertag makes one in the Discord
//!   server; it is tied to their Discord account at once, and its PIN shown to them only.
//! - `POST /identity/v1/discord/delete {"discordId", "name"}`: a member deletes their gamertag; the name becomes free.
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
        })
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
        .route(&p("/discord/account"), get(account))
        .route(&p("/discord/register"), post(register))
        .route(&p("/discord/delete"), post(delete))
        .with_state(accounts)
}

/// The caller is the bot: its token, compared in constant time.
#[allow(clippy::result_large_err)]
fn the_bot(a: &Accounts, h: &HeaderMap) -> Result<Arc<DiscordLinks>, Response> {
    let d = a.discord().cloned().ok_or_else(|| error(StatusCode::NOT_FOUND, "NOT_FOUND", "no Discord links here"))?;
    let sent = bearer(h).unwrap_or("").as_bytes();
    let want = d.token.as_bytes();
    let same = sent.len() == want.len() && sent.iter().zip(want).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
    if !same {
        return Err(error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "the Discord bot's link token only"));
    }
    Ok(d)
}

#[allow(clippy::result_large_err)]
fn discord_id(id: &str) -> Result<(), Response> {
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
fn too_new(d: &DiscordLinks, id: &str, now: u64) -> Option<Response> {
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
fn wait(code: &str, message: &str, wait_ms: u64) -> Response {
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
/// all: the account's age); null when they may now. `deleteUntiedHours`: how long an untied gamertag lasts (0: always).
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
    no_store(json!({
        "name": a.registry().name_of_discord(&q.discord_id),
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
    match a.registry().delete_discord(&b.discord_id, &tied) {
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
    fn the_refusal_fits_a_mod() {
        let mut d = DiscordLinks {
            token: String::new(),
            invite_url: Some("https://discord.gg/abcdefgh".into()),
            min_account_age_days: 7,
            required: true,
            delete_untied_after_hours: 24,
            custom_message: None,
        };
        let m = d.required_message();
        assert!(m.contains("/link") && m.contains("https://discord.gg/abcdefgh") && m.len() < 200, "{m}");
        d.custom_message = Some("Press Start in #my-account".into());
        assert_eq!(d.required_message(), "Press Start in #my-account");
    }
}
