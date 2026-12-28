// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! A seat server that trusts an Identity Provider (a real one, on a loopback port): seats for identity tokens and for
//! released launchers' names and PINs, friends in the lobby roster from the Identity Provider, account calls
//! forwarded, this server's own bans, `identity` in the status.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use identity::http::{system_clock, Accounts, NoSeats};
use identity::privacy::Policy;
use identity::provider::{self, Provider};
use seat::http::{router, AppState};
use seat::registry::Registry;
use seat::recheck;
use seat::remote::{Remote, SeatsCheckError};
use seat::roster::{Roster, Rules, Seated, TicketFormat};
use serde_json::{json, Value};
use tower::ServiceExt;

const AUD: &str = "https://play.example.net:8001";
/// An address the server had before.
const OLD_AUD: &str = "http://203.0.113.5:7000";
const LOBBY: &str = "lobby-token";

struct H {
    seat: axum::Router,
    idp: String,
    http: reqwest::Client,
    clock: Arc<AtomicU64>,
    /// The Identity Provider's accounts (an admin's bans), the seat server's state and its client of the Identity
    /// Provider (the seat check).
    idp_accounts: Accounts,
    state: AppState,
    remote: Arc<Remote>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

impl H {
    /// An Identity Provider on a loopback port (its policy `policy`) and a seat server trusting it.
    async fn new(policy: Policy) -> Self {
        Self::accepting(policy, &[]).await
    }

    /// The same, with other addresses whose tokens the seat server takes.
    async fn accepting(policy: Policy, also: &[String]) -> Self {
        Self::build(policy, also, None).await
    }

    /// The same, and seats get tickets of the game's own `format`, if any.
    async fn build(policy: Policy, also: &[String], format: Option<TicketFormat>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp = format!("http://{}", listener.local_addr().unwrap());
        // This server's game ("npln", as the workspace's own identity) is kept there under another id.
        let accounts = Accounts::new(Registry::open(None, &[], 30).unwrap(), None, system_clock(), Arc::new(NoSeats))
            .with_privacy(policy)
            .with_game_aliases([("npln".to_string(), "npln-before".to_string())].into());
        let issuer = identity::token::Issuer::new(&idp, "id1", SigningKey::from_bytes(&[5; 32]), 600);
        let idp_accounts = accounts.clone();
        let app = provider::router(Provider::new(accounts, issuer, "Infinity Official"));
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });

        let clock = Arc::new(AtomicU64::new(now_ms()));
        let remote = Arc::new(Remote::new(&idp, "", AUD).also_accept(also));
        remote.refresh(now_ms()).await.unwrap();
        let mut rules = Rules { capacity: 5, lobby_endpoint: "203.0.113.5:8905".into(), ..Rules::default() };
        if format.is_some() {
            rules.ticket_ttl_secs = 600; // as such a game's lobby wants them: minutes
        }
        let mut roster = Roster::new(rules, ticket::Issuer::new("k1", SigningKey::from_bytes(&[3; 32])));
        if let Some(format) = format {
            roster = roster.with_ticket_format(format);
        }
        let c = clock.clone();
        let state = AppState::new(roster, Registry::open(None, &[], 30).unwrap(), vec![LOBBY.into()], None, Arc::new(move || c.load(Ordering::SeqCst)))
            .with_remote(remote.clone());
        let seat = router(state.clone()).layer(MockConnectInfo("198.51.100.7:4000".parse::<SocketAddr>().unwrap()));
        Self { seat, idp, http: reqwest::Client::new(), clock, idp_accounts, state, remote }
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

    /// A token that names the game it is for.
    async fn token_for(&self, signed_in: &str, game: &str) -> String {
        let (st, r) = self.idp("POST", "/identity/v1/tokens", Some(signed_in), Some(json!({"aud": AUD, "game": game}))).await;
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

/// A game whose lobby reads tickets of its own: they name the account, renew like this server's, and the lobby finds
/// the seat by that account.
#[tokio::test]
async fn a_game_s_own_ticket_names_the_player_s_account() {
    let format: TicketFormat = Arc::new(|s: &Seated<'_>| format!("{}|{}|{}|{}.signed", s.account, s.name, s.exp, s.iat));
    let h = H::build(Policy::default(), &[], Some(format)).await;
    let ana = h.sign_up("Ana").await;
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": h.token(&ana, AUD).await})), &[]).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let (sid, key) = (v["sessionId"].as_str().unwrap().to_string(), v["sessionKey"].as_str().unwrap().to_string());
    let ticket = v["ticket"]["token"].as_str().unwrap().to_string();
    let parts: Vec<&str> = ticket.split('|').collect();
    let account = parts[0].to_string();
    assert!(account.len() == 32 && account.bytes().all(|b| b.is_ascii_hexdigit()), "{ticket}");
    assert_eq!(parts[1], "Ana");
    let exp: u64 = parts[2].parse().unwrap();
    assert_eq!(v["ticket"]["expiresAt"], exp);
    assert_eq!(v["ticket"]["lobby"], "203.0.113.5:8905");

    // The lobby knows only the account: the answer gives the session, and the account again.
    let ask = |accounts: Vec<String>| h.seat("POST", "/seat/v1/lobby/roster", Some(LOBBY), Some(json!({"sessionIds": [], "accounts": accounts})), &[]);
    let (st, r) = ask(vec![account.clone(), "0".repeat(32)]).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let sessions = r["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{r}");
    assert_eq!((&sessions[0]["sessionId"], &sessions[0]["name"], &sessions[0]["account"]), (&json!(sid), &json!("Ana"), &json!(account)));
    assert_eq!(sessions[0]["alive"], true);

    // Past half its life, a poll brings a fresh one; until then the same.
    let session = format!("/seat/v1/sessions/{sid}");
    let mut seen = Vec::new();
    for _ in 0..7 {
        h.clock.fetch_add(50_000, Ordering::SeqCst);
        let (st, v) = h.seat("GET", &session, Some(&key), None, &[]).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        seen.push(v["ticket"]["token"].as_str().unwrap().to_string());
    }
    assert_eq!(seen[..5], vec![ticket.clone(); 5][..], "under half its life");
    assert!(seen[6].starts_with(&format!("{account}|Ana|")) && seen[6] != ticket, "{seen:?}");

    // Gone from its seat, it is found no more.
    let (st, _) = h.seat("DELETE", &format!("/seat/v1/sessions/{sid}"), Some(&key), None, &[]).await;
    assert!(st.is_success());
    let (_, r) = ask(vec![account]).await;
    assert_eq!(r["sessions"], json!([]));
}

/// `token` as the Identity Provider signs one that says more: `platform` too, in its own key.
fn saying(token: &str, platform: Value) -> String {
    let mut claims: Value = serde_json::from_slice(&B64.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
    claims["platform"] = platform;
    let input = format!("nplnid1.{}", B64.encode(claims.to_string()));
    let sig = SigningKey::from_bytes(&[5; 32]).sign(input.as_bytes());
    format!("{input}.{}", B64.encode(sig.to_bytes()))
}

/// What a player plays on: the token's word first, then the mod's, then how the Switch's module names itself.
#[tokio::test]
async fn a_token_s_seat_says_what_its_player_plays_on() {
    let h = H::new(Policy::default()).await;
    let agent = [("user-agent", "infinity-switch-game")];
    let mut token = String::new();
    for (name, signed, said, from) in [
        ("Ana", Value::Null, Some("ps5"), &[][..]),
        ("Bia", Value::Null, None, &agent[..]),
        ("Cid", Value::Null, None, &[][..]),
        ("Dora", json!("ps5"), Some("pc"), &agent[..]),
        ("Edu", json!("toaster"), None, &agent[..]),
    ] {
        token = h.token(&h.sign_up(name).await, AUD).await;
        if !signed.is_null() {
            token = saying(&token, signed);
        }
        let mut body = json!({"identityToken": token});
        if let Some(said) = said {
            body["platform"] = json!(said);
        }
        let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(body), from).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
    }
    let nobody = json!({"sessionIds": [], "lobbyList": {}});
    assert_eq!(h.seat("POST", "/seat/v1/lobby/roster", Some(LOBBY), Some(nobody), &[]).await.0, StatusCode::OK);
    let view = h.state.roster().lock().unwrap().lobbies(h.clock.load(Ordering::SeqCst));
    let on: Vec<_> = view.idle.iter().map(|p| (p.name.as_str(), p.platform)).collect();
    assert_eq!(on, [("Ana", Some("ps5")), ("Bia", Some("switch")), ("Cid", None), ("Dora", Some("ps5")), ("Edu", Some("switch"))]);

    // One changed by anybody else is no token at all.
    let (forged, sig) = (saying(&token, json!("ps5")), token.rsplit('.').next().unwrap());
    let forged = format!("{}.{sig}", forged.rsplit_once('.').unwrap().0);
    let (st, v) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"identityToken": forged})), &[]).await;
    assert_eq!((st, v["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("TOKEN_INVALID")), "{v}");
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

/// A game holds a key that plays that game alone. Its tokens take seats in that game, whichever of the game's ids they
/// name it by, and in no other's.
#[tokio::test]
async fn a_game_s_key_takes_seats_in_that_game_alone() {
    let h = H::new(Policy::default()).await;
    let ana = h.sign_up("Ana").await;
    // Seated, and up again: a gamertag has one seat.
    let sits = async |token: &str| {
        let (id, key) = h.seat_with(token).await;
        assert_eq!(h.seat("DELETE", &format!("/seat/v1/sessions/{id}"), Some(&key), None, &[]).await.0, StatusCode::NO_CONTENT);
    };
    // Asked for by the game itself, by the id this server has or the one the Identity Provider keeps it under.
    for game in ["npln", "npln-before"] {
        sits(&h.token_for(&ana, game).await).await;
    }
    let sign_in = async |game: &str| {
        let (st, r) = h.idp("POST", "/identity/v1/play-keys", Some(&ana), Some(json!({"game": game}))).await;
        assert_eq!(st, StatusCode::CREATED, "{r}");
        let (st, r) = h.idp("POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": r["key"]}))).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        r["token"].as_str().unwrap().to_string()
    };
    sits(&h.token(&sign_in("npln").await, AUD).await).await;
    let refused = async |body: Value| {
        let (st, r) = h.seat("POST", "/seat/v1/sessions", None, Some(body), &[]).await;
        (st, r["error"]["code"].as_str().unwrap_or("").to_string())
    };
    let wrong = (StatusCode::UNAUTHORIZED, "TOKEN_INVALID".to_string());
    assert_eq!(refused(json!({"identityToken": h.token(&sign_in("another-game").await, AUD).await})).await, wrong);
    assert_eq!(refused(json!({"identityToken": h.token_for(&ana, "another-game").await})).await, wrong);

    // A released mod sends its key as a name and PIN, and the server asks for the token: just the same.
    let key = async |game: &str| h.idp("POST", "/identity/v1/play-keys", Some(&ana), Some(json!({"game": game}))).await.1["key"].clone();
    let (st, r) = h.seat("POST", "/seat/v1/sessions", None, Some(json!({"name": "Ana", "pin": key("npln").await})), &[]).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    assert_eq!(refused(json!({"name": "Ana", "pin": key("another-game").await})).await, wrong);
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

/// Who the lobby's roster call says is alive, by session id.
async fn alive(h: &H, sids: &[&str]) -> Vec<bool> {
    let (st, v) = h.seat("POST", "/seat/v1/lobby/roster", Some(LOBBY), Some(json!({"sessionIds": sids})), &[]).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["sessions"].as_array().unwrap().iter().map(|e| e["alive"].as_bool().unwrap()).collect()
}

/// The names the lobby refuses (its ban list).
async fn refused(h: &H) -> Vec<String> {
    let (st, v) = h.seat("POST", "/seat/v1/lobby/bans", Some(LOBBY), Some(json!({})), &[]).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect()
}

/// Banned at the Identity Provider while seated: the next seat check ends the seat, the lobby sees it dead and
/// refuses the name (its seat ticket is still good for hours) until the Identity Provider lets them play again.
#[tokio::test]
async fn a_seated_player_the_identity_provider_bans_loses_the_seat() {
    let h = H::new(Policy::default()).await;
    let (ana, bia) = (h.sign_up("Ana").await, h.sign_up("Bia").await);
    let (ana_sid, ana_key) = h.seat_with(&h.token(&ana, AUD).await).await;
    let (bia_sid, _) = h.seat_with(&h.token(&bia, AUD).await).await;
    let none = recheck::once(&h.state, &h.remote).await.unwrap();
    assert_eq!((none.asked, none.ended.len()), (2, 0));

    h.idp_accounts.apply_ban("Ana", None, "cheating", "").unwrap();
    let o = recheck::once(&h.state, &h.remote).await.unwrap();
    assert_eq!(o.ended, vec![("Ana".to_string(), "BANNED".to_string())]);
    assert_eq!(h.seat("GET", &format!("/seat/v1/sessions/{ana_sid}"), Some(&ana_key), None, &[]).await.0, StatusCode::NOT_FOUND);
    assert_eq!(alive(&h, &[&ana_sid, &bia_sid]).await, vec![false, true]);
    assert_eq!(refused(&h).await, vec!["Ana"]);
    // Asked again, still gone: nothing more happens.
    assert_eq!(recheck::once(&h.state, &h.remote).await.unwrap(), recheck::Outcome { asked: 1, ..Default::default() });

    h.idp_accounts.registry().unban("Ana").unwrap();
    let o = recheck::once(&h.state, &h.remote).await.unwrap();
    assert_eq!(o.forgiven, vec!["Ana"]);
    assert!(refused(&h).await.is_empty());
}

/// A server that moved: tokens for its old address seat players, refresh their friends and are checked again as those
/// for its new one. Without the setting, or for any other address, they are refused as before.
#[tokio::test]
async fn a_server_takes_the_tokens_of_its_old_address_too() {
    let h = H::accepting(Policy::default(), &[OLD_AUD.into(), AUD.into()]).await;
    assert_eq!((h.remote.audience(), h.remote.also_accepted()), (AUD, &[OLD_AUD.to_string()][..]));
    let names = ["Ana", "Bia", "Cid", "Dan"];
    let mut signed_in = Vec::new();
    for name in names {
        signed_in.push(h.sign_up(name).await);
    }
    h.befriend(&signed_in[1], &signed_in[0], "Ana", "Bia").await;
    let mut seats = Vec::new();
    for (i, s) in signed_in.iter().enumerate() {
        seats.push(h.seat_with(&h.token(s, [AUD, OLD_AUD][i % 2]).await).await);
    }
    let (sid, key) = &seats[1];
    assert_eq!(h.roster_friends(&[sid]).await, vec![vec![("Ana".to_string(), true)]]);
    // A heartbeat's token may be for either address.
    for aud in [AUD, OLD_AUD] {
        let fresh = json!({"identityToken": h.token(&signed_in[1], aud).await});
        let (st, v) = h.seat("PUT", &format!("/seat/v1/sessions/{sid}/identity"), Some(key), Some(fresh), &[]).await;
        assert_eq!(st, StatusCode::NO_CONTENT, "{aud}: {v}");
    }
    // Everyone is asked about, whichever address their token names, and only the banned lose their seat.
    assert_eq!(recheck::once(&h.state, &h.remote).await.unwrap(), recheck::Outcome { asked: 4, ..Default::default() });
    for name in ["Cid", "Dan"] {
        h.idp_accounts.apply_ban(name, None, "cheating", "").unwrap();
    }
    let mut ended = recheck::once(&h.state, &h.remote).await.unwrap().ended;
    ended.sort();
    assert_eq!(ended, vec![("Cid".to_string(), "BANNED".to_string()), ("Dan".to_string(), "BANNED".to_string())]);
    let sids: Vec<&str> = seats.iter().map(|(sid, _)| sid.as_str()).collect();
    assert_eq!(alive(&h, &sids).await, vec![true, true, false, false]);
    for name in ["Cid", "Dan"] {
        h.idp_accounts.registry().unban(name).unwrap();
    }
    let mut forgiven = recheck::once(&h.state, &h.remote).await.unwrap().forgiven;
    forgiven.sort();
    assert_eq!(forgiven, vec!["Cid", "Dan"]);

    // A third address is still another server's, and so is the old one without the setting.
    let refused = |h: &H, token: String| {
        let seat = h.seat.clone();
        async move {
            let join = Request::post("/seat/v1/sessions").header("content-type", "application/json");
            let res = seat.oneshot(join.body(Body::from(json!({"identityToken": token}).to_string())).unwrap()).await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        }
    };
    refused(&h, h.token(&signed_in[0], "https://play.example.net:8000").await).await;
    let plain = H::new(Policy::default()).await;
    let eva = plain.sign_up("Eva").await;
    refused(&plain, plain.token(&eva, OLD_AUD).await).await;
}

/// Taking a seat again with a new token (the Identity Provider gave it, so they play) lifts the refusal at once.
#[tokio::test]
async fn a_new_seat_lifts_the_refusal() {
    let h = H::new(Policy::default()).await;
    let (_, r) = h.idp("POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    let pin = r["pin"].clone();
    let sign_in = || async {
        let (_, r) = h.idp("POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
        r["token"].as_str().unwrap().to_string()
    };
    h.seat_with(&h.token(&sign_in().await, AUD).await).await;
    h.idp_accounts.apply_ban("Ana", None, "cheating", "").unwrap();
    recheck::once(&h.state, &h.remote).await.unwrap();
    assert_eq!(refused(&h).await, vec!["Ana"]);
    // Unbanned, signed in again (the ban ended the sign-in), seated again before any check.
    h.idp_accounts.registry().unban("Ana").unwrap();
    h.seat_with(&h.token(&sign_in().await, AUD).await).await;
    assert!(refused(&h).await.is_empty());
}

/// A deleted profile's seat ends too; the token checked is the latest one a heartbeat brought.
#[tokio::test]
async fn a_deleted_profile_loses_the_seat_by_its_latest_token() {
    let h = H::new(Policy::default()).await;
    let (st, r) = h.idp("POST", "/identity/v1/profiles", None, Some(json!({"name": "Ana"}))).await;
    assert_eq!(st, StatusCode::CREATED);
    let pin = r["pin"].clone();
    let (_, r) = h.idp("POST", "/identity/v1/presence", None, Some(json!({"name": "Ana", "pin": pin}))).await;
    let ana = r["token"].as_str().unwrap().to_string();
    let (sid, key) = h.seat_with(&h.token(&ana, AUD).await).await;
    let fresh = h.token(&ana, AUD).await;
    let (st, _) = h.seat("PUT", &format!("/seat/v1/sessions/{sid}/identity"), Some(&key), Some(json!({"identityToken": fresh})), &[]).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(h.idp("DELETE", "/identity/v1/profiles/Ana", None, Some(json!({"pin": pin}))).await.0, StatusCode::NO_CONTENT);
    let o = recheck::once(&h.state, &h.remote).await.unwrap();
    assert_eq!(o.ended, vec![("Ana".to_string(), "PROFILE_NOT_FOUND".to_string())]);
}

/// An Identity Provider without the seat check, or none at all: nobody's seat ends.
#[tokio::test]
async fn without_an_answer_nobody_s_seat_ends() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, axum::Router::new()).await.unwrap() });
    let t = ["nplnid1.a.b".to_string()];
    assert_eq!(Remote::new(&old, "", AUD).seats_check(AUD, &t).await, Err(SeatsCheckError::Unsupported));
    assert!(matches!(Remote::new("http://127.0.0.1:9", "", AUD).seats_check(AUD, &t).await, Err(SeatsCheckError::Failed(_))));
}

/// Friends on the server see where each other's player is only while both have the other as a friend, whatever an older
/// list says.
#[tokio::test]
async fn friends_show_where_they_are() {
    let h = H::new(Policy::default()).await;
    let mut players = Vec::new();
    for name in ["Ana", "Bia"] {
        let (_, r) = h.idp("POST", "/identity/v1/profiles", None, Some(json!({"name": name}))).await;
        let (_, r) = h.idp("POST", "/identity/v1/presence", None, Some(json!({"name": name, "pin": r["pin"]}))).await;
        players.push(r["token"].as_str().unwrap().to_string());
    }
    let h = &h;
    h.idp("POST", "/identity/v1/friends", Some(&players[0]), Some(json!({"name": "Bia"}))).await;
    h.idp("POST", "/identity/v1/friends/Ana/accept", Some(&players[1]), None).await;
    let ana = h.seat_with(&h.token(&players[0], AUD).await).await;
    let bia = h.seat_with(&h.token(&players[1], AUD).await).await;
    let show = |(sid, key): (String, String), data: &'static str| async move {
        h.seat("PUT", &format!("/seat/v1/sessions/{sid}/presence"), Some(&key), Some(json!({"data": data})), &[]).await.1
    };
    show(ana.clone(), "room=5").await;
    assert_eq!(show(bia.clone(), "").await, json!({"friends": [{"name": "Ana", "data": "room=5"}]}));
    h.state.roster().lock().unwrap().set_friends(&ana.0, vec![], 0); // Ana removed Bia; Bia's list is older
    assert_eq!(show(bia, "").await, json!({"friends": []}));
}

/// The Identity Provider moves to another public URL: a seat server already on the new name, while the Identity
/// Provider still signs as the old one, takes its tokens only with the old name in `also_issuer`; it reads them the same.
#[tokio::test]
async fn a_server_on_the_identity_providers_new_name_takes_its_old_one_too() {
    let h = H::new(Policy::default()).await;
    let signed_in = h.sign_up("Ana").await;
    let token = h.token(&signed_in, AUD).await;
    const NEW: &str = "https://id.example.org";
    let only_new = Remote::new(NEW, &h.idp, AUD);
    let err = only_new.refresh(now_ms()).await.unwrap_err();
    assert!(err.contains("signs as"), "{err}");
    let both = Remote::new(NEW, &h.idp, AUD).also_issuer(&[h.idp.clone(), NEW.into()]);
    assert_eq!((both.url(), both.also_issuers()), (NEW, &[h.idp.clone()][..]));
    both.refresh(now_ms()).await.unwrap();
    let c = both.check(&token, now_ms()).await.unwrap();
    assert_eq!((c.name.as_str(), both.addressed_to(&token)), ("Ana", AUD));
    // Its seated players are still checked with the Identity Provider (which reads its own tokens).
    let check = both.seats_check(AUD, &[token]).await.unwrap();
    assert!(check.gone.is_empty() && check.unread.is_empty(), "{check:?}");
}