// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Remote identity: a game server whose players' accounts live at an Identity Provider (docs/remote-identity.md).
//!
//! - Taking a seat: the launcher brings an identity token addressed to this server's public endpoint; the server
//!   checks it as Infinity's SDK does, with the Identity Provider's keys, fetched at start and again when a token names an
//!   unknown key. Checking a token never calls the Identity Provider.
//! - Friends in the lobby: the server reads the player's friend names with that token, at the seat and when a
//!   heartbeat brings a fresh token.
//! - Released launchers still send a name and PIN: the server signs them in at the Identity Provider for a token,
//!   and forwards their account calls there ([`forward`]).

use std::sync::Mutex;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, OriginalUri, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use identity::http::{client_ip, error};
use infinity::token::{Bad, Keyring, Player};
use serde_json::{json, Value};

/// How long a call to the Identity Provider may take (a friends long poll waits up to 25 s).
const TIMEOUT: Duration = Duration::from_secs(10);
const FORWARD_TIMEOUT: Duration = Duration::from_secs(40);
/// Keys are fetched again at most this often for a token with an unknown key.
const REFRESH_MS: u64 = 30_000;
/// The Identity Provider's prefix.
const ID_PREFIX: &str = "/identity/v1";

/// The Identity Provider's privacy policy, as its status gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdPrivacy {
    pub version: String,
    pub enforced: bool,
}

/// What the player of `token` plays on ([`crate::roster::platform`]), as the software that asked the Identity Provider for it said of
/// itself. For a token that [`Remote::check`] took: this reads it and checks nothing. (The SDK's [`Player`] doesn't have it.)
pub fn plays_on(token: &str) -> Option<&'static str> {
    let claims: Value = serde_json::from_slice(&B64.decode(token.split('.').nth(1)?).ok()?).ok()?;
    crate::roster::platform(claims["platform"].as_str()?)
}

struct Known {
    /// The Identity Provider's keys, once for each URL it may sign as.
    rings: Vec<Keyring>,
    privacy: Option<IdPrivacy>,
    /// When keys were last fetched (ms), whatever came of it.
    fetched_at: Option<u64>,
}

impl Known {
    /// Whose token this is, or was: `now` (ms) when it also has to be good. Of several reasons against it, the nearest to a good one.
    fn read<'a>(&mut self, token: &str, auds: impl Iterator<Item = &'a str> + Clone, now: Option<u64>) -> Result<Player, Bad> {
        let near = |b: &Bad| [Bad::Invalid, Bad::UnknownKey, Bad::OtherPlace, Bad::Expired].iter().position(|x| x == b);
        let mut why = Bad::Invalid;
        for ring in &mut self.rings {
            for aud in auds.clone() {
                // Tokens name the game by either of its ids, or by the one the Identity Provider keeps it under.
                for game in [product::get().game, product::get().id] {
                    let r = match now {
                        Some(ms) => ring.check(token, aud, game, ms / 1000),
                        None => ring.signed(token, aud, game),
                    };
                    match r {
                        Ok(p) => return Ok(p),
                        Err(b) if near(&b) > near(&why) => why = b,
                        Err(_) => {}
                    }
                }
            }
        }
        Err(why)
    }
}

/// Why a token is not taken, for the player.
pub fn why(b: Bad) -> &'static str {
    match b {
        Bad::Invalid => "not an identity token of this server's Identity Provider",
        Bad::UnknownKey => "identity token signed with an unknown key",
        Bad::OtherPlace => "identity token for another server or game",
        Bad::Expired => "identity token expired, or not good yet",
    }
}

/// The Identity Provider this server trusts.
pub struct Remote {
    /// Its public URL: the issuer its tokens name.
    url: String,
    /// Where this server calls it (`internal_url`, else `url`).
    base: String,
    /// This server's public seat endpoint: what tokens for it are addressed to.
    aud: String,
    /// Its other addresses, whose tokens it takes too (`[identity] also_accept`).
    also: Vec<String>,
    /// The Identity Provider's other public URLs, whose tokens it takes too (`[identity] also_issuer`).
    also_iss: Vec<String>,
    http: reqwest::Client,
    known: Mutex<Known>,
}

/// Why a seat could not be had through the Identity Provider: an answer to relay as is.
pub type Refusal = Response;

/// The Identity Provider's answer to a seat check, by index in the tokens sent.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SeatsCheck {
    /// Players who no longer play, and why (`BANNED`, `PROFILE_NOT_FOUND`, `DISCORD_REQUIRED`, ...).
    pub gone: Vec<(usize, String)>,
    /// Tokens it could not read (another key, no account id): nothing is known of those players.
    pub unread: Vec<usize>,
}

/// Why a seat check could not be had: either way, nobody's seat ends.
#[derive(Debug, PartialEq, Eq)]
pub enum SeatsCheckError {
    /// The Identity Provider has no seat check (older than it).
    Unsupported,
    Failed(String),
}

impl Remote {
    pub fn new(url: &str, internal_url: &str, aud: &str) -> Self {
        let base = if internal_url.is_empty() { url } else { internal_url };
        let http = reqwest::Client::builder()
            .user_agent(format!("{}-seat/{}", product::get().id, product::get().version))
            .build()
            .unwrap_or_default();
        Self {
            url: url.to_string(),
            base: base.to_string(),
            aud: aud.to_string(),
            also: Vec::new(),
            also_iss: Vec::new(),
            http,
            known: Mutex::new(Known { rings: vec![Keyring::new(url)], privacy: None, fetched_at: None }),
        }
    }

    /// Take tokens addressed to these addresses of this server too. Its own stays the one it lists and asks tokens for.
    pub fn also_accept(mut self, also: &[String]) -> Self {
        self.also = also.iter().filter(|a| **a != self.aud).cloned().collect();
        self
    }

    /// Take tokens whose issuer is one of these other URLs of the same Identity Provider: the one it had before it moved,
    /// or the one it moves to. Either way the Identity Provider may sign as `url` or as one of these.
    pub fn also_issuer(mut self, also: &[String]) -> Self {
        self.also_iss = also.iter().filter(|a| **a != self.url).cloned().collect();
        self.known.lock().unwrap().rings = self.empty_rings();
        self
    }

    fn empty_rings(&self) -> Vec<Keyring> {
        std::iter::once(&self.url).chain(&self.also_iss).map(|url| Keyring::new(url)).collect()
    }

    /// The Identity Provider's other public URLs whose tokens it takes.
    pub fn also_issuers(&self) -> &[String] {
        &self.also_iss
    }

    /// The Identity Provider's public URL (what `/seat/v1/status` and the announcement name).
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn audience(&self) -> &str {
        &self.aud
    }

    /// The other addresses whose tokens it takes.
    pub fn also_accepted(&self) -> &[String] {
        &self.also
    }

    /// Which of this server's addresses `token` is for, however old it is; its endpoint when that can't be told.
    pub fn addressed_to(&self, token: &str) -> &str {
        if self.also.is_empty() {
            return &self.aud;
        }
        let mut known = self.known.lock().unwrap();
        self.also.iter().find(|a| known.read(token, std::iter::once(a.as_str()), None).is_ok()).unwrap_or(&self.aud)
    }

    /// A token made for another game takes no seat here, even when it was addressed to this server.
    fn verify(&self, token: &str, now: u64) -> Result<Player, Bad> {
        let auds = std::iter::once(&self.aud).chain(&self.also).map(String::as_str);
        self.known.lock().unwrap().read(token, auds, Some(now))
    }

    /// The Identity Provider's privacy policy, once it was read.
    pub fn privacy(&self) -> Option<IdPrivacy> {
        self.known.lock().unwrap().privacy.clone()
    }

    /// Fetch the keys (and the privacy policy) now. A wrong issuer is an error: this is not the Identity Provider
    /// the config names.
    pub async fn refresh(&self, now: u64) -> Result<(), String> {
        self.known.lock().unwrap().fetched_at = Some(now);
        let keys: Value = self.get_json(&format!("{}{ID_PREFIX}/keys", self.base)).await?;
        let signs_as = keys["issuer"].as_str().unwrap_or_default();
        if signs_as != self.url && !self.also_iss.iter().any(|a| a == signs_as) {
            return Err(format!("the Identity Provider at {} signs as {}, not {}", self.base, keys["issuer"], self.url));
        }
        let mut rings = self.empty_rings();
        if !rings.iter_mut().all(|r| r.fill(&keys)) {
            return Err(format!("the Identity Provider at {} gave no key that can be read", self.base));
        }
        let privacy = match self.get_json(&format!("{}{ID_PREFIX}/status", self.base)).await {
            Ok(s) => s["privacy"]["version"].as_str().map(|version| IdPrivacy {
                version: version.to_string(),
                enforced: s["privacy"]["enforced"].as_bool().unwrap_or(false),
            }),
            Err(_) => None,
        };
        let mut k = self.known.lock().unwrap();
        k.rings = rings;
        if privacy.is_some() {
            k.privacy = privacy;
        }
        Ok(())
    }

    async fn get_json(&self, url: &str) -> Result<Value, String> {
        let r = self.http.get(url).timeout(TIMEOUT).send().await.map_err(|e| format!("{url}: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("{url}: HTTP {}", r.status().as_u16()));
        }
        r.json().await.map_err(|e| format!("{url}: {e}"))
    }

    /// The player of a token addressed to this server. A token signed by a key not known yet fetches the keys again
    /// (at most every 30 s).
    pub async fn check(&self, token: &str, now: u64) -> Result<Player, Bad> {
        let first = self.verify(token, now);
        if first != Err(Bad::UnknownKey) {
            return first;
        }
        let due = self.known.lock().unwrap().fetched_at.is_none_or(|at| now.saturating_sub(at) >= REFRESH_MS);
        if due {
            if let Err(e) = self.refresh(now).await {
                eprintln!("seat: identity keys: {e}");
            }
        }
        self.verify(token, now)
    }

    /// The token's player's friends, by name.
    pub async fn friend_names(&self, token: &str) -> Result<Vec<String>, String> {
        let url = format!("{}{ID_PREFIX}/friends/names", self.base);
        let r = self.http.get(&url).bearer_auth(token).timeout(TIMEOUT).send().await.map_err(|e| format!("{url}: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("{url}: HTTP {}", r.status().as_u16()));
        }
        let v: Value = r.json().await.map_err(|e| format!("{url}: {e}"))?;
        Ok(v["friends"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect())
    }

    /// Which of these identity tokens' players no longer play (`POST /identity/v1/seats/check`). At most
    /// `identity::provider::MAX_SEAT_CHECK` tokens, all for the same address `aud` of this server
    /// ([`Self::addressed_to`]): the Identity Provider reads no others.
    pub async fn seats_check(&self, aud: &str, tokens: &[String]) -> Result<SeatsCheck, SeatsCheckError> {
        let url = format!("{}{ID_PREFIX}/seats/check", self.base);
        let r = self
            .http
            .post(&url)
            .json(&json!({"aud": aud, "tokens": tokens}))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|e| SeatsCheckError::Failed(format!("{url}: {e}")))?;
        match r.status().as_u16() {
            200 => {}
            404 | 405 => return Err(SeatsCheckError::Unsupported),
            s => return Err(SeatsCheckError::Failed(format!("{url}: HTTP {s}"))),
        }
        let v: Value = r.json().await.map_err(|e| SeatsCheckError::Failed(format!("{url}: {e}")))?;
        let gone = v["gone"].as_array().ok_or_else(|| SeatsCheckError::Failed(format!("{url}: no gone list")))?;
        let index = |i: &Value| i.as_u64().map(|i| i as usize).filter(|i| *i < tokens.len());
        Ok(SeatsCheck {
            gone: gone.iter().filter_map(|g| Some((index(&g["index"])?, g["reason"].as_str().unwrap_or("GONE").to_string()))).collect(),
            unread: v["unread"].as_array().into_iter().flatten().filter_map(index).collect(),
        })
    }

    /// A released launcher's name and PIN: sign in at the Identity Provider (as the player's address `ip`), take a
    /// token for this server, and end that sign-in. The Identity Provider's refusal (wrong PIN, banned, rate limit,
    /// consent) is relayed as it answered.
    #[allow(clippy::result_large_err)]
    pub async fn sign_in(&self, name: &str, pin: &str, ip: &str) -> Result<String, Refusal> {
        let presence = format!("{}{ID_PREFIX}/presence", self.base);
        let r = self
            .http
            .post(&presence)
            .header("cf-connecting-ip", ip)
            .json(&json!({"name": name, "pin": pin}))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(unreachable)?;
        let signed_in = relay_unless_ok(r).await?;
        let Some(session) = signed_in["token"].as_str() else { return Err(unreachable("no presence token")) };
        let r = self
            .http
            .post(format!("{}{ID_PREFIX}/tokens", self.base))
            .header("cf-connecting-ip", ip)
            .bearer_auth(session)
            .json(&json!({"aud": self.aud}))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(unreachable);
        // The launcher has its own sign-in for friends: this one was only for the token.
        let end = self.http.delete(&presence).bearer_auth(session).timeout(TIMEOUT).send();
        let _ = end.await;
        let token = relay_unless_ok(r?).await?;
        token["token"].as_str().map(String::from).ok_or_else(|| unreachable("no identity token"))
    }
}

fn unreachable(e: impl std::fmt::Display) -> Response {
    eprintln!("seat: identity provider: {e}");
    error(StatusCode::SERVICE_UNAVAILABLE, "IDENTITY_UNAVAILABLE", "the server's Identity Provider can't be reached; try again")
}

/// The JSON of a 2xx answer, or the answer itself to relay.
#[allow(clippy::result_large_err)]
async fn relay_unless_ok(r: reqwest::Response) -> Result<Value, Response> {
    if r.status().is_success() {
        return r.json().await.map_err(unreachable);
    }
    Err(relay(r).await)
}

/// The Identity Provider's answer, as this server's.
async fn relay(r: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL, header::ETAG, header::RETRY_AFTER] {
        if let Some(v) = r.headers().get(name.as_str()).and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok()) {
            headers.insert(name, v);
        }
    }
    let body = r.bytes().await.unwrap_or_default();
    let mut out = (status, body).into_response();
    out.headers_mut().extend(headers);
    out
}

/// A released launcher's account call (profiles, sign-in, consent, friends, invitations, reports), sent on to the
/// Identity Provider with the player's address, and its answer relayed. `/seat/v1/<path>` becomes
/// `/identity/v1/<path>`; `/privacy` stays.
pub async fn forward(
    State(remote): State<std::sync::Arc<Remote>>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    let to = match path.strip_prefix(crate::http::PREFIX) {
        Some(rest) => format!("{ID_PREFIX}{rest}"),
        None => path.to_string(),
    };
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let Ok(m) = reqwest::Method::from_bytes(method.as_str().as_bytes()) else {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    };
    let mut req = remote
        .http
        .request(m, format!("{}{to}{query}", remote.base))
        .header("cf-connecting-ip", client_ip(peer, &h))
        .timeout(FORWARD_TIMEOUT);
    for name in [header::AUTHORIZATION, header::CONTENT_TYPE, header::IF_NONE_MATCH] {
        if let Some(v) = h.get(&name) {
            req = req.header(name.as_str(), v.as_bytes());
        }
    }
    let r = match req.body(body.to_vec()).send().await {
        Ok(r) => r,
        Err(e) => return unreachable(e),
    };
    let mut out = relay(r).await;
    // Pages read the policy and the status from anywhere.
    if path == "/privacy" {
        out.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        out.headers_mut().insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("ETag"));
    }
    out
}
