// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The accounts served alone, with no seats, under a prefix of their own: what an Identity Provider serves.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use identity::http::{router, Accounts, NoSeats};
use identity::registry::Registry;
use serde_json::{json, Value};
use tower::ServiceExt;

fn app() -> Router {
    let registry = Registry::open(None, &[], 30).unwrap();
    let accounts = Accounts::new(registry, None, Arc::new(|| 1_800_000_000_000), Arc::new(NoSeats));
    router(accounts, "/identity/v1").layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()))
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut r = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(t) = token {
        r = r.header("authorization", format!("Bearer {t}"));
    }
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    let res = app.clone().oneshot(r.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn sign_up(app: &Router, name: &str) -> String {
    let (st, r) = call(app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (st, r) = call(app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn accounts_and_friends_work_without_seats() {
    let app = app();
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);

    let (st, r) = call(&app, "POST", "/identity/v1/friends", Some(&ana), Some(json!({"name": "Bia"}))).await;
    assert_eq!((st, r["state"].as_str()), (StatusCode::OK, Some("pending")));
    let (st, _) = call(&app, "POST", "/identity/v1/friends/Ana/accept", Some(&bia), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // No seats: a friend signed in is "online", never "playing".
    let (st, r) = call(&app, "GET", "/identity/v1/friends", Some(&ana), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["friends"], json!([{"name": "Bia", "state": "online"}]));

    // The policy is served at the root, as a seat server serves it.
    let (st, _) = call(&app, "GET", "/privacy", None, None).await;
    assert_eq!(st, StatusCode::OK);
    // Nothing of a seat server is here.
    assert_eq!(call(&app, "GET", "/identity/v1/status", None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "GET", "/seat/v1/friends", Some(&ana), None).await.0, StatusCode::NOT_FOUND);
}

/// The request log (`<PRODUCT>_LOG_REQUESTS=1`) only watches: what is answered stays the same.
#[tokio::test]
async fn the_request_log_changes_no_answer() {
    let app = identity::http::with_request_log(app(), "identity");
    let token = sign_up(&app, "Logged").await;
    let (st, r) = call(&app, "GET", "/identity/v1/friends", Some(&token), None).await;
    assert_eq!((st, r["friends"].clone()), (StatusCode::OK, json!([])));
    let (st, _) = call(&app, "GET", "/identity/v1/friends", Some("not-a-token"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}
