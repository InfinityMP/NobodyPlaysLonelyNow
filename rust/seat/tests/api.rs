// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The seat HTTP API end to end, on a fake clock: join, queue, heartbeat,
//! promotion, friends and the lobby roster.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use seat::http::{router, AppState};
use seat::registry::Registry;
use seat::roster::{Roster, Rules, Words};
use serde_json::{json, Value};
use ticket::{Issuer, TicketVerifier};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    clock: Arc<AtomicU64>,
    pins: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Harness {
    fn new(capacity: usize) -> Self {
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let c = clock.clone();
        let rules = Rules { capacity, lobby_endpoint: "203.0.113.5:8905".into(), ..Rules::default() };
        let roster = Roster::new(rules, Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
        Self::with(roster, "203.0.113.9:5000", clock, c)
    }

    /// `peer` is the TCP peer the server sees (loopback = through the tunnel or local).
    fn with(roster: Roster, peer: &str, clock: Arc<AtomicU64>, c: Arc<AtomicU64>) -> Self {
        let registry = Registry::open(None, &["peppy".into()], 180).unwrap();
        let state = AppState::new(
            roster,
            registry,
            vec!["lobby-secret".into()],
            Some("admin-secret".into()),
            Arc::new(move || c.load(Ordering::SeqCst)),
        );
        let peer: SocketAddr = peer.parse().unwrap();
        Self { app: router(state).layer(MockConnectInfo(peer)), clock, pins: Default::default() }
    }

    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    async fn call(&self, method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        self.call_h(method, uri, bearer, body, &[]).await
    }

    async fn call_h(
        &self,
        method: &str,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(b) = bearer {
            req = req.header("authorization", format!("Bearer {b}"));
        }
        let req = match body {
            Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
        (status, v)
    }

    /// Register (once) then join with the PIN.
    async fn join(&self, name: &str, friends: &[&str]) -> (StatusCode, Value) {
        let key = name.to_ascii_lowercase();
        let known = self.pins.lock().unwrap().get(&key).cloned();
        let pin = match known {
            Some(p) => p,
            None => {
                let (st, v) = self.call("POST", "/seat/v1/profiles", None, Some(json!({"name": name}))).await;
                if st != StatusCode::CREATED {
                    return (st, v);
                }
                let p = v["pin"].as_str().unwrap().to_string();
                self.pins.lock().unwrap().insert(key, p.clone());
                p
            }
        };
        let _ = friends;
        self.call("POST", "/seat/v1/sessions", None, Some(json!({"name": name, "pin": pin}))).await
    }

    /// Register `name` if needed and sign its launcher in; the presence token.
    async fn presence(&self, name: &str) -> String {
        let key = name.to_ascii_lowercase();
        if !self.pins.lock().unwrap().contains_key(&key) {
            let (_, v) = self.call("POST", "/seat/v1/profiles", None, Some(json!({"name": name}))).await;
            self.pins.lock().unwrap().insert(key.clone(), v["pin"].as_str().expect("registered").to_string());
        }
        let pin = self.pins.lock().unwrap()[&key].clone();
        let (st, v) = self.call("POST", "/seat/v1/presence", None, Some(json!({"name": name, "pin": pin}))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v["token"].as_str().unwrap().to_string()
    }
}

fn sid_key(v: &Value) -> (String, String) {
    (v["sessionId"].as_str().unwrap().into(), v["sessionKey"].as_str().unwrap().into())
}

#[tokio::test]
async fn join_queue_heartbeat_promote() {
    let h = Harness::new(1);
    let (st, a) = h.join("Ana", &["bia"]).await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(a["state"], "seated");
    assert_eq!(a["ticket"]["lobby"], "203.0.113.5:8905");
    assert!(a["bootId"].as_str().unwrap().len() == 16);

    // The ticket verifies with the published key.
    let (_, keys) = h.call("GET", "/seat/v1/keys", None, None).await;
    let entry = format!("{}:{}", keys["keys"][0]["kid"].as_str().unwrap(), keys["keys"][0]["publicKey"].as_str().unwrap());
    let claims = TicketVerifier::from_entries(&[entry])
        .unwrap()
        .verify(a["ticket"]["token"].as_str().unwrap(), 1_700_000_001)
        .unwrap();
    assert_eq!(claims.name, "Ana");

    let (_, b) = h.join("bia", &["ANA"]).await;
    assert_eq!((b["state"].as_str(), b["position"].as_u64()), (Some("queued"), Some(1)));
    assert!(b.get("ticket").is_none());

    let (st, e) = h.join("ana", &[]).await; // same profile, already online
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("NAME_TAKEN")));
    let (st, e) = h.join("no spaces", &[]).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("NAME_INVALID")));

    // Ana heartbeats; Bia polls; both stay.
    let (a_sid, a_key) = sid_key(&a);
    let (b_sid, b_key) = sid_key(&b);
    h.advance(20_000);
    let (st, _) = h.call("GET", &format!("/seat/v1/sessions/{a_sid}"), Some(&a_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h.call("GET", &format!("/seat/v1/sessions/{a_sid}"), Some("wrong"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Ana leaves; Bia is seated on her next poll.
    let (st, _) = h.call("DELETE", &format!("/seat/v1/sessions/{a_sid}"), Some(&a_key), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, b2) = h.call("GET", &format!("/seat/v1/sessions/{b_sid}"), Some(&b_key), None).await;
    assert_eq!(b2["state"], "seated");
    assert!(b2["ticket"]["token"].as_str().unwrap().starts_with("npln1."));
}

#[tokio::test]
async fn lobby_reported_rooms_reach_only_their_own_seat() {
    let h = Harness::new(5);
    let (_, a) = h.join("ana", &[]).await;
    let (_, b) = h.join("bia", &[]).await;
    let ((a_sid, a_key), (b_sid, b_key)) = (sid_key(&a), sid_key(&b));
    assert_eq!(a["room"], Value::Null, "no room until the lobby says");

    let poll = |sid: String, key: String| {
        let h = &h;
        async move { h.call("GET", &format!("/seat/v1/sessions/{sid}"), Some(&key), None).await.1 }
    };
    let lobby = "80379bc5-c904-43af-b02d-cfd4f1452697";
    let body = json!({
        "sessionIds": [a_sid, b_sid],
        "rooms": {a_sid.clone(): {"lobby": lobby, "ussid": 12, "ussids": [16, 3, 12, 3]}},
    });
    let (st, _) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body)).await;
    assert_eq!(st, StatusCode::OK);
    let room = &poll(a_sid.clone(), a_key.clone()).await["room"];
    assert_eq!((room["lobby"].as_str(), room["ussid"].as_u64()), (Some(lobby), Some(12)));
    assert_eq!(room["ussids"], json!([16, 3, 12]), "in the lobby's join order (the mesh host first), deduplicated");
    assert_eq!(poll(b_sid.clone(), b_key.clone()).await["room"], Value::Null, "Bia is in no room");

    // Ana leaves the room: listed without a room.
    let body = json!({"sessionIds": [a_sid], "rooms": {}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body)).await;
    assert_eq!(poll(a_sid.clone(), a_key.clone()).await["room"], Value::Null);

    // A lobby that stops reporting: the room goes stale after 60 s. An old lobby (no `rooms`)
    // changes nothing.
    let body = json!({"sessionIds": [a_sid], "rooms": {a_sid.clone(): {"lobby": lobby, "ussid": 12, "ussids": [12]}}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body)).await;
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(json!({"sessionIds": [a_sid]}))).await;
    assert_eq!(poll(a_sid.clone(), a_key.clone()).await["room"]["ussid"], 12);
    h.advance(30_000);
    assert_eq!(poll(a_sid.clone(), a_key.clone()).await["room"]["ussid"], 12);
    h.advance(31_000);
    assert_eq!(poll(a_sid, a_key).await["room"], Value::Null);
}

#[tokio::test]
async fn lobby_roster_reports_liveness_and_mutual_friends() {
    let h = Harness::new(5);
    let (_, a) = h.join("ana", &[]).await;
    let (_, b) = h.join("bia", &[]).await;
    let (a_sid, _) = sid_key(&a);
    let (b_sid, _) = sid_key(&b);

    let body = json!({"sessionIds": [a_sid, "gone"]});
    let (st, _) = h.call("POST", "/seat/v1/lobby/roster", Some("nope"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["sessions"][0]["alive"], true);
    assert_eq!(r["sessions"][0]["friends"], json!([]));
    assert_eq!(r["sessions"][1]["alive"], false);

    // Launcher presences (no seat), a request, then Bia accepts: friends.
    let ta = h.presence("ana").await;
    let tb = h.presence("bia").await;
    let (st, v) = h.call("POST", "/seat/v1/friends", Some(&ta), Some(json!({"name": "BIA"}))).await;
    assert_eq!((st, v["state"].as_str()), (StatusCode::OK, Some("pending")));
    let (_, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body.clone())).await;
    assert_eq!(r["sessions"][0]["friends"], json!([]), "pending is not friends");
    let (_, f) = h.call("GET", "/seat/v1/friends", Some(&tb), None).await;
    assert_eq!(f["incoming"][0]["name"], "ana");
    let (st, _) = h.call("POST", "/seat/v1/friends/ana/accept", Some(&tb), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body.clone())).await;
    assert_eq!(r["sessions"][0]["friends"], json!([{"sessionId": b_sid, "name": "bia", "seated": true}]));
    let (_, f) = h.call("GET", "/seat/v1/friends", Some(&ta), None).await;
    assert_eq!(f["friends"], json!([{"name": "bia", "state": "playing"}]));

    // Bia goes silent past the seat timeout while Ana keeps her seat: Bia
    // stays in Ana's friends, without a session (the game reads the list once).
    h.advance(40_000);
    let a_key = sid_key(&a).1;
    let (st, _) = h.call("GET", &format!("/seat/v1/sessions/{a_sid}"), Some(&a_key), None).await;
    assert_eq!(st, StatusCode::OK);
    h.advance(21_000);
    let (_, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body.clone())).await;
    assert_eq!(r["sessions"][0]["alive"], true);
    assert_eq!(r["sessions"][0]["friends"], json!([{"name": "bia", "seated": false}]));

    // Ana goes silent past the seat timeout: the lobby sees her gone.
    h.advance(61_000);
    let (_, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body)).await;
    assert_eq!(r["sessions"][0]["alive"], false);
}

/// The lobby asks by gamertag about a player whose session it does not know: the session it has here now, if any.
#[tokio::test]
async fn lobby_roster_finds_a_seat_by_its_gamertag() {
    let h = Harness::new(5);
    let (_, a) = h.join("Ana", &[]).await;
    let (_, b) = h.join("Bia", &[]).await;
    let ((a_sid, _), (b_sid, _)) = (sid_key(&a), sid_key(&b));
    let ask = |body: Value| h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body));
    let (st, r) = ask(json!({"sessionIds": [a_sid], "names": ["bia", "Ana", "Nobody"]})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["sessions"], json!([
        {"sessionId": a_sid, "name": "Ana", "alive": true, "friends": []},
        {"sessionId": b_sid, "name": "Bia", "alive": true, "friends": []}]), "once each; no word about who has no seat");
    let many: Vec<String> = (0..256).map(|i| format!("p{i}")).collect();
    assert_eq!(ask(json!({"sessionIds": [], "names": many})).await.0, StatusCode::OK);
    assert_eq!(ask(json!({"sessionIds": [a_sid], "names": many})).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn friends_states_presence_and_profile_delete() {
    let h = Harness::new(1);
    let ta = h.presence("ana").await;
    let tb = h.presence("bia").await;
    let tc = h.presence("cid").await;
    for (t, other) in [(&tb, "ana"), (&tc, "ana")] {
        h.call("POST", "/seat/v1/friends", Some(t), Some(json!({"name": other}))).await;
    }
    h.call("POST", "/seat/v1/friends/bia/accept", Some(&ta), None).await;
    // Asking back accepts.
    let (_, v) = h.call("POST", "/seat/v1/friends", Some(&ta), Some(json!({"name": "cid"}))).await;
    assert_eq!(v["state"], "accepted");
    // Presence holds no seat: the pool is untouched.
    let (_, st) = h.call("GET", "/seat/v1/status", None, None).await;
    assert_eq!(st["seated"], 0);
    let (_, f) = h.call("GET", "/seat/v1/friends", Some(&ta), None).await;
    assert_eq!(f["friends"], json!([{"name": "bia", "state": "online"}, {"name": "cid", "state": "online"}]));
    // Cid's launcher quits: offline.
    h.call("DELETE", "/seat/v1/presence", Some(&tc), None).await;
    let (_, f) = h.call("GET", "/seat/v1/friends", Some(&ta), None).await;
    assert_eq!(f["friends"][1], json!({"name": "cid", "state": "offline"}));
    // A stale cursor answers at once.
    let (st, _) = h.call("GET", "/seat/v1/friends?since=0", Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);
    // Errors are plain.
    let (st, e) = h.call("POST", "/seat/v1/friends", Some(&ta), Some(json!({"name": "zed"}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::NOT_FOUND, Some("FRIEND_UNKNOWN")));
    let (st, _) = h.call("GET", "/seat/v1/friends", Some("bogus"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // Bia deletes her profile: gone from Ana's list, her presence ends.
    let pin = h.pins.lock().unwrap()["bia"].clone();
    let (st, _) = h.call("DELETE", "/seat/v1/profiles/bia", None, Some(json!({"pin": pin}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, f) = h.call("GET", "/seat/v1/friends", Some(&ta), None).await;
    assert_eq!(f["friends"], json!([{"name": "cid", "state": "offline"}]));
    let (st, _) = h.call("GET", "/seat/v1/friends", Some(&tb), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn status_is_public() {
    let h = Harness::new(2);
    h.join("ana", &[]).await;
    let res = h
        .app
        .clone()
        .oneshot(Request::builder().uri("/seat/v1/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.headers()["access-control-allow-origin"], "*");
    let (st, s) = h.call("GET", "/seat/v1/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!((s["seatsTotal"].as_u64(), s["seated"].as_u64(), s["queued"].as_u64()), (Some(2), Some(1), Some(0)));
    assert_eq!(s["lobbyEndpoint"], "203.0.113.5:8905");
    assert_eq!(s["natPort"], 10025);
    assert_eq!(s["reportKinds"], json!(["voice", "camera"]));
}

fn harness_at(peer: &str) -> Harness {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let c = clock.clone();
    let roster = Roster::new(Rules::default(), Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
    Harness::with(roster, peer, clock, c)
}

#[tokio::test]
async fn profiles_register_once_and_need_the_pin() {
    let h = Harness::new(5);
    let (st, p) = h.call("GET", "/seat/v1/profiles/Ana", None, None).await;
    assert_eq!((st, p["registered"].as_bool()), (StatusCode::OK, Some(false)));
    let (st, r) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    assert_eq!(st, StatusCode::CREATED);
    let pin = r["pin"].as_str().unwrap().to_string();
    assert_eq!(pin.len(), 6);
    let (_, p) = h.call("GET", "/seat/v1/profiles/ana", None, None).await;
    assert_eq!(p["registered"], true);

    // Someone else tries the name.
    let (st, e) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "ANA"}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("NAME_REGISTERED")));
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    let (st, e) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ana", "pin": wrong}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("PIN_WRONG")));
    let (st, e) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "Zed", "pin": "123456"}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::NOT_FOUND, Some("PROFILE_NOT_FOUND")));

    // The owner, with any capitalisation, plays under the registered spelling.
    let (st, v) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ANA", "pin": pin}))).await;
    assert_eq!((st, v["name"].as_str()), (StatusCode::CREATED, Some("Ana")));

    let (st, e) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "peppy"}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("NAME_RESERVED")));
}

#[tokio::test]
async fn pin_guessing_is_rate_limited_per_name() {
    let h = Harness::new(5);
    let (_, r) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    let pin = r["pin"].as_str().unwrap().to_string();
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    for _ in 0..10 {
        let (st, _) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ana", "pin": wrong}))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    // Locked for this name, even with the right PIN, until the window passes.
    let (st, e) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ana", "pin": pin}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("RATE_LIMITED")));
    h.advance(3_600_000);
    let (st, _) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ana", "pin": pin}))).await;
    assert_eq!(st, StatusCode::CREATED);
}

#[tokio::test]
async fn registrations_are_limited_per_client_ip_behind_the_tunnel() {
    let h = harness_at("127.0.0.1:40000"); // cloudflared on the same machine
    let max = seat::limits::REGISTER_PER_IP.max;
    let ips: Vec<&str> = std::iter::repeat_n("198.51.100.1", max + 1).chain(["198.51.100.2"]).collect();
    for (i, ip) in ips.iter().enumerate() {
        let name = format!("player{i}");
        let (st, _) = h
            .call_h("POST", "/seat/v1/profiles", None, Some(json!({"name": name})), &[("cf-connecting-ip", ip)])
            .await;
        let want = if i == max { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::CREATED };
        assert_eq!(st, want, "{name} from {ip}");
    }
}

#[tokio::test]
async fn admin_only_from_this_machine_with_the_token() {
    let remote = harness_at("203.0.113.9:5000");
    let body = json!({"action": "register", "name": "peppy"});
    let (st, _) = remote.call("POST", "/seat/v1/admin/profiles", Some("admin-secret"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let local = harness_at("127.0.0.1:40000");
    let (st, _) = local
        .call_h("POST", "/seat/v1/admin/profiles", Some("admin-secret"), Some(body.clone()), &[("cf-connecting-ip", "198.51.100.1")])
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "through the tunnel");
    let (st, _) = local.call("POST", "/seat/v1/admin/profiles", Some("wrong"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, v) = local.call("POST", "/seat/v1/admin/profiles", Some("admin-secret"), Some(body)).await;
    assert_eq!(st, StatusCode::OK);
    let pin = v["pin"].as_str().unwrap();
    let (st, _) = local.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "peppy", "pin": pin}))).await;
    assert_eq!(st, StatusCode::CREATED);
    let (_, l) = local.call("GET", "/seat/v1/admin/profiles", Some("admin-secret"), None).await;
    assert_eq!(l["profiles"][0]["reserved"], true);
}

#[tokio::test]
async fn owner_deletes_profile_with_pin_and_its_session_ends() {
    let h = Harness::new(5);
    let (st, _) = h.join("Ana", &[]).await;
    assert_eq!(st, StatusCode::CREATED);
    let pin = h.pins.lock().unwrap()["ana"].clone();
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    let (st, _) = h.call("DELETE", "/seat/v1/profiles/ana", None, Some(json!({"pin": wrong}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = h.call("DELETE", "/seat/v1/profiles/ANA", None, Some(json!({"pin": pin}))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, s) = h.call("GET", "/seat/v1/status", None, None).await;
    assert_eq!(s["seated"], 0);
    // The account is put away, not erased: its name is held for it (60 days) and its PIN says why.
    let (st, _) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "ana"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "the name is held for the deleted account");
    let (st, r) = h.call("POST", "/seat/v1/sessions", None, Some(json!({"name": "ana", "pin": pin}))).await;
    assert_eq!((st, r["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("ACCOUNT_DELETED")), "{r}");
}

#[tokio::test]
async fn voice_reports_one_open_per_player_rate_limited_and_admin_reviewed() {
    let h = harness_at("127.0.0.1:40000"); // local: the admin calls work too
    let ta = h.presence("ana").await;
    let _ = h.presence("bia").await;
    let _ = h.presence("cid").await;
    let file = |name: &str| json!({"name": name, "reason": "harassment", "details": "shouting slurs"});

    let (st, _) = h.call("POST", "/seat/v1/reports", None, Some(file("bia"))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "needs the launcher's sign-in");
    let (st, v) = h.call("GET", "/seat/v1/reports", Some(&ta), None).await;
    assert_eq!((st, &v["report"]), (StatusCode::OK, &Value::Null));

    let (st, v) = h.call("POST", "/seat/v1/reports", Some(&ta), Some(file("BIA"))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["report"]["reported"], "bia");
    let (st, v) = h.call("POST", "/seat/v1/reports", Some(&ta), Some(file("cid"))).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("REPORT_ACTIVE")));
    let (_, v) = h.call("GET", "/seat/v1/reports", Some(&ta), None).await;
    assert_eq!(v["report"]["reported"], "bia");

    // The host sees it, then closes it; Ana may report again.
    let (st, v) = h.call("GET", "/seat/v1/admin/reports", Some("admin-secret"), None).await;
    assert_eq!(st, StatusCode::OK);
    let id = v["reports"][0]["id"].as_i64().unwrap();
    assert_eq!(v["reports"][0]["details"], "shouting slurs");
    let (st, _) = h.call("GET", "/seat/v1/admin/reports", Some("wrong"), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = h
        .call("POST", "/seat/v1/admin/reports", Some("admin-secret"), Some(json!({"action": "close", "id": id, "outcome": "warned"})))
        .await;
    assert_eq!(st, StatusCode::OK);
    let (_, v) = h.call("GET", "/seat/v1/reports", Some(&ta), None).await;
    assert_eq!(v["report"], Value::Null);

    // Withdraw and refile: 5 tries per profile per day (2 so far, the refused
    // one included), then 429.
    let (st, _) = h.call("DELETE", "/seat/v1/reports", Some(&ta), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "nothing open");
    for i in 0..3 {
        let (st, v) = h.call("POST", "/seat/v1/reports", Some(&ta), Some(file("cid"))).await;
        assert_eq!(st, StatusCode::CREATED, "{i} {v}");
        let (st, _) = h.call("DELETE", "/seat/v1/reports", Some(&ta), None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    let (st, _) = h.call("POST", "/seat/v1/reports", Some(&ta), Some(file("cid"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    h.advance(86_400_000 + 1);
    let ta = h.presence("ana").await;
    let (st, v) = h.call("POST", "/seat/v1/reports", Some(&ta), Some(file("cid"))).await;
    assert_eq!(st, StatusCode::CREATED, "a day later: {v}");
}

#[tokio::test]
async fn an_expired_profile_comes_back_with_its_old_pin() {
    let h = Harness::new(5);
    let (st, v) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "Ana", "pin": "482913"}))).await;
    assert_eq!((st, v["pin"].as_str()), (StatusCode::CREATED, Some("482913")));
    let (st, _) = h.call("POST", "/seat/v1/presence", None, Some(json!({"name": "ana", "pin": "482913"}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h.call("POST", "/seat/v1/profiles", None, Some(json!({"name": "Bia", "pin": "12"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reports_take_a_kind() {
    let h = harness_at("127.0.0.1:40000");
    let ta = h.presence("ana").await;
    let tb = h.presence("bia").await;
    // Reports: kind defaults to voice, takes camera, refuses anything else.
    let (st, v) = h
        .call("POST", "/seat/v1/reports", Some(&ta), Some(json!({"name": "bia", "reason": "sexual", "kind": "camera"})))
        .await;
    assert_eq!((st, v["report"]["kind"].as_str()), (StatusCode::CREATED, Some("camera")), "{v}");
    let (st, v) =
        h.call("POST", "/seat/v1/reports", Some(&tb), Some(json!({"name": "ana", "reason": "other", "kind": "smell"}))).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("REPORT_INVALID")));
    let (st, v) = h.call("POST", "/seat/v1/reports", Some(&tb), Some(json!({"name": "ana", "reason": "other"}))).await;
    assert_eq!((st, v["report"]["kind"].as_str()), (StatusCode::CREATED, Some("voice")));
    let (_, v) = h.call("GET", "/seat/v1/admin/reports", Some("admin-secret"), None).await;
    assert_eq!(v["reports"].as_array().unwrap().len(), 2);
}

// ---- bans -----------------------------------------------------------------

const DAY_MS: u64 = 86_400_000;

/// A launcher behind the tunnel at `ip`: register `name` and take a seat. (status, answer, pin)
async fn tunnel_join(h: &Harness, name: &str, ip: &str) -> (StatusCode, Value, String) {
    let cf = [("cf-connecting-ip", ip)];
    let (st, v) = h.call_h("POST", "/seat/v1/profiles", None, Some(json!({"name": name})), &cf).await;
    if st != StatusCode::CREATED {
        return (st, v, String::new());
    }
    let pin = v["pin"].as_str().unwrap().to_string();
    let (st, v) = h.call_h("POST", "/seat/v1/sessions", None, Some(json!({"name": name, "pin": pin})), &cf).await;
    (st, v, pin)
}

fn is_banned(st: StatusCode, v: &Value) -> bool {
    st == StatusCode::FORBIDDEN && v["error"]["code"] == "BANNED" && v["error"]["message"] == "This profile is banned from NPLN servers."
}

#[tokio::test]
async fn a_lobby_ban_revokes_the_seat_and_refuses_the_name_and_the_address() {
    let h = harness_at("127.0.0.1:40000"); // everything arrives through the tunnel; the admin is local
    let (st, ana, pin) = tunnel_join(&h, "Ana", "198.51.100.1").await;
    assert_eq!(st, StatusCode::CREATED);
    let (sid, key) = sid_key(&ana);
    let cf = [("cf-connecting-ip", "198.51.100.1")];
    let (_, p) = h.call_h("POST", "/seat/v1/presence", None, Some(json!({"name": "Ana", "pin": pin})), &cf).await;
    let presence = p["token"].as_str().unwrap().to_string();

    // Only a lobby reports bans.
    let report = json!({"bans": [{"name": "ana", "ip": "203.0.113.50", "reason": "name spoofing", "detail": "claimed \"Bia\""}]});
    let (st, _) = h.call("POST", "/seat/v1/lobby/bans", Some("nope"), Some(report.clone())).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, v) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(report.clone())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["names"], json!(["ana"]));
    let now = h.clock.load(Ordering::SeqCst) / 1000;
    let mut ips: Vec<(String, u64)> = v["ips"].as_array().unwrap().iter().map(|i| (i["ip"].as_str().unwrap().into(), i["expires"].as_u64().unwrap())).collect();
    ips.sort();
    // the address the lobby saw the game at, and the one the seat was taken from: 14 days each
    assert_eq!(ips, vec![("198.51.100.1".to_string(), now + 14 * 86_400), ("203.0.113.50".to_string(), now + 14 * 86_400)]);
    let rev = v["rev"].as_str().unwrap().to_string();

    // The seat and the ticket are gone, the launcher is signed out, the lobby sees the seat dead.
    let (st, _) = h.call("GET", &format!("/seat/v1/sessions/{sid}"), Some(&key), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, v) = h.call("GET", "/seat/v1/friends", Some(&presence), None).await;
    assert_ne!(st, StatusCode::OK, "{v}");
    let (_, r) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(json!({"sessionIds": [sid]}))).await;
    assert_eq!(r["sessions"][0]["alive"], false);
    let (_, s) = h.call("GET", "/seat/v1/status", None, None).await;
    assert_eq!(s["seated"], 0);

    // The name is refused everywhere, from any address, whatever the PIN.
    let other = [("cf-connecting-ip", "192.0.2.77")];
    for (path, body) in [
        ("/seat/v1/sessions", json!({"name": "ANA", "pin": pin})),
        ("/seat/v1/presence", json!({"name": "Ana", "pin": pin})),
        ("/seat/v1/profiles", json!({"name": "ana"})),
    ] {
        let (st, v) = h.call_h("POST", path, None, Some(body), &other).await;
        assert!(is_banned(st, &v), "{path}: {st} {v}");
    }
    // Both addresses are refused under any name; another address is not.
    for ip in ["198.51.100.1", "203.0.113.50"] {
        let (st, v, _) = tunnel_join(&h, "Newname", ip).await;
        assert!(is_banned(st, &v), "{ip}: {st} {v}");
    }
    let (st, _, _) = tunnel_join(&h, "Bia", "192.0.2.77").await;
    assert_eq!(st, StatusCode::CREATED);

    // The same report again changes nothing; a lobby that is up to date gets only the revision.
    let mut again = report.clone();
    again["rev"] = json!(rev);
    let (st, v) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(again)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(v.get("names").is_some(), "the addresses' 14 days moved: a new revision");
    let (_, v) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(json!({"rev": v["rev"]}))).await;
    assert!(v.get("names").is_none() && v.get("ips").is_none(), "{v}");
    // A name no profile can have is skipped, not an error.
    let (st, _) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(json!({"bans": [{"name": "not a name"}]}))).await;
    assert_eq!(st, StatusCode::OK);

    // 14 days later the addresses are free again; the name never is.
    h.advance(14 * DAY_MS - 60_000);
    let (st, v, _) = tunnel_join(&h, "Newname", "203.0.113.50").await;
    assert!(is_banned(st, &v), "day 13: {st} {v}");
    h.advance(120_000);
    let (st, _, _) = tunnel_join(&h, "Newname", "203.0.113.50").await;
    assert_eq!(st, StatusCode::CREATED, "the address ban ended");
    let (st, v) = h.call_h("POST", "/seat/v1/sessions", None, Some(json!({"name": "Ana", "pin": pin})), &other).await;
    assert!(is_banned(st, &v), "the name ban is permanent: {st} {v}");
    let (_, v) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(json!({}))).await;
    assert_eq!((v["names"].clone(), v["ips"].clone()), (json!(["ana"]), json!([])));
}

#[tokio::test]
async fn the_admin_lists_and_lifts_bans() {
    let h = harness_at("127.0.0.1:40000");
    let (_, _, pin) = tunnel_join(&h, "Ana", "198.51.100.1").await;
    let report = json!({"bans": [{"name": "Ana", "ip": "203.0.113.50", "reason": "name spoofing", "detail": "claimed \"Bia\" in lobby x (ussid 3)"}]});
    h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(report)).await;
    let now = h.clock.load(Ordering::SeqCst) / 1000;

    // Admin only: this machine, not through the tunnel, with the token.
    let (st, _) = h.call_h("GET", "/seat/v1/admin/bans", Some("admin-secret"), None, &[("cf-connecting-ip", "198.51.100.1")]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = h.call("GET", "/seat/v1/admin/bans", Some("wrong"), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, v) = h.call("GET", "/seat/v1/admin/bans", Some("admin-secret"), None).await;
    assert_eq!(st, StatusCode::OK);
    let list = v["bans"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!((list[0]["kind"].as_str(), list[0]["name"].as_str(), list[0]["expires"].is_null()), (Some("name"), Some("Ana"), true));
    assert_eq!(list[0]["reason"], "name spoofing");
    assert!(list[1..].iter().all(|b| b["kind"] == "ip" && b["name"] == "Ana" && b["expires"] == now + 14 * 86_400), "{v}");

    // Lifting one address leaves the rest; lifting the name lifts its addresses too.
    let act = |action: &'static str, target: &'static str| json!({"action": action, "target": target});
    let (st, _) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("unban", "203.0.113.50"))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = tunnel_join(&h, "Cid", "203.0.113.50").await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, v, _) = tunnel_join(&h, "Dan", "198.51.100.1").await;
    assert!(is_banned(st, &v));
    let (st, _) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("unban", "ana"))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("unban", "ana"))).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::NOT_FOUND, Some("BAN_NOT_FOUND")));
    let (_, v) = h.call("GET", "/seat/v1/admin/bans", Some("admin-secret"), None).await;
    assert_eq!(v["bans"], json!([]));
    let (st, _) = h.call_h("POST", "/seat/v1/sessions", None, Some(json!({"name": "Ana", "pin": pin})), &[("cf-connecting-ip", "198.51.100.1")]).await;
    assert_eq!(st, StatusCode::CREATED, "the profile and its PIN are as they were");

    // The admin can ban by hand: a name (its seat ends), or an address.
    let (st, _) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("ban", "Ana"))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, s) = h.call("GET", "/seat/v1/status", None, None).await;
    assert_eq!(s["seated"], 1, "Cid stays, Ana is out");
    let (st, _) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("ban", "192.0.2.9"))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v, _) = tunnel_join(&h, "Eve", "192.0.2.9").await;
    assert!(is_banned(st, &v));
    let (st, _) = h.call("POST", "/seat/v1/admin/bans", Some("admin-secret"), Some(act("ban", "127.0.0.1"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "this machine is never banned");
}

#[tokio::test]
async fn bans_survive_a_restart() {
    let file = std::env::temp_dir().join(format!("npln-bans-{}-{}.db", std::process::id(), rand_suffix()));
    let _ = std::fs::remove_file(&file);
    let open = || {
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let c = clock.clone();
        let roster = Roster::new(Rules::default(), Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
        let state = AppState::new(
            roster,
            Registry::open(Some(&file), &[], 30).unwrap(),
            vec!["lobby-secret".into()],
            Some("admin-secret".into()),
            Arc::new(move || c.load(Ordering::SeqCst)),
        );
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        Harness { app: router(state).layer(MockConnectInfo(peer)), clock, pins: Default::default() }
    };
    let pin = {
        let h = open();
        let (st, _, pin) = tunnel_join(&h, "Ana", "198.51.100.1").await;
        assert_eq!(st, StatusCode::CREATED);
        h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(json!({"bans": [{"name": "Ana", "ip": "203.0.113.50"}]}))).await;
        pin
    };
    let h = open(); // the seat server restarted: seats are gone, bans are not
    let (st, v) = h.call_h("POST", "/seat/v1/sessions", None, Some(json!({"name": "Ana", "pin": pin})), &[("cf-connecting-ip", "192.0.2.1")]).await;
    assert!(is_banned(st, &v), "{st} {v}");
    let (st, v, _) = tunnel_join(&h, "Bia", "203.0.113.50").await;
    assert!(is_banned(st, &v), "{st} {v}");
    let (_, v) = h.call("POST", "/seat/v1/lobby/bans", Some("lobby-secret"), Some(json!({}))).await;
    assert_eq!(v["names"], json!(["ana"]), "a restarted lobby learns them again");
    assert_eq!(v["ips"].as_array().unwrap().len(), 2);
    drop(h);
    for ext in ["db", "db-wal", "db-shm"] {
        let _ = std::fs::remove_file(file.with_extension(ext));
    }
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() as u64
}

/// A game shows its player's friends on the server where they are, and nobody else.
#[tokio::test]
async fn games_show_friends_where_their_player_is() {
    let h = Harness::new(3);
    let (ana, bia) = (h.presence("Ana").await, h.presence("Bia").await);
    h.call("POST", "/seat/v1/friends", Some(&ana), Some(json!({"name": "Bia"}))).await;
    let mut seats = Vec::new();
    for name in ["Ana", "Bia", "Cai", "Dio"] {
        let (_, v) = h.join(name, &[]).await;
        let text = |k: &str| v[k].as_str().unwrap().to_owned();
        seats.push((text("sessionId"), text("sessionKey")));
    }
    let h = &h;
    let show = |who: usize, data: &str| {
        let ((sid, key), body) = (seats[who].clone(), json!({"data": data}));
        async move { h.call("PUT", &format!("/seat/v1/sessions/{sid}/presence"), Some(&key), Some(body)).await }
    };
    let nobody = (StatusCode::OK, json!({"friends": []}));
    assert_eq!(show(0, "room=5").await, nobody);
    assert_eq!(show(1, "").await, nobody, "only asked so far");
    assert_eq!(h.call("POST", "/seat/v1/friends/Ana/accept", Some(&bia), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(show(1, "").await.1, json!({"friends": [{"name": "Ana", "data": "room=5"}]}));
    assert_eq!(show(2, "room=5").await, nobody, "a stranger");
    assert_eq!(show(3, "room=9").await, nobody, "in line");
    assert_eq!(show(0, &"x".repeat(1025)).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(show(0, "two words").await.0, StatusCode::BAD_REQUEST);
    let path = format!("/seat/v1/sessions/{}/presence", seats[0].0);
    assert_eq!(h.call("PUT", &path, Some("wrong"), Some(json!({"data": ""}))).await.0, StatusCode::NOT_FOUND);
    h.call("DELETE", &format!("/seat/v1/sessions/{}", seats[0].0), Some(&seats[0].1), None).await;
    assert_eq!(show(1, "").await, nobody, "gone with the seat");
}

const LOBBIES: &str = "/seat/v1/lobbies";

/// The lobby's report, the page's answer: gamertags and counts, and nothing that names a lobby or a session.
#[tokio::test]
async fn the_live_lobbies_for_a_status_page() {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let rules = Rules { capacity: 5, ..Rules::default() };
    let h = Harness::with(Roster::new(rules, Issuer::new("k1", SigningKey::from_bytes(&[3; 32]))), "127.0.0.1:5000", clock.clone(), clock.clone());
    let mut sids = vec![];
    for name in ["Ana", "Bia", "Cid", "Dora"] {
        sids.push(sid_key(&h.join(name, &[]).await.1).0);
    }
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!(v, json!({"at": null, "players": {"online": 4, "inLobbies": 0, "searching": 0}, "lobbies": [], "idle": []}), "the lobby has not reported");

    let (t0, t1) = (1_699_999_900_000u64, 1_699_999_990_000u64);
    let report = json!({"sessionIds": sids, "lobbyList": {
        "lobbies": [
            {"kind": "race", "state": "in_event", "capacity": 12, "members": [[sids[0], 1], [sids[1], 2], ["gone", 1]], "startedAt": t1, "endedAt": t0, "map": 4_000_000_000u32},
            {"kind": "friend", "state": "intermission", "capacity": 4, "members": [[sids[2], 1]], "startedAt": null, "endedAt": t1, "map": null},
            {"kind": "no good!", "state": "gathering", "capacity": 12, "members": [["gone", 1]]},
        ],
        "searching": {"consoles": 1, "players": 2}}});
    let (st, _) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(report)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v, json!({
        "at": 1_700_000_000_000u64,
        "players": {"online": 6, "inLobbies": 4, "searching": 2},
        "lobbies": [
            {"kind": "race", "state": "playing", "capacity": 12, "players": [{"name": "Ana", "players": 1}, {"name": "Bia", "players": 2}],
             "startedAt": t1, "endedAt": t0, "map": 4_000_000_000u32},
            {"kind": "friend", "state": "choosing", "capacity": 4, "players": [{"name": "Cid", "players": 1}],
             "startedAt": null, "endedAt": t1, "map": null},
        ],
        "idle": [{"name": "Dora", "players": 1, "searching": false}]}));
    assert!(!sids.iter().any(|sid| v.to_string().contains(sid.as_str())));

    // Members whose session is not one of ours are who their gamertag says, when that one is seated here.
    let named = json!({"sessionIds": [], "lobbyList": {"lobbies": [
        {"kind": "race", "state": "open", "capacity": 12, "members": [["", 2], ["before-the-restart", 1], [sids[2], 1], ["", 1], ["", 1]],
         "names": ["ana", "Bia", "Cid", "Nobody", null]}]}});
    // Who is in no lobby: those who search first, found the same way; nobody without a seat here.
    let seeks = json!({"sessionIds": [], "lobbyList": {
        "lobbies": [{"kind": "race", "state": "open", "capacity": 12, "members": [[sids[1], 1]], "names": ["Bia"]}],
        "searching": {"consoles": 3, "players": 4, "members": [["", 2], [sids[2], 1], ["", 1]], "names": ["DORA", "Cid", "Nobody"]}}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(seeks)).await;
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!(v["idle"], json!([
        {"name": "Cid", "players": 1, "searching": true},
        {"name": "Dora", "players": 2, "searching": true},
        {"name": "Ana", "players": 1, "searching": false}]));
    assert!(!sids.iter().any(|sid| v.to_string().contains(sid.as_str())));

    let (st, _) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(named)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!(v["lobbies"][0]["players"], json!([{"name": "Ana", "players": 2}, {"name": "Bia", "players": 1}, {"name": "Cid", "players": 1}]));
    assert_eq!(v["players"], json!({"online": 5, "inLobbies": 4, "searching": 0}));

    // A report without a list (an older lobby) leaves the last one, which goes stale.
    h.advance(60_000);
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(json!({"sessionIds": []}))).await;
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!((&v["at"], &v["lobbies"], &v["idle"]), (&Value::Null, &json!([]), &json!([])));
}

/// The lists say what each player plays on, as their game said it with the join; whoever said nothing, or no word for it, has none.
#[tokio::test]
async fn the_live_lobbies_say_what_each_player_plays_on() {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let rules = Rules { capacity: 12, ..Rules::default() };
    let h = Harness::with(Roster::new(rules, Issuer::new("k1", SigningKey::from_bytes(&[3; 32]))), "127.0.0.1:5000", clock.clone(), clock);
    let agent = |a: &'static str| Some(("user-agent", a));
    let mut sids = vec![];
    for (name, said, from, want) in [
        ("Ana", json!(3), None, Some(3)),
        ("Bia", Value::Null, agent("infinity-switch-game"), Some(2)),
        ("Cid", json!(1), agent("infinity-switch-game"), Some(1)),
        ("Dora", Value::Null, agent("mkwmp"), None),
        ("Edu", json!(9), None, None),
        ("Fia", json!({"os": 5}), None, None),
        ("Gil", json!("3"), agent("not-infinity-switch-game"), None),
        ("Hugo", json!(2.5), None, None),
        ("Ivo", json!(-1), None, None),
        ("Joa", json!(u64::MAX), None, None),
    ] {
        // each from an address of their own: one registers only so many
        let ip = format!("198.51.100.{}", sids.len() + 1);
        let (st, v) = h.call_h("POST", "/seat/v1/profiles", None, Some(json!({"name": name})), &[("cf-connecting-ip", &ip)]).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let mut body = json!({"name": name, "pin": v["pin"]});
        if !said.is_null() {
            body["platform"] = said;
        }
        let (st, v) = h.call_h("POST", "/seat/v1/sessions", None, Some(body), from.as_slice()).await;
        assert_eq!(st, StatusCode::CREATED, "{name} is seated whatever the game says: {v}");
        sids.push((sid_key(&v).0, name, want));
    }
    let member = |players: usize, (_, name, want): &(String, &str, Option<u8>)| {
        let mut p = json!({"name": name, "players": players});
        if let Some(want) = want {
            p["platform"] = json!(want);
        }
        p
    };
    // Half of them in a lobby, one of those with a second player beside them; the others in none.
    let members: Vec<Value> = sids[..4].iter().enumerate().map(|(i, s)| json!([s.0, if i == 0 { 2 } else { 1 }])).collect();
    let report = json!({"sessionIds": [], "lobbyList": {"lobbies": [{"kind": "race", "state": "open", "capacity": 12, "members": members}]}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(report)).await;
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    let seated: Vec<Value> = sids[..4].iter().enumerate().map(|(i, s)| member(if i == 0 { 2 } else { 1 }, s)).collect();
    assert_eq!(v["lobbies"][0]["players"], json!(seated));
    let idle: Vec<Value> = sids[4..].iter().map(|s| member(1, s)).map(|mut p| { p["searching"] = json!(false); p }).collect();
    assert_eq!(v["idle"], json!(idle));
}

/// A join may say the content its game plays with (a pack of tracks): its ticket says it, in lower case, so the game's
/// server keeps the player with those whose tickets say the same. Anything but up to 64 hexadecimal digits is refused.
#[tokio::test]
async fn a_join_names_its_content_and_its_ticket_says_it() {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let rules = Rules { capacity: 12, ..Rules::default() };
    let h = Harness::with(Roster::new(rules, Issuer::new("k1", SigningKey::from_bytes(&[3; 32]))), "127.0.0.1:5000", clock.clone(), clock);
    let (_, keys) = h.call("GET", "/seat/v1/keys", None, None).await;
    let entry = format!("{}:{}", keys["keys"][0]["kid"].as_str().unwrap(), keys["keys"][0]["publicKey"].as_str().unwrap());
    let verifier = TicketVerifier::from_entries(&[entry]).unwrap();
    let pack = "0123456789ABCDEF".repeat(4);
    for (i, (name, said, want)) in [
        ("Ana", json!(pack), Ok(pack.to_ascii_lowercase())),
        ("Bia", Value::Null, Ok(String::new())),
        ("Cid", json!(""), Ok(String::new())),
        ("Dora", json!("e3b0c442"), Ok("e3b0c442".to_string())),
        ("Edu", json!(format!("{pack}0")), Err(())),
        ("Fia", json!("not hex"), Err(())),
        ("Gil", json!("0x1f"), Err(())),
        ("Hugo", json!(42), Err(())),
    ]
    .into_iter()
    .enumerate()
    {
        let ip = format!("198.51.100.{}", i + 1);
        let (st, v) = h.call_h("POST", "/seat/v1/profiles", None, Some(json!({"name": name})), &[("cf-connecting-ip", &ip)]).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let mut body = json!({"name": name, "pin": v["pin"]});
        if !said.is_null() {
            body["content"] = said;
        }
        let (st, v) = h.call("POST", "/seat/v1/sessions", None, Some(body)).await;
        match want {
            Ok(want) => {
                assert_eq!(st, StatusCode::CREATED, "{name}: {v}");
                let token = v["ticket"]["token"].as_str().unwrap();
                let (claims, content) = verifier.verify_content(token, 1_700_000_001).unwrap();
                assert_eq!((claims.name.as_str(), content), (name, want));
            }
            Err(()) => assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("CONTENT_INVALID")), "{name}"),
        }
    }
}

/// A player's launcher says what is played on, and reads the rooms its player may know of: in the general words, and in
/// those a game's released clients know.
#[tokio::test]
async fn a_players_game_reports_its_map_and_reads_the_rooms() {
    reports_its_map(Words::default()).await;
    reports_its_map(Words { playing: "underway", started_at: "kickoffAt", ended_at: "whistleAt", map: "pitch" }).await;
}

async fn reports_its_map(words: Words) {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let roster = Roster::new(Rules { capacity: 5, words, ..Rules::default() }, Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
    let h = Harness::with(roster, "127.0.0.1:5000", clock.clone(), clock);
    let mut seats = vec![];
    for name in ["Ana", "Bia", "Cid", "Dora"] {
        seats.push(sid_key(&h.join(name, &[]).await.1));
    }
    let play = |i: usize, map: Value| {
        let (h, (sid, key)) = (&h, seats[i].clone());
        async move { h.call("PUT", &format!("/seat/v1/sessions/{sid}/game"), Some(&key), Some(json!({words.map: map}))).await }
    };
    let (st, v) = play(0, Value::Null).await;
    assert_eq!((st, v), (StatusCode::OK, json!({"known": false, "online": 4, "rooms": []})));

    let sid = |i: usize| seats[i].0.clone();
    let report = json!({"sessionIds": [], "lobbyList": {"lobbies": [
        {"code": "11111", "kind": "race", "state": "open", "capacity": 12, "members": [[sid(0), 2], [sid(1), 1], [sid(2), 1]]},
        {"code": "22222", "kind": "friend", "state": "open", "capacity": 8, "members": [[sid(3), 1]]}]}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(report)).await;
    play(0, json!(27)).await;
    play(1, json!(27)).await;
    play(2, json!(99)).await;
    let race = |code: Option<&str>, state: &str, map: Value| {
        let mut v = json!({"yours": code.is_some(), "kind": "race", "state": state, "players": 4, "capacity": 12, words.map: map});
        if let Some(code) = code {
            v["code"] = json!(code);
        }
        v
    };
    // A room for friends is told only to who is in it, and no one else's room by its code.
    let (_, v) = play(1, json!(27)).await;
    assert_eq!(v, json!({"known": true, "online": 5, "rooms": [race(Some("11111"), words.playing, json!(27))]}));
    let (_, v) = play(3, Value::Null).await;
    let own = json!({"code": "22222", "yours": true, "kind": "friend", "state": "waiting", "players": 1, "capacity": 8, words.map: null});
    assert_eq!(v["rooms"], json!([race(None, words.playing, json!(27)), own]));
    // The status page has it too, and still no code.
    let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
    assert_eq!((&v["lobbies"][0]["state"], &v["lobbies"][0][words.map]), (&json!(words.playing), &json!(27)));
    let keys: Vec<_> = v["lobbies"][0].as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = ["kind", "state", "capacity", "players", words.started_at, words.ended_at, words.map];
    want.sort_unstable();
    assert_eq!(keys, want, "one word for each thing");
    assert!(v["lobbies"][0].get("code").is_none() && !v.to_string().contains("11111"));

    for i in 0..3 {
        play(i, Value::Null).await;
    }
    let (_, v) = play(3, Value::Null).await;
    assert_eq!(v["rooms"][0], race(None, "waiting", Value::Null));

    let path = format!("/seat/v1/sessions/{}/game", sid(0));
    for no in [json!("27"), json!(-1), json!(1u64 << 32)] {
        let (st, v) = h.call("PUT", &path, Some(&seats[0].1), Some(json!({words.map: no}))).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!("DATA_INVALID")));
    }
    // Neither its word nor an object: a client that says another word is told so.
    for no in [json!({"elsewhere": 1}), json!({}), json!([]), json!("x")] {
        let (st, v) = h.call("PUT", &path, Some(&seats[0].1), Some(no)).await;
        assert_eq!((st, &v["error"]["code"]), (StatusCode::BAD_REQUEST, &json!("DATA_INVALID")));
        assert!(v["error"]["message"].as_str().unwrap().contains(words.map), "{v}");
    }
    // What the lobby's rules say comes first, also by the word of an older lobby.
    for (word, n) in [("map", 5), ("course", 6)] {
        let report = json!({"sessionIds": [], "lobbyList": {"lobbies": [
            {"code": "11111", "kind": "race", "state": "in_event", "capacity": 12, "members": [[sid(0), 1]], "startedAt": 7, word: n}]}});
        h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(report)).await;
        let (_, v) = h.call("GET", LOBBIES, Some("admin-secret"), None).await;
        let l = &v["lobbies"][0];
        assert_eq!((&l["state"], &l[words.map], &l[words.started_at]), (&json!(words.playing), &json!(n), &json!(7)), "{v}");
    }
    let (st, v) = h.call("PUT", &path, Some("wrong"), Some(json!({words.map: 1}))).await;
    assert_eq!((st, &v["error"]["code"]), (StatusCode::NOT_FOUND, &json!("SESSION_NOT_FOUND")));
}

#[tokio::test]
async fn the_live_lobbies_are_read_only_from_here_with_a_token() {
    let app = |peer: &str| {
        let roster = Roster::new(Rules::default(), Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
        let registry = Registry::open(None, &[], 180).unwrap();
        let state = AppState::new(roster, registry, vec!["lobby-secret".into()], None, Arc::new(|| 1)).with_stats_token(Some("stats".into()));
        router(state).layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
    };
    let get = |peer: &'static str, bearer: &'static str, tunnel: bool| async move {
        let mut req = Request::builder().uri(LOBBIES).header("authorization", format!("Bearer {bearer}"));
        if tunnel {
            req = req.header("cf-connecting-ip", "203.0.113.9");
        }
        app(peer).oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
    };
    assert_eq!(get("127.0.0.1:5000", "stats", false).await, StatusCode::OK);
    for (peer, bearer, tunnel) in [("203.0.113.9:5000", "stats", false), ("127.0.0.1:5000", "stats", true), ("127.0.0.1:5000", "lobby-secret", false), ("127.0.0.1:5000", "", false)] {
        assert_eq!(get(peer, bearer, tunnel).await, StatusCode::FORBIDDEN, "{peer} {bearer} {tunnel}");
    }
}

/// A full house: the roster call of 256 seats, each with its room, is past the other routes' 16 KiB.
#[tokio::test]
async fn a_roster_call_of_a_full_house_fits() {
    let h = Harness::new(5);
    let sids: Vec<String> = (0..256).map(|i| format!("{i:032x}")).collect();
    let rooms: serde_json::Map<String, Value> =
        sids.iter().map(|s| (s.clone(), json!({"lobby": "80379bc5-c904-43af-b02d-cfd4f1452697", "ussid": 1, "ussids": (1..=24).collect::<Vec<u32>>()}))).collect();
    let members: Vec<Value> = sids.iter().map(|s| json!([s, 1])).collect();
    let body = json!({"sessionIds": sids, "rooms": rooms, "lobbyList": {"lobbies": [{"kind": "race", "state": "open", "capacity": 12, "members": members}]}});
    assert!(body.to_string().len() > 16 * 1024);
    let (st, _) = h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(body)).await;
    assert_eq!(st, StatusCode::OK);
}

/// A game's report of what went wrong for its player: its own seat only, one a minute per player, bounded.
#[tokio::test]
async fn a_game_reports_what_went_wrong_once_a_minute() {
    let h = Harness::new(5);
    let (_, a) = h.join("ana", &[]).await;
    let (sid, key) = sid_key(&a);
    let path = format!("/seat/v1/sessions/{sid}/diag");
    let body = json!({"kind": "comm_error", "error": "0x2b1", "isHost": true, "raceSecs": 31.5,
                      "frames": ["main+0x10"], "log": ["pia: peer 203.0.113.9:5000 left"]});
    let lobby = "80379bc5-c904-43af-b02d-cfd4f1452697";
    let roster = json!({"sessionIds": [sid], "rooms": {sid.clone(): {"lobby": lobby, "ussid": 3, "ussids": [3, 12]}}});
    h.call("POST", "/seat/v1/lobby/roster", Some("lobby-secret"), Some(roster)).await;

    let (st, _) = h.call("POST", &path, Some("wrong"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "another's key");
    let (st, e) = h.call("POST", &path, Some(&key), Some(json!({"error": "0x2b1"}))).await;
    assert_eq!((st, e["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("DATA_INVALID")), "no kind");
    let (st, _) = h.call("POST", &path, Some(&key), Some(body.clone())).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h.call("POST", &path, Some(&key), Some(body.clone())).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "a second one in the same minute");

    // A seat taken again is the same player: still the same minute.
    h.call("DELETE", &format!("/seat/v1/sessions/{sid}"), Some(&key), None).await;
    let (_, a2) = h.join("ana", &[]).await;
    let (sid2, key2) = sid_key(&a2);
    let path2 = format!("/seat/v1/sessions/{sid2}/diag");
    let (st, _) = h.call("POST", &path2, Some(&key2), Some(body.clone())).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    let beat = || async { h.call("GET", &format!("/seat/v1/sessions/{sid2}"), Some(&key2), None).await.0 };
    h.advance(30_000);
    assert_eq!(beat().await, StatusCode::OK);
    h.advance(31_000);
    let (st, _) = h.call("POST", &path2, Some(&key2), Some(body.clone())).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Past 12 KiB: 413, before anything is read.
    h.advance(30_000);
    assert_eq!(beat().await, StatusCode::OK);
    h.advance(31_000);
    let big = json!({"kind": "comm_error", "log": vec!["x".repeat(400); 40]});
    let req = Request::builder()
        .method("POST")
        .uri(&path2)
        .header("authorization", format!("Bearer {key2}"))
        .header("content-type", "application/json")
        .body(Body::from(big.to_string()))
        .unwrap();
    assert_eq!(h.app.clone().oneshot(req).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
}
