// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Announcing this seat server to a beholder: a signed announce at start, then every 30 s ± 3 s.
//! (`POST /v2/<product game>/announce`, https://github.com/InfinityMP/beholder). A 429 waits its Retry-After (default 60 s, at most
//! 300 s); any other answer or a network failure keeps the cadence. Logs the outcome when it
//! changes, never the key.

use std::path::Path;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as B64STD, URL_SAFE_NO_PAD as B64};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use rand::Rng;

use crate::http::AppState;
use crate::listing::{Listing, MAX_COUNT};

pub const INTERVAL_SECS: u64 = 30;
const JITTER_SECS: u64 = 3;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Everything an announce needs but the live counts.
pub struct Settings {
    /// The beholder's base URL, no trailing `/`.
    pub beholder: String,
    pub endpoint: String,
    pub name: String,
    pub region: String,
    pub capacity: u32,
    /// The Identity Provider's URL, under remote identity: the players' accounts are kept there.
    pub identity: Option<String>,
    pub key: SigningKey,
}

impl Settings {
    /// From the config; `Ok(None)` when no beholder is set. Breaking a field rule is an error, so
    /// the server refuses to start rather than be refused every 30 s.
    pub fn from_config(cfg: &config::ServerConfig) -> Result<Option<Self>, String> {
        let a = &cfg.announce;
        let base = a.beholder_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Ok(None);
        }
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err("[announce] beholder_url must start with http:// or https://".into());
        }
        let key_file = match (&a.key_file, &cfg.ticket.private_key_file) {
            (Some(p), _) => p.clone(),
            (None, Some(t)) => t.with_file_name("beholder-ed25519.key"),
            (None, None) => return Err("set [announce] key_file (or [ticket] private_key_file)".into()),
        };
        let name = if a.name.trim().is_empty() { cfg.server.name.trim() } else { a.name.trim() };
        let s = Self {
            beholder: base.to_string(),
            endpoint: a.endpoint.trim().trim_end_matches('/').to_string(),
            name: name.to_string(),
            region: a.region.trim().to_string(),
            capacity: u32::try_from(cfg.seats.capacity).unwrap_or(u32::MAX),
            identity: cfg.identity.is_remote().then(|| cfg.identity.url.clone()),
            key: load_or_create_key(&key_file)?,
        };
        if let Err(field) = s.listing(0, 0).check() {
            let setting = match field {
                "endpoint" => "[announce] endpoint (http(s)://host[:port], public, no path)",
                "name" => "[announce] name (1-48 characters)",
                "region" => "[announce] region (up to 16 of A-Z a-z 0-9 -)",
                "capacity" => "[seats] capacity (at most 100000 to announce)",
                other => other,
            };
            return Err(format!("{setting} can't be announced"));
        }
        Ok(Some(s))
    }

    pub fn listing(&self, seated: usize, queued: usize) -> Listing {
        let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Listing {
            endpoint: self.endpoint.clone(),
            name: self.name.clone(),
            region: self.region.clone(),
            version: product::get().version.into(),
            capacity: self.capacity,
            seated: clamp(seated).min(self.capacity),
            queued: clamp(queued).min(MAX_COUNT),
        }
    }

    pub fn public_key(&self) -> String {
        B64STD.encode(self.key.verifying_key().as_bytes())
    }

    /// An announce: its body and the `Beholder-Signature` over
    /// "beholder-v2\nannounce\n<product game>\n\n" + body (the key is standard base64 there).
    pub fn signed(&self, seated: usize, queued: usize, issued_at: u64) -> (Vec<u8>, String) {
        let f = self.listing(seated, queued);
        let mut body = serde_json::json!({
            "publicKey": self.public_key(),
            "issuedAt": issued_at,
            "name": f.name,
            "region": f.region,
            "version": f.version,
            "players": f.seated,
            "capacity": f.capacity,
            "meta": {"queued": f.queued},
            "endpoint": f.endpoint,
        });
        // Beholders that know it list it; a mod then keeps one account for every server naming the same URL.
        if let Some(id) = &self.identity {
            body["identity"] = serde_json::json!(id);
        }
        let body = serde_json::to_vec(&body).expect("plain JSON");
        let mut msg = format!("beholder-v2\nannounce\n{}\n\n", product::get().game).into_bytes();
        msg.extend_from_slice(&body);
        let sig = B64STD.encode(self.key.sign(&msg).to_bytes());
        (body, sig)
    }
}

/// The announce key: read the base64url seed, or make one (0600) on first start.
pub fn load_or_create_key(path: &Path) -> Result<SigningKey, String> {
    let shown = |e: std::io::Error| format!("{}: {e}", path.display());
    match std::fs::read_to_string(path) {
        Ok(text) => {
            // An app's secret, as the network's site shows it: `secret_<app>_<seed>`, the same on all of its developer's servers.
            let text = text.trim();
            let seed = text.strip_prefix("secret_").and_then(|t| t.split_once('_')).map_or(text, |(_, seed)| seed);
            let seed: [u8; 32] = B64
                .decode(seed)
                .ok()
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| format!("{}: not a base64url Ed25519 seed", path.display()))?;
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SigningKey::generate(&mut rand::rngs::OsRng);
            write_secret(path, format!("{}\n", B64.encode(key.to_bytes())).as_bytes()).map_err(shown)?;
            println!("announce: made a new server key in {}", path.display());
            Ok(key)
        }
        Err(e) => Err(shown(e)),
    }
}

fn write_secret(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(bytes)
}

/// One announce now: the outcome (`listed`, `429`, `HTTP <code> <error>`, `timeout`, `connect`,
/// `other`) and the wait before the next.
pub async fn once(http: &reqwest::Client, s: &Settings, state: &AppState) -> (String, Duration) {
    let (seated, queued) = {
        let st = state.roster().lock().unwrap().status(state.now());
        (st.seated, st.queued)
    };
    let now = state.now() / 1000;
    let normal = Duration::from_secs(INTERVAL_SECS - JITTER_SECS + rand::thread_rng().gen_range(0..=2 * JITTER_SECS));
    let (body, sig) = s.signed(seated, queued, now);
    let sent = http
        .post(format!("{}/v2/{}/announce", s.beholder, product::get().game))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("Beholder-Signature", sig)
        .body(body)
        .timeout(TIMEOUT)
        .send()
        .await;
    match sent {
        Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
            let wait = r
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                .unwrap_or(60)
                .clamp(1, 300);
            ("429".into(), Duration::from_secs(wait))
        }
        Ok(r) if r.status().is_success() => ("listed".into(), normal),
        Ok(r) => {
            let code = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            if code == 404 && !text.contains("UNKNOWN_GAME") {
                return ("this address is no Beholder that knows /v2 (https://github.com/InfinityMP/beholder); this server is not listed".into(), normal);
            }
            let why = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    let e = &v["error"];
                    Some(format!("{} {}", e["code"].as_str()?, e["field"].as_str().unwrap_or("")).trim().to_string())
                })
                .unwrap_or_default();
            (format!("HTTP {code} {why}").trim().to_string(), normal)
        }
        Err(e) if e.is_timeout() => ("timeout".into(), normal),
        Err(e) if e.is_connect() => ("connect".into(), normal),
        Err(_) => ("other".into(), normal),
    }
}

/// Announce until the process ends.
pub fn spawn(s: Settings, state: AppState) {
    println!("announce: to a beholder as \"{}\" ({}), every {INTERVAL_SECS} s", s.name, s.endpoint);
    println!("announce: this server's public key is {}", s.public_key());
    tokio::spawn(async move {
        let http = reqwest::Client::builder().user_agent(format!("{}-seat/{}", product::get().id, product::get().version)).build().unwrap_or_default();
        let mut last = String::new();
        loop {
            let (outcome, wait) = once(&http, &s, &state).await;
            if outcome != last {
                println!("announce: {outcome}");
                last = outcome;
            }
            tokio::time::sleep(wait).await;
        }
    });
}
