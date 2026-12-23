// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! A server program that knows its players itself serves a lobby of its own: no config, no seat server, a certificate
//! for its game's hosts. A game signs in over TLS and two players meet.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use h2::client::SendRequest;
use lobby::wire::{self, Msg};
use lobby::{Core, CoreConfig, GameRules, Known, Players, Policy, RosterEntry};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime};

/// A game whose services are at hosts of their own.
struct Game;
impl GameRules for Game {
    fn host_names(&self) -> Vec<String> {
        vec!["*.play.example.net".into()]
    }
}

/// Tokens are `<account>:<name>`.
struct Accounts;
impl Players for Accounts {
    fn sign_in(&self, token: &str, _peer: Option<IpAddr>) -> Result<Known, String> {
        let (key, name) = token.split_once(':').ok_or("not an account here")?;
        Ok(Known { key: key.into(), name: name.into() })
    }
}

/// Trusts one certificate, for the hosts it names, as a game's patch does (it is its own CA, which rustls takes from no
/// server).
#[derive(Debug)]
struct Patch(CertificateDer<'static>, Arc<CryptoProvider>);
impl ServerCertVerifier for Patch {
    fn verify_server_cert(&self, shown: &CertificateDer<'_>, _: &[CertificateDer<'_>], host: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        if *shown != self.0 {
            return Err(rustls::Error::General("another certificate".into()));
        }
        rustls::client::verify_server_name(&rustls::server::ParsedCertificate::try_from(shown)?, host)?;
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.1.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.1.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.signature_verification_algorithms.supported_schemes()
    }
}

async fn connect(port: u16, host: &'static str, trusted: &str) -> Result<SendRequest<Bytes>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let patch = Patch(CertificateDer::from_pem_slice(trusted.as_bytes()).unwrap(), provider.clone());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(patch))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
    let name = ServerName::try_from(host).unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.map_err(|e| e.to_string())?;
    let (send, conn) = h2::client::handshake(tls).await.map_err(|e| e.to_string())?;
    tokio::spawn(conn);
    Ok(send)
}

/// One call: its messages until `enough` came or it ended, and how it ended if it did.
async fn call(h2: &mut SendRequest<Bytes>, path: &str, bearer: Option<&str>, body: &[u8], enough: usize) -> (Vec<Vec<u8>>, Option<String>) {
    let mut r = http::Request::post(format!("https://eu.play.example.net{path}")).header("content-type", "application/grpc").header("te", "trailers");
    if let Some(b) = bearer {
        r = r.header("authorization", format!("Bearer {b}"));
    }
    let work = async {
        let (resp, mut send) = h2.send_request(r.body(()).unwrap(), false).unwrap();
        send.send_data(Bytes::from(gateway::grpc::frame(body)), true).unwrap();
        let resp = resp.await.unwrap();
        if let Some(status) = resp.headers().get("grpc-status") {
            return (vec![], Some(status.to_str().unwrap().to_owned()));
        }
        let (mut body, mut deframer, mut got) = (resp.into_body(), gateway::grpc::Deframer::default(), vec![]);
        while let Some(d) = body.data().await {
            let d = d.unwrap();
            let _ = body.flow_control().release_capacity(d.len());
            got.extend(deframer.push(&d).unwrap());
            if got.len() >= enough {
                return (got, None);
            }
        }
        let end = body.trailers().await.unwrap().and_then(|t| Some(t.get("grpc-status")?.to_str().unwrap().to_owned()));
        (got, end)
    };
    tokio::time::timeout(Duration::from_secs(10), work).await.expect(path)
}

async fn sign_in(h2: &mut SendRequest<Bytes>, token: &str) -> Result<(String, String), String> {
    let body = Msg::new().bytes(1, "tenants/t-test").msg(3, &Msg::new().bytes(1, token)).into_bytes();
    let (got, end) = call(h2, "/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken", None, &body, 1).await;
    let reply = got.first().ok_or_else(|| end.unwrap_or_default())?;
    let token = wire::bytes_field(reply, 2).unwrap().unwrap();
    Ok((wire::str_field(token, 1).unwrap().unwrap(), wire::str_field(token, 2).unwrap().unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_serves_its_own_lobby() {
    let dir = std::env::temp_dir().join(format!("npln-own-players-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = npln_server::certificate(&Game.host_names(), "a test").unwrap();
    std::fs::write(dir.join("cert.pem"), &cert).unwrap();
    std::fs::write(dir.join("key.pem"), key).unwrap();

    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let voice = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let policy = Policy { gather_secs: 0.5, ..Policy::default() };
    let core = Core::with_players(CoreConfig { gamesync_port: port, ..CoreConfig::default() }, policy, Arc::new(Game), Arc::new(Accounts));
    let games = gateway::GatewayConfig {
        host: Ipv4Addr::LOCALHOST.into(),
        public_host: Ipv4Addr::LOCALHOST,
        npln_port: port,
        gamesync_port: 0,
        turn_port: 0,
        nat_port: 0,
        turn_username: String::new(),
        turn_password: String::new(),
        relay_ports: None,
        tls: Some((dir.join("cert.pem"), dir.join("key.pem"))),
    };
    let voice = npln_server::Voice { listen: voice, video: false, video_budget: 0 };
    let serving = tokio::spawn({
        let core = core.clone();
        async move { npln_server::serve_lobby(core, games, Some(voice)).await.map_err(|e| e.to_string()) }
    });
    let mut first = Err(String::new());
    for _ in 0..100 {
        first = connect(port, "eu.play.example.net", &cert).await;
        if first.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut ana_game = first.expect("the game's own host");
    assert!(connect(port, "eu.lp1.t.npln.srv.nintendo.net", &cert).await.is_err(), "not a host of this game");
    assert_eq!(sign_in(&mut ana_game, "nobody").await, Err("16".into()));
    let mut bia_game = connect(port, "us.play.example.net", &cert).await.unwrap();
    let (ana, ana_token) = sign_in(&mut ana_game, "acc-1:Ana").await.unwrap();
    let (_, bia_token) = sign_in(&mut bia_game, "acc-2:Bia").await.unwrap();
    assert!(ana.ends_with(&lobby::users::ticket_user_id("acc-1")));

    // The program keeps the roster itself.
    let mut here = core.live_sessions();
    here.sort();
    assert_eq!(here, ["acc-1", "acc-2"]);
    core.roster(here.iter().map(|k| RosterEntry { session_id: k.clone(), name: k.clone(), alive: true, friends: vec![] }).collect());

    let session = |mut game: SendRequest<Bytes>, token: String| async move {
        let player = Msg::new().bytes(1, "tenants/current/users/current").bytes(2, "attrs");
        let ticket = Msg::new().bytes(2, "tenants/current/matchmakingConfigs/versus").msg(4, &player);
        let body = Msg::new().msg(2, &ticket).into_bytes();
        let (got, _) = call(&mut game, "/nn.npln.matchmaking.v1.Matchmaker/CreateMatchmakingTicket", Some(&token), &body, 1).await;
        let name = wire::str_field(&got[0], 1).unwrap().unwrap();
        let ticket = Msg::new().bytes(1, format!("tenants/current/matchmakingTickets/{}", name.rsplit('/').next().unwrap())).into_bytes();
        let (got, end) = call(&mut game, "/nn.npln.matchmaking.v1.Matchmaker/TrackMatchmakingTicket", Some(&token), &ticket, usize::MAX).await;
        assert_eq!(end.as_deref(), Some("0"));
        let found = got.iter().rev().find_map(|m| wire::bytes_field(m, 7).unwrap()).expect("a session");
        wire::str_field(found, 1).unwrap().unwrap()
    };
    let (a, b) = tokio::join!(session(ana_game, ana_token), session(bia_game, bia_token));
    assert_eq!(a, b, "they meet in one session");
    assert!(!serving.is_finished());
    serving.abort();
    std::fs::remove_dir_all(&dir).unwrap();
}