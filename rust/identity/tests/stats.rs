// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! `GET /admin/stats`: counts and initials, for this machine, with a token that opens nothing else.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use identity::http::{router, Accounts, NoSeats, MAX_INITIALS};
use identity::presence::Activity;
use identity::registry::Registry;
use serde_json::{json, Value};
use tower::ServiceExt;

const NOW: u64 = 1_800_000_000_000;

fn accounts() -> Accounts {
    let registry = Registry::open(None, &[], 30).unwrap();
    Accounts::new(registry, Some("admin".into()), Arc::new(|| NOW), Arc::new(NoSeats))
        .with_games([("mkwmp".to_string(), "MKW".to_string()), ("starfoxmp".to_string(), "Star Fox".to_string())].into())
}

fn app(accounts: Accounts, peer: &str) -> Router {
    router(accounts, "/identity/v1").layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
}

async fn get(app: &Router, path: &str, token: &str, proxied: bool) -> (StatusCode, Value) {
    let mut r = Request::get(format!("/identity/v1/admin/{path}")).header("authorization", format!("Bearer {token}"));
    if proxied {
        r = r.header("cf-connecting-ip", "127.0.0.1");
    }
    let res = app.clone().oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn counts_without_names_or_unknown_games() {
    let a = accounts().with_stats_token(Some("stats".into()));
    {
        let mut p = a.presence().lock().unwrap();
        for (name, game) in [("AnaLu", Some("mkwmp")), ("Bia", Some("made-up")), ("Caio", None)] {
            let t = p.sign_in(name, "h", NOW);
            p.set_activity(&t, game.map(|g| Activity { game: g.into(), server: "https://play.example.net".into(), joinable: true }));
        }
    }
    let (st, v) = get(&app(a, "127.0.0.1:4000"), "stats", "stats", false).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v, json!({
        "registered": 0, "online": 3, "playing": 2, "otherGames": 1,
        "games": {"mkwmp": {"playing": 1, "initials": ["AL"]}, "starfoxmp": {"playing": 0, "initials": []}},
    }));
}

#[tokio::test]
async fn only_from_here_and_only_the_stats() {
    let a = accounts().with_stats_token(Some("stats".into()));
    let here = app(a.clone(), "127.0.0.1:4000");
    assert_eq!(get(&here, "stats", "admin", false).await.0, StatusCode::OK);
    assert_eq!(get(&here, "stats", "wrong", false).await.0, StatusCode::FORBIDDEN);
    assert_eq!(get(&here, "stats", "stats", true).await.0, StatusCode::FORBIDDEN, "through the proxy");
    assert_eq!(get(&app(a, "198.51.100.7:4000"), "stats", "stats", false).await.0, StatusCode::FORBIDDEN);
    for path in ["profiles", "bans", "reports"] {
        assert_eq!(get(&here, path, "stats", false).await.0, StatusCode::FORBIDDEN, "{path}");
    }
    // No stats token set, or an empty file: nobody reads it without the admin token.
    for none in [None, Some(String::new())] {
        let here = app(accounts().with_stats_token(none), "127.0.0.1:4000");
        assert_eq!(get(&here, "stats", "", false).await.0, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn a_banned_or_lapsed_player_is_gone_and_the_list_is_bounded() {
    let a = accounts().with_stats_token(Some("stats".into()));
    let play = |name: &str, seen: u64| {
        let mut p = a.presence().lock().unwrap();
        let t = p.sign_in(name, "h", seen);
        p.set_activity(&t, Some(Activity { game: "mkwmp".into(), server: "https://play.example.net".into(), joinable: false }));
    };
    play("Lapsed", NOW - identity::presence::TTL_MS - 1);
    play("Banned", NOW);
    let here = app(a.clone(), "127.0.0.1:4000");
    let game = |v: &Value| v["games"]["mkwmp"].clone();
    assert_eq!(game(&get(&here, "stats", "stats", false).await.1), json!({"playing": 1, "initials": ["B"]}));
    a.apply_ban("Banned", None, "test", "").unwrap();
    assert_eq!(game(&get(&here, "stats", "stats", false).await.1), json!({"playing": 0, "initials": []}));

    for i in 0..MAX_INITIALS + 5 {
        play(&format!("player{i}"), NOW);
    }
    let g = game(&get(&here, "stats", "stats", false).await.1);
    assert_eq!((g["playing"].as_u64(), g["initials"].as_array().unwrap().len()), (Some(MAX_INITIALS as u64 + 5), MAX_INITIALS));
}
