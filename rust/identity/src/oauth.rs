// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Sign in with Discord (`[discord] oauth_client_id`): a player makes or recovers their gamertag with one Discord
//! login, typing no PIN. The gamertag still has a PIN (the server makes it): the game keeps it as its device key and
//! signs in with it as before, so seats, lobbies, friends and voice see no difference.
//!
//! ```text
//! game                                    Identity Provider                           browser / Discord
//!  POST /identity/v1/discord/oauth/begin  -> code K7Q2M9XD, pollToken (10 min)
//!  shows the code, a QR code of the url, opens the url
//!                                         GET /link?code=K7Q2M9XD  ------------------> Discord's authorize
//!                                         GET /discord/callback?code&state <---------- (identify guilds.join)
//!                                           exchange the code, read the user
//!                                           page: "Sign in as @them on the game showing K7Q2-M9XD?"
//!                                         POST /discord/confirm
//!                                           join the Discord server (the Login app's bot), then:
//!                                           a gamertag tied to them: a device key for this device (others stay)
//!                                           none: "choose", with a suggested gamertag
//!  POST .../oauth/poll {pollToken}        -> waiting | confirming | choose | done {name, deviceKey} | failed
//!  POST .../oauth/finish {pollToken, name} -> done {name, pin}: the gamertag made, tied to that Discord account
//! ```
//!
//! The confirmation page is the guard against a sent link: whoever completes a login gives the game that began it
//! their gamertag, so the page names both the Discord account and the code the game shows, and is a POST with a
//! single-use token. The codes last 10 minutes and are single use; nothing of Discord is kept past the request (the
//! access token is used for the user and the join, then dropped; no refresh token).
//!
//! The rules of `/link` and `/register` hold: the account's age, its ban, one gamertag per Discord account, the wait
//! after a delete or untie.
//!
//! Link Discord: a gamertag made with a PIN (where Discord sign-in isn't the only way) is tied to a Discord account the
//! same way. `begin {"mode": "link", "name", "pin"}` proves the gamertag first (a wrong PIN is refused there, counted as
//! a sign-in counts it); the page says "Link <gamertag> to @them"; confirmed, the gamertag is tied, and the poll says
//! `done {"name", "linked": true}` (the game keeps its PIN, a hidden key from then on). A Discord account that has a
//! gamertag already ties no other: `failed {"code": "DISCORD_HAS_GAMERTAG", "gamertag"}`, and nothing changes.
//!
//! An app (`[apps]`, [`crate::apps`]) begins with its key, `begin {"device", "appKey"}`, and its player is asked on the
//! network's site instead: the url is `{site}/authorize?code=`, and [`crate::site`] settles it. Such a sign-in never gives
//! the player's own key away: `done {"name", "playKey"}`, a key that plays that app's game alone.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rand::Rng;
use serde::Deserialize;
use serde_json::json;

use crate::http::{client_ip, error, no_store, registry_error, too_many, Accounts};
use crate::{discord, limits, names};

/// How long a sign-in lasts from its start (ms).
pub const FLOW_MS: u64 = 10 * 60_000;
/// Sign-ins held at once (a flood of starts ends here, not in memory).
pub const MAX_FLOWS: usize = 4096;
/// The short code's letters: no 0/O, 1/I/L.
const CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
const CODE_LEN: usize = 8;

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A Discord user, as `users/@me` gives it.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DiscordUser {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
}

impl DiscordUser {
    /// The name people see: the display name, else the username.
    pub fn shown(&self) -> &str {
        self.global_name.as_deref().filter(|g| !g.trim().is_empty()).unwrap_or(&self.username)
    }
}

/// What the Identity Provider asks Discord. [`RealDiscord`] in service; tests give their own.
pub trait DiscordApi: Send + Sync + 'static {
    /// The user's access token for an authorization code.
    fn exchange(&self, code: &str, redirect_uri: &str) -> BoxFut<Result<String, String>>;
    /// The user the token is for.
    fn me(&self, access_token: &str) -> BoxFut<Result<DiscordUser, String>>;
    /// The user into the guild (guilds.join), with these roles: a new member gets them with the join, one already
    /// there gets them one by one. Err: a sentence for the log.
    fn join(&self, guild: &str, user: &str, access_token: &str, roles: &[String]) -> BoxFut<Result<(), String>>;
    /// The user an access token of this very application is for: proof that they signed in with it, as a token of some
    /// other application isn't.
    fn whose(&self, access_token: &str) -> BoxFut<Result<DiscordUser, String>> {
        self.me(access_token)
    }
    /// The roles a user has in the guild, asked as the bot; none for who isn't in it.
    fn roles(&self, _guild: &str, _user: &str) -> BoxFut<Result<Vec<String>, String>> {
        Box::pin(async { Err("this Discord tells no roles".into()) })
    }
    /// The bytes of a picture at an address of Discord's CDN. Err: a sentence for the log, without the address.
    fn picture(&self, _url: &str) -> BoxFut<Result<Vec<u8>, String>> {
        Box::pin(async { Err("this Discord has no pictures".into()) })
    }
    /// One line in a channel, as the application's bot, pinging nobody. Err: a sentence for the log.
    fn post(&self, _channel: &str, _content: &str) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("this Discord can't post".into()) })
    }
}

/// Discord's API over HTTPS.
pub struct RealDiscord {
    http: reqwest::Client,
    client_id: String,
    secret: String,
    bot_token: Option<String>,
}

const API: &str = "https://discord.com/api/v10";

impl RealDiscord {
    pub fn new(client_id: &str, secret: &str, bot_token: Option<String>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .user_agent(concat!("NPLN-identity (https://github.com/InfinityMP/NobodyPlaysLonelyNow, ", env!("CARGO_PKG_VERSION"), ")"))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, client_id: client_id.into(), secret: secret.into(), bot_token })
    }
}

impl DiscordApi for RealDiscord {
    fn exchange(&self, code: &str, redirect_uri: &str) -> BoxFut<Result<String, String>> {
        let req = self
            .http
            .post(format!("{API}/oauth2/token"))
            .basic_auth(&self.client_id, Some(&self.secret))
            .form(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", redirect_uri)]);
        Box::pin(async move {
            let r = req.send().await.map_err(|e| format!("token exchange: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("token exchange: HTTP {}", r.status().as_u16()));
            }
            let v: serde_json::Value = r.json().await.map_err(|e| format!("token exchange: {e}"))?;
            v["access_token"].as_str().map(str::to_string).ok_or_else(|| "token exchange: no access_token".into())
        })
    }

    fn me(&self, access_token: &str) -> BoxFut<Result<DiscordUser, String>> {
        let req = self.http.get(format!("{API}/users/@me")).bearer_auth(access_token);
        Box::pin(async move {
            let r = req.send().await.map_err(|e| format!("users/@me: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("users/@me: HTTP {}", r.status().as_u16()));
            }
            r.json::<DiscordUser>().await.map_err(|e| format!("users/@me: {e}"))
        })
    }

    fn join(&self, guild: &str, user: &str, access_token: &str, roles: &[String]) -> BoxFut<Result<(), String>> {
        let Some(bot) = self.bot_token.clone() else { return Box::pin(async { Ok(()) }) };
        let http = self.http.clone();
        let (guild, user, roles) = (guild.to_string(), user.to_string(), roles.to_vec());
        let body = json!({"access_token": access_token, "roles": roles});
        Box::pin(async move {
            let auth = format!("Bot {bot}");
            let r = http
                .put(format!("{API}/guilds/{guild}/members/{user}"))
                .header(header::AUTHORIZATION, &auth)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("guild join: {e}"))?;
            match r.status().as_u16() {
                201 => Ok(()), // a new member, with the roles
                204 => {
                    // already a member: the join's roles don't apply, so each one alone
                    for role in &roles {
                        let r = http
                            .put(format!("{API}/guilds/{guild}/members/{user}/roles/{role}"))
                            .header(header::AUTHORIZATION, &auth)
                            .header(header::CONTENT_LENGTH, "0")
                            .send()
                            .await
                            .map_err(|e| format!("role {role}: {e}"))?;
                        if !r.status().is_success() {
                            return Err(format!("role {role}: HTTP {}", r.status().as_u16()));
                        }
                    }
                    Ok(())
                }
                s => Err(format!("guild join: HTTP {s}")),
            }
        })
    }

    fn whose(&self, access_token: &str) -> BoxFut<Result<DiscordUser, String>> {
        #[derive(Deserialize)]
        struct App {
            id: String,
        }
        #[derive(Deserialize)]
        struct Authorization {
            application: App,
            user: DiscordUser,
            expires: String,
        }
        let (req, ours) = (self.http.get(format!("{API}/oauth2/@me")).bearer_auth(access_token), self.client_id.clone());
        Box::pin(async move {
            let r = req.send().await.map_err(|e| format!("oauth2/@me: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("oauth2/@me: HTTP {}", r.status().as_u16()));
            }
            let a: Authorization = r.json().await.map_err(|e| format!("oauth2/@me: {e}"))?;
            if a.application.id != ours {
                return Err("oauth2/@me: a token of another application".into());
            }
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            match signed_in_ago(&a.expires, now) {
                Some(ago) if ago <= PROOF_SECS => Ok(a.user),
                ago => Err(format!("oauth2/@me: a sign-in of {} min ago (expires {})", ago.unwrap_or_default() / 60, a.expires)),
            }
        })
    }

    fn roles(&self, guild: &str, user: &str) -> BoxFut<Result<Vec<String>, String>> {
        #[derive(Deserialize)]
        struct Member {
            roles: Vec<String>,
        }
        let Some(bot) = self.bot_token.clone() else { return Box::pin(async { Err("roles: no bot token".into()) }) };
        let req = self.http.get(format!("{API}/guilds/{guild}/members/{user}")).header(header::AUTHORIZATION, format!("Bot {bot}"));
        Box::pin(async move {
            let r = req.send().await.map_err(|e| format!("roles: {e}"))?;
            match r.status().as_u16() {
                404 => Ok(Vec::new()),
                200 => Ok(r.json::<Member>().await.map_err(|e| format!("roles: {e}"))?.roles),
                s => Err(format!("roles: HTTP {s}")),
            }
        })
    }

    fn picture(&self, url: &str) -> BoxFut<Result<Vec<u8>, String>> {
        let req = self.http.get(url);
        Box::pin(async move {
            let mut r = req.send().await.map_err(|e| e.without_url().to_string())?;
            if !r.status().is_success() {
                return Err(format!("HTTP {}", r.status().as_u16()));
            }
            let mut bytes = Vec::new();
            while let Some(some) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
                bytes.extend_from_slice(&some);
                if bytes.len() > crate::pictures::MAX_BYTES {
                    return Err("too large".into());
                }
            }
            Ok(bytes)
        })
    }

    fn post(&self, channel: &str, content: &str) -> BoxFut<Result<(), String>> {
        let Some(bot) = self.bot_token.clone() else { return Box::pin(async { Err("post: no bot token".into()) }) };
        let req = self
            .http
            .post(format!("{API}/channels/{channel}/messages"))
            .header(header::AUTHORIZATION, format!("Bot {bot}"))
            .json(&json!({"content": content, "allowed_mentions": {"parse": []}}));
        Box::pin(async move {
            let r = req.send().await.map_err(|e| format!("post: {e}"))?;
            if r.status().is_success() {
                Ok(())
            } else {
                Err(format!("post: HTTP {}", r.status().as_u16()))
            }
        })
    }
}

/// How long a sign-in with Discord proves who somebody is.
const PROOF_SECS: u64 = 3600;
/// Discord's access tokens are good for seven days.
const TOKEN_SECS: u64 = 604_800;

/// How long ago the access token was made that `expires` then (ISO 8601, as Discord writes it, in UTC).
fn signed_in_ago(expires: &str, now: u64) -> Option<u64> {
    let n = |at: std::ops::Range<usize>| expires.get(at)?.parse::<i64>().ok();
    let utc = expires.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if !matches!(utc, "Z" | "+00:00" | "") || expires.get(10..11)? != "T" {
        return None;
    }
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    // Days since 1970, March first in a year: February's length is the last thing that matters.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    let end = days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    Some((now + TOKEN_SECS).saturating_sub(u64::try_from(end).ok()?))
}

/// `[discord] oauth_*`, its secrets read.
pub struct OAuth {
    pub client_id: String,
    /// `{public_url}/discord/callback`, as registered in Discord's developer portal.
    pub redirect_uri: String,
    /// `{public_url}/link`: what the game shows as the QR code.
    pub link_url: String,
    /// The other names the Identity Provider answers as (`[identity] also_issuer`): a sign-in begun on one of them
    /// stays on it (its link page, and Discord's callback there), as a mod takes only a page on the address it called
    /// and Discord only a callback registered for the app.
    pub also_names: Vec<String>,
    /// Where a player joins (needed for the join; `None`: no join).
    pub guild_id: Option<String>,
    /// Roles a player gets with the join (the server's Member role, say).
    pub join_roles: Vec<String>,
    /// Statements the player agrees to on the confirmation page, each a box to tick (the server's rules).
    pub agreement: Vec<String>,
    /// The SHA-256 of the agreement's statements (one per line), kept on the gamertag with when it was agreed to, so
    /// a change to them is told apart. `None`: no agreement.
    pub rules_version: Option<String>,
    /// Above the agreement on the page: an introduction, rules quoted, a link to all of them.
    pub rules_page: RulesPage,
    /// Where the bot posts `npln tied <discord id> <gamertag> <signin|link>` when a sign-in ties a gamertag (the
    /// server's own bot reads it there: a welcome, say). `None`: nothing posted.
    pub events_channel: Option<String>,
    pub api: Arc<dyn DiscordApi>,
    flows: Mutex<HashMap<String, Flow>>,
}

impl OAuth {
    pub fn new(client_id: &str, public_url: &str, guild_id: Option<String>, join_roles: Vec<String>, agreement: Vec<String>, api: Arc<dyn DiscordApi>) -> Self {
        let base = public_url.trim_end_matches('/');
        Self {
            client_id: client_id.into(),
            redirect_uri: format!("{base}/discord/callback"),
            link_url: format!("{base}/link"),
            also_names: Vec::new(),
            guild_id,
            join_roles,
            rules_version: (!agreement.is_empty()).then(|| {
                use sha2::Digest;
                sha2::Sha256::digest(agreement.join("\n").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
            }),
            agreement,
            rules_page: RulesPage::default(),
            events_channel: None,
            api,
            flows: Mutex::new(HashMap::new()),
        }
    }

    /// The Identity Provider's other names (`[identity] also_issuer`): a sign-in begun on one stays on it.
    pub fn also_names(mut self, names: &[String]) -> Self {
        self.also_names = names.iter().map(|n| n.trim_end_matches('/').to_string()).collect();
        self
    }

    /// The Identity Provider's own address, without a slash at its end.
    pub fn base(&self) -> &str {
        self.link_url.strip_suffix("/link").unwrap_or(&self.link_url)
    }

    /// The other name a request reached (its Host header, port and case aside), if it reached one.
    fn other_name(&self, host: Option<&str>) -> Option<&str> {
        let bare = |h: &str| h.trim().split(':').next().unwrap_or("").to_ascii_lowercase();
        let want = bare(host?);
        self.also_names
            .iter()
            .find(|n| !want.is_empty() && bare(n.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("")) == want)
            .map(String::as_str)
    }

    /// The link page on the name a request reached, else on the public name.
    pub fn link_url_for(&self, host: Option<&str>) -> String {
        self.other_name(host).map_or_else(|| self.link_url.clone(), |n| format!("{n}/link"))
    }

    /// Discord's callback on the name a request reached, else on the public name.
    pub fn redirect_uri_for(&self, host: Option<&str>) -> String {
        self.other_name(host).map_or_else(|| self.redirect_uri.clone(), |n| format!("{n}/discord/callback"))
    }

    pub fn from_config(cfg: &config::DiscordCfg, public_url: &str) -> Result<Option<Self>, String> {
        let Some(id) = cfg.oauth_client_id.as_deref() else { return Ok(None) };
        if !config::snowflake(id) {
            return Err("[discord] oauth_client_id: the Discord application's id".into());
        }
        let read = |p: &std::path::Path| std::fs::read_to_string(p).map(|t| t.trim().to_string()).map_err(|e| format!("reading {}: {e}", p.display()));
        let secret = read(cfg.oauth_client_secret_file.as_deref().ok_or("[discord] oauth_client_secret_file is needed with oauth_client_id")?)?;
        let bot = match &cfg.oauth_bot_token_file {
            Some(p) => Some(read(p)?),
            None => None,
        };
        if bot.is_some() && cfg.guild_id.is_none() {
            return Err("[discord] oauth_bot_token_file needs guild_id (the server players join)".into());
        }
        if let Some(g) = cfg.guild_id.as_deref().filter(|g| !config::snowflake(g)) {
            return Err(format!("[discord] guild_id {g:?}: a Discord id"));
        }
        if let Some(r) = cfg.oauth_join_roles.iter().find(|r| !config::snowflake(r)) {
            return Err(format!("[discord] oauth_join_roles {r:?}: role ids"));
        }
        if let Some(c) = cfg.oauth_events_channel.as_deref() {
            if !config::snowflake(c) {
                return Err(format!("[discord] oauth_events_channel {c:?}: a channel id"));
            }
            if bot.is_none() {
                return Err("[discord] oauth_events_channel needs oauth_bot_token_file (the bot posts there)".into());
            }
        }
        let guild = bot.as_ref().and(cfg.guild_id.clone());
        let api = RealDiscord::new(id, &secret, bot)?;
        let page = RulesPage { intro: cfg.oauth_agreement_intro.clone(), rules: cfg.oauth_rules.clone(), url: cfg.oauth_rules_url.clone() };
        Ok(Some(
            Self::new(id, public_url, guild, cfg.oauth_join_roles.clone(), cfg.oauth_agreement.clone(), Arc::new(api))
                .with_rules_page(page)
                .with_events_channel(cfg.oauth_events_channel.clone()),
        ))
    }

    pub fn with_rules_page(mut self, page: RulesPage) -> Self {
        self.rules_page = page;
        self
    }

    pub fn with_events_channel(mut self, channel: Option<String>) -> Self {
        self.events_channel = channel;
        self
    }

    /// A sign-in tied `name` to `discord` (`via`: signin | link): told in the events channel, in the background (a
    /// failure is only logged; the tie stands).
    fn tied(&self, discord: &str, name: &str, via: &str) {
        let Some(channel) = self.events_channel.clone() else { return };
        let (api, line) = (self.api.clone(), format!("npln tied {discord} {name} {via}"));
        tokio::spawn(async move {
            if let Err(e) = api.post(&channel, &line).await {
                eprintln!("identity: the tie of a gamertag wasn't posted to the events channel: {e}");
            }
        });
    }

    /// Discord's authorize page for a sign-in.
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        let mut u = reqwest::Url::parse("https://discord.com/oauth2/authorize").unwrap();
        let scope = if self.guild_id.is_some() { "identify guilds.join" } else { "identify" };
        u.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("scope", scope)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state);
        u.into()
    }

    fn with_flows<T>(&self, now: u64, f: impl FnOnce(&mut HashMap<String, Flow>) -> T) -> T {
        let mut m = self.flows.lock().unwrap();
        m.retain(|_, fl| now < fl.created_ms + FLOW_MS);
        f(&mut m)
    }

    /// Sign-ins held now (tests, the log).
    pub fn flows(&self, now: u64) -> usize {
        self.with_flows(now, |m| m.len())
    }

    /// The sign-in that an app began and that waits for its player, by the code the game shows. `take`: it is being settled,
    /// and nobody else can until [`Self::settle`].
    pub(crate) fn asking(&self, code: &str, take: bool, now: u64) -> Option<Asking> {
        let code = typed_code(code);
        self.with_flows(now, |m| {
            let (poll, fl) = m.iter_mut().find(|(_, f)| f.code == code && matches!(f.stage, Stage::Waiting))?;
            let app = fl.app.clone()?;
            if take {
                fl.stage = Stage::Working;
            }
            Some(Asking { poll: poll.clone(), app, device: fl.device.clone(), ip: fl.ip.clone(), code })
        })
    }

    /// What became of it.
    pub(crate) fn settle(&self, asking: &Asking, stage: Stage, now: u64) {
        self.with_flows(now, |m| {
            if let Some(fl) = m.get_mut(&asking.poll) {
                fl.stage = stage;
            }
        });
    }
}

/// A sign-in that an app began: its player is asked about it on the network's site.
pub(crate) struct Asking {
    poll: String,
    pub app: String,
    pub device: String,
    pub ip: String,
    pub code: String,
}

/// What the confirmation page shows above the agreement (`[discord] oauth_agreement_intro`, `oauth_rules`,
/// `oauth_rules_url`).
#[derive(Clone, Debug, Default)]
pub struct RulesPage {
    pub intro: Option<String>,
    /// Rules quoted, one each.
    pub rules: Vec<String>,
    /// Where all the rules are (https).
    pub url: Option<String>,
}

struct Flow {
    code: String,
    /// What the game calls the device it runs on, for the device list.
    device: String,
    /// The address it was begun from.
    ip: String,
    /// The app that began it, by its key: settled on the network's site alone, never here.
    app: Option<String>,
    /// Link Discord: the gamertag to tie, its PIN proven at the start.
    link: Option<LinkOf>,
    /// Set when the browser went to Discord: what Discord gives back, once.
    state: Option<String>,
    /// The callback Discord was sent with (the name the link page was reached on): the code is exchanged with it.
    redirect_uri: String,
    created_ms: u64,
    stage: Stage,
}

struct LinkOf {
    name: String,
    /// The PIN's hash when it was proven: a PIN changed since ties nothing.
    pin_hash: String,
}

pub(crate) enum Stage {
    /// The game waits for the browser.
    Waiting,
    /// Back from Discord: the confirmation page is up.
    Confirming { form: String, user: DiscordUser, access: String },
    /// Confirmed; the join and the gamertag are under way.
    Working,
    /// A Discord account with no gamertag: the game confirms or changes the suggested one.
    Choose { user: DiscordUser, suggested: String },
    Done { name: String, device_key: String, avatar_url: Option<String> },
    /// An app's: a key that only plays.
    Plays { name: String, play_key: String, avatar_url: String, created: bool },
    /// Link Discord: the gamertag is tied.
    Linked { name: String, avatar_url: Option<String> },
    /// `gamertag`: with DISCORD_HAS_GAMERTAG, the one the Discord account has.
    Failed { code: &'static str, message: String, gamertag: Option<String> },
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill(&mut b[..]);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn new_code() -> String {
    let mut r = rand::thread_rng();
    (0..CODE_LEN).map(|_| CODE_ALPHABET[r.gen_range(0..CODE_ALPHABET.len())] as char).collect()
}

/// "K7Q2-M9XD", as the game and the page show it.
pub fn shown_code(code: &str) -> String {
    if code.len() == CODE_LEN { format!("{}-{}", &code[..4], &code[4..]) } else { code.to_string() }
}

/// A code as a person typed it: letters upper-cased, spaces and dashes dropped.
pub fn typed_code(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).take(16).collect()
}

/// A gamertag for a Discord account: its username (its handle; else its display name) with what a gamertag can't
/// hold made `_`, 3 to 16 long; with 2, 3, ... after it while `taken` says so.
pub fn suggest(user: &DiscordUser, taken: impl Fn(&str) -> bool) -> String {
    let clean = |s: &str| -> String {
        let mut out = String::new();
        for c in s.chars() {
            let c = fold(c);
            let c = if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' };
            if !(c == '_' && (out.is_empty() || out.ends_with('_'))) {
                out.push(c);
            }
        }
        out.trim_end_matches('_').chars().take(names::MAX_LEN).collect()
    };
    let has_letters = |s: &str| s.bytes().any(|b| b.is_ascii_alphanumeric());
    let mut base = clean(&user.username);
    if !has_letters(&base) {
        base = clean(user.shown());
    }
    if !has_letters(&base) {
        base = "Player".into();
    }
    while base.len() < names::MIN_LEN {
        base.push('_');
    }
    if names::is_valid(&base) && !taken(&base) {
        return base;
    }
    for n in 2..10_000u32 {
        let tail = n.to_string();
        let keep = base.len().min(names::MAX_LEN - tail.len());
        let candidate = format!("{}{tail}", &base[..keep]);
        if names::is_valid(&candidate) && !taken(&candidate) {
            return candidate;
        }
    }
    format!("Player{}", rand::thread_rng().gen_range(10_000..100_000))
}

/// A Latin letter with an accent as the plain letter (é: e), so "José" suggests "Jose".
pub(crate) fn fold(c: char) -> char {
    const FROM: &str = "ÀÁÂÃÄÅàáâãäåÇçÈÉÊËèéêëÌÍÎÏìíîïÑñÒÓÔÕÖØòóôõöøÙÚÛÜùúûüÝýÿ";
    const TO: &str = "AAAAAAaaaaaaCcEEEEeeeeIIIIiiiiNnOOOOOOooooooUUUUuuuuYyy";
    FROM.chars().position(|f| f == c).and_then(|i| TO.chars().nth(i)).unwrap_or(c)
}

// ---- routes

/// The routes: the game's under `prefix`, the browser's at the root. None without sign-in configured.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.oauth().is_none() {
        return Router::new();
    }
    let p = |path: &str| format!("{prefix}{path}");
    Router::new()
        .route(&p("/discord/oauth/begin"), post(begin))
        .route(&p("/discord/oauth/poll"), post(poll))
        .route(&p("/discord/oauth/finish"), post(finish))
        .route("/link", get(link_page))
        .route("/discord/callback", get(callback))
        .route("/discord/confirm", post(confirm))
        .with_state(accounts)
}

fn oauth(a: &Accounts) -> &Arc<OAuth> {
    a.oauth().expect("routed only with sign-in configured")
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BeginBody {
    /// What the game calls the device ("Windows PC", "Steam Deck"); the device list shows it.
    #[serde(default)]
    device: Option<String>,
    /// The key of the app that asks ([`crate::apps`]).
    #[serde(default)]
    app_key: Option<String>,
    /// "link": Link Discord for `name`, proven with `pin`; else a sign-in.
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    pin: Option<String>,
}

/// A sign-in starts: `{"code", "shownCode", "url", "pollToken", "expiresIn", "interval"}`. Body (optional):
/// `{"device"}`; Link Discord: `{"device", "mode": "link", "name", "pin"}` (401 `PIN_WRONG`, counted as a sign-in's;
/// 404 `NOT_FOUND`; 409 `GAMERTAG_HAS_DISCORD` when it is tied already). An app's: `{"device", "appKey"}`, and `"app":
/// {"id", "name"}` in the answer (403 `APP_UNKNOWN`, `APP_KEY_ENDED`, `APP_PAUSED`, `APP_BANNED`, and `APP_REQUIRED` without a
/// key where every sign-in needs one); where there are no apps the key is no matter. 429 per address; 503 `BUSY` when full.
async fn begin(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, body: Option<Json<BeginBody>>) -> Response {
    let b = body.map(|Json(b)| b).unwrap_or_default();
    let device = b.device.clone().unwrap_or_default();
    let now = a.now();
    let ip = client_ip(peer, &h);
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthbegin:{ip}"), limits::OAUTH_BEGIN_PER_IP, now) {
        return too_many(w);
    }
    if a.registry().banned_ip(&ip, now / 1000) {
        return registry_error(crate::registry::RegistryError::Banned);
    }
    let link = match b.mode.as_deref() {
        None | Some("") | Some("signin") => None,
        Some("link") => match prove(&a, &ip, b.name.as_deref().unwrap_or(""), b.pin.as_deref().unwrap_or(""), now).await {
            Ok(l) => Some(l),
            Err(r) => return r,
        },
        Some(_) => return error(StatusCode::BAD_REQUEST, "BAD_MODE", "mode is \"link\" or none"),
    };
    let app = match (a.apps(), b.app_key.as_deref().map(str::trim).filter(|k| !k.is_empty())) {
        (Some(_), Some(key)) if link.is_none() => match a.registry().app_of_key(key) {
            Ok(app) => Some(app),
            Err(r) => return r.into(),
        },
        (Some(apps), None) if link.is_none() => {
            apps.keyless.count("sign-ins", h.get(header::USER_AGENT).and_then(|v| v.to_str().ok()), now);
            if apps.sign_in_needs_key {
                return error(StatusCode::FORBIDDEN, "APP_REQUIRED", "This version of the game is too old to sign in. Update it.");
            }
            None
        }
        _ => None,
    };
    let o = oauth(&a);
    let (code, poll) = (new_code(), random_hex(32));
    let full = o.with_flows(now, |m| {
        if m.len() >= MAX_FLOWS {
            return true;
        }
        let app = app.as_ref().map(|a| a.id.clone());
        let (code, device, ip) = (code.clone(), device.clone(), ip.clone());
        m.insert(poll.clone(), Flow { code, device, ip, app, link, state: None, redirect_uri: String::new(), created_ms: now, stage: Stage::Waiting });
        false
    });
    if full {
        return error(StatusCode::SERVICE_UNAVAILABLE, "BUSY", "too many sign-ins at once; try again in a minute");
    }
    let url = match (&app, a.apps()) {
        (Some(_), Some(apps)) => format!("{}/authorize?code={code}", apps.site),
        _ => format!("{}?code={code}", o.link_url_for(h.get(header::HOST).and_then(|v| v.to_str().ok()))),
    };
    let mut answer = json!({
        "code": code,
        "shownCode": shown_code(&code),
        "url": url,
        "pollToken": poll,
        "expiresIn": FLOW_MS / 1000,
        "interval": 2,
    });
    if let Some(app) = app {
        answer["app"] = json!({"id": app.id, "name": app.title()});
    }
    no_store(answer)
}

/// Link Discord's start: the gamertag is untied, and the PIN is its own (wrong ones wait and count, as a sign-in's).
#[allow(clippy::result_large_err)]
async fn prove(a: &Accounts, ip: &str, name: &str, pin: &str, now: u64) -> Result<LinkOf, Response> {
    use crate::registry::RegistryError;
    let name = name.trim().to_string();
    a.ban_gate(ip, &name)?;
    a.pin_wait(ip, &name, now)?;
    if a.registry().discord_of(&name).is_some() {
        return Err(error(StatusCode::CONFLICT, "GAMERTAG_HAS_DISCORD", "this gamertag is linked to a Discord account already"));
    }
    let (n, p) = (name.clone(), pin.trim().to_string());
    match a.hashing(move |r| r.login(&n, &p, now / 1000)).await {
        Ok(spelling) => match a.registry().pin_hash(&spelling) {
            Some(pin_hash) => Ok(LinkOf { name: spelling, pin_hash }),
            None => Err(registry_error(RegistryError::NotFound)),
        },
        Err(RegistryError::WrongPin) => {
            a.pin_failed(ip, &name, now);
            Err(registry_error(RegistryError::WrongPin))
        }
        Err(e) => Err(registry_error(e)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PollBody {
    poll_token: String,
}

/// Where a sign-in is: `{"state": "waiting" | "confirming"}`; `{"state": "choose", "suggested", "discordName",
/// "avatarUrl"}`; `{"state": "done", "name", "deviceKey", "avatarUrl", "created": false}` (a gamertag the Discord
/// account had: this device's key, which signs in where a PIN does); an app's: `{"state": "done", "name", "playKey",
/// "avatarUrl", "created"}`; Link Discord: `{"state": "done", "name", "linked": true, "avatarUrl"}`; and `{"state": "failed", "code", "message"}` (with `"gamertag"` for
/// DISCORD_HAS_GAMERTAG), each
/// once (the sign-in is over then). 404 `SIGN_IN_NOT_FOUND`: unknown or past its 10 minutes.
async fn poll(State(a): State<Accounts>, Json(b): Json<PollBody>) -> Response {
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthpoll:{}", b.poll_token), limits::POLL_PER_SESSION, now) {
        return too_many(w);
    }
    oauth(&a).with_flows(now, |m| {
        let Some(fl) = m.get(&b.poll_token) else { return gone() };
        let body = match &fl.stage {
            Stage::Waiting => json!({"state": "waiting"}),
            Stage::Confirming { .. } | Stage::Working => json!({"state": "confirming"}),
            Stage::Choose { user, suggested } => json!({
                "state": "choose",
                "suggested": suggested,
                "discordName": user.shown(),
                "avatarUrl": a.face_signed_in(user, None),
            }),
            Stage::Done { name, device_key, avatar_url } => {
                json!({"state": "done", "name": name, "deviceKey": device_key, "avatarUrl": avatar_url, "created": false})
            }
            Stage::Plays { name, play_key, avatar_url, created } => {
                json!({"state": "done", "name": name, "playKey": play_key, "avatarUrl": avatar_url, "created": created})
            }
            Stage::Linked { name, avatar_url } => json!({"state": "done", "name": name, "linked": true, "avatarUrl": avatar_url}),
            Stage::Failed { code, message, gamertag } => match gamertag {
                Some(g) => json!({"state": "failed", "code": code, "message": message, "gamertag": g}),
                None => json!({"state": "failed", "code": code, "message": message}),
            },
        };
        if matches!(fl.stage, Stage::Done { .. } | Stage::Plays { .. } | Stage::Linked { .. } | Stage::Failed { .. }) {
            m.remove(&b.poll_token);
        }
        no_store(body)
    })
}

fn gone() -> Response {
    error(StatusCode::NOT_FOUND, "SIGN_IN_NOT_FOUND", "this sign-in is over or past its 10 minutes; start again")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FinishBody {
    poll_token: String,
    /// The gamertag the player kept or typed.
    name: String,
}

/// The gamertag of a "choose" sign-in, made and tied to its Discord account: `{"state": "done", "name", "pin",
/// "avatarUrl", "created": true}`. The device that made it signs in with the PIN, as every build of every game can
/// (the mod keeps it unseen); devices that sign in later get a device key each.
/// Refused, the sign-in stays at "choose" for another name: 400 `NAME_INVALID`, 409 `NAME_REGISTERED`, 403
/// `NAME_RESERVED`, 403 `BANNED`, 429 `CREATE_WAIT` (30 minutes after a delete or untie), 429 `RATE_LIMITED`. 409
/// `SIGN_IN_STATE` when it is not at "choose".
async fn finish(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(b): Json<FinishBody>) -> Response {
    let now = a.now();
    let ip = client_ip(peer, &h);
    let o = oauth(&a).clone();
    // Some(None): a sign-in, not at "choose"
    let user = o.with_flows(now, |m| {
        m.get(&b.poll_token).map(|f| match &f.stage {
            Stage::Choose { user, .. } => Some(user.clone()),
            _ => None,
        })
    });
    let user = match user {
        Some(Some(u)) => u,
        Some(None) => return error(StatusCode::CONFLICT, "SIGN_IN_STATE", "this sign-in is not waiting for a gamertag"),
        None => return gone(),
    };
    let name = b.name.trim().to_string();
    if let Err(r) = a.ban_gate(&ip, &name) {
        return r;
    }
    match make_gamertag(&a, &user, &name, now).await {
        Ok(pin) => {
            o.with_flows(now, |m| m.remove(&b.poll_token));
            let avatar_url = a.face_signed_in(&user, Some(&name));
            no_store(json!({"state": "done", "name": name, "pin": pin, "avatarUrl": avatar_url, "created": true}))
        }
        Err(r) => r,
    }
}

/// A gamertag for a Discord account that has none, tied to it: its PIN. The account may play here, and agreed to the rules.
#[allow(clippy::result_large_err)]
pub(crate) async fn make_gamertag(a: &Accounts, user: &DiscordUser, name: &str, now: u64) -> Result<String, Response> {
    {
        let mut l = a.limiter().lock().unwrap();
        let w = l.wait_ms(&format!("create:{}", user.id), limits::CREATE_AFTER_DROP, now);
        if w > 0 {
            return Err(discord::wait("CREATE_WAIT", "a new gamertag 30 minutes after deleting or untying one", w));
        }
        if let Err(w) = l.take(&format!("register:{}", user.id), limits::REGISTER_PER_DISCORD, now) {
            return Err(too_many(w));
        }
    }
    let (n, id) = (name.to_string(), user.id.clone());
    let pin = a.hashing(move |r| r.register_discord(&n, &id, now / 1000)).await.map_err(registry_error)?;
    let _ = a.registry().set_discord_avatars(&[(user.id.clone(), user.avatar.clone())]);
    let o = oauth(a);
    if let Some(v) = &o.rules_version {
        let _ = a.registry().set_rules(name, v, now / 1000);
    }
    a.friends_changed();
    eprintln!("identity: {name} made by Discord sign-in, tied to its Discord account");
    o.tied(&user.id, name, "signin");
    Ok(pin)
}
#[derive(Deserialize)]
struct LinkQuery {
    #[serde(default)]
    code: Option<String>,
}

/// The page a QR code or a typed address opens: with a live code, on to Discord; without one, a box for it.
async fn link_page(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Query(q): Query<LinkQuery>) -> Response {
    let now = a.now();
    let Some(code) = q.code.as_deref().map(typed_code).filter(|c| !c.is_empty()) else {
        return code_page(&a, StatusCode::OK, "Sign in to Infinity", "");
    };
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthpage:{}", client_ip(peer, &h)), limits::OAUTH_PAGE_PER_IP, now) {
        return too_many_page(w);
    }
    let o = oauth(&a);
    let state = random_hex(24);
    let redirect = o.redirect_uri_for(h.get(header::HOST).and_then(|v| v.to_str().ok()));
    let found = o.with_flows(now, |m| {
        let fl = m.values_mut().find(|f| f.code == code)?;
        if !matches!(fl.stage, Stage::Waiting) {
            return None; // used already
        }
        if fl.app.is_some() {
            return Some(true);
        }
        fl.state = Some(state.clone());
        fl.redirect_uri = redirect.clone();
        Some(false)
    });
    match found {
        Some(app) => {
            // An app's player is asked on the site, where it says who asks.
            let to = match a.apps() {
                Some(apps) if app => format!("{}/authorize?code={code}", apps.site),
                _ => o.authorize_url(&state, &redirect),
            };
            let mut r = (StatusCode::FOUND, [(header::LOCATION, to)]).into_response();
            secure(&mut r);
            r
        }
        None => code_page(
            &a,
            StatusCode::NOT_FOUND,
            "That code didn't work",
            &format!("<p>The code <b>{}</b> is wrong, used already, or older than 10 minutes. Check it, or start again in the game.</p>", esc(&shown_code(&code))),
        ),
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Back from Discord: the user read, then the confirmation page.
async fn callback(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Query(q): Query<CallbackQuery>) -> Response {
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthpage:{}", client_ip(peer, &h)), limits::OAUTH_PAGE_PER_IP, now) {
        return too_many_page(w);
    }
    let o = oauth(&a).clone();
    let Some(state) = q.state.filter(|s| !s.is_empty()) else { return expired_page() };
    // the sign-in this state is for, its state used up
    let found = o.with_flows(now, |m| {
        let (poll, fl) = m.iter_mut().find(|(_, f)| f.state.as_deref() == Some(state.as_str()))?;
        fl.state = None;
        Some((poll.clone(), fl.code.clone(), fl.link.as_ref().map(|l| l.name.clone()), fl.redirect_uri.clone()))
    });
    let Some((poll, code, linking, redirect)) = found else { return expired_page() };
    let fail_with = |code_: &'static str, message: &str, gamertag: Option<String>| {
        o.with_flows(now, |m| {
            if let Some(fl) = m.get_mut(&poll) {
                fl.stage = Stage::Failed { code: code_, message: message.to_string(), gamertag };
            }
        })
    };
    let fail = |code_: &'static str, message: &str| fail_with(code_, message, None);
    if q.error.is_some() || q.code.is_none() {
        fail("CANCELLED", "the Discord login was cancelled");
        return page(StatusCode::OK, "Cancelled", "<p>Nothing changed. You can close this page and start again in the game.</p>");
    }
    let access = match o.api.exchange(q.code.as_deref().unwrap_or(""), &redirect).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("identity: Discord sign-in: {e}");
            fail("DISCORD_UNREACHABLE", "Discord didn't answer; try again");
            return page(StatusCode::BAD_GATEWAY, "Discord didn't answer", "<p>Try again in a moment from the game.</p>");
        }
    };
    let user = match o.api.me(&access).await {
        Ok(u) if config::snowflake(&u.id) => u,
        Ok(_) | Err(_) => {
            fail("DISCORD_UNREACHABLE", "Discord didn't answer; try again");
            return page(StatusCode::BAD_GATEWAY, "Discord didn't answer", "<p>Try again in a moment from the game.</p>");
        }
    };
    let form = random_hex(24);
    let tied = a.registry().name_of_discord(&user.id);
    // Link Discord, with a Discord account that has a gamertag of its own already: said now, nothing changes
    if let (Some(name), Some(has)) = (&linking, &tied) {
        if !names::key(name).eq(&names::key(has)) {
            let message = format!("This Discord account already has a gamertag: {has}");
            fail_with("DISCORD_HAS_GAMERTAG", &message, Some(has.clone()));
            return page(StatusCode::CONFLICT, "Already has a gamertag", &format!("<p>{}. Nothing changed: sign in as {} in the game instead.</p>", esc(&message), esc(has)));
        }
    }
    let body = match &linking {
        Some(name) => link_form(&o, &user, &shown_code(&code), name, &form),
        None => confirm_form(&o, &user, &shown_code(&code), tied.as_deref(), &form),
    };
    o.with_flows(now, |m| {
        if let Some(fl) = m.get_mut(&poll) {
            fl.stage = Stage::Confirming { form, user, access };
        }
    });
    page(StatusCode::OK, "Sign in to Infinity", &body)
}

struct ConfirmForm {
    form: String,
    /// The agreement's boxes ticked, by number (1, 2, ...).
    agree: Vec<String>,
}

/// Confirmed: the join, then the gamertag (a device key for the one tied, or "choose").
async fn confirm(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let now = a.now();
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthpage:{}", client_ip(peer, &h)), limits::OAUTH_PAGE_PER_IP, now) {
        return too_many_page(w);
    }
    // (the agreement's boxes share a name: a repeated key, which Form's map reading would not keep)
    let mut f = ConfirmForm { form: String::new(), agree: Vec::new() };
    for (k, v) in form_pairs(&body) {
        match k.as_str() {
            "form" => f.form = v,
            "agree" => f.agree.push(v),
            _ => {}
        }
    }
    let o = oauth(&a).clone();
    let taken = o.with_flows(now, |m| {
        let (poll, fl) = m.iter_mut().find(|(_, fl)| matches!(&fl.stage, Stage::Confirming { form, .. } if !f.form.is_empty() && *form == f.form))?;
        if (1..=o.agreement.len()).any(|i| !f.agree.contains(&i.to_string())) {
            return Some(Err(()));
        }
        match std::mem::replace(&mut fl.stage, Stage::Working) {
            Stage::Confirming { user, access, .. } => {
                Some(Ok((poll.clone(), user, access, fl.device.clone(), fl.link.as_ref().map(|l| (l.name.clone(), l.pin_hash.clone())))))
            }
            _ => None,
        }
    });
    let (poll, user, access, device, link) = match taken {
        Some(Ok(x)) => x,
        Some(Err(())) => return page(StatusCode::BAD_REQUEST, "One more thing", "<p>Tick every box to sign in. Go back to the previous page.</p>"),
        None => return expired_page(),
    };
    let set = |stage: Stage| {
        o.with_flows(now, |m| {
            if let Some(fl) = m.get_mut(&poll) {
                fl.stage = stage;
            }
        })
    };
    let refuse_with = |code: &'static str, message: String, title: &str, gamertag: Option<String>| {
        set(Stage::Failed { code, message: message.clone(), gamertag });
        page(StatusCode::FORBIDDEN, title, &format!("<p>{}</p>", esc(&message)))
    };
    let refuse = |code: &'static str, message: String, title: &str| refuse_with(code, message, title, None);
    let d = a.discord().cloned();
    if a.registry().banned_discord(&user.id) {
        return refuse("BANNED", "This Discord account is banned from Infinity.".into(), "Not allowed");
    }
    if let Some(d) = &d {
        let from = discord::created_ms(&user.id).unwrap_or(u64::MAX).saturating_add(d.min_account_age_days * 86_400_000);
        if now < from {
            let days = d.min_account_age_days;
            return refuse("DISCORD_TOO_NEW", format!("A Discord account must be {days} days old to play on Infinity."), "Not yet");
        }
    }
    if let Some(guild) = &o.guild_id {
        if let Err(e) = o.api.join(guild, &user.id, &access, &o.join_roles).await {
            eprintln!("identity: Discord sign-in: {e}");
            return refuse("NOT_JOINED", "You couldn't be added to the Infinity Discord server.".into(), "Couldn't join the server");
        }
    }
    drop(access);
    if let Some((name, pin_hash)) = link {
        // Link Discord: the gamertag proven at the start, tied now
        use crate::registry::RegistryError;
        return match a.registry().link_discord_proven(&name, &pin_hash, &user.id, now / 1000) {
            Ok(spelling) => {
                let _ = a.registry().set_discord_avatars(&[(user.id.clone(), user.avatar.clone())]);
                if let Some(v) = &o.rules_version {
                    let _ = a.registry().set_rules(&spelling, v, now / 1000);
                }
                a.friends_changed();
                eprintln!("identity: {spelling} tied to a Discord account (Link Discord)");
                o.tied(&user.id, &spelling, "link");
                let avatar_url = a.face_signed_in(&user, Some(&spelling));
                set(Stage::Linked { name: spelling.clone(), avatar_url });
                page(StatusCode::OK, "Linked", &format!("<p><b>{}</b> is linked to your Discord account. You can go back to the game.</p>", esc(&spelling)))
            }
            Err(RegistryError::Discord("DISCORD_HAS_GAMERTAG", _)) => {
                let has = a.registry().name_of_discord(&user.id).unwrap_or_else(|| "another gamertag".into());
                refuse_with("DISCORD_HAS_GAMERTAG", format!("This Discord account already has a gamertag: {has}"), "Already has a gamertag", Some(has))
            }
            Err(RegistryError::Banned) => refuse("BANNED", format!("{name} is banned."), "Not allowed"),
            Err(RegistryError::Discord(code, message)) => refuse(code, message, "Not linked"),
            Err(_) => refuse("LINK_FAILED", format!("{name} couldn't be linked (its PIN changed, or it is gone). Try again from the game."), "Not linked"),
        };
    }
    let _ = a.registry().set_discord_avatars(&[(user.id.clone(), user.avatar.clone())]);
    let Some(tied) = a.registry().name_of_discord(&user.id) else {
        // new here: the game confirms the gamertag
        let reg = a.registry().clone();
        let suggested = suggest(&user, |n| reg.exists(n, now / 1000) || reg.is_reserved(n) || reg.banned_name(n));
        set(Stage::Choose { user, suggested });
        return page(StatusCode::OK, "Almost there", "<p>Go back to the game to confirm your gamertag.</p>");
    };
    if a.registry().banned_name(&tied) {
        return refuse("BANNED", format!("{tied} is banned."), "Not allowed");
    }
    if let Err(w) = a.limiter().lock().unwrap().take(&format!("oauthsignin:{}", user.id), limits::SIGN_IN_PER_DISCORD, now) {
        return refuse("RATE_LIMITED", format!("Too many sign-ins; wait {} min.", w.div_ceil(60_000)), "Wait a little");
    }
    // this device's own key; the others stay signed in
    match a.registry().add_device(&tied, &device, now / 1000) {
        Ok(device_key) => {
            if let Some(v) = &o.rules_version {
                let _ = a.registry().set_rules(&tied, v, now / 1000);
            }
            a.pin_failures_forget(&tied);
            eprintln!("identity: {tied} signed in with Discord on a device");
            let avatar_url = a.face_signed_in(&user, Some(&tied));
            set(Stage::Done { name: tied.clone(), device_key, avatar_url });
            page(StatusCode::OK, "You're signed in", &format!("<p>Welcome back, <b>{}</b>. You can go back to the game.</p>", esc(&tied)))
        }
        Err(e) => refuse("SERVER_ERROR", format!("Something went wrong ({e}); try again."), "Something went wrong"),
    }
}

/// The pairs of an `application/x-www-form-urlencoded` body.
fn form_pairs(body: &[u8]) -> Vec<(String, String)> {
    reqwest::Url::parse("http://x/")
        .map(|mut u| {
            u.set_query(Some(&String::from_utf8_lossy(body)));
            u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).take(32).collect()
        })
        .unwrap_or_default()
}

// ---- pages

fn esc(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

fn secure(r: &mut Response) {
    secure_with(r, "'self'");
}

/// `forms`: where a form on the page may lead, redirects after it included.
fn secure_with(r: &mut Response, forms: &str) {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    h.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        format!("default-src 'none'; style-src 'unsafe-inline'; img-src https://cdn.discordapp.com; form-action {forms}; frame-ancestors 'none'; base-uri 'none'")
            .parse()
            .unwrap(),
    );
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>\
         <title>{t} - Infinity</title><style>\
         body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:radial-gradient(circle at 20% 10%,#2b1458,#0b0d14 60%);\
         font:17px/1.5 system-ui,'Segoe UI',sans-serif;color:#e8eaf0}}\
         main{{width:min(440px,92vw);background:#161922ee;border:1px solid #2a2e3a;border-radius:18px;padding:32px 30px;box-shadow:0 20px 60px #0008}}\
         h1{{font-size:24px;margin:0 0 14px;background:linear-gradient(90deg,#2bd4ee,#e04bd6);-webkit-background-clip:text;background-clip:text;color:transparent}}\
         .who{{display:flex;align-items:center;gap:14px;margin:18px 0}}.who img{{width:56px;height:56px;border-radius:50%;border:3px solid #2bd4ee}}\
         .code{{font:600 26px ui-monospace,Consolas,monospace;letter-spacing:.12em;color:#fff;background:#0f1118;border-radius:10px;padding:8px 14px;display:inline-block}}\
         input[type=text]{{width:100%;box-sizing:border-box;font:600 22px ui-monospace,Consolas,monospace;letter-spacing:.1em;text-transform:uppercase;padding:12px;border-radius:10px;border:1px solid #333a4a;background:#0f1118;color:#fff}}\
         button{{width:100%;margin-top:18px;padding:14px;border:0;border-radius:12px;font:600 18px system-ui,sans-serif;background:#5865f2;color:#fff;cursor:pointer}}\
         .rules{{border-top:1px solid #2a2e3a;margin-top:18px;padding-top:6px}}.rules ul{{padding-left:20px;color:#cfd3dc;font-size:15px}}.rules li{{margin:6px 0}}a{{color:#2bd4ee}}\
         label{{display:flex;gap:10px;align-items:flex-start;margin:10px 0;color:#cfd3dc}}.dim{{color:#8a90a0;font-size:15px}}</style>\
         <main><h1>{t}</h1>{body}</main></html>",
        t = esc(title)
    );
    let mut r = (status, Html(html)).into_response();
    secure(&mut r);
    r
}

/// A page with a box for a code. The answer to the code is a redirect to Discord, or to the site for an app's, and browsers
/// hold the form to that as well: a rule that names neither makes the button do nothing.
fn code_page(a: &Accounts, status: StatusCode, title: &str, before: &str) -> Response {
    let form = "<p>Type the code your game shows.</p><form method=get action='/link'>\
         <input type=text name=code maxlength=9 autocomplete=off autofocus placeholder='K7Q2-M9XD'>\
         <button>Continue with Discord</button></form>";
    let mut r = page(status, title, &format!("{before}{form}"));
    let site = a.apps().map(|apps| apps.site.as_str()).unwrap_or_default();
    secure_with(&mut r, format!("'self' https://discord.com {site}").trim_end());
    r
}

fn confirm_form(o: &OAuth, user: &DiscordUser, code: &str, tied: Option<&str>, form: &str) -> String {
    let avatar = discord::avatar_url(&user.id, user.avatar.as_deref());
    let what = match tied {
        Some(name) => format!("Your gamertag <b>{}</b> signs in there too.", esc(name)),
        None => "You'll pick your gamertag in the game next.".to_string(),
    };
    let r = &o.rules_page;
    let mut boxes = String::new();
    if !o.agreement.is_empty() {
        boxes.push_str("<div class=rules>");
        if let Some(t) = &r.intro {
            boxes.push_str(&format!("<p>{}</p>", esc(t)));
        }
        if !r.rules.is_empty() {
            boxes.push_str("<ul>");
            for rule in &r.rules {
                boxes.push_str(&format!("<li>{}</li>", esc(rule)));
            }
            boxes.push_str("</ul>");
        }
        if let Some(u) = &r.url {
            boxes.push_str(&format!("<p><a href='{}' target=_blank rel=noopener>Read all the rules</a></p>", esc(u)));
        }
        for (i, s) in o.agreement.iter().enumerate() {
            boxes.push_str(&format!("<label><input type=checkbox name=agree value={} required> <span>{}</span></label>", i + 1, esc(s)));
        }
        boxes.push_str("</div>");
    }
    format!(
        "<div class=who><img src='{avatar}' alt=''><div><b>{shown}</b><br><span class=dim>@{user}</span></div></div>\
         <p>Sign in on the game showing this code?</p><p><span class=code>{code}</span></p><p class=dim>{what}</p>\
         <p class=dim>If you didn't start this on your own game just now, close this page: someone else would get your account.</p>\
         <form method=post action='/discord/confirm'><input type=hidden name=form value='{form}'>{boxes}<button>Sign in</button></form>",
        avatar = esc(&avatar),
        shown = esc(user.shown()),
        user = esc(&user.username),
        code = esc(code),
    )
}

/// Link Discord's confirmation: the gamertag and the Discord account it is tied to, the code, the agreement.
fn link_form(o: &OAuth, user: &DiscordUser, code: &str, name: &str, form: &str) -> String {
    let page = confirm_form(o, user, code, None, form);
    page.replacen("<p>Sign in on the game showing this code?</p>", &format!("<p>Link <b>{}</b> to @{} on the game showing this code?</p>", esc(name), esc(&user.username)), 1)
        .replacen("<p class=dim>You'll pick your gamertag in the game next.</p>", "<p class=dim>One Discord account has one gamertag: this one, from now on.</p>", 1)
        .replacen("<button>Sign in</button>", "<button>Link</button>", 1)
}

fn expired_page() -> Response {
    page(StatusCode::NOT_FOUND, "This sign-in is over", "<p>It was used already, or it's older than 10 minutes. Start again in the game.</p>")
}

fn too_many_page(wait_ms: u64) -> Response {
    page(StatusCode::TOO_MANY_REQUESTS, "Slow down", &format!("<p>Too many tries from here. Wait {} min.</p>", wait_ms.div_ceil(60_000).max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_is_as_old_as_its_token() {
        // 2026-12-23T10:00:00Z, and how Discord writes when a token made then ends.
        let made = 1_798_020_000;
        for expires in ["2026-12-30T10:00:00.123000+00:00", "2026-12-30T10:00:00+00:00", "2026-12-30T10:00:00Z"] {
            assert_eq!(signed_in_ago(expires, made + 90), Some(90), "{expires}");
        }
        assert_eq!(signed_in_ago("2028-03-07T00:00:00Z", 1_835_395_200 + 5), Some(5), "made on a 29 February");
        assert_eq!(signed_in_ago("2027-01-06T10:00:00Z", made), Some(0), "a clock that is behind");
        for bad in ["", "2026-12-30", "2026-12-30T10:00:00+02:00", "2026-12-30 10:00:00Z", "tomorrow, at ten o'clock"] {
            assert_eq!(signed_in_ago(bad, made), None, "{bad}");
        }
    }

    fn user(username: &str, global: Option<&str>) -> DiscordUser {
        DiscordUser { id: "175928847299117063".into(), username: username.into(), global_name: global.map(str::to_string), avatar: None }
    }

    #[test]
    fn a_suggested_gamertag_is_a_valid_free_one() {
        let free = |_: &str| false;
        assert_eq!(suggest(&user("anarqz", Some("Anarqz Prime")), free), "anarqz"); // the handle first
        assert_eq!(suggest(&user("an.arqz", None), free), "an_arqz");
        assert_eq!(suggest(&user("xy", None), free), "xy_");
        assert_eq!(suggest(&user("a_very_long_username_indeed", None), free), "a_very_long_user");
        assert_eq!(suggest(&user("___", Some("José María")), free), "Jose_Maria"); // nothing usable in the handle
        assert_eq!(suggest(&user("___", Some("日本")), free), "Player");
        let taken = |n: &str| ["anarqz", "anarqz2"].contains(&n);
        assert_eq!(suggest(&user("anarqz", None), taken), "anarqz3");
        let long_taken = |n: &str| n == "sixteencharsname";
        assert_eq!(suggest(&user("sixteencharsname", None), long_taken), "sixteencharsnam2");
    }
    #[test]
    fn codes_read_as_typed() {
        let c = new_code();
        assert_eq!(c.len(), CODE_LEN);
        assert!(c.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert_eq!(shown_code("K7Q2M9XD"), "K7Q2-M9XD");
        assert_eq!(typed_code(" k7q2-m9xd "), "K7Q2M9XD");
    }

    #[test]
    fn pages_escape() {
        assert_eq!(esc("<b>\"x\"&'"), "&lt;b&gt;&quot;x&quot;&amp;&#39;");
    }
}
