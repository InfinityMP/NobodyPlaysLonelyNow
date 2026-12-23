// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Players' profiles, for a signed-in player: the social half of a profile page (who they are, whether you're friends,
//! what they play, their friends). Signed in as for the friends API (`Authorization: Bearer <presence token>`, and
//! consent to the privacy policy when it is enforced).
//!
//! - `GET /players/me`, `GET /players/<gamertag>` (any case; `me` is always the one asking):
//!   `{"name", "avatarUrl", "relation": "owner"|"friend"|"member", "online", "playing", "friendsVisibility", "friends"}`.
//!   - `online` (bool) and `playing` (`{"game", "title", "inLobby": false, "kind", "kindName", "state", "stateName",
//!     "course"}`, the last five null here, or null) only for the owner and their friends; null for anyone else, as
//!     friends lists show presence to friends only.
//!   - `friends`: `[{"name", "avatarUrl"}]` (at most 200) when the owner's `friendsVisibility` lets the one asking see
//!     them ("everyone" and "members": any signed-in player; "me": the owner only), else null. The owner's own list
//!     also has each friend's `state` (playing|online|offline), `game` and `gameName`.
//!   - 404 `PROFILE_NOT_FOUND` for a gamertag that isn't registered or is banned.
//! - `PUT /players/me/friends-visibility {"friendsVisibility": "everyone"|"members"|"me"}`: who sees your friends list.
//!   Answers `{"friendsVisibility"}`; 400 `VISIBILITY_INVALID`.
//! - `PUT /players/me/name {"name"}`: rename your gamertag, once every 60 days (`GET /players/me` has `nextRenameAt`,
//!   unix seconds, null when a rename is allowed now). Answers `{"name", "previousName", "nextRenameAt"}`, and your
//!   sign-ins end: sign in again under the new name (device keys move with it). 429 `RENAME_TOO_SOON` (with
//!   `nextRenameAt`), 400 `NAME_INVALID`, 409 `NAME_REGISTERED` (also a name another account gave up in the last 60
//!   days), 403 `NAME_RESERVED`, `BANNED`. Old names stay in the account's history for moderators. 403 `DISCORD_ONLY`
//!   where that is done in the Discord server alone (`[discord] changes_in_discord_only`).
//!
//! A game signed in with a play key changes neither: 403 `KEY_LIMITED`.
//!
//! 401 `PRESENCE_NOT_FOUND` (sign in again), 429 with `Retry-After` ([`limits::PLAYERS_PER_TOKEN`],
//! [`limits::PLAYER_LOOKUPS_PER_NAME`], [`limits::SETTINGS_PER_TOKEN`]).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::http::{error, friends_answer, member, no_store, owner, registry_error, too_many, Accounts};
use crate::limits;
use crate::names;
use crate::presence::Who;
use crate::registry::FRIENDS_VISIBILITY;

/// The most friends a profile lists (the owner's own list: all of them).
pub const PROFILE_FRIENDS: usize = 200;

pub fn router(accounts: Accounts, prefix: &str) -> Router {
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route(&p("/players/me"), get(mine))
        .route(&p("/players/me/friends-visibility"), put(set_visibility))
        .route(&p("/players/me/name"), put(rename))
        .route(&p("/players/:name"), get(theirs))
        .with_state(accounts)
}

/// How the one asking stands to a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Owner,
    Friend,
    Member,
}

impl Relation {
    pub fn label(self) -> &'static str {
        match self {
            Relation::Owner => "owner",
            Relation::Friend => "friend",
            Relation::Member => "member",
        }
    }

    /// Whether this one sees a friends list its owner set to `visible`. "everyone" is for websites too (signed out);
    /// here everyone asking is signed in, so it and "members" read the same.
    pub fn sees_friends(self, visible: &str) -> bool {
        self == Relation::Owner || visible != "me"
    }
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "PROFILE_NOT_FOUND", "no such gamertag")
}

async fn mine(State(a): State<Accounts>, h: HeaderMap) -> Response {
    let (token, who) = match member(&a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("pget:{token}"), limits::PLAYERS_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    let name = who.name.clone();
    answer(&a, &who, &name)
}

async fn theirs(State(a): State<Accounts>, h: HeaderMap, Path(name): Path<String>) -> Response {
    let (token, who) = match member(&a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let now = a.now();
    {
        let mut l = a.limiter().lock().unwrap();
        if let Err(w) = l.take(&format!("pget:{token}"), limits::PLAYERS_PER_TOKEN, now) {
            return too_many(w);
        }
        if names::key(&name) != who.key {
            if let Err(w) = l.take(&format!("plook:{}", who.key), limits::PLAYER_LOOKUPS_PER_NAME, now) {
                return too_many(w);
            }
        }
    }
    answer(&a, &who, name.trim())
}

/// `name`'s profile as `me` sees it.
fn answer(a: &Accounts, me: &Who, name: &str) -> Response {
    let r = a.registry();
    if name.is_empty() || name.len() > 32 || !r.exists(name, a.now() / 1000) || r.banned_name(name) {
        return not_found();
    }
    let Some(spelling) = r.spelling(name) else { return not_found() };
    let key = names::key(&spelling);
    let relation = if key == me.key {
        Relation::Owner
    } else {
        match r.friend_lists(&me.name) {
            Ok(l) if l.friends.iter().any(|f| names::key(f) == key) => Relation::Friend,
            Ok(_) => Relation::Member,
            Err(e) => return registry_error(e),
        }
    };
    let visible = r.friends_visible(&spelling);
    let friends = if !relation.sees_friends(&visible) {
        Value::Null
    } else if relation == Relation::Owner {
        // The owner's own list: what the friends API shows them, each friend's state and game.
        match friends_answer(a, me) {
            Ok(v) => Value::Array(
                v["friends"]
                    .as_array()
                    .map(|l| {
                        l.iter()
                            .map(|f| {
                                json!({"name": f["name"], "avatarUrl": f.get("avatarUrl").cloned().unwrap_or(Value::Null),
                                    "state": f["state"], "game": f.get("game").cloned().unwrap_or(Value::Null),
                                    "gameName": f.get("gameName").cloned().unwrap_or(Value::Null)})
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            Err(r) => return r,
        }
    } else {
        match r.friend_lists(&spelling) {
            Ok(l) => Value::Array(
                l.friends
                    .iter()
                    .filter(|f| !r.banned_name(f))
                    .take(PROFILE_FRIENDS)
                    .map(|f| json!({"name": f, "avatarUrl": l.discord.get(f).map(|(id, av)| crate::discord::avatar_url(id, av.as_deref()))}))
                    .collect(),
            ),
            Err(e) => return registry_error(e),
        }
    };
    let (online, playing) = if relation == Relation::Member { (Value::Null, Value::Null) } else { presence_of(a, &spelling, &key) };
    let avatar = r.discord_avatar_of(&spelling).map(|(id, av)| crate::discord::avatar_url(&id, av.as_deref()));
    let mut body = json!({
        "name": spelling,
        "avatarUrl": avatar,
        "relation": relation.label(),
        "online": online,
        "playing": playing,
        "friendsVisibility": visible,
        "friends": friends,
    });
    if relation == Relation::Owner {
        body["nextRenameAt"] = json!(r.next_rename_at(&spelling, a.now() / 1000));
    }
    no_store(body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameBody {
    name: String,
}

/// The owner renames their gamertag ([`crate::registry::Registry::rename`]). Their sign-ins under the old name end:
/// the launcher signs in again under the new one (its device key moved with it).
async fn rename(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<RenameBody>) -> Response {
    let (token, who) = match owner(&a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(r) = a.changes_gate() {
        return r;
    }
    if let Err(r) = a.privacy_gate(&who.name) {
        return r;
    }
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("pset:{token}"), limits::SETTINGS_PER_TOKEN, now) {
        return too_many(w);
    }
    renamed(&a, &who.name, b.name.trim(), now)
}

/// `name` becomes `new`, asked by its player (here, or in the Discord server through the bot).
pub(crate) fn renamed(a: &Accounts, name: &str, new: &str, now: u64) -> Response {
    match a.registry().rename(name, new, now / 1000) {
        Ok((spelling, next)) => {
            a.seats().drop_name(name, now);
            a.presence().lock().unwrap().end_name(name);
            a.friends_changed();
            eprintln!("identity: {name} renamed to {spelling}");
            no_store(json!({"name": spelling, "previousName": name, "nextRenameAt": next}))
        }
        Err(e) => registry_error(e),
    }
}

/// Whether `name` is online and what they play, as their friends see it in the friends list.
fn presence_of(a: &Accounts, name: &str, key: &str) -> (Value, Value) {
    let now = a.now();
    let seat = a.seats().state_of(name);
    let p = a.presence().lock().unwrap();
    let online = seat.is_some() || p.online(key, now);
    let playing = match p.activity(key, now) {
        Some(act) => json!({"game": act.game, "title": a.game_name(&act.game), "inLobby": false, "kind": null, "kindName": null,
            "state": null, "stateName": null, "course": null}),
        None => Value::Null,
    };
    (json!(online), playing)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VisibilityBody {
    friends_visibility: String,
}

async fn set_visibility(State(a): State<Accounts>, h: HeaderMap, Json(b): Json<VisibilityBody>) -> Response {
    let (token, who) = match owner(&a, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(r) = a.privacy_gate(&who.name) {
        return r;
    }
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("pset:{token}"), limits::SETTINGS_PER_TOKEN, a.now()) {
        return too_many(w);
    }
    set_friends_visible(&a, &who.name, &b.friends_visibility)
}

/// Save who sees `name`'s friends list (the launcher's call and the website's, through `crate::web`).
pub(crate) fn set_friends_visible(a: &Accounts, name: &str, visible: &str) -> Response {
    if !FRIENDS_VISIBILITY.contains(&visible) {
        return error(StatusCode::BAD_REQUEST, "VISIBILITY_INVALID", "friendsVisibility is everyone, members or me");
    }
    match a.registry().set_friends_visible(name, visible) {
        Ok(()) => no_store(json!({"friendsVisibility": visible})),
        Err(e) => registry_error(e),
    }
}
