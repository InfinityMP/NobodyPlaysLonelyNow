// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! `PUT /snapshots/<game>`: only the listed servers, only their games, one upload per gap, size-capped, kept per server.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use identity::snapshots::{router, Snapshots};
use tower::ServiceExt;

const SAO: &str = "sao-token-0123456789abcdef0123456789abcdef";
const FRA: &str = "fra-token-0123456789abcdef0123456789abcdef";
const START: u64 = 1_800_000_000_000;

struct Setup {
    app: Router,
    snaps: Arc<Snapshots>,
    clock: Arc<AtomicU64>,
    dir: std::path::PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn setup(name: &str) -> Setup {
    let dir = std::env::temp_dir().join(format!("npln-snapshots-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let clock = Arc::new(AtomicU64::new(START));
    let c = clock.clone();
    let servers = vec![
        ("mkwmp-sao-1".to_string(), SAO.to_string(), vec!["mkwmp".to_string()]),
        ("mkwmp-fra-1".to_string(), FRA.to_string(), vec!["mkwmp".to_string(), "deluxekartmp".to_string()]),
    ];
    let snaps = Arc::new(Snapshots::new(&dir, 1024, 570, servers, Arc::new(move || c.load(Ordering::SeqCst))).unwrap());
    Setup { app: router(Some(snaps.clone()), "/identity/v1"), snaps, clock, dir }
}

async fn put(app: &Router, game: &str, token: &str, body: Vec<u8>, gzip: bool) -> (StatusCode, Option<String>) {
    let mut r = Request::put(format!("/identity/v1/snapshots/{game}")).header("authorization", format!("Bearer {token}")).header("content-type", "application/json");
    if gzip {
        r = r.header("content-encoding", "gzip");
    }
    let res = app.clone().oneshot(r.body(Body::from(body)).unwrap()).await.unwrap();
    let retry = res.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string());
    (res.status(), retry)
}

fn json(v: &str) -> Vec<u8> {
    v.as_bytes().to_vec()
}

#[tokio::test]
async fn only_listed_servers_and_their_games() {
    let s = setup("who");
    assert_eq!(put(&s.app, "mkwmp", "community-server-token-0123456789abcdef", json("{}"), false).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(put(&s.app, "mkwmp", "", json("{}"), false).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(put(&s.app, "deluxekartmp", SAO, json("{}"), false).await.0, StatusCode::FORBIDDEN);
    assert_eq!(put(&s.app, "mkwmp", SAO, json(r#"{"vr":[["a",1000]]}"#), false).await.0, StatusCode::CREATED);
    assert_eq!(put(&s.app, "deluxekartmp", FRA, json("{}"), false).await.0, StatusCode::CREATED);
    // each server keeps its own file
    assert_eq!(put(&s.app, "mkwmp", FRA, json(r#"{"vr":[["b",1200]]}"#), false).await.0, StatusCode::CREATED);
    let mut kept: Vec<(String, String)> = s.snaps.latest("mkwmp").into_iter().map(|x| (x.server, x.body["vr"][0][0].as_str().unwrap().to_string())).collect();
    kept.sort();
    assert_eq!(kept, [("mkwmp-fra-1".to_string(), "b".to_string()), ("mkwmp-sao-1".to_string(), "a".to_string())]);
    assert!(s.dir.join("mkwmp").join("mkwmp-sao-1.json").exists());
}

#[tokio::test]
async fn one_upload_per_gap_per_game_per_server() {
    let s = setup("gap");
    assert_eq!(put(&s.app, "mkwmp", SAO, json(r#"{"n":1}"#), false).await.0, StatusCode::CREATED);
    s.clock.fetch_add(569_000, Ordering::SeqCst);
    let (st, retry) = put(&s.app, "mkwmp", SAO, json(r#"{"n":2}"#), false).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry.as_deref(), Some("1"));
    // another server, or the same server's other game, has its own gap
    assert_eq!(put(&s.app, "mkwmp", FRA, json("{}"), false).await.0, StatusCode::CREATED);
    s.clock.fetch_add(1_000, Ordering::SeqCst);
    assert_eq!(put(&s.app, "mkwmp", SAO, json(r#"{"n":3}"#), false).await.0, StatusCode::CREATED);
    let sao = s.snaps.latest("mkwmp").into_iter().find(|x| x.server == "mkwmp-sao-1").unwrap();
    assert_eq!(sao.body["n"], 3);
}

#[tokio::test]
async fn refused_uploads_spend_no_gap() {
    let s = setup("refused");
    assert_eq!(put(&s.app, "mkwmp", SAO, json("[1,2]"), false).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(put(&s.app, "mkwmp", SAO, json("not json"), false).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(put(&s.app, "mkwmp", SAO, vec![b' '; 2048], false).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(put(&s.app, "mkwmp", SAO, json("{}"), false).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn gzip_is_undone_and_capped_after() {
    let s = setup("gzip");
    let gz = |raw: &[u8]| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    };
    // small when sent, too large once undone
    let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(4096));
    assert_eq!(put(&s.app, "mkwmp", SAO, gz(big.as_bytes()), true).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(put(&s.app, "mkwmp", SAO, b"not gzip".to_vec(), true).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(put(&s.app, "mkwmp", SAO, gz(br#"{"ok":true}"#), true).await.0, StatusCode::CREATED);
    assert_eq!(s.snaps.latest("mkwmp")[0].body["ok"], true);
}

#[tokio::test]
async fn a_restart_keeps_the_gap() {
    let s = setup("restart");
    assert_eq!(put(&s.app, "mkwmp", SAO, json("{}"), false).await.0, StatusCode::CREATED);
    // a new process: the file's time is its last upload (real time, as files have)
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let again = Snapshots::new(&s.dir, 1024, 570, vec![("mkwmp-sao-1".into(), SAO.into(), vec!["mkwmp".into()])], Arc::new(move || now)).unwrap();
    let app = router(Some(Arc::new(again)), "/identity/v1");
    assert_eq!(put(&app, "mkwmp", SAO, json("{}"), false).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn short_tokens_are_refused() {
    let dir = std::env::temp_dir().join(format!("npln-snapshots-test-short-{}", std::process::id()));
    let r = Snapshots::new(&dir, 1024, 570, vec![("x".into(), "short".into(), vec!["mkwmp".into()])], Arc::new(|| START));
    assert!(r.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn no_servers_no_route() {
    let app = router(None, "/identity/v1");
    assert_eq!(put(&app, "mkwmp", SAO, json("{}"), false).await.0, StatusCode::NOT_FOUND);
}
