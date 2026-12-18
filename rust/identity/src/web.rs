// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The Infinity portal's calls (infinity.anarqz.dev): a player signed in there with Discord sees and manages their
//! friends, and anyone sees a gamertag's public profile. The portal calls these from its own server, never a browser,
//! with the Discord bot's link token (`Authorization: Bearer <token>`), as the bot does; none exist without `[discord]`.
//!
//! - `GET /identity/v1/web/profile?name=`: `{"name", "avatarUrl", "friendsVisibility", "friends": [{"name", "avatarUrl"}]}`,
//!   no states.
//!   404 `PROFILE_NOT_FOUND` for a gamertag that isn't registered or is banned.
//! - `GET /identity/v1/web/friends?discordId=`: the friends answer the mods get (states, games, requests both ways) for
//!   the gamertag tied to that Discord account, plus `"name"`. 404 `PROFILE_NOT_FOUND` when none is tied.
//! - `POST /identity/v1/web/friends {"discordId", "name"}`: ask `name` (or accept, if they asked first).
//! - `POST /identity/v1/web/friends/accept {"discordId", "name"}` and `.../friends/remove {"discordId", "name"}`.
//! - `POST /identity/v1/web/friends-visibility {"discordId", "friendsVisibility"}`: who sees that player's friends list
//!   (`crate::players`); `/web/profile` answers it as `"friendsVisibility"`, and the portal shows the list by it.
//!
//! The same limits as a mod's friends calls, per gamertag; consent to the privacy policy as for them (removing needs none).

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::discord::{avatar_url, discord_id, the_bot};
use crate::http::{error, friends_answer, no_store, registry_error, too_many, Accounts};
use crate::limits;
use crate::presence::Who;
use crate::registry::{RegistryError, Requested};

/// The most friends a public profile lists.
const PROFILE_FRIENDS: usize = crate::players::PROFILE_FRIENDS;

pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.discord().is_none() {
        return Router::new();
    }
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route(&p("/web/profile"), get(profile))
        .route(&p("/web/friends"), get(friends).post(request))
        .route(&p("/web/friends/accept"), post(accept))
        .route(&p("/web/friends/remove"), post(remove))
        .route(&p("/web/friends-visibility"), post(visibility))
        .with_state(accounts)
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "no such gamertag")
}

#[derive(Deserialize)]
struct NameQuery {
    name: String,
}

async fn profile(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<NameQuery>) -> Response {
    if let Err(r) = the_bot(&a, &h) {
        return r;
    }
    let name = q.name.trim();
    if name.is_empty() || name.len() > 32 || !a.registry().exists(name, a.now() / 1000) || a.registry().banned_name(name) {
        return not_found();
    }
    let Some(spelling) = a.registry().spelling(name) else { return not_found() };
    let lists = match a.registry().friend_lists(&spelling) {
        Ok(l) => l,
        Err(e) => return registry_error(e),
    };
    let friends: Vec<_> = lists
        .friends
        .iter()
        .filter(|f| !a.registry().banned_name(f))
        .take(PROFILE_FRIENDS)
        .map(|f| json!({"name": f, "avatarUrl": lists.discord.get(f).map(|(id, av)| avatar_url(id, av.as_deref()))}))
        .collect();
    let avatar = a.registry().discord_avatar_of(&spelling).map(|(id, av)| avatar_url(&id, av.as_deref()));
    let visible = a.registry().friends_visible(&spelling);
    no_store(json!({"name": spelling, "avatarUrl": avatar, "friendsVisibility": visible, "friends": friends}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscordQuery {
    discord_id: String,
}

/// The gamertag tied to a Discord account, as a mod's sign-in would be: not banned, the account not banned.
#[allow(clippy::result_large_err)]
fn tied(a: &Accounts, h: &HeaderMap, discord: &str) -> Result<Who, Response> {
    the_bot(a, h)?;
    discord_id(discord)?;
    if a.registry().banned_discord(discord) {
        return Err(registry_error(RegistryError::Banned));
    }
    let name = a.registry().name_of_discord(discord).ok_or_else(|| error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "this Discord account has no gamertag tied"))?;
    if a.registry().banned_name(&name) {
        return Err(registry_error(RegistryError::Banned));
    }
    Ok(Who { key: crate::names::key(&name), name, pin_hash: String::new() })
}

async fn friends(State(a): State<Accounts>, h: HeaderMap, Query(q): Query<DiscordQuery>) -> Response {
    let who = match tied(&a, &h, &q.discord_id) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("webfget:{}", who.key), limits::FRIENDS_GET_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    match friends_answer(&a, &who) {
        Ok(mut answer) => {
            answer["name"] = json!(who.name);
            no_store(answer)
        }
        Err(r) => r,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FriendBody {
    discord_id: String,
    name: String,
}

async fn request(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<FriendBody>) -> Response {
    let who = match tied(&a, &h, &b.discord_id) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if let Err(r) = a.privacy_gate(&who.name) {
        return r;
    }
    let now = a.now();
    let add_key = format!("fadd:{}", who.key);
    {
        let mut l = a.limiter().lock().unwrap();
        let wait = l.wait_ms(&add_key, limits::FRIEND_ADD_PER_NAME, now);
        if wait > 0 {
            return too_many(wait);
        }
        if let Err(w) = l.take(&format!("ftry:{}", who.key), limits::FRIEND_TRY_PER_NAME, now) {
            return too_many(w);
        }
    }
    match a.registry().request_friend(&who.name, b.name.trim(), now / 1000) {
        Ok((outcome, name)) => {
            a.limiter().lock().unwrap().record(&add_key, limits::FRIEND_ADD_PER_NAME, now);
            a.friends_changed();
            let state = match outcome {
                Requested::Pending => "pending",
                Requested::Accepted => "accepted",
            };
            no_store(json!({"name": name, "state": state}))
        }
        Err(e) => registry_error(e),
    }
}

async fn accept(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<FriendBody>) -> Response {
    let who = match tied(&a, &h, &b.discord_id) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if let Err(r) = a.privacy_gate(&who.name) {
        return r;
    }
    act(&a, &who, |a| a.registry().accept_friend(&who.name, b.name.trim(), a.now() / 1000))
}

async fn remove(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<FriendBody>) -> Response {
    let who = match tied(&a, &h, &b.discord_id) {
        Ok(w) => w,
        Err(r) => return r,
    };
    act(&a, &who, |a| a.registry().remove_friend(&who.name, b.name.trim()))
}

fn act(a: &Accounts, who: &Who, f: impl FnOnce(&Accounts) -> Result<(), RegistryError>) -> Response {
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("fact:{}", who.key), limits::FRIEND_ACT_PER_NAME, a.now()) {
        return too_many(w);
    }
    match f(a) {
        Ok(()) => {
            a.friends_changed();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => registry_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VisibilityBody {
    discord_id: String,
    friends_visibility: String,
}

async fn visibility(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<VisibilityBody>) -> Response {
    let who = match tied(&a, &h, &b.discord_id) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("pset:web:{}", who.key), limits::SETTINGS_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    crate::players::set_friends_visible(&a, &who.name, &b.friends_visibility)
}