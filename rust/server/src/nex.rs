//! `server nex`: the game server of a game that speaks NEX, beside the seat server that seats its players.

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use nex::seats::{Seats, Watch};
use serde_json::{json, Value};

use crate::lobby::Seen;

pub async fn serve(cfg: &config::ServerConfig, watch: Option<Watch>) -> Result<(), Box<dyn Error>> {
    let n = cfg.nex.as_ref().ok_or("the config has no [nex]")?;
    if cfg.ticket.public_keys.is_empty() {
        return Err("server nex needs [ticket] public_keys".into());
    }
    let (Some(url), Some(token_file)) = (&cfg.lobby.roster_url, &cfg.lobby.roster_token_file) else {
        return Err("server nex needs [lobby] roster_url and roster_token_file: they say who still plays".into());
    };
    let token = std::fs::read_to_string(token_file)
        .map_err(|e| format!("lobby.roster_token_file {}: {e}", token_file.display()))?;
    let token = token.lines().next().unwrap_or("").trim().to_owned();

    let seats = Seats::watched(&cfg.ticket.public_keys, watch)?;
    let server = nex::Server::bind(
        &nex::Config {
            access_key: n.access_key.clone(),
            listen: SocketAddr::new(n.host, n.port),
            certificate: cfg.tls.cert.clone(),
            key: cfg.tls.key.clone(),
            address: n.public_host.to_string(),
            port: n.public_port,
            nat_check: n.nat_check.clone(),
            relay: (n.relay_port != 0).then(|| nex::relay::Config {
                listen: SocketAddr::new(n.host, n.relay_port),
                address: n.public_host,
                port: n.relay_port,
                game_server: n.game_server,
            }),
            public_ip: n.test_public_ip,
            no_common_data: hex(&n.no_common_data).ok_or("nex.no_common_data is not hexadecimal")?,
            max_connections: n.max_connections,
        },
        seats.clone(),
    )
    .await?;
    tracing::info!("nex on {}", server.local_addr()?);
    let joined = seats.clone();
    let mut sync = Sync::new(seats, url, token);
    let every = Duration::from_secs(cfg.lobby.roster_secs.max(1));
    tokio::select! {
        () = server.run() => {}
        () = async {
            loop {
                sync.round().await;
                tokio::select! {
                    () = tokio::time::sleep(every) => {}
                    () = joined.joined() => {}
                }
            }
        } => {}
    }
    Ok(())
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text.chars().map(|c| Some(c.to_digit(16)? as u8)).collect();
    let digits = digits.filter(|d| d.len() % 2 == 0)?;
    Some(digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect())
}

/// Keeps the players in step with the seat server.
struct Sync {
    seats: Seats,
    http: reqwest::Client,
    url: String,
    token: String,
    seen: Seen,
    /// The refused list this server has.
    rev: String,
    failing: bool,
}

impl Sync {
    fn new(seats: Seats, url: &str, token: String) -> Self {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().expect("http client");
        let url = url.trim_end_matches('/').to_owned();
        Self { seats, http, url, token, seen: Seen::default(), rev: String::new(), failing: false }
    }

    /// A seat server that does not answer ends nobody's game.
    async fn round(&mut self) {
        let result = self.try_round().await;
        if let (Err(e), false) = (&result, self.failing) {
            tracing::warn!("seat server: {e}");
        }
        self.failing = result.is_err();
    }

    async fn try_round(&mut self) -> Result<(), reqwest::Error> {
        let refused = self.ask("bans", &json!({"rev": self.rev, "bans": []})).await?;
        if let (Some(names), Some(ips)) = (refused["names"].as_array(), refused["ips"].as_array()) {
            self.seats.refuse(
                names.iter().filter_map(|n| n.as_str().map(str::to_owned)),
                ips.iter().filter_map(|i| i["ip"].as_str()?.parse().ok()),
            );
        }
        self.rev = refused["rev"].as_str().unwrap_or("").to_owned();

        let live = self.seats.live();
        // The seat server takes at most 256 ids per call.
        for seats in live.chunks(256) {
            let answer = self.ask("roster", &json!({"sessionIds": seats})).await?;
            for seat in self.seen.entries(&answer).iter().filter(|e| !e.alive) {
                self.seats.ended(&seat.session_id);
            }
            for seat in answer["sessions"].as_array().into_iter().flatten().filter(|s| s["alive"] == true) {
                let friends = seat["friends"].as_array().into_iter().flatten().filter_map(|f| f["name"].as_str());
                self.seats.befriend(seat["sessionId"].as_str().unwrap_or(""), friends);
            }
        }
        self.seen.keep(&live);
        Ok(())
    }

    async fn ask(&self, what: &str, body: &Value) -> Result<Value, reqwest::Error> {
        let url = format!("{}/seat/v1/lobby/{what}", self.url);
        self.http.post(url).bearer_auth(&self.token).json(body).send().await?.error_for_status()?.json().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nex::Accounts;

    /// Against a real seat server: who leaves its seat, or is refused, plays no longer; a seat server that is away or
    /// starts again ends nobody's game.
    #[tokio::test]
    async fn players_follow_the_seat_server() {
        let issuer = || ticket::Issuer::from_seed_b64("k1", &"A".repeat(43)).unwrap();
        let state = || {
            let roster = seat::roster::Roster::new(seat::roster::Rules::default(), issuer());
            let registry = seat::registry::Registry::open(None, &[], 30).unwrap();
            seat::http::AppState::new(roster, registry, vec!["tok".into()], None, seat::http::system_clock())
        };
        let serve = |listener, state| {
            tokio::spawn(async move {
                let app = seat::http::router(state).into_make_service_with_connect_info::<SocketAddr>();
                axum::serve(listener, app).await.unwrap();
            })
        };
        let first = state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let running = serve(listener, first.clone());

        let seats = Seats::new(&[format!("k1:{}", issuer().public_key_b64())]).unwrap();
        let mut sync = Sync::new(seats.clone(), &format!("http://{address}/"), "tok".into());
        let sit = |name: &str| {
            let created = first.roster().lock().unwrap().join(name, first.now()).unwrap();
            let ticket = created.view.ticket.unwrap().token;
            let pid = seats.sign_in([203, 0, 113, 2].into(), name, &ticket).unwrap();
            (pid, ticket, created.view.session_id, created.session_key)
        };
        let (ana, ana_ticket, ana_seat, ana_key) = sit("Ana");
        let (bia, bia_ticket, ..) = sit("Bia");
        sync.try_round().await.unwrap();
        assert!(seats.may_play(ana) && seats.may_play(bia));

        first.roster().lock().unwrap().leave(&ana_seat, &ana_key, first.now());
        sync.try_round().await.unwrap();
        assert!(!seats.may_play(ana) && seats.may_play(bia));
        assert!(seats.sign_in([203, 0, 113, 2].into(), "Ana", &ana_ticket).is_none());

        sync.ask("bans", &json!({"bans": [{"name": "Bia"}]})).await.unwrap();
        sync.try_round().await.unwrap();
        assert!(!seats.may_play(bia));
        first.registry().unban("Bia").unwrap();
        sync.try_round().await.unwrap();
        assert!(seats.sign_in([203, 0, 113, 2].into(), "Bia", &bia_ticket).is_none(), "the ban ended that seat");
        let (bia, ..) = sit("Bia");
        sync.try_round().await.unwrap();

        running.abort();
        let _ = running.await;
        sync.round().await;
        assert!(seats.may_play(bia), "away");
        // The connection kept alive is gone with its task; the address is free again.
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        serve(listener, state());
        sync.try_round().await.unwrap();
        assert!(seats.may_play(bia), "started again: it knows no seat");
    }
}
