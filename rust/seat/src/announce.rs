// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! This seat server's place in a server directory (a beholder: https://github.com/InfinityMP/beholder), kept by Infinity's SDK: it signs the
//! announces, renews them every 30 s, sooner when the counts change, and logs what comes of them when that changes, never the key.
//!
//! The key is in `[announce] key_file`: an app's secret as the network's site shows it (`secret_<app>_...`, the same on all of its
//! developer's servers, which makes them the app's own), or a seed of this server's own, made on the first start.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as B64STD, URL_SAFE_NO_PAD as B64};
use base64::Engine;
use ed25519_dalek::SigningKey;
use infinity::server::{Config, Info, MetaValue, Server};

use crate::http::AppState;
use crate::listing::{Listing, MAX_COUNT};

/// How often the SDK is told the live counts.
const TELL_EVERY: Duration = Duration::from_secs(5);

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
    /// What [`load_or_create_key`] reads. The SDK's own files are beside it.
    pub key_file: PathBuf,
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
            key_file,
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

    /// What the list says of this server now.
    pub fn info(&self, seated: usize, queued: usize) -> Info {
        let l = self.listing(seated, queued);
        Info {
            name: l.name,
            region: l.region,
            players: l.seated,
            max: l.capacity,
            details: [("queued".to_string(), MetaValue::Int(l.queued.into()))].into(),
        }
    }

    /// The SDK's server, with this server's key. It says nothing to the directory before it is told what to say.
    pub fn open(&self) -> Result<Server, String> {
        let secret = app_secret(&self.key_file)?;
        // The SDK writes its own keys in another form: it gets a copy, so that a server of before still reads the first.
        let mut copy = self.key_file.clone().into_os_string();
        copy.push(".sdk");
        let copy = PathBuf::from(copy);
        if secret.is_none() {
            let text = format!("{}\n", B64STD.encode(load_or_create_key(&self.key_file)?.to_bytes()));
            if std::fs::read_to_string(&copy).ok().as_ref() != Some(&text) {
                let _ = std::fs::remove_file(&copy);
                write_secret(&copy, text.as_bytes()).map_err(|e| format!("{}: {e}", copy.display()))?;
            }
        }
        // The game is listed under the id it has there, and an app's secret may be of its short one (another app's is refused).
        let (id, listed) = (product::get().id, product::get().game);
        let short = secret.as_ref().is_some_and(|s| s.starts_with(&format!("secret_{id}_")));
        // A server that keeps its own accounts has no use for the network's keys, nor for its list of apps.
        let own_accounts = self.identity.is_none();
        Server::open(Config {
            secret_key: secret.unwrap_or_default(),
            game: if short { id } else { listed }.into(),
            version: product::get().version.into(),
            address: self.endpoint.clone(),
            key_file: copy,
            identity: self.identity.clone().unwrap_or_default(),
            beholder: self.beholder.clone(),
            log: infinity::Log::new(move |line| {
                if !(own_accounts && line.starts_with("the network's ")) {
                    println!("announce: {line}");
                }
            }),
            ..Config::default()
        })
    }
}

/// The app's secret, when that is what the key file holds.
fn app_secret(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|t| t.starts_with("secret_"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// This server's own announce key: read the base64url seed, or make one (0600) on first start.
pub fn load_or_create_key(path: &Path) -> Result<SigningKey, String> {
    let shown = |e: std::io::Error| format!("{}: {e}", path.display());
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let seed: [u8; 32] = B64
                .decode(text.trim())
                .ok()
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| format!("{}: not an app's secret, nor a base64url Ed25519 seed", path.display()))?;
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

/// Tells the SDK the live counts now. False: it won't list what these settings say.
pub fn tell(server: &Server, s: &Settings, state: &AppState) -> bool {
    let (seated, queued) = {
        let st = state.roster().lock().unwrap().status(state.now());
        (st.seated, st.queued)
    };
    server.announce(s.info(seated, queued)) == infinity::code::OK
}

/// Announce until the process ends.
pub fn spawn(server: Server, s: Settings, state: AppState) {
    println!("announce: to a beholder as \"{}\" ({})", s.name, s.endpoint);
    tokio::spawn(async move {
        let mut refused = false;
        loop {
            let ok = tell(&server, &s, &state);
            if !ok && !refused {
                eprintln!("announce: these settings can't be listed: name, region, endpoint or capacity");
            }
            refused = !ok;
            tokio::time::sleep(TELL_EVERY).await;
        }
    });
}