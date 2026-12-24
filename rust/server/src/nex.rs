// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `server nex`: the game server of a game that speaks NEX, beside the seat server that seats its players.

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use nex::rooms::Listed;
use nex::seats::Seats;
use serde_json::{json, Value};

use crate::lobby::Seen;
use crate::{MatchmakeSession, NexGame, RoomNow};

/// `own`: the calls the game answers itself.
pub async fn serve(cfg: &config::ServerConfig, game: NexGame, own: Option<Box<dyn nex::Extension>>) -> Result<(), Box<dyn Error>> {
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

    let seats = Seats::watched(&cfg.ticket.public_keys, game.watch)?;
    let server = nex::Server::bind_with(
        &nex::Config {
            access_key: n.access_key.clone(),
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
            code_alphabet: String::new(),
        },
        &nex::Listen { listen: SocketAddr::new(n.host, n.port), certificate: cfg.tls.cert.clone(), key: cfg.tls.key.clone() },
        seats.clone(),
        own,
    )
    .await?;
    if let Some(check) = game.common_data {
        let kick = n.spoof_kick.unwrap_or(game.spoof_kick_default);
        server.service().check_names(check, kick);
        let set = if n.spoof_kick.is_some() { "[nex] spoof_kick" } else { "the game's default" };
        tracing::info!(kick, set, "names checked: others see only gamertags");
    }
    tracing::info!("nex on {}", server.local_addr()?);
    let follow = Follow {
        seats,
        service: server.service(),
        seat_url: url.clone(),
        lobby_token: token,
        every: Duration::from_secs(cfg.lobby.roster_secs.max(1)),
        kind: game.kind,
        rooms: game.rooms,
    };
    tokio::select! {
        () = server.run() => {}
        () = follow.run() => {}
    }
    Ok(())
}

/// Keeps a NEX game server's players in step with its seat server: who still has a seat, who is refused, who their
/// friends are; and shows the seat server the rooms, for status pages. `server nex` runs it; so does a host program
/// that serves its connections itself ([`nex::Hosted`]), with players it vouches for ([`nex::Accounts::admit`]).
pub struct Follow {
    pub seats: Seats,
    pub service: std::sync::Arc<nex::service::Service>,
    /// The seat server, as `[lobby] roster_url` names it, and one of its lobby tokens.
    pub seat_url: String,
    pub lobby_token: String,
    /// How often, at most: also whenever somebody signs in.
    pub every: Duration,
    /// What a status page calls a room a search opened ([`NexGame::kind`]).
    pub kind: fn(&MatchmakeSession) -> &'static str,
    /// Shown every room each time ([`NexGame::rooms`]).
    pub rooms: Option<crate::Look>,
}

impl Follow {
    /// Runs until dropped. A seat server that does not answer ends nobody's game.
    pub async fn run(self) {
        let Follow { seats, service, seat_url, lobby_token, every, kind, rooms: look } = self;
        let mut sync = Sync::new(seats.clone(), &seat_url, lobby_token);
        loop {
            let rooms = service.rooms();
            if let Some(look) = &look {
                look(&shown(&rooms, &seats));
            }
            sync.round(list(&rooms, &seats, kind)).await;
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = seats.joined() => {}
            }
        }
    }
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text.chars().map(|c| Some(c.to_digit(16)? as u8)).collect();
    let digits = digits.filter(|d| d.len() % 2 == 0)?;
    Some(digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect())
}

/// The rooms as a game's rules are shown them ([`NexGame::rooms`]): the players with a seat, by gamertag, once each.
fn shown<'a>(rooms: &'a [Listed], seats: &Seats) -> Vec<RoomNow<'a>> {
    rooms
        .iter()
        .map(|r| {
            let mut players: Vec<String> = r.players.iter().filter_map(|(pid, _)| Some(seats.who(*pid)?.1)).collect();
            players.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            RoomNow { session: &r.session, made: r.made, players }
        })
        .collect()
}

/// The rooms as the seat server takes them (`seat::roster::LobbyList`). Who searches is in a room already, alone.
fn list(rooms: &[Listed], seats: &Seats, kind: fn(&MatchmakeSession) -> &'static str) -> Value {
    let room = |r: &Listed| {
        let here = r.players.iter().filter_map(|(pid, n)| seats.who(*pid).map(|(seat, name)| ((seat, *n), name)));
        let (members, names): (Vec<_>, Vec<_>) = here.unzip();
        let state = match (r.started, r.ended) {
            (Some(_), _) => "in_event",
            (None, Some(_)) => "intermission",
            (None, None) => "open",
        };
        json!({"code": r.code, "kind": if r.made { "friend" } else { kind(&r.session) }, "state": state,
               "capacity": r.session.max_participants, "members": members, "names": names,
               "startedAt": r.started, "endedAt": r.ended})
    };
    json!({"lobbies": rooms.iter().map(room).collect::<Vec<_>>()})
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
    async fn round(&mut self, list: Value) {
        let result = self.try_round(list).await;
        if let (Err(e), false) = (&result, self.failing) {
            tracing::warn!("seat server: {e}");
        }
        self.failing = result.is_err();
    }

    /// `list` is what [`list`] makes of the rooms.
    async fn try_round(&mut self, list: Value) -> Result<(), reqwest::Error> {
        let refused = self.ask("bans", &json!({"rev": self.rev, "bans": []})).await?;
        if let (Some(names), Some(ips)) = (refused["names"].as_array(), refused["ips"].as_array()) {
            self.seats.refuse(
                names.iter().filter_map(|n| n.as_str().map(str::to_owned)),
                ips.iter().filter_map(|i| i["ip"].as_str()?.parse().ok()),
            );
        }
        self.rev = refused["rev"].as_str().unwrap_or("").to_owned();

        // Players by their seat, and those vouched for whose seat is not known yet by their account.
        let (live, unseated) = (self.seats.live(), self.seats.unseated());
        // The seat server takes at most 256 ids and accounts per call. The rooms ride on the first, also when nobody
        // plays.
        let none: &[String] = &[];
        let mut calls: Vec<(&[String], &[String])> = live.chunks(256).map(|c| (c, none)).collect();
        calls.extend(unseated.chunks(256).map(|c| (none, c)));
        if calls.is_empty() {
            calls.push((none, none));
        }
        let mut list = Some(list);
        let mut found = std::collections::HashSet::new();
        for (seats, accounts) in calls {
            let ask = json!({"sessionIds": seats, "accounts": accounts, "lobbyList": list.take()});
            let answer = self.ask("roster", &ask).await?;
            for s in answer["sessions"].as_array().into_iter().flatten() {
                let (Some(account), Some(seat)) = (s["account"].as_str(), s["sessionId"].as_str()) else { continue };
                if s["alive"].as_bool() == Some(true) && accounts.iter().any(|a| a == account) {
                    self.seats.seated_as(account, seat);
                    found.insert(account.to_owned());
                }
            }
            for seat in self.seen.entries(&answer) {
                self.seats.befriend(&seat.session_id, seat.friends.iter().map(String::as_str));
            }
            for seat in self.seen.over() {
                self.seats.ended(&seat);
            }
        }
        for account in unseated.iter().filter(|a| !found.contains(*a)) {
            self.seats.not_seated(account);
        }
        self.seen.keep(&self.seats.live());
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

    /// Players a host program vouches for by account: followed by account until the seat server gives their seat, then
    /// by seat. One it has no seat for plays no longer.
    #[tokio::test]
    async fn players_vouched_for_by_account_follow_the_seat_server() {
        let issuer = ticket::Issuer::from_seed_b64("k1", &"A".repeat(43)).unwrap();
        let roster = seat::roster::Roster::new(seat::roster::Rules::default(), issuer);
        let registry = seat::registry::Registry::open(None, &[], 30).unwrap();
        let state = seat::http::AppState::new(roster, registry, vec!["tok".into()], None, seat::http::system_clock());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = seat::http::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let seats = Seats::new::<&str>(&[]).unwrap();
        let mut sync = Sync::new(seats.clone(), &format!("http://{address}"), "tok".into());
        let peer: std::net::IpAddr = [10, 99, 0, 2].into();
        let vouch = |account: &str, name: &str| {
            let who = nex::Admitted { account: account.into(), name: name.into(), partition: Vec::new() };
            seats.admit(peer, &who).unwrap()
        };
        let created = state.roster().lock().unwrap().join_as("Ana", Some("acc-ana"), state.now()).unwrap();
        let (ana_seat, ana_key) = (created.view.session_id, created.session_key);
        let (ana, bia) = (vouch("acc-ana", "Ana"), vouch("acc-bia", "Bia"));
        assert!(seats.may_play(ana) && seats.may_play(bia));
        assert_eq!(seats.who(ana), None, "its seat is not known yet");
        assert!(seats.sign_in(peer, "Ana", "a token").is_none(), "no ticket of npln's is taken");

        sync.try_round(Value::Null).await.unwrap();
        assert_eq!(seats.who(ana), Some((ana_seat.clone(), "Ana".to_owned())));
        assert_eq!(seats.live(), [ana_seat.as_str()]);
        assert!(!seats.may_play(bia), "Bia has no seat");
        assert!(seats.ended_at("acc-bia").is_some() && seats.ended_at("acc-ana").is_none());

        sync.try_round(Value::Null).await.unwrap();
        assert!(seats.may_play(ana), "followed by its seat now");
        state.roster().lock().unwrap().leave(&ana_seat, &ana_key, state.now());
        sync.try_round(Value::Null).await.unwrap();
        assert!(!seats.may_play(ana));
        assert!(seats.ended_at("acc-ana").is_some());

        // Refused names stay refused, vouched for or not.
        sync.ask("bans", &json!({"bans": [{"name": "Cid"}]})).await.unwrap();
        sync.try_round(Value::Null).await.unwrap();
        let who = nex::Admitted { account: "acc-cid".into(), name: "Cid".into(), partition: Vec::new() };
        assert_eq!(seats.admit(peer, &who), None);
    }

    /// What the game server says of its rooms is what a status page reads from the seat server.
    #[tokio::test]
    async fn a_status_page_sees_the_rooms() {
        let issuer = || ticket::Issuer::from_seed_b64("k1", &"A".repeat(43)).unwrap();
        let roster = seat::roster::Roster::new(seat::roster::Rules::default(), issuer());
        let registry = seat::registry::Registry::open(None, &[], 30).unwrap();
        let state = seat::http::AppState::new(roster, registry, vec!["tok".into()], None, seat::http::system_clock());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = seat::http::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let seats = Seats::new(&[format!("k1:{}", issuer().public_key_b64())]).unwrap();
        let mut sync = Sync::new(seats.clone(), &format!("http://{address}"), "tok".into());
        let sit = |name: &str| {
            let view = state.roster().lock().unwrap().join(name, state.now()).unwrap().view;
            seats.sign_in([203, 0, 113, 2].into(), name, &view.ticket.unwrap().token).unwrap()
        };
        let (ana, bia, cid) = (sit("Ana"), sit("Bia"), sit("Cid"));
        sit("Dora");
        let room = |players: &[(u64, usize)], made, started, ended| Listed {
            session: MatchmakeSession { max_participants: 12, ..Default::default() },
            players: players.to_vec(),
            made,
            code: None,
            started,
            ended,
        };
        let rooms = [
            room(&[(ana, 2), (bia, 1), (7, 1)], false, Some(20), Some(10)),
            room(&[(cid, 1)], true, None, Some(10)),
        ];
        sync.try_round(list(&rooms, &seats, |_| "race")).await.unwrap();
        // the game's rules see the same rooms, by gamertag, without players who have no seat here
        let seen: Vec<(bool, Vec<String>)> = shown(&rooms, &seats).into_iter().map(|r| (r.made, r.players)).collect();
        assert_eq!(seen, [(false, vec!["Ana".to_owned(), "Bia".to_owned()]), (true, vec!["Cid".to_owned()])]);

        let view = state.roster().lock().unwrap().lobbies(state.now());
        let view = serde_json::to_value(view).unwrap();
        assert_eq!(view["lobbies"], json!([
            {"kind": "race", "state": "racing", "capacity": 12,
             "players": [{"name": "Ana", "players": 2}, {"name": "Bia", "players": 1}],
             "raceStartedAt": 20, "raceEndedAt": 10, "course": null},
            {"kind": "friend", "state": "choosing", "capacity": 12, "players": [{"name": "Cid", "players": 1}],
             "raceStartedAt": null, "raceEndedAt": 10, "course": null},
        ]));
        assert_eq!(view["idle"], json!([{"name": "Dora", "players": 1, "searching": false}]));
        assert_eq!(view["players"], json!({"online": 5, "inLobbies": 4, "searching": 0}));
    }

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
        sync.try_round(Value::Null).await.unwrap();
        assert!(seats.may_play(ana) && seats.may_play(bia));

        first.roster().lock().unwrap().leave(&ana_seat, &ana_key, first.now());
        sync.try_round(Value::Null).await.unwrap();
        assert!(!seats.may_play(ana) && seats.may_play(bia));
        assert!(seats.sign_in([203, 0, 113, 2].into(), "Ana", &ana_ticket).is_none());

        sync.ask("bans", &json!({"bans": [{"name": "Bia"}]})).await.unwrap();
        sync.try_round(Value::Null).await.unwrap();
        assert!(!seats.may_play(bia));
        first.registry().unban("Bia").unwrap();
        sync.try_round(Value::Null).await.unwrap();
        assert!(seats.sign_in([203, 0, 113, 2].into(), "Bia", &bia_ticket).is_none(), "the ban ended that seat");
        let (bia, ..) = sit("Bia");
        sync.try_round(Value::Null).await.unwrap();

        running.abort();
        let _ = running.await;
        sync.round(Value::Null).await;
        assert!(seats.may_play(bia), "away");
        // The connection kept alive is gone with its task; the address is free again.
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        serve(listener, state());
        sync.try_round(Value::Null).await.unwrap();
        assert!(seats.may_play(bia), "started again: it knows no seat");
    }
}
