// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Only mods at or above the server's minimum get a seat (`[seats] min_mod_version`, `latest_mod_url`).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use seat::http::{router, AppState};
use seat::modver::{ModGate, Version};
use seat::registry::Registry;
use seat::roster::{Roster, Rules};
use serde_json::{json, Value};
use ticket::Issuer;
use tower::ServiceExt;

const NOW: u64 = 1_800_000_000_000;

fn app(gate: Arc<ModGate>) -> axum::Router {
    let rules = Rules { capacity: 5, lobby_endpoint: "203.0.113.5:8905".into(), ..Rules::default() };
    let roster = Roster::new(rules, Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
    let registry = Registry::open(None, &[], 30).unwrap();
    let st = AppState::new(roster, registry, vec![], None, Arc::new(|| NOW)).with_mod_gate(gate);
    router(st).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()))
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let b = res.into_body().collect().await.unwrap().to_bytes();
    (st, if b.is_empty() { Value::Null } else { serde_json::from_slice(&b).unwrap() })
}

async fn register(app: &axum::Router, name: &str) -> String {
    let (st, v) = call(app, "POST", "/seat/v1/profiles", Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v["pin"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn without_a_minimum_every_mod_is_seated() {
    let app = app(Arc::new(ModGate::default()));
    let (_, s) = call(&app, "GET", "/seat/v1/status", None).await;
    assert!(s.get("minModVersion").is_none(), "{s}");
    let pin = register(&app, "Ana").await;
    let (st, v) = call(&app, "POST", "/seat/v1/sessions", Some(json!({"name": "Ana", "pin": pin}))).await;
    assert_eq!(st, StatusCode::CREATED, "a mod that says no version: {v}");
}

#[tokio::test]
async fn only_the_newest_release_is_seated() {
    let gate = Arc::new(ModGate::new(Some("2.0.8")).unwrap());
    gate.set_latest(Version::parse("v2.0.9"));
    let app = app(gate.clone());
    let (_, s) = call(&app, "GET", "/seat/v1/status", None).await;
    assert_eq!(s["minModVersion"], "2.0.9", "the higher of the two");

    let pin = register(&app, "Bia").await;
    for (sent, why) in [(None, "a mod from before the check"), (Some("2.0.8"), "the last release"), (Some("2.0.9-rc.1"), "its test version")] {
        let mut b = json!({"name": "Bia", "pin": pin});
        if let Some(v) = sent {
            b["modVersion"] = json!(v);
        }
        let (st, v) = call(&app, "POST", "/seat/v1/sessions", Some(b)).await;
        assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("UPDATE_REQUIRED")), "{why}: {v}");
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains("2.0.9 or newer"), "{msg}");
        assert!(msg.contains(sent.unwrap_or("an older version")), "{msg}");
    }
    let (st, v) = call(&app, "POST", "/seat/v1/sessions", Some(json!({"name": "Bia", "pin": pin, "modVersion": "2.0.9"}))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");

    // a newer release comes out: the next join needs it
    gate.set_latest(Version::parse("v2.1.0"));
    let (_, s) = call(&app, "GET", "/seat/v1/status", None).await;
    assert_eq!(s["minModVersion"], "2.1.0");
    let pin = register(&app, "Caio").await;
    let (st, _) = call(&app, "POST", "/seat/v1/sessions", Some(json!({"name": "Caio", "pin": pin, "modVersion": "2.0.9"}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, v) = call(&app, "POST", "/seat/v1/sessions", Some(json!({"name": "Caio", "pin": pin, "modVersion": "2.1.1-rc.1"}))).await;
    assert_eq!(st, StatusCode::CREATED, "an alpha player ahead of the release: {v}");
}
