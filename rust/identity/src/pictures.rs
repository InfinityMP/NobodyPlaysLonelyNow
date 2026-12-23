// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Players' pictures at addresses of our own. A picture on Discord's CDN has its owner's Discord id in the address, so
//! whoever sees the picture has the id. `GET /identity/v1/pictures/<32 hex>.png` serves the same picture and tells nothing:
//! the name is random, another one each time the picture changes, and it ends with the account or its tie to Discord.
//!
//! - A game that signed its player in as an app gets these alone.
//! - Everybody else gets Discord's address until `[discord] own_pictures` is set: games and launchers released before
//!   there were such addresses load a picture from Discord's CDN and nowhere else.
//! - The network's site gets both (`avatarUrl`, and `pictureUrl` for its pages).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use crate::http::{client_ip, error, too_many, Accounts};
use crate::limits;
use crate::presence::Who;

/// The largest picture taken from Discord: a 64-pixel PNG is about 8 KiB.
pub const MAX_BYTES: usize = 128 * 1024;
/// What all pictures held in memory take at most, how long one is held, and how long a failure is.
const HELD_BYTES: usize = 32 * 1024 * 1024;
const HELD_MS: u64 = 24 * 3_600_000;
const FAILED_MS: u64 = 5 * 60_000;
/// Pictures asked of Discord at once.
const AT_ONCE: usize = 8;

/// The picture of a gamertag's Discord account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face {
    pub discord: String,
    /// As the bot last sent it; `None`: Discord's default picture.
    pub avatar: Option<String>,
    /// Its name here.
    pub picture: Option<String>,
}

impl Face {
    /// Where it is on Discord's CDN.
    pub fn at_discord(&self) -> String {
        crate::discord::avatar_url(&self.discord, self.avatar.as_deref())
    }
}

/// Whose addresses an answer has.
#[derive(Clone, Copy, PartialEq)]
pub enum Faces {
    Discord,
    Own,
    /// For the network's site.
    Both,
}

struct Held {
    at: u64,
    /// `None`: Discord gave none.
    bytes: Option<Bytes>,
}

/// The pictures held in memory, by their name here.
pub struct Pictures {
    held: Mutex<HashMap<String, Held>>,
    asking: tokio::sync::Semaphore,
}

impl Default for Pictures {
    fn default() -> Self {
        Self { held: Mutex::default(), asking: tokio::sync::Semaphore::new(AT_ONCE) }
    }
}

impl Pictures {
    fn get(&self, name: &str, now: u64) -> Option<Option<Bytes>> {
        let held = self.held.lock().unwrap();
        held.get(name).filter(|h| now.saturating_sub(h.at) < if h.bytes.is_some() { HELD_MS } else { FAILED_MS }).map(|h| h.bytes.clone())
    }

    fn put(&self, name: &str, bytes: Option<Bytes>, now: u64) {
        let mut held = self.held.lock().unwrap();
        held.insert(name.into(), Held { at: now, bytes });
        // A failure takes room too: its name and what surrounds it.
        let size = |h: &Held| h.bytes.as_ref().map_or(0, Bytes::len) + 256;
        let mut all: usize = held.values().map(size).sum();
        if all <= HELD_BYTES {
            return;
        }
        let mut oldest: Vec<(u64, String)> = held.iter().map(|(k, h)| (h.at, k.clone())).collect();
        oldest.sort();
        for (_, k) in oldest {
            if all <= HELD_BYTES / 4 * 3 {
                break;
            }
            all -= held.remove(&k).as_ref().map_or(0, size);
        }
    }
}

impl Accounts {
    /// Whose addresses `who` gets.
    pub(crate) fn faces_for(&self, who: &Who) -> Faces {
        if self.own_pictures() || self.registry().app_of_cred(&who.name, &who.pin_hash).is_some() {
            Faces::Own
        } else {
            Faces::Discord
        }
    }

    /// `[discord] own_pictures`: nobody is told Discord's address any more.
    fn own_pictures(&self) -> bool {
        self.discord().is_some_and(|d| d.own_pictures)
    }

    /// A picture's address here. `None` without a sign-in with Discord to fetch it by, and then there are no apps either.
    pub(crate) fn picture_url(&self, face: &Face) -> Option<String> {
        Some(format!("{}{}/pictures/{}.png", self.oauth()?.base(), crate::provider::PREFIX, face.picture.as_deref()?))
    }

    /// The address of `face` for whoever gets `faces`.
    pub(crate) fn face_url(&self, face: &Face, faces: Faces) -> Option<String> {
        if faces == Faces::Own || self.own_pictures() { self.picture_url(face) } else { Some(face.at_discord()) }
    }

    /// The same for whoever just signed in with Discord in a game from before apps. `name`: their gamertag, once they have one.
    pub(crate) fn face_signed_in(&self, user: &crate::oauth::DiscordUser, name: Option<&str>) -> Option<String> {
        if self.own_pictures() { self.picture_url(&self.registry().face_of(name?)?) } else { Some(crate::discord::avatar_url(&user.id, user.avatar.as_deref())) }
    }

    /// Writes `face` into an object of an answer: `avatarUrl`, and `pictureUrl` for the site; null for none.
    pub(crate) fn show_face(&self, v: &mut Value, face: Option<&Face>, faces: Faces) {
        v["avatarUrl"] = json!(face.and_then(|f| self.face_url(f, faces)));
        if faces == Faces::Both {
            v["pictureUrl"] = json!(face.and_then(|f| self.picture_url(f)));
        }
    }
}

pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.oauth().is_none() {
        return Router::new();
    }
    Router::new().route(&format!("{prefix}/pictures/:file"), get(picture)).with_state(accounts)
}

/// A player's picture. No sign-in: a page or a game shows it by its address alone.
async fn picture(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Path(file): Path<String>) -> Response {
    let now = a.now();
    let site = a.apps().is_some_and(|x| crate::discord::sent(&h, &x.token)); // it counts its visitors itself
    if !site {
        if let Err(w) = a.limiter().lock().unwrap().take(&format!("picture:{}", client_ip(peer, &h)), limits::PICTURES_PER_IP, now) {
            return too_many(w);
        }
    }
    let none = || error(StatusCode::NOT_FOUND, "PICTURE_NOT_FOUND", "no such picture");
    let Some(name) = file.strip_suffix(".png").filter(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit())) else { return none() };
    // Asked each time, so that a picture ends with its account.
    let (Some(face), Some(o)) = (a.registry().face_of_picture(name), a.oauth()) else { return none() };
    let pictures = a.pictures().clone();
    let mut got = pictures.get(name, now);
    if got.is_none() {
        let Ok(_one) = pictures.asking.acquire().await else { return none() };
        got = pictures.get(name, now); // somebody else may have asked meanwhile
        if got.is_none() {
            let bytes = match o.api.picture(&face.at_discord()).await {
                Ok(b) if b.len() <= MAX_BYTES && b.starts_with(b"\x89PNG\r\n\x1a\n") => Some(Bytes::from(b)),
                Ok(_) => None,
                Err(e) => {
                    eprintln!("identity: a player's picture: {e}"); // never its address: it holds an id
                    None
                }
            };
            pictures.put(name, bytes.clone(), now);
            got = Some(bytes);
        }
    }
    let Some(Some(bytes)) = got else { return none() };
    let headers = [
        (header::CONTENT_TYPE, "image/png"),
        (header::CACHE_CONTROL, "private, max-age=86400"), // no cache in between keeps one of an account that is gone
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
    ];
    (headers, bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_held_has_an_end() {
        let p = Pictures::default();
        p.put("a", Some(Bytes::from(vec![1; 10])), 0);
        p.put("b", None, 0);
        assert!(p.get("a", HELD_MS - 1).unwrap().is_some() && p.get("a", HELD_MS).is_none());
        assert!(p.get("b", FAILED_MS - 1) == Some(None) && p.get("b", FAILED_MS).is_none());
        // Full: the oldest go first.
        let big = Bytes::from(vec![0; MAX_BYTES]);
        for n in 0..HELD_BYTES / MAX_BYTES + 1 {
            p.put(&format!("p{n}"), Some(big.clone()), 10 + n as u64);
        }
        let held = p.held.lock().unwrap();
        assert!(held.values().map(|h| h.bytes.as_ref().map_or(0, Bytes::len)).sum::<usize>() <= HELD_BYTES);
        assert!(!held.contains_key("a") && !held.contains_key("p0") && held.contains_key(&format!("p{}", HELD_BYTES / MAX_BYTES)));
    }
}