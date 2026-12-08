//! The Identity Provider through its router: accounts, activity, tokens a game server checks with the published keys,
//! friend names by token, consent.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use identity::http::{Accounts, NoSeats};
use identity::privacy::Policy;
use identity::provider::{router, Provider};
use identity::registry::Registry;
use identity::token::{Issuer, TokenError, Verifier};
use serde_json::{json, Value};
use tower::ServiceExt;

const ISS: &str = "https://id.example.net";
const MKW: &str = "https://play.example.net:8000";
const SF: &str = "https://play.example.net:8001";
const NOW_MS: u64 = 1_800_000_000_000;

fn app(policy: Policy) -> Router {
    let registry = Registry::open(None, &[], 30).unwrap();
    let accounts = Accounts::new(registry, None, Arc::new(|| NOW_MS), Arc::new(NoSeats)).with_privacy(policy);
    let issuer = Issuer::new(ISS, "id1", SigningKey::from_bytes(&[7; 32]), 600);
    router(Provider::new(accounts, issuer, "Infinity Official"))
        .layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()))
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

/// Registers `name` and signs it in: its presence token.
async fn sign_up(app: &Router, name: &str) -> String {
    let (st, r) = call(app, "POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (st, r) = call(app, "POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    r["token"].as_str().unwrap().to_string()
}

async fn befriend(app: &Router, a: &str, b: &str, b_name: &str, a_name: &str) {
    let (st, _) = call(app, "POST", "/identity/v1/friends", Some(a), Some(json!({"name": b_name}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(app, "POST", &format!("/identity/v1/friends/{a_name}/accept"), Some(b), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn status_and_keys_say_who_signs() {
    let app = app(Policy::default());
    let (st, s) = call(&app, "GET", "/identity/v1/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!((s["kind"].as_str(), s["name"].as_str(), s["issuer"].as_str()), (Some("identity"), Some("Infinity Official"), Some(ISS)));
    let (_, k) = call(&app, "GET", "/identity/v1/keys", None, None).await;
    assert_eq!((k["issuer"].as_str(), k["keys"][0]["kid"].as_str()), (Some(ISS), Some("id1")));
}

#[tokio::test]
async fn a_token_seats_its_player_at_one_server_and_lists_its_friends_there() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;

    // Ana asks for a token for the StarFoxMP server.
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!((r["name"].as_str(), r["aud"].as_str(), r["expiresAt"].as_u64()), (Some("Ana"), Some(SF), Some(NOW_MS / 1000 + 600)));
    let token = r["token"].as_str().unwrap();

    // The server checks it with the published keys: good for itself, not for the MKWMP server.
    let (_, keys) = call(&app, "GET", "/identity/v1/keys", None, None).await;
    let mut v = Verifier::new(keys["issuer"].as_str().unwrap());
    for k in keys["keys"].as_array().unwrap() {
        v.add(k["kid"].as_str().unwrap(), k["publicKey"].as_str().unwrap()).unwrap();
    }
    let claims = v.verify(token, Some(SF), NOW_MS / 1000).unwrap();
    assert_eq!((claims.sub.as_str(), claims.name.as_str()), ("ana", "Ana"));
    assert_eq!(v.verify(token, Some(MKW), NOW_MS / 1000), Err(TokenError::WrongAudience));

    // With the token, the server learns Ana's friends.
    let (st, r) = call(&app, "GET", "/identity/v1/friends/names", Some(token), None).await;
    assert_eq!((st, r), (StatusCode::OK, json!({"name": "Ana", "friends": ["Bia"]})));
    // A presence token is not an identity token, and nothing else is either.
    assert_eq!(call(&app, "GET", "/identity/v1/friends/names", Some(&ana), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/identity/v1/friends/names", None, None).await.0, StatusCode::UNAUTHORIZED);

    // A token needs a signed-in launcher and a server's address.
    assert_eq!(call(&app, "POST", "/identity/v1/tokens", None, Some(json!({"aud": SF}))).await.0, StatusCode::UNAUTHORIZED);
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": "play.example.net"}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("AUDIENCE_INVALID")));
}

#[tokio::test]
async fn friends_see_what_a_friend_plays_and_where() {
    let app = app(Policy::default());
    let (ana, bia) = (sign_up(&app, "Ana").await, sign_up(&app, "Bia").await);
    befriend(&app, &ana, &bia, "Bia", "Ana").await;

    let playing = json!({"game": "starfoxmp", "server": SF, "joinable": true});
    assert_eq!(call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(playing)).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "playing", "game": "starfoxmp", "server": SF, "joinable": true}]));

    // Back at the menu: online again.
    assert_eq!(call(&app, "DELETE", "/identity/v1/presence/activity", Some(&ana), None).await.0, StatusCode::NO_CONTENT);
    let (_, r) = call(&app, "GET", "/identity/v1/friends", Some(&bia), None).await;
    assert_eq!(r["friends"], json!([{"name": "Ana", "state": "online"}]));

    let bad = json!({"game": "Star Fox", "server": SF});
    let (st, r) = call(&app, "PUT", "/identity/v1/presence/activity", Some(&ana), Some(bad)).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("ACTIVITY_INVALID")));
}

#[tokio::test]
async fn enforced_consent_comes_before_a_token() {
    let policy = Policy::new("# Policy", true);
    let version = policy.version.clone();
    let app = app(policy);
    let ana = sign_up(&app, "Ana").await;
    let (st, r) = call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("PRIVACY_REQUIRED")));
    let (st, _) = call(&app, "PUT", "/identity/v1/privacy", Some(&ana), Some(json!({"accepted": true, "version": version}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(call(&app, "POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": SF}))).await.0, StatusCode::OK);
}
