// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Who a caller is: user ids, the small per-user numbers the game needs, launcher names,
//! and the access tokens the lobby hands out.
//!
//! - A registered player signs in with a seat ticket (rust/ticket); their user id is
//!   `uuid5(URL, "<product id>-user/" + lower(name))`, the same on every server and restart. A game that keeps fewer
//!   characters of an id signs its players in under the start it keeps ([`crate::GameRules::user_id`]): the short form.
//! - Local development builds of the probe sign in with fixed test users
//!   `00000000-0000-4000-8000-0000000000NN` (only accepted when tickets are not required).
//! - Access tokens are HS256 JWTs `{sub: user resource, iss, aud, iat, exp}`. They are
//!   self-describing, so with a persistent secret a restarted lobby still knows which player
//!   a running game is (the game keeps its token for an hour).

use std::collections::{HashMap, HashSet};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

/// Prefix of the probe's local test users; the last 12 hex digits are the player number.
pub const LEGACY_USER: &str = "00000000-0000-4000-8000-";
/// The second local test user's sign-in token (probe slot 2), sent verbatim by the probe: an unsigned JWT
/// `{"sub":"<product id>-local-2","iss":"<product id>"}`.
pub fn second_local_token() -> String {
    let id = product::get().id;
    format!("eyJhbGciOiJub25lIn0.{}.", B64.encode(format!(r#"{{"sub":"{id}-local-2","iss":"{id}"}}"#)))
}
/// Default token lifetime advertised to the game (Duration in the Token message), and how long after its end a token
/// still proves its user.
/// 12 h (was 1 h): the game refreshes shortly before expiry (Auth RefreshToken), so a long
/// lifetime keeps most sessions from ever needing a refresh.
pub const TOKEN_TTL_SECS: u64 = 12 * 3600;
/// The issuer of the lobby's access tokens.
fn issuer() -> &'static str {
    product::get().id
}

/// Stable user id of a registered (PIN-proven) seat-ticket name.
pub fn ticket_user_id(name: &str) -> String {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{}-user/{}", product::get().id, name.to_lowercase()).as_bytes()).to_string()
}

/// Fewest characters of a seat-ticket id a short form keeps: its first four groups.
pub const SHORT_ID_MIN: usize = 24;
const NIL_UUID: &str = "00000000-0000-0000-0000-000000000000";

/// `id` filled up to a UUID's length (a short form's missing end reads as zeros).
pub fn padded(id: &str) -> String {
    format!("{id}{}", NIL_UUID.get(id.len()..).unwrap_or(""))
}

/// Whether `id` is the short form of a seat-ticket id: the start of a UUID, as a game that keeps fewer characters
/// of a user id knows its players.
pub fn is_short_id(id: &str) -> bool {
    (SHORT_ID_MIN..NIL_UUID.len()).contains(&id.len()) && id.is_ascii() && Uuid::parse_str(&padded(id)).is_ok()
}

/// A user id of ours: a UUID (seat ticket, local test user) or its short form.
pub fn is_user_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok() || is_short_id(id)
}

/// Whether two ids name one player, whichever form each is in.
pub fn same_user(a: &str, b: &str) -> bool {
    a == b || (is_short_id(a) && b.starts_with(a)) || (is_short_id(b) && a.starts_with(b))
}

/// Last path component: the user id of `tenants/<t>/users/<id>` or of a document name.
pub fn tail(resource: &str) -> &str {
    resource.rsplit('/').next().unwrap_or(resource)
}

/// Tenant part of a user resource (`tenants/<t>`).
pub fn tenant(user_resource: &str) -> &str {
    user_resource.split_once("/users/").map_or("tenants/current", |(t, _)| t)
}

/// Which service a token is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    Npln,
    Gamesync,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    iss: String,
    aud: Audience,
    iat: u64,
    exp: u64,
    /// The seat ticket's profile name of a ticket sign-in: a token without one was never proven by a ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// What the player is known by, when that isn't its name ([`crate::Known::key`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

/// What a valid token of ours says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    /// User resource.
    pub sub: String,
    pub aud: Audience,
    /// The seat ticket's profile name (ticket sign-ins only).
    pub name: Option<String>,
    /// What the player is known by, when that isn't its name.
    pub key: Option<String>,
}

/// Mints and checks the lobby's access tokens.
pub struct Tokens {
    secret: Vec<u8>,
    ttl: u64,
}

impl Tokens {
    /// `ttl`: how long a token lasts, in seconds.
    pub fn new(secret: Vec<u8>, ttl: u64) -> Self {
        Self { secret, ttl }
    }

    pub fn ttl(&self) -> u64 {
        self.ttl
    }

    fn mac(&self, input: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("hmac accepts any key");
        mac.update(input.as_bytes());
        B64.encode(mac.finalize().into_bytes())
    }

    pub fn mint(&self, user: &str, aud: Audience, now: u64) -> String {
        self.mint_named(user, None, None, aud, now)
    }

    /// A token that also carries the seat ticket's profile name, so a refresh (even after a restart) knows the
    /// player was proven by a ticket and under which name; `key` is what it is known by, when that isn't its name.
    pub fn mint_named(&self, user: &str, name: Option<&str>, key: Option<&str>, aud: Audience, now: u64) -> String {
        let header = B64.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let (name, key) = (name.map(str::to_owned), key.map(str::to_owned));
        let claims = Claims { sub: user.into(), iss: issuer().into(), aud, iat: now, exp: now + self.ttl, name, key };
        let payload = B64.encode(serde_json::to_vec(&claims).expect("claims serialize"));
        let input = format!("{header}.{payload}");
        let sig = self.mac(&input);
        format!("{input}.{sig}")
    }

    /// The user resource of a valid, unexpired token of ours (any audience). Only for a bearer that names who
    /// calls: never as proof for a new token ([`Tokens::verify`] with its audience).
    /// Expiry is checked with a grace of [`TOKEN_TTL_SECS`]: the game refreshes late after a long race.
    pub fn subject(&self, token: &str, now: u64) -> Option<String> {
        self.verify(token, now).map(|v| v.sub)
    }

    /// A valid, unexpired token of ours, with its audience and name.
    pub fn verify(&self, token: &str, now: u64) -> Option<Verified> {
        let (input, sig) = token.rsplit_once('.')?;
        let expected = self.mac(input);
        if !constant_time_eq(sig.as_bytes(), expected.as_bytes()) {
            return None;
        }
        let payload = input.split_once('.')?.1;
        let claims: Claims = serde_json::from_slice(&B64.decode(payload).ok()?).ok()?;
        (claims.iss == issuer() && claims.exp + TOKEN_TTL_SECS > now && claims.sub.contains("/users/"))
            .then_some(Verified { sub: claims.sub, aud: claims.aud, name: claims.name, key: claims.key })
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Small player numbers (`ussid`, `ucsid`, `upcsid`, the ids of a game's per-member documents)
/// and display names, per user id. Numbers are unique across all lobbies and kept for the
/// life of the process, so a player who rejoins keeps theirs.
#[derive(Default)]
pub struct Directory {
    numbers: HashMap<String, u32>,
    used: HashSet<u32>,
    next: u32,
    names: HashMap<String, String>,
    /// What players are known by, where that isn't their name.
    keys: HashMap<String, String>,
}

impl Directory {
    /// Number of a user id (or of a resource / document name ending in one).
    pub fn number(&mut self, user: &str) -> u32 {
        let id = tail(user);
        if let Some(n) = legacy_number(id) {
            self.used.insert(n);
            return n;
        }
        if let Some(&n) = self.numbers.get(id) {
            return n;
        }
        if !is_user_id(id) {
            return 1; // not a user id (matches the reference server's fallback)
        }
        loop {
            self.next += 1;
            if self.used.insert(self.next) {
                break;
            }
        }
        self.numbers.insert(id.to_owned(), self.next);
        self.next
    }

    pub fn set_name(&mut self, user: &str, name: &str) {
        self.names.insert(tail(user).to_owned(), name.to_owned());
    }

    /// Launcher name of a seat-ticket player.
    pub fn name(&self, user: &str) -> Option<&str> {
        self.names.get(tail(user)).map(String::as_str)
    }

    /// The player is known by `key` and not by its name ([`crate::Known`]).
    pub fn set_key(&mut self, user: &str, key: &str) {
        self.keys.insert(tail(user).to_owned(), key.to_owned());
    }

    /// The key a player was signed in with, when that isn't its name.
    pub fn own_key(&self, user: &str) -> Option<&str> {
        self.keys.get(tail(user)).map(String::as_str)
    }

    /// What the seat server, or the game's own program, knows this player by.
    pub fn key(&self, user: &str) -> Option<&str> {
        self.own_key(user).or_else(|| self.name(user))
    }
}

fn legacy_number(id: &str) -> Option<u32> {
    let rest = id.strip_prefix(LEGACY_USER)?;
    Some(u32::from_str_radix(rest, 16).ok().filter(|&n| n != 0).unwrap_or(1))
}

/// A local test user's id.
pub fn legacy_user(n: u32) -> String {
    format!("{LEGACY_USER}{n:012}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_ids_match_the_reference_server() {
        // python: str(uuid5(NAMESPACE_URL, "npln-user/" + "alex"))
        assert_eq!(ticket_user_id("Alex"), ticket_user_id("alex"));
        assert_eq!(ticket_user_id("alex"), Uuid::new_v5(&Uuid::NAMESPACE_URL, b"npln-user/alex").to_string());
    }

    #[test]
    fn short_ids_are_the_start_of_a_ticket_id_and_keep_their_player() {
        let full = ticket_user_id("Ana");
        let short = &full[..28];
        assert!(is_short_id(short) && !is_short_id(&full) && !is_short_id(&full[..23]) && !is_short_id("current"));
        assert!(is_user_id(short) && is_user_id(&full) && !is_user_id("current"));
        assert!(same_user(short, &full) && same_user(&full, short) && same_user(short, short));
        assert!(!same_user(short, &ticket_user_id("Bia")) && !same_user("3f1ae3c2", &full));
        assert_eq!(padded(short).len(), 36);
        let mut d = Directory::default();
        let (a, b) = (d.number(short), d.number(&ticket_user_id("Bia")[..28]));
        assert!(a != b && d.number(&format!("tenants/t/users/{short}")) == a);
    }

    #[test]
    fn the_second_local_token_is_an_unsigned_jwt_of_the_product() {
        assert_eq!(second_local_token(), "eyJhbGciOiJub25lIn0.eyJzdWIiOiJucGxuLWxvY2FsLTIiLCJpc3MiOiJucGxuIn0.");
    }

    #[test]
    fn tokens_roundtrip_and_reject_tampering() {
        let t = Tokens::new(b"secret".to_vec(), TOKEN_TTL_SECS);
        let tok = t.mint("tenants/x/users/abc", Audience::Npln, 1000);
        assert_eq!(t.subject(&tok, 1001).as_deref(), Some("tenants/x/users/abc"));
        assert_eq!(t.subject(&tok, 1000 + 3 * TOKEN_TTL_SECS), None);
        assert_eq!(Tokens::new(b"other".to_vec(), TOKEN_TTL_SECS).subject(&tok, 1001), None);
        let mut bad = tok.clone();
        bad.insert(40, 'A');
        assert_eq!(t.subject(&bad, 1001), None);
    }

    #[test]
    fn numbers_are_small_unique_and_skip_legacy() {
        let mut d = Directory::default();
        assert_eq!(d.number(&legacy_user(1)), 1);
        let a = ticket_user_id("ana");
        let b = ticket_user_id("bia");
        assert_eq!(d.number(&a), 2);
        assert_eq!(d.number(&format!("tenants/t/users/{b}")), 3);
        assert_eq!(d.number(&format!("docs/__pgn/All/__pus/{a}")), 2);
        assert_eq!(d.number(&legacy_user(2)), 2); // legacy keeps its own number
        assert_eq!(d.number("not-a-user"), 1);
    }
}
