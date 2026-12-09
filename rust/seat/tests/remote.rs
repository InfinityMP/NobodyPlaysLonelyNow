//! A seat server that trusts an Identity Provider (a real one, on a loopback port): seats for identity tokens and for
//! released launchers' names and PINs, friends in the lobby roster from the Identity Provider, account calls
//! forwarded, this server's own bans, `identity` in the status.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use identity::http::{system_clock, Accounts, NoSeats};
use identity::privacy::Policy;
use identity::provider::{self, Provider};
use seat::http::{router, AppState};
use seat::registry::Registry;
use seat::remote::Remote;
use seat::roster::{Roster, Rules};
use serde_json::{json, Value};
use tower::ServiceExt;

const AUD: &str = "https://play.example.net:8001";
const LOBBY: &str = "lobby-token";

struct H {
    seat: axum::Router,
    idp: String,
    http: reqwest::Client,
    clock: Arc<AtomicU64>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

impl H {
    /// An Identity Provider on a loopback port (its policy `policy`) and a seat server trusting it.
    async fn new(policy: Policy) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp = format!("http://{}", listener.local_addr().unwrap());
        let accounts = Accounts::new(Registry::open(None, &[], 30).unwrap(), None, system_clock(), Arc::new(NoSeats)).with_privacy(policy);
        let issuer = identity::token::Issuer::new(&idp, "id1", SigningKey::from_bytes(&[5; 32]), 600);
        let app = provider::router(Provider::new(accounts, issuer, "Infinity Official"));
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });

        let clock = Arc::new(AtomicU64::new(now_ms()));
        let remote = Arc::new(Remote::new(&idp, "", AUD));
        remote.refresh(now_ms()).await.unwrap();
        let rules = Rules { capacity: 5, lobby_endpoint: "203.0.113.5:8905".into(), ..Rules::default() };
        let roster = Roster::new(rules, ticket::Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
        let c = clock.clone();
        let state = AppState::new(roster, Registry::open(None, &[], 30).unwrap(), vec![LOBBY.into()], None, Arc::new(move || c.load(Ordering::SeqCst)))
            .with_remote(remote);
        let seat = router(state).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
        Self { seat, idp, http: reqwest::Client::new(), clock }
    }

    async fn seat(&self, method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>, extra: &[(&str, &str)]) -> (StatusCode, Value) {
        let mut r = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        if let Some(b) = bearer {
            r = r.header("authorization", format!("Bearer {b}"));
        }
        for (k, v) in extra {
            r = r.header(*k, *v);
        }
        let res = self.seat.clone().oneshot(r.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn idp(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        let mut r = self.http.request(method.parse().unwrap(), format!("{}{path}", self.idp));
        if let Some(b) = bearer {
            r = r.bearer_auth(b);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        let res = r.send().await.unwrap();
        let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    /// Sign up at the Identity Provider: the launcher's sign-in token.
    async fn sign_up(&self, name: &str) -> String {
        let (st, r) = self.idp("POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
        assert_eq!(st, StatusCode::CREATED, "{r}");
        let (_, r) = self.idp("POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": r["pin"]}))).await;
        r["token"].as_str().unwrap().to_string()
    }

    async fn token(&self, signed_in: &str, aud: &str) -> String {
        let (st, r) = self.idp("POST", "/identity/v1/tokens", Some(signed_in), Some(json!({"aud": aud}))).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        r["token"].as_str().unwrap().to_string()
    }

    async fn befriend(&self, a: &str, b: &str, b_name: &str, a_name: &str) {
        assert_eq!(self.idp("POST", "/identity/v1/friends", Some(a), Some(json!({"name": b_name}))).await.0, StatusCode::OK);
        assert_eq!(self.idp("POST", &format!("/identity/v1/friends/{a_name}/accept"), Some(b), None).await.0, StatusCode::NO_CONTENT);
    }

    /// A seat for an identity token: (session id, session key).
    async fn seat_with(&self, token: &str) -> (String, String) {
        let (st, v) = self.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": token})), &[]).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        assert_eq!(v["state"], "seated");
        (v["sessionId"].as_str().unwrap().to_string(), v["sessionKey"].as_str().unwrap().to_string())
    }

    /// Each listed session's friends, from the lobby roster: (name, seated).
    async fn roster_friends(&self, sids: &[&str]) -> Vec<Vec<(String, bool)>> {
        let (st, v) = self.seat("POST", "/seat/v1/lobby/roster", Some(LOBBY), Some(json!({"sessionIds": sids})), &[]).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["friends"].as_array().unwrap().iter().map(|f| (f["name"].as_str().unwrap().to_string(), f["seated"].as_bool().unwrap())).collect())
            .collect()
    }
}

#[tokio::test]
async fn a_token_takes_a_seat_and_brings_its_friends_to_the_lobby() {
    let h = H::new(Policy::default()).await;
    let (ana, bia) = (h.sign_up("Ana").await, h.sign_up("Bia").await);
    h.befriend(&ana, &bia, "Bia", "Ana").await;

    let (ana_sid, _) = h.seat_with(&h.token(&ana, AUD).await).await;
    assert_eq!(h.roster_friends(&[&ana_sid]).await, vec![vec![("Bia".to_string(), false)]]);
    let (bia_sid, _) = h.seat_with(&h.token(&bia, AUD).await).await;
    assert_eq!(
        h.roster_friends(&[&ana_sid, &bia_sid]).await,
        vec![vec![("Bia".to_string(), true)], vec![("Ana".to_string(), true)]]
    );

    // A token for another server, or none at all, seats nobody.
    let other = h.token(&ana, "https://play.example.net:8000").await;
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": other})), &[]).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("TOKEN_INVALID")));
    let (st, _) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": "nplnid1.x.y"})), &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_heartbeat_s_fresh_token_brings_new_friends() {
    let h = H::new(Policy::default()).await;
    let (ana, cid) = (h.sign_up("Ana").await, h.sign_up("Cid").await);
    let (sid, key) = h.seat_with(&h.token(&ana, AUD).await).await;
    assert_eq!(h.roster_friends(&[&sid]).await, vec![vec![]]);

    h.befriend(&ana, &cid, "Cid", "Ana").await;
    let fresh = json!({"identityToken": h.token(&ana, AUD).await});
    let path = format!("/seat/v1/sessions/{sid}/identity");
    // Within a minute of the last read, a fresh token reads nothing.
    h.clock.fetch_add(30_000, Ordering::SeqCst);
    assert_eq!(h.seat("PUT", &path, Some(&key), Some(fresh.clone()), &[]).await.0, StatusCode::NO_CONTENT);
    assert_eq!(h.roster_friends(&[&sid]).await, vec![vec![]]);
    h.clock.fetch_add(31_000, Ordering::SeqCst);
    assert_eq!(h.seat("PUT", &path, Some(&key), Some(fresh.clone()), &[]).await.0, StatusCode::NO_CONTENT);
    assert_eq!(h.roster_friends(&[&sid]).await, vec![vec![("Cid".to_string(), false)]]);

    // Another player's token, or the wrong session key, changes nothing.
    let cid_token = json!({"identityToken": h.token(&cid, AUD).await});
    let (st, v) = h.seat("PUT", &path, Some(&key), Some(cid_token), &[]).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("TOKEN_INVALID")));
    assert_eq!(h.seat("PUT", &path, Some("not-the-key"), Some(fresh), &[]).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_released_launcher_keeps_working_through_the_forwarded_routes() {
    let h = H::new(Policy::default()).await;
    // Registering at the seat server registers at the Identity Provider.
    let (st, r) = h.seat("POST", "/seat/v1/profiles", None, Some(json!({"name": "Dan"})), &[]).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let pin = r["pin"].as_str().unwrap().to_string();
    let (_, p) = h.idp("GET", "/identity/v1/profiles/Dan", None, None).await;
    assert_eq!(p["registered"], true);

    // Its launcher's sign-in and friends calls, too.
    let (st, signed_in) = h.seat("POST", "/seat/v1/presence", None, Some(json!({"name": "Dan", "pin": pin})), &[]).await;
    assert_eq!(st, StatusCode::OK, "{signed_in}");
    let (st, f) = h.seat("GET", "/seat/v1/friends", signed_in["token"].as_str(), None, &[]).await;
    assert_eq!((st, f["friends"].clone()), (StatusCode::OK, json!([])));

    // Name and PIN take a seat; a wrong PIN is the Identity Provider's answer.
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"name": "Dan", "pin": pin})), &[]).await;
    assert_eq!((st, v["name"].as_str()), (StatusCode::CREATED, Some("Dan")), "{v}");
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"name": "Dan", "pin": "000000"})), &[]).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("PIN_WRONG")));

    // The policy text is the Identity Provider's.
    let (st, _) = h.seat("GET", "/privacy", None, None, &[]).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn status_names_the_identity_provider_and_its_policy() {
    let policy = Policy::new("# The network's policy", true);
    let version = policy.version.clone();
    let h = H::new(policy).await;
    let (st, s) = h.seat("GET", "/seat/v1/status", None, None, &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s["identity"].as_str(), Some(h.idp.as_str()));
    assert_eq!((s["privacy"]["version"].as_str(), s["privacy"]["enforced"].as_bool()), (Some(version.as_str()), Some(true)));

    // Consent is the Identity Provider's to ask: no token, no seat.
    let ana = h.sign_up("Ana").await;
    let (st, v) = h.idp("POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": AUD}))).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("PRIVACY_REQUIRED")));
}

#[tokio::test]
async fn this_server_s_own_bans_hold_against_a_good_token() {
    let h = H::new(Policy::default()).await;
    let ana = h.sign_up("Ana").await;
    h.seat_with(&h.token(&ana, AUD).await).await;
    let (st, _) = h.seat("POST", "/seat/v1/lobby/bans", Some(LOBBY), Some(json!({"bans": [{"name": "Ana"}]})), &[]).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": h.token(&ana, AUD).await})), &[]).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("BANNED")));
    // Banned here, not on the network: the Identity Provider still gives Ana tokens.
    assert_eq!(h.idp("POST", "/identity/v1/tokens", Some(&ana), Some(json!({"aud": AUD}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_server_with_its_own_accounts_refuses_identity_tokens() {
    let rules = Rules { capacity: 5, lobby_endpoint: "203.0.113.5:8905".into(), ..Rules::default() };
    let roster = Roster::new(rules, ticket::Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
    let state = AppState::new(roster, Registry::open(None, &[], 30).unwrap(), vec![], None, system_clock());
    let app = router(state).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
    let send = |req: Request<Body>| {
        let app = app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            (res.status(), serde_json::from_slice::<Value>(&res.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let join = Request::post("/seat/v1/sessions").header("content-type", "application/json");
    let (st, v) = send(join.body(Body::from(r#"{"identityToken":"nplnid1.x.y"}"#)).unwrap()).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("IDENTITY_LOCAL")));
    let (_, s) = send(Request::get("/seat/v1/status").body(Body::empty()).unwrap()).await;
    assert!(s.get("identity").is_none() && s["privacy"]["version"].is_string());
}

#[test]
fn the_announcement_carries_the_identity_provider() {
    let mut s = seat::announce::Settings {
        beholder: "https://beholder.example.net".into(),
        endpoint: AUD.into(),
        name: "Infinity Official".into(),
        region: "sa-east".into(),
        capacity: 5,
        identity: Some("https://id.example.net".into()),
        key: SigningKey::from_bytes(&[9; 32]),
        v1_only: Default::default(),
    };
    let body: Value = serde_json::from_slice(&s.v2(0, 0, 1_800_000_000).0).unwrap();
    assert_eq!(body["identity"], "https://id.example.net");
    s.identity = None;
    let body: Value = serde_json::from_slice(&s.v2(0, 0, 1_800_000_000).0).unwrap();
    assert!(body.get("identity").is_none());
}
