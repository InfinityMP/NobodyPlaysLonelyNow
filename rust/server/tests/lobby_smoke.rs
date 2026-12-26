// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Smoke test of the real `server lobby` process: two game-like clients sign
//! in over TLS (NPLN), matchmake, both get the same assignment, open their
//! Gamesync sessions over h2c, and the UDP services answer. The game-protocol
//! details are the lobby crate's tests; this checks the wiring end to end.

use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use h2::client::SendRequest;
use lobby::wire::{self, Msg};
use tokio::net::TcpStream;

const SIGN_IN: &str = "/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken";
const CREATE: &str = "/nn.npln.matchmaking.v1.Matchmaker/CreateMatchmakingTicket";
const TRACK: &str = "/nn.npln.matchmaking.v1.Matchmaker/TrackMatchmakingTicket";
const KUS: &str = "/nn.npln.gamesync.v1.Gamesync/KeepUserSession";
const ISSUE: &str = "/nn.npln.gamesync.v1.Gamesync/IssueToken";

struct Lobby {
    child: Child,
    seat: Option<Child>,
    log: Arc<std::sync::Mutex<String>>,
    seat_port: u16,
    dir: std::path::PathBuf,
    npln: u16,
    gamesync: u16,
    turn: u16,
    nat: u16,
    voice: u16,
}

impl Drop for Lobby {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(s) = self.seat.as_mut() {
            let _ = s.kill();
            let _ = s.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A port nothing has, TCP or UDP, for a server started later. Below those the system gives out by itself (from 32768 on Linux, 49152 on
/// Windows): one of those can go to anybody's connection before the server has it.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    loop {
        let port = 20_000 + ((std::process::id() * 64 + N.fetch_add(1, Ordering::Relaxed)) % 12_000) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() && UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn start() -> (Lobby, rcgen::CertifiedKey) {
    start_with(false)
}

/// `with_seat`: also run `server seat` with signing keys and the roster
/// enabled, and point the lobby at it (sync every second).
fn start_with(with_seat: bool) -> (Lobby, rcgen::CertifiedKey) {
    // One folder per lobby: tests run in parallel.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("npln-lobby-smoke-{}-{with_seat}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["lobby.test".into()]).unwrap();
    std::fs::write(dir.join("cert.pem"), cert.cert.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), cert.key_pair.serialize_pem()).unwrap();
    std::fs::write(dir.join("secret"), [7u8; 32]).unwrap();
    let (npln, gamesync, turn, nat, seat_port) = (free_port(), free_port(), free_port(), free_port(), free_port());
    let voice = free_port();
    std::fs::write(dir.join("lobby-tokens.txt"), "lt-smoke\n").unwrap();
    std::fs::write(dir.join("stats-token.txt"), "st-smoke\n").unwrap();
    // A fixed test key pair (`server keygen t1`).
    std::fs::write(dir.join("seat.key"), "G7pdXMxFuREdTbldNlub-3RQ2ihATuJMBrfdG9Tx7AY\n").unwrap();
    let seat_cfg = if with_seat {
        format!(
            r#"lobby_tokens_file = "lobby-tokens.txt"
stats_token_file = "stats-token.txt"
[ticket]
kid = "t1"
private_key_file = "seat.key"
public_keys = ["t1:ffHoVXEaR0CTOos3YCcffxs6uVsmPT7Vp2y3zcI025w"]
[registry]
file = "registry.db"
"#
        )
    } else {
        String::new()
    };
    let roster = if with_seat {
        format!("roster_url = \"http://127.0.0.1:{seat_port}\"\nroster_token_file = \"lobby-tokens.txt\"\nroster_secs = 1\n")
    } else {
        String::new()
    };
    let toml = format!(
        r#"
[server]
name = "smoke"
bind = "127.0.0.1:0"
[seats]
capacity = 10
bind = "127.0.0.1:{seat_port}"
lobby_endpoint = "127.0.0.1:{npln}"
{seat_cfg}
[lobby]
{roster}
npln_port = {npln}
gamesync_port = {gamesync}
turn_port = {turn}
nat_port = {nat}
voice_port = {voice}
gamesync_host = "lobby.test"
token_secret_file = "secret"
[lobby.policy]
gather_secs = 1
[tls]
cert = "cert.pem"
key = "key.pem"
"#
    );
    std::fs::write(dir.join("server.toml"), toml).unwrap();
    let cfg = dir.join("server.toml");
    let seat = with_seat.then(|| spawn_seat(&cfg, seat_port));
    let log = Arc::new(std::sync::Mutex::new(String::new()));
    let child = spawn_lobby(&cfg, gamesync, &log);
    (Lobby { child, seat, log, seat_port, dir, npln, gamesync, turn, nat, voice }, cert)
}

fn spawn_seat(cfg: &std::path::Path, seat_port: u16) -> Child {
    let c = Command::new(env!("CARGO_BIN_EXE_server")).args(["server", cfg.to_str().unwrap()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", seat_port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    c
}

fn spawn_lobby(cfg: &std::path::Path, gamesync: u16, log: &Arc<std::sync::Mutex<String>>) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_server"))
        .args(["lobby", cfg.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Keep the lobby's log for assertions (and echo it with SMOKE_LOG=1).
    let (stderr, sink) = (child.stderr.take().unwrap(), log.clone());
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            if std::env::var_os("SMOKE_LOG").is_some() {
                eprintln!("{line}");
            }
            sink.lock().unwrap().push_str(&line);
            sink.lock().unwrap().push('\n');
        }
    });
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", gamesync)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child
}

impl Lobby {
    /// Both processes again, as a deploy does it: same files and ports, nothing left in memory.
    fn restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let seat = self.seat.as_mut().expect("a seat server");
        let _ = seat.kill();
        let _ = seat.wait();
        let cfg = self.dir.join("server.toml");
        self.seat = Some(spawn_seat(&cfg, self.seat_port));
        self.child = spawn_lobby(&cfg, self.gamesync, &self.log);
    }
}

async fn h2c(port: u16) -> SendRequest<Bytes> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (send, conn) = h2::client::handshake(tcp).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    send
}

async fn tls(port: u16, cert: &rcgen::CertifiedKey) -> SendRequest<Bytes> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let name = rustls_pki_types::ServerName::try_from("lobby.test").unwrap();
    let s = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.unwrap();
    let (send, conn) = h2::client::handshake(s).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    send
}

fn request(path: &str, bearer: Option<&str>) -> http::Request<()> {
    let mut r = http::Request::builder()
        .method("POST")
        .uri(format!("https://lobby.test{path}"))
        .header("content-type", "application/grpc")
        .header("te", "trailers");
    if let Some(b) = bearer {
        r = r.header("authorization", format!("Bearer {b}"));
    }
    r.body(()).unwrap()
}

fn frame(m: &[u8]) -> Bytes {
    Bytes::from(gateway::grpc::frame(m))
}

/// A streaming call's replies, one message at a time.
struct Replies {
    body: h2::RecvStream,
    deframer: gateway::grpc::Deframer,
    queue: std::collections::VecDeque<Vec<u8>>,
}

impl Replies {
    async fn open(h2: &mut SendRequest<Bytes>, path: &str, bearer: Option<&str>, body: &[u8], close: bool) -> (Self, h2::SendStream<Bytes>) {
        let (resp, mut send) = h2.send_request(request(path, bearer), false).unwrap();
        send.send_data(frame(body), close).unwrap();
        let resp = tokio::time::timeout(Duration::from_secs(5), resp).await.expect("response headers").unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        (Self { body: resp.into_body(), deframer: Default::default(), queue: Default::default() }, send)
    }

    /// The next message, or None when the stream ended / nothing came in `wait`.
    async fn next(&mut self, wait: Duration) -> Option<Vec<u8>> {
        loop {
            if let Some(m) = self.queue.pop_front() {
                return Some(m);
            }
            let d = tokio::time::timeout(wait, self.body.data()).await.ok()??.ok()?;
            let _ = self.body.flow_control().release_capacity(d.len());
            self.queue.extend(self.deframer.push(&d).unwrap());
        }
    }

    async fn status(mut self) -> String {
        while self.next(Duration::from_secs(5)).await.is_some() {}
        let t = self.body.trailers().await.unwrap().unwrap();
        t["grpc-status"].to_str().unwrap().to_string()
    }
}

async fn unary(h2: &mut SendRequest<Bytes>, path: &str, bearer: Option<&str>, body: &[u8]) -> Vec<u8> {
    let (mut r, _send) = Replies::open(h2, path, bearer, body, true).await;
    let m = r.next(Duration::from_secs(5)).await.unwrap_or_default();
    assert_eq!(r.status().await, "0", "{path}");
    m
}

struct Player {
    npln: SendRequest<Bytes>,
    token: String,
    uid: String,
}

async fn sign_in(lobby: &Lobby, cert: &rcgen::CertifiedKey, seat: &str) -> Player {
    let mut npln = tls(lobby.npln, cert).await;
    let body = Msg::new().bytes(1, "tenants/t-test").msg(3, &Msg::new().bytes(1, seat)).into_bytes();
    let reply = unary(&mut npln, SIGN_IN, None, &body).await;
    let token = wire::bytes_field(&reply, 2).unwrap().unwrap();
    let user = wire::str_field(token, 1).unwrap().unwrap();
    let access = wire::str_field(token, 2).unwrap().unwrap();
    Player { npln, token: access, uid: user.rsplit('/').next().unwrap().to_string() }
}

async fn search(p: &mut Player, mode: &str) -> Replies {
    let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
    let body = Msg::new()
        .msg(2, &Msg::new().bytes(2, format!("tenants/current/matchmakingConfigs/{mode}")).msg(4, &player))
        .into_bytes();
    let reply = unary(&mut p.npln, CREATE, Some(&p.token), &body).await;
    let name = wire::str_field(&reply, 1).unwrap().unwrap();
    let ticket = format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap());
    let (track, _send) = Replies::open(&mut p.npln, TRACK, Some(&p.token), &Msg::new().bytes(1, &ticket).into_bytes(), true).await;
    track
}

fn session_of(assignment: &[u8]) -> String {
    let s = wire::bytes_field(assignment, 7).unwrap().unwrap();
    wire::str_field(s, 1).unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_players_reach_a_session_through_the_real_process() {
    let (lobby, cert) = start();
    let mut a = sign_in(&lobby, &cert, "dev").await;
    let mut b = sign_in(&lobby, &cert, &lobby::users::second_local_token()).await;
    assert_ne!(a.uid, b.uid);

    let mut ta = search(&mut a, "versus").await;
    let mut tb = search(&mut b, "versus").await;
    // Gathering (1 s here), then both trackers get the same session.
    let ma = ta.next(Duration::from_secs(5)).await.expect("assignment for A");
    let mb = tb.next(Duration::from_secs(5)).await.expect("assignment for B");
    assert_eq!(session_of(&ma), session_of(&mb));
    assert_eq!(ta.status().await, "0");

    // Gamesync over h2c: token, then the user session stream.
    let mut gs = h2c(lobby.gamesync).await;
    unary(&mut gs, ISSUE, Some(&a.token), &Msg::new().bytes(1, format!("userSessions/{}", a.uid)).bytes(2, &a.uid).0).await;
    let target = Msg::new()
        .bytes(1, "userSessions/current/targets/1")
        .msg(2, &Msg::new().bytes(1, format!("docs/__us/{}", a.uid)));
    let frame1 = Msg::new().bytes(1, "userSessions/current").msg(3, &Msg::new().msg(1, &target));
    let (mut kus, _keep) = Replies::open(&mut gs, KUS, Some(&a.token), &frame1.0, false).await;
    let mut got = 0;
    while kus.next(Duration::from_millis(500)).await.is_some() {
        got += 1;
    }
    assert_eq!(got, 4, "__us + __gs/f + current + done");

    // UDP: NAT probe and a TURN Binding.
    let u = UdpSocket::bind("127.0.0.1:0").unwrap();
    u.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut probe = [0u8; 16];
    probe[3] = 101;
    u.send_to(&probe, ("127.0.0.1", lobby.nat)).unwrap();
    let mut buf = [0u8; 256];
    let (n, _) = u.recv_from(&mut buf).unwrap();
    assert_eq!((n, &buf[..4]), (16, &[0, 0, 0, 101][..]));
    let SocketAddr::V4(me) = u.local_addr().unwrap() else { panic!() };
    assert_eq!(u16::from_be_bytes([buf[6], buf[7]]), me.port());
    let bind = gateway::turn::build(gateway::turn::msg_type(gateway::turn::BINDING, gateway::turn::REQUEST), &[1; 12], &[], None);
    u.send_to(&bind, ("127.0.0.1", lobby.turn)).unwrap();
    let (n, _) = u.recv_from(&mut buf).unwrap();
    let m = gateway::turn::parse(&buf[..n]).unwrap();
    assert_eq!(m.class, gateway::turn::SUCCESS);
    drop(b);
}

/// Seat server JSON over plain HTTP/1.1 (std only; the test needs nothing fancy).
fn seat_call(port: u16, method: &str, path: &str, bearer: Option<&str>, body: &str) -> serde_json::Value {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let auth = bearer.map(|b| format!("authorization: Bearer {b}\r\n")).unwrap_or_default();
    write!(s, "{method} {path} HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\n{auth}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let body = out.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
    serde_json::from_str(body).unwrap_or(serde_json::Value::Null)
}

#[tokio::test(flavor = "multi_thread")]
async fn roster_sync_ends_a_dropped_seat() {
    let (lobby, cert) = start_with(true);
    let p = lobby.seat_port;
    let mut tickets = vec![];
    for (name, friend) in [("Ana", "bia"), ("Bia", "ana")] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let v = seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}","friends":["{friend}"]}}"#));
        let ticket = v["ticket"]["token"].as_str().expect("seated with a ticket").to_string();
        tickets.push((v["sessionId"].as_str().unwrap().to_string(), v["sessionKey"].as_str().unwrap().to_string(), ticket));
    }
    let _a = sign_in(&lobby, &cert, &tickets[0].2).await;
    let _b = sign_in(&lobby, &cert, &tickets[1].2).await;
    // A sync confirms both alive; then Ana's seat is dropped at the seat server.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!lobby.log.lock().unwrap().contains("seat no longer alive"));
    seat_call(p, "DELETE", &format!("/seat/v1/sessions/{}", tickets[0].0), Some(&tickets[0].1), "");
    for _ in 0..40 {
        if lobby.log.lock().unwrap().contains("seat no longer alive") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = lobby.log.lock().unwrap().clone();
    let kicked: Vec<&str> = log.lines().filter(|l| l.contains("seat no longer alive")).collect();
    assert_eq!(kicked.len(), 1, "{log}");
    assert!(kicked[0].contains("Ana"), "{}", kicked[0]);
    assert!(!log.contains("roster call"), "roster errors: {log}");
}

/// The list of live lobbies end to end: the lobby reports it with its roster, the seat server names the players.
#[tokio::test(flavor = "multi_thread")]
async fn a_status_page_reads_the_live_lobbies() {
    let (lobby, cert) = start_with(true);
    let p = lobby.seat_port;
    let mut players = vec![];
    // Cid has a seat and plays nothing yet.
    let pin = seat_call(p, "POST", "/seat/v1/profiles", None, r#"{"name":"Cid"}"#)["pin"].as_str().unwrap().to_string();
    seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"Cid","pin":"{pin}"}}"#));
    for name in ["Ana", "Bia"] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let v = seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}"}}"#));
        players.push(sign_in(&lobby, &cert, v["ticket"]["token"].as_str().unwrap()).await);
    }
    let mut tracks = vec![];
    for player in &mut players {
        tracks.push(search(player, "versus").await);
    }
    for t in &mut tracks {
        t.next(Duration::from_secs(5)).await.expect("assigned");
    }
    let mut v = serde_json::Value::Null;
    for _ in 0..50 {
        v = seat_call(p, "GET", "/seat/v1/lobbies", Some("st-smoke"), "");
        if v["lobbies"][0]["players"].as_array().is_some_and(|l| l.len() == 2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let l = &v["lobbies"][0];
    assert_eq!((l["kind"].as_str(), l["state"].as_str()), (Some("match"), Some("waiting")), "{v}");
    let mut names: Vec<&str> = l["players"].as_array().unwrap().iter().filter_map(|x| x["name"].as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Ana", "Bia"]);
    assert_eq!(v["players"], serde_json::json!({"online": 3, "inLobbies": 2, "searching": 0}));
    assert_eq!(v["idle"], serde_json::json!([{"name": "Cid", "players": 1, "searching": false}]));
    assert_eq!(seat_call(p, "GET", "/seat/v1/lobbies", None, "")["error"]["code"], "FORBIDDEN");
}

/// A deploy under running games: their launchers take new seats, the games keep their tokens and never show a ticket
/// again. The list names them all the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_list_names_players_whose_games_outlived_a_restart() {
    let (mut lobby, cert) = start_with(true);
    let p = lobby.seat_port;
    let seat = |name: &str, pin: &str| seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}"}}"#));
    let mut players = vec![];
    for name in ["Ana", "Bia"] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let v = seat(name, &pin);
        let player = sign_in(&lobby, &cert, v["ticket"]["token"].as_str().unwrap()).await;
        players.push((name, pin, player));
    }
    lobby.restart();
    let mut tracks = vec![];
    for (name, pin, player) in &mut players {
        assert!(seat(name, pin)["sessionId"].is_string(), "seated again");
        player.npln = tls(lobby.npln, &cert).await;
        tracks.push(search(player, "versus").await);
    }
    for t in &mut tracks {
        t.next(Duration::from_secs(5)).await.expect("assigned");
    }
    let mut v = serde_json::Value::Null;
    for _ in 0..50 {
        v = seat_call(p, "GET", "/seat/v1/lobbies", Some("st-smoke"), "");
        if v["lobbies"][0]["players"].as_array().is_some_and(|l| l.len() == 2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut names: Vec<&str> = v["lobbies"][0]["players"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Ana", "Bia"], "{v}");
    assert_eq!(v["players"], serde_json::json!({"online": 2, "inLobbies": 2, "searching": 0}));
}

/// The same deploy, seen from the seats: a launcher that is not back yet is no reason to drop its game, and once it is
/// back the seat knows the game's room again and takes the game out of it when it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_outlived_a_restart_gets_its_seat_back() {
    let (mut lobby, cert) = start_with(true);
    let p = lobby.seat_port;
    let seat = |name: &str, pin: &str| seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}"}}"#));
    let in_lobbies = || seat_call(p, "GET", "/seat/v1/status", None, "")["lobbies"].clone();
    let mut players = vec![];
    for name in ["Ana", "Bia"] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let v = seat(name, &pin);
        let player = sign_in(&lobby, &cert, v["ticket"]["token"].as_str().unwrap()).await;
        players.push((name, pin, player));
    }
    lobby.restart();
    let mut tracks = vec![];
    for (_, _, player) in &mut players {
        player.npln = tls(lobby.npln, &cert).await;
        tracks.push(search(player, "versus").await);
    }
    for t in &mut tracks {
        t.next(Duration::from_secs(5)).await.expect("assigned");
    }
    // Several rosters without a seat for either: they play on.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(!lobby.log.lock().unwrap().contains("seat no longer alive"));
    assert_eq!(in_lobbies(), serde_json::json!({"versus": 1}));

    let back: Vec<(String, String)> = players
        .iter()
        .map(|(name, pin, _)| {
            let v = seat(name, pin);
            (v["sessionId"].as_str().unwrap().to_string(), v["sessionKey"].as_str().unwrap().to_string())
        })
        .collect();
    let mut room = serde_json::Value::Null;
    for _ in 0..50 {
        room = seat_call(p, "GET", &format!("/seat/v1/sessions/{}", back[0].0), Some(&back[0].1), "")["room"].clone();
        if !room.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(room["ussids"].as_array().map(Vec::len), Some(2), "Ana's launcher knows the room: {room}");

    seat_call(p, "DELETE", &format!("/seat/v1/sessions/{}", back[0].0), Some(&back[0].1), "");
    for _ in 0..50 {
        if lobby.log.lock().unwrap().contains("seat no longer alive") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = lobby.log.lock().unwrap().clone();
    let ended: Vec<&str> = log.lines().filter(|l| l.contains("seat no longer alive")).collect();
    assert!(ended.len() == 1 && ended[0].contains("Ana"), "{log}");
    assert!(!log.contains("roster call"), "roster errors: {log}");
}

/// A launcher that lost its seat and holds another when the lobby hears of it: the player stays in the lobby, however
/// often that happens. One who holds none leaves it at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_player_with_another_seat_keeps_their_place_in_the_lobby() {
    let (mut lobby, cert) = start_with(true);
    // Rosters far enough apart to act between two of them.
    let cfg = lobby.dir.join("server.toml");
    std::fs::write(&cfg, std::fs::read_to_string(&cfg).unwrap().replace("roster_secs = 1", "roster_secs = 3")).unwrap();
    lobby.restart();
    let p = lobby.seat_port;
    let seat = |name: &str, pin: &str| {
        let v = seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}"}}"#));
        (v["sessionId"].as_str().expect("seated").to_string(), v["sessionKey"].as_str().unwrap().to_string(), v["ticket"]["token"].as_str().unwrap().to_string())
    };
    let leave = |s: &(String, String, String)| seat_call(p, "DELETE", &format!("/seat/v1/sessions/{}", s.0), Some(&s.1), "");
    let list = || seat_call(p, "GET", "/seat/v1/lobbies", Some("st-smoke"), "");
    let in_lobby = |v: &serde_json::Value| v["lobbies"][0]["players"].as_array().map_or(0, Vec::len);
    // Waits for the lobby's next report; the list then.
    let report = || async move {
        let before = list()["at"].clone();
        for _ in 0..100 {
            let v = list();
            if v["at"] != before && !v["at"].is_null() {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no report from the lobby");
    };
    let ended = |lobby: &Lobby| lobby.log.lock().unwrap().lines().filter(|l| l.contains("seat no longer alive")).count();

    let mut players = vec![];
    for name in ["Ana", "Bia"] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let s = seat(name, &pin);
        let player = sign_in(&lobby, &cert, &s.2).await;
        players.push((name, pin, s, player));
    }
    let mut tracks = vec![];
    for (_, _, _, player) in &mut players {
        tracks.push(search(player, "versus").await);
    }
    for t in &mut tracks {
        t.next(Duration::from_secs(5)).await.expect("assigned");
    }
    while in_lobby(&report().await) != 2 {}

    // The new seat is there before the lobby asks again.
    let (name, pin) = (players[0].0, players[0].1.clone());
    for time in 1..=2 {
        leave(&players[0].2);
        players[0].2 = seat(name, &pin);
        for _ in 0..3 {
            report().await;
        }
        assert_eq!((ended(&lobby), in_lobby(&list())), (0, 2), "another seat, time {time}");
    }
    let room = seat_call(p, "GET", &format!("/seat/v1/sessions/{}", players[0].2 .0), Some(&players[0].2 .1), "")["room"].clone();
    assert_eq!(room["ussids"].as_array().map(Vec::len), Some(2), "the new seat knows its room: {room}");

    // No other seat: out of the lobby with the round that finds out, not one later; and only that player.
    leave(&players[0].2);
    report().await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(ended(&lobby), 1, "at once");
    report().await;
    let v = list();
    assert_eq!((ended(&lobby), in_lobby(&v), v["lobbies"][0]["players"][0]["name"].as_str()), (1, 1, Some("Bia")), "{v}");
}

/// Voice relay end to end: real seat tickets, a real lobby, UDP in and out.
#[tokio::test(flavor = "multi_thread")]
async fn voice_relay_gives_matchmade_lobbies_no_voice() {
    use gateway::voice;
    let (lobby, cert) = start_with(true);
    let p = lobby.seat_port;
    let mut tickets = vec![];
    for name in ["Vox", "Ear"] {
        let pin = seat_call(p, "POST", "/seat/v1/profiles", None, &format!(r#"{{"name":"{name}"}}"#))["pin"].as_str().unwrap().to_string();
        let v = seat_call(p, "POST", "/seat/v1/sessions", None, &format!(r#"{{"name":"{name}","pin":"{pin}"}}"#));
        tickets.push(v["ticket"]["token"].as_str().expect("seated with a ticket").to_string());
    }
    let udp = |t: &str| {
        let u = UdpSocket::bind("127.0.0.1:0").unwrap();
        u.set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
        let c = voice::Control { op: voice::OP_SUBSCRIBE, self_flags: 0, mutes: vec![], ticket: t.to_string() };
        u.send_to(&voice::write_control(&c, &[7; 12]), ("127.0.0.1", lobby.voice)).unwrap();
        u
    };
    let recv = |u: &UdpSocket| {
        let mut buf = [0u8; 1500];
        u.recv_from(&mut buf).ok().map(|(n, _)| buf[..n].to_vec())
    };
    // Not in a lobby yet: a state with no room.
    let a = udp(&tickets[0]);
    assert_eq!(voice::parse_state(&recv(&a).expect("state down")), Some((false, voice::BUNDLE, vec![])));
    // A bad ticket gets nothing.
    let x = udp("npln1.bogus.ticket");
    assert!(recv(&x).is_none());

    let mut pa = sign_in(&lobby, &cert, &tickets[0]).await;
    let mut pb = sign_in(&lobby, &cert, &tickets[1]).await;
    let mut ta = search(&mut pa, "versus").await;
    let mut tb = search(&mut pb, "versus").await;
    ta.next(Duration::from_secs(5)).await.expect("assignment for A");
    tb.next(Duration::from_secs(5)).await.expect("assignment for B");

    // Both in one matchmade lobby: voice is only for rooms, so the
    // relay still says "no room" and A's voice reaches nobody.
    let b = udp(&tickets[1]);
    assert_eq!(voice::parse_state(&recv(&b).expect("state for B")), Some((false, voice::BUNDLE, vec![])));
    let up = voice::write(voice::KIND_VOICE, &[1, 0, 0, 9, 0, 0, 0, 27, 1, 2, 3, 4], voice::ATTR_VOICE_UP, &[0xF8, 1, 2]);
    a.send_to(&up, ("127.0.0.1", lobby.voice)).unwrap();
    while let Some(d) = recv(&b) {
        assert_ne!(voice::kind_of(&d), Some(voice::KIND_VOICE), "no voice in matchmaking");
        if voice::parse_state(&d).is_some() {
            break;
        }
    }
}
