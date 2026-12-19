// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Game servers' stats snapshots: the network's own game servers upload what their games keep (ratings, records),
//! and the Identity Provider keeps the latest one per game per server, so one place holds every server's stats.
//!
//! - `PUT /identity/v1/snapshots/<game>` with `Authorization: Bearer <that server's token>` and a JSON object as the
//!   body (`Content-Encoding: gzip` allowed): kept as `<dir>/<game>/<server>.json`, replacing that server's last one.
//!   `201 {"server", "game", "bytes"}`.
//!   - 401 `UNAUTHORIZED`: not one of `[[snapshots.server]]`'s tokens (a community server keeps its stats on its own
//!     Identity Provider).
//!   - 403 `GAME_NOT_ALLOWED`: that server may not upload for that game.
//!   - 429 `TOO_MANY_REQUESTS` with `Retry-After`: its last upload for that game is younger than `min_interval_secs`.
//!   - 413 `TOO_LARGE`: over `max_bytes` (after gzip is undone). 400 `BAD_SNAPSHOT`: not a JSON object.
//!
//! What is in a snapshot is the game's business; the Identity Provider only checks it is a JSON object. Which
//! server sent it is known from the token alone, never from the body.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use axum::{Json, Router};
use serde_json::json;

use crate::http::{bearer, error, too_many, Clock};

/// The shortest token a server may be given.
pub const MIN_TOKEN: usize = 32;

struct Server {
    id: String,
    token: String,
    games: Vec<String>,
}

pub struct Snapshots {
    dir: PathBuf,
    max_bytes: usize,
    gap_ms: u64,
    servers: Vec<Server>,
    /// When each (server, game) last had an upload taken, in ms.
    last: Mutex<HashMap<(String, String), u64>>,
    clock: Clock,
}

/// One server's latest snapshot of a game.
pub struct Snapshot {
    pub server: String,
    /// When it was taken, in ms.
    pub received: u64,
    pub body: serde_json::Value,
}

impl Snapshots {
    /// `servers`: (id, token, games). The folder is made if missing; the time of each kept file counts as its server's
    /// last upload, so a restart opens no early second one.
    pub fn new(dir: impl Into<PathBuf>, max_bytes: usize, min_interval_secs: u64, servers: Vec<(String, String, Vec<String>)>, clock: Clock) -> Result<Self, String> {
        let dir = dir.into();
        if let Some((id, _, _)) = servers.iter().find(|(_, t, _)| t.len() < MIN_TOKEN) {
            return Err(format!("snapshots: {id}'s token is shorter than {MIN_TOKEN} characters"));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("snapshots: making {}: {e}", dir.display()))?;
        let servers: Vec<Server> = servers.into_iter().map(|(id, token, games)| Server { id, token, games }).collect();
        let mut last = HashMap::new();
        for s in &servers {
            for g in &s.games {
                let kept = file_of(&dir, g, &s.id).metadata().and_then(|m| m.modified()).ok();
                if let Some(ms) = kept.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64) {
                    last.insert((s.id.clone(), g.clone()), ms);
                }
            }
        }
        Ok(Self { dir, max_bytes, gap_ms: min_interval_secs * 1000, servers, last: Mutex::new(last), clock })
    }

    /// From `[snapshots]`; None when it lists no server (nobody may upload).
    pub fn from_config(cfg: &config::SnapshotsCfg, clock: Clock) -> Result<Option<Self>, String> {
        if cfg.server.is_empty() {
            return Ok(None);
        }
        let mut servers = Vec::new();
        for s in &cfg.server {
            let token = std::fs::read_to_string(&s.token_file).map_err(|e| format!("reading {}: {e}", s.token_file.display()))?;
            servers.push((s.id.clone(), token.trim().to_string(), s.games.clone()));
        }
        Self::new(&cfg.dir, cfg.max_bytes, cfg.min_interval_secs, servers, clock).map(Some)
    }

    pub fn server_ids(&self) -> Vec<&str> {
        self.servers.iter().map(|s| s.id.as_str()).collect()
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// The server whose token was sent; every token is compared in full, so timing tells nothing.
    fn server_of(&self, sent: &str) -> Option<&Server> {
        let mut found = None;
        for s in &self.servers {
            let (a, b) = (sent.as_bytes(), s.token.as_bytes());
            let same = a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
            if same {
                found = Some(s);
            }
        }
        found
    }

    /// Every listed server's latest snapshot of a game that is still readable, oldest server id first.
    pub fn latest(&self, game: &str) -> Vec<Snapshot> {
        let mut out = Vec::new();
        for s in self.servers.iter().filter(|s| s.games.iter().any(|g| g == game)) {
            let path = file_of(&self.dir, game, &s.id);
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(body) = serde_json::from_slice(&bytes) else { continue };
            let received = path.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
            out.push(Snapshot { server: s.id.clone(), received, body });
        }
        out
    }
}

fn file_of(dir: &Path, game: &str, server: &str) -> PathBuf {
    dir.join(game).join(format!("{server}.json"))
}

/// The routes, or none without servers.
pub fn router(snapshots: Option<Arc<Snapshots>>, prefix: &str) -> Router {
    let Some(s) = snapshots else { return Router::new() };
    let limit = s.max_bytes;
    Router::new()
        .route(&format!("{prefix}/snapshots/:game"), put(upload))
        .layer(axum::extract::DefaultBodyLimit::max(limit))
        .with_state(s)
}

async fn upload(State(s): State<Arc<Snapshots>>, UrlPath(game): UrlPath<String>, h: HeaderMap, body: Bytes) -> Response {
    let Some(server) = s.server_of(bearer(&h).unwrap_or("")) else {
        return error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "only this network's own game servers upload snapshots");
    };
    if !server.games.contains(&game) {
        return error(StatusCode::FORBIDDEN, "GAME_NOT_ALLOWED", format!("{} may not upload for {game}", server.id));
    }
    let body = match decoded(&h, &body, s.max_bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !matches!(serde_json::from_slice::<serde_json::Value>(&body), Ok(serde_json::Value::Object(_))) {
        return error(StatusCode::BAD_REQUEST, "BAD_SNAPSHOT", "a snapshot is a JSON object");
    }
    // Taken under the lock, so two uploads at once can't both pass; given back if the write fails.
    let key = (server.id.clone(), game.clone());
    let now = (s.clock)();
    let before = {
        let mut last = s.last.lock().unwrap();
        let before = last.get(&key).copied();
        if let Some(t) = before {
            if now < t + s.gap_ms {
                return too_many(t + s.gap_ms - now);
            }
        }
        last.insert(key.clone(), now);
        before
    };
    let path = file_of(&s.dir, &game, &server.id);
    let len = body.len();
    let written = tokio::task::spawn_blocking(move || write_atomically(&path, &body)).await.unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = written {
        let mut last = s.last.lock().unwrap();
        match before {
            Some(t) => last.insert(key, t),
            None => last.remove(&key),
        };
        eprintln!("snapshots: {} {game}: not kept: {e}", server.id);
        return error(StatusCode::SERVICE_UNAVAILABLE, "NOT_KEPT", "the snapshot could not be kept; try again later");
    }
    eprintln!("snapshots: {} {game}: {len} bytes", server.id);
    let mut r = (StatusCode::CREATED, Json(json!({"server": server.id, "game": game, "bytes": len}))).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r
}

/// The body with any gzip undone, at most `max` bytes.
#[allow(clippy::result_large_err)]
fn decoded(h: &HeaderMap, body: &Bytes, max: usize) -> Result<Vec<u8>, Response> {
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, "TOO_LARGE", format!("at most {max} bytes"));
    match h.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_ascii_lowercase()) {
        None => (body.len() <= max).then(|| body.to_vec()).ok_or_else(too_large),
        Some(e) if e == "identity" => (body.len() <= max).then(|| body.to_vec()).ok_or_else(too_large),
        Some(e) if e == "gzip" => {
            let mut out = Vec::new();
            let read = flate2::read::GzDecoder::new(&body[..]).take(max as u64 + 1).read_to_end(&mut out);
            match read {
                Ok(_) if out.len() > max => Err(too_large()),
                Ok(_) => Ok(out),
                Err(_) => Err(error(StatusCode::BAD_REQUEST, "BAD_SNAPSHOT", "the gzip body could not be read")),
            }
        }
        Some(_) => Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "BAD_ENCODING", "gzip or none")),
    }
}

/// Write beside it, then rename over it: a reader sees the old file or the new one, never half of one.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("snapshot")));
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
