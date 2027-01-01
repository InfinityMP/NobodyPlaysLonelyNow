// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `server lobby`: the gateway (TLS/h2, gRPC framing, TURN, Pia NAT) in front
//! of the lobby Core (the game protocol), plus the lobby-count report to the
//! seat server.

use std::error::Error;
use std::time::Duration;

use npln::{serve_core, Voice};

/// The config's policy, without what the game's rules fix: the size of lobbies that fill before another opens.
fn policy(p: &config::LobbyPolicy, rules: &dyn lobby::GameRules) -> lobby::Policy {
    let mut out = lobby::Policy::default();
    for (mode, players) in &p.capacity {
        if rules.fills_lobbies(mode) {
            eprintln!("[lobby.policy] capacity of {mode} ignored: the game's lobbies have a fixed size");
        } else {
            out.capacity.insert(mode.clone(), *players);
        }
    }
    if let Some(v) = p.default_capacity {
        out.default_capacity = v;
    }
    if let Some(v) = p.min_start {
        out.min_start = v;
    }
    if let Some(v) = p.gather_secs {
        out.gather_secs = v;
    }
    if let Some(v) = p.leave_grace_secs {
        out.leave_grace_secs = v;
    }
    if let Some(v) = p.connect_timeout_secs {
        out.connect_timeout_secs = v;
    }
    if p.maxu.is_some() && !rules.fills_lobbies(rules.default_room_mode()) {
        out.maxu = p.maxu;
    }
    if let Some(v) = p.friend_join_public {
        out.friend_join_public = v;
    }
    if let Some(v) = p.rejoin {
        out.rejoin = v;
    }
    if p.rejoin_window_secs.is_some() {
        out.rejoin_window_secs = p.rejoin_window_secs;
    }
    if let Some(v) = p.join_at_start_secs {
        out.join_at_start_secs = v.max(0.0);
    }
    if let Some(v) = p.late_join_spacing_secs {
        out.late_join_spacing_secs = v.max(0.0);
    }
    if let Some(v) = p.intermission_joins {
        out.intermission_joins = v;
    }
    if let Some(v) = p.host_by_connection {
        out.host_by_connection = v;
    }
    if let Some(v) = p.join_window_secs {
        out.join_window_secs = v;
    }
    out
}

pub async fn serve(cfg: &config::ServerConfig, rules: std::sync::Arc<dyn lobby::GameRules>) -> Result<(), Box<dyn Error>> {
    let l = &cfg.lobby;
    let token_secret = match &l.token_secret_file {
        Some(p) => {
            let b = std::fs::read(p).map_err(|e| format!("lobby.token_secret_file {}: {e}", p.display()))?;
            if b.len() < 32 {
                return Err(format!("lobby.token_secret_file {}: needs at least 32 bytes", p.display()).into());
            }
            Some(b)
        }
        None => {
            eprintln!("{} lobby: no token_secret_file; a restart will forget running games", product::get().id);
            None
        }
    };
    for f in [&cfg.tls.cert, &cfg.tls.key] {
        if !f.exists() {
            return Err(format!("[tls] {} is missing (the pair the game patch trusts)", f.display()).into());
        }
    }
    let core = lobby::Core::with_rules(
        lobby::CoreConfig {
            public_host: l.public_host.clone(),
            turn_port: l.turn_port,
            nat_port: l.nat_port,
            gamesync_host: l.gamesync_host.clone(),
            gamesync_port: if l.gamesync_port == 0 { l.npln_port } else { l.gamesync_port },
            token_secret,
            token_ttl_secs: l.token_ttl_secs,
            ticket_keys: cfg.ticket.public_keys.clone(),
            require_ticket: l.require_ticket,
            ban_enforce: l.ban_enforce,
            spoof_kick: l.spoof_kick,
            flood: match l.flood {
                config::FloodSetting::Off => lobby::Flood::Off,
                config::FloodSetting::Watch => lobby::Flood::Watch,
                config::FloodSetting::Enforce => lobby::Flood::Enforce,
            },
        },
        policy(&l.policy, &*rules),
        rules,
    );
    if l.require_ticket && cfg.ticket.public_keys.is_empty() {
        return Err("lobby.require_ticket needs [ticket] public_keys".into());
    }
    if let (Some(url), Some(token_file)) = (&l.roster_url, &l.roster_token_file) {
        let token = std::fs::read_to_string(token_file)
            .map_err(|e| format!("lobby.roster_token_file {}: {e}", token_file.display()))?
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        // Roster mode from the first sign-in: nobody is a friend until the seat server says so, and
        // a first friend-users answer waits for it.
        core.roster(Vec::new());
        tokio::spawn(roster_sync(
            core.clone(),
            url.trim_end_matches('/').to_string(),
            token.clone(),
            l.roster_secs.max(1),
            l.unseated_grace_secs.map(Duration::from_secs),
        ));
        // Bans: the ones an earlier run could not deliver, then the seat server's list.
        if let Some(file) = &l.ban_queue_file {
            core.requeue_bans(load_ban_queue(file));
        }
        tokio::spawn(ban_sync(core.clone(), url.trim_end_matches('/').to_string(), token, l.roster_secs.max(1), l.ban_queue_file.clone()));
    } else {
        eprintln!("{} lobby: no roster_url; bans last until this process ends", product::get().id);
    }
    let gw = gateway::GatewayConfig {
        host: l.host.parse()?,
        public_host: l.public_host.parse()?,
        npln_port: l.npln_port,
        gamesync_port: l.gamesync_port,
        turn_port: l.turn_port,
        nat_port: l.nat_port,
        turn_username: lobby::ice::turn_username().into(),
        turn_password: lobby::ice::turn_password().into(),
        relay_ports: l.relay_range()?,
        tls: Some((cfg.tls.cert.clone(), cfg.tls.key.clone())),
    };
    let voice = (l.voice_port != 0).then(|| Voice {
        listen: std::net::SocketAddr::new(gw.host, l.voice_port),
        video: l.video,
        video_budget: l.video_budget,
    });
    serve_core(core, gw, voice).await
}

/// Every `roster_secs`: the seat server learns the live lobby counts (`lobby::Core::counted`), and the Core
/// learns which online seats are still alive and who their mutual friends
/// are (friend lists and presence show only those). A player whose seat session
/// is not known (its game outlived a restart) is asked about by gamertag. With `grace` (`[lobby] unseated_grace_secs`),
/// one the seat server's current boot has held no seat for that long has its search ended, at every round until it
/// holds one ([`Seen::unseated`]).
async fn roster_sync(core: lobby::Core, url: String, token: String, every: u64, grace: Option<Duration>) {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().expect("http client");
    let mut seen = Seen::default();
    let mut failing = false;
    let signal = core.roster_signal();
    loop {
        // Counted under the game's words (`GameRules::counted_as`): its modes, unless its rules name others.
        let lobbies: std::collections::BTreeMap<String, usize> = core.counted();
        let sids = core.live_sessions();
        let names = core.unknown_sessions();
        let rooms = core.seat_rooms();
        let mut entries = vec![];
        let mut ok = true;
        // The seat server takes at most 256 ids and names per call; counts ride on the first.
        let asked: Vec<(bool, &String)> = sids.iter().map(|s| (true, s)).chain(names.iter().map(|n| (false, n))).collect();
        let chunks: Vec<&[(bool, &String)]> = if asked.is_empty() { vec![&[]] } else { asked.chunks(256).collect() };
        for (i, chunk) in chunks.into_iter().enumerate() {
            let part = |ids: bool| -> Vec<&String> { chunk.iter().filter(|(id, _)| *id == ids).map(|(_, v)| *v).collect() };
            let chunk = part(true);
            // Each seat's room, for the seats of this chunk only: its kind and state as in the list of live lobbies, and
            // what this member is in it by the game's rules, for that player's own mod.
            let chunk_rooms: serde_json::Map<String, serde_json::Value> = chunk
                .iter()
                .filter_map(|sid| {
                    let r = rooms.get(*sid)?;
                    let mut room = serde_json::json!({"lobby": r.lobby, "ussid": r.ussid, "ussids": r.ussids,
                                                      "kind": r.kind, "state": r.state.as_str(), "capacity": r.capacity});
                    if let Some(role) = r.role {
                        room["role"] = role.into();
                    }
                    Some((sid.to_string(), room))
                })
                .collect();
            let mut body = serde_json::json!({ "sessionIds": chunk, "names": part(false), "rooms": chunk_rooms });
            if i == 0 {
                body["lobbies"] = serde_json::json!(lobbies);
                body["lobbyList"] = list_json(&core.listing());
            }
            let res = http.post(format!("{url}/seat/v1/lobby/roster")).bearer_auth(&token).json(&body).send().await;
            let reply = match res {
                Ok(r) if r.status().is_success() => r.json::<serde_json::Value>().await.ok(),
                Ok(r) => {
                    if !failing {
                        eprintln!("{} lobby: roster call answered {}", product::get().id, r.status());
                    }
                    None
                }
                Err(e) => {
                    if !failing {
                        eprintln!("{} lobby: roster call failed: {e}", product::get().id);
                    }
                    None
                }
            };
            match reply {
                Some(v) => entries.extend(seen.entries(&v)),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        failing = !ok;
        // Never act on a partial or failed answer: a missing seat would be
        // kicked mid-race.
        if ok {
            entries.extend(seen.ended(&sids));
            if let Some(grace) = grace {
                let unseated = seen.unseated(&names, &entries, std::time::Instant::now(), grace);
                entries.extend(unseated);
            }
            if !(sids.is_empty() && names.is_empty() && entries.is_empty()) {
                core.roster(entries);
            }
        }
        let unknown = std::mem::take(&mut seen.unknown);
        if ok {
            core.forget_sessions(&unknown);
            let live = core.live_sessions();
            seen.alive_in.retain(|sid, _| live.contains(sid));
            if !unknown.is_empty() {
                continue; // their players by name, at once
            }
        }
        // The next round: on time, or at once for a sign-in waiting on it (its friends hold the game's sign-in).
        tokio::select! {
            _ = signal.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(every)) => {}
        }
    }
}

/// The live lobbies as the seat server takes them (`seat::roster::LobbyList`).
fn list_json(l: &lobby::Listing) -> serde_json::Value {
    let sessions = |m: &[lobby::ListedMember]| -> Vec<_> { m.iter().map(|m| (m.session.clone().unwrap_or_default(), m.players)).collect() };
    let names = |m: &[lobby::ListedMember]| -> Vec<_> { m.iter().map(|m| m.name.clone()).collect() };
    let lobbies: Vec<_> = l
        .lobbies
        .iter()
        .map(|l| {
            serde_json::json!({"kind": l.kind, "state": l.state.as_str(), "capacity": l.capacity,
                               "members": sessions(&l.members), "names": names(&l.members),
                               "startedAt": l.started_at, "endedAt": l.ended_at, "map": l.map})
        })
        .collect();
    let players: usize = l.searching.iter().map(|m| m.players).sum();
    serde_json::json!({"lobbies": lobbies, "searching": {"consoles": l.searching.len(), "players": players,
                                                         "members": sessions(&l.searching), "names": names(&l.searching)}})
}

/// Bans one call reports (the seat server's MAX_BAN_BATCH).
const BAN_BATCH: usize = 32;

fn ban_json(b: &lobby::BanReport) -> serde_json::Value {
    serde_json::json!({"name": b.name, "ip": b.ip, "reason": b.reason, "detail": b.detail, "at": b.at})
}

fn ban_from_json(v: &serde_json::Value) -> Option<lobby::BanReport> {
    Some(lobby::BanReport {
        name: v["name"].as_str()?.to_string(),
        ip: v["ip"].as_str().map(str::to_string),
        reason: v["reason"].as_str().unwrap_or("name spoofing").to_string(),
        detail: v["detail"].as_str().unwrap_or("").to_string(),
        at: v["at"].as_u64().unwrap_or(0),
    })
}

/// The bans a previous run made and the seat server never confirmed.
fn load_ban_queue(file: &std::path::Path) -> Vec<lobby::BanReport> {
    let Ok(text) = std::fs::read_to_string(file) else { return vec![] };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let bans: Vec<_> = v.as_array().into_iter().flatten().filter_map(ban_from_json).collect();
    if !bans.is_empty() {
        eprintln!("{} lobby: {} ban(s) from {} still to deliver", product::get().id, bans.len(), file.display());
    }
    bans
}

/// Keep the undelivered bans on disk (written before each delivery try; empty once delivered).
fn save_ban_queue(file: Option<&std::path::Path>, bans: &[lobby::BanReport], last: &mut Option<String>) {
    let Some(file) = file else { return };
    let text = serde_json::Value::Array(bans.iter().map(ban_json).collect()).to_string();
    if last.as_deref() == Some(text.as_str()) || (last.is_none() && bans.is_empty() && !file.exists()) {
        return;
    }
    match std::fs::write(file, &text) {
        Ok(()) => *last = Some(text),
        Err(e) => eprintln!("{} lobby: ban queue {}: {e}", product::get().id, file.display()),
    }
}

/// Bans: the Core bans a spoofer and drops it at once; here the seat server is
/// told (`POST /seat/v1/lobby/bans`), at once and again until it answers, so the ban is kept
/// across restarts and applies to seats too. The answer is every ban in force, which the Core
/// then enforces: bans survive a lobby restart, and one the admin lifted is lifted here within
/// `every` seconds. The same report twice is harmless (the seat server ignores a name it has).
async fn ban_sync(core: lobby::Core, url: String, token: String, every: u64, queue: Option<std::path::PathBuf>) {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().expect("http client");
    let signal = core.ban_signal();
    let (mut rev, mut failing, mut saved) = (String::new(), false, None);
    loop {
        let pending = core.pending_bans();
        save_ban_queue(queue.as_deref(), &pending, &mut saved);
        let batch = &pending[..pending.len().min(BAN_BATCH)];
        let body = serde_json::json!({"rev": rev, "bans": batch.iter().map(ban_json).collect::<Vec<_>>()});
        let res = http.post(format!("{url}/seat/v1/lobby/bans")).bearer_auth(&token).json(&body).send().await;
        let reply = match res {
            Ok(r) if r.status().is_success() => r.json::<serde_json::Value>().await.ok(),
            Ok(r) => {
                if !failing {
                    eprintln!("{} lobby: ban call answered {} ({} ban(s) waiting)", product::get().id, r.status(), pending.len());
                }
                None
            }
            Err(e) => {
                if !failing {
                    eprintln!("{} lobby: ban call failed: {e} ({} ban(s) waiting)", product::get().id, pending.len());
                }
                None
            }
        };
        failing = reply.is_none();
        let mut more = pending.len() > batch.len();
        if let Some(v) = reply {
            core.bans_delivered(batch);
            if let (Some(names), Some(ips)) = (v["names"].as_array(), v["ips"].as_array()) {
                let names: Vec<String> = names.iter().filter_map(|n| n.as_str().map(str::to_string)).collect();
                let ips: Vec<(String, u64)> =
                    ips.iter().filter_map(|i| Some((i["ip"].as_str()?.to_string(), i["expires"].as_u64()?))).collect();
                core.set_bans(&names, &ips);
            }
            rev = v["rev"].as_str().unwrap_or("").to_string();
            let left = core.pending_bans();
            save_ban_queue(queue.as_deref(), &left, &mut saved);
            more |= !left.is_empty();
        }
        // A ban waiting: again in 2 s; else at the next ban, or the periodic refresh.
        let wait = Duration::from_secs(if failing && !pending.is_empty() { 2 } else { every });
        if !more || failing {
            tokio::select! {
                _ = signal.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }
}

/// Which seats each seat-server boot has confirmed alive. A seat is reported
/// dead to the Core only when the same boot that saw it alive says it's gone
/// (left or timed out); a seat server restart forgets every seat, and that
/// must not end running games. Nor must a launcher that took another seat
/// meanwhile: its player is first asked about by name, at once.
#[derive(Default)]
pub(crate) struct Seen {
    alive_in: std::collections::HashMap<String, (String, String)>, // sid -> (bootId, name)
    /// Sessions the last answers knew nothing of, or said are gone: ask for their players by name.
    unknown: Vec<String>,
    /// Players whose confirmed seat is gone, by name key: (bootId, name, session).
    ending: std::collections::HashMap<String, (String, String, String)>,
    /// Players asked about by gamertag whom the seat server had no seat for, by name key: (since when, last asked,
    /// whether their first ended search was logged).
    unseated: std::collections::HashMap<String, (std::time::Instant, std::time::Instant, bool)>,
}

impl Seen {
    /// Forgets the seats that are not in `sids`.
    pub(crate) fn keep(&mut self, sids: &[String]) {
        self.alive_in.retain(|sid, _| sids.contains(sid));
    }

    /// The seats that ended since the last call, for a game server whose players keep the seat they signed in with:
    /// nobody is asked about by name.
    pub(crate) fn over(&mut self) -> Vec<String> {
        self.unknown.clear();
        self.ended(&[]).into_iter().map(|e| e.session_id).collect()
    }

    /// The live seats of one answer. A confirmed one that is gone waits in `ending`.
    pub(crate) fn entries(&mut self, v: &serde_json::Value) -> Vec<lobby::RosterEntry> {
        let boot = v["bootId"].as_str().unwrap_or("").to_string();
        // Another boot knows nothing of the seats that ended before it.
        self.ending.retain(|_, (b, ..)| *b == boot);
        let mut out = vec![];
        for s in v["sessions"].as_array().into_iter().flatten() {
            let Some(sid) = s["sessionId"].as_str() else { continue };
            let name = s["name"].as_str().unwrap_or("").to_string();
            if !s["alive"].as_bool().unwrap_or(false) {
                // Unknown to this boot and never confirmed by it: leave the player be. A dropped seat has no name in
                // the roster: use the last one seen.
                if let Some((b, n)) = self.alive_in.remove(sid).filter(|(b, _)| *b == boot) {
                    self.ending.entry(n.to_lowercase()).or_insert((b, n, sid.to_string()));
                }
                self.unknown.push(sid.to_string());
                continue;
            }
            self.ending.remove(&name.to_lowercase());
            self.alive_in.insert(sid.to_string(), (boot.clone(), name.clone()));
            out.push(lobby::RosterEntry {
                session_id: sid.to_string(),
                name,
                alive: true,
                friends: s["friends"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["name"].as_str().map(str::to_string))
                    .collect(),
            });
        }
        out
    }

    /// After a round that asked about the players `asked` by gamertag and got every answer (`answered`): those the
    /// seat server has held no seat for since `grace` or longer, each as a seat no longer alive (the Core ends its
    /// search), at every round until one turns up. A game that outlived a seat server restart with a mod the seat now
    /// refuses keeps signing in with its old ticket: this is what ends its play. A name that is no gamertag (a
    /// game's own key, which the seat server can't look up) is never ended, and one not asked about for an hour is
    /// forgotten.
    pub(crate) fn unseated(
        &mut self,
        asked: &[String],
        answered: &[lobby::RosterEntry],
        now: std::time::Instant,
        grace: Duration,
    ) -> Vec<lobby::RosterEntry> {
        let seated: std::collections::HashSet<String> =
            answered.iter().filter(|e| e.alive).map(|e| e.name.to_lowercase()).collect();
        // Seated now, by session or by name: whatever was counted against them is gone (a later restart of the seat
        // server starts a new grace, never an old one).
        self.unseated.retain(|k, _| !seated.contains(k));
        // A round in which the seat server seats nobody at all is its trouble (Identity away, a restart), not the
        // players': the grace waits, and starts again from here.
        if seated.is_empty() {
            for (since, last, _) in self.unseated.values_mut() {
                (*since, *last) = (now, now);
            }
            return vec![];
        }
        let mut out = vec![];
        for name in asked {
            let key = name.to_lowercase();
            if seated.contains(&key) || !seat::names::is_valid(name) {
                self.unseated.remove(&key);
                continue;
            }
            let (since, last, told) = self.unseated.entry(key).or_insert((now, now, false));
            *last = now;
            let held = now.saturating_duration_since(*since);
            if held >= grace {
                if !*told {
                    *told = true;
                    eprintln!(
                        "{} lobby: {name} has held no seat on the seat server for {} s: their search ends (unseated_grace_secs)",
                        product::get().id,
                        held.as_secs()
                    );
                }
                out.push(lobby::RosterEntry { session_id: String::new(), name: name.clone(), alive: false, friends: vec![] });
            }
        }
        self.unseated.retain(|_, (_, last, _)| now.saturating_duration_since(*last) < Duration::from_secs(3600));
        out
    }

    /// The players whose seat ended and who hold no other, after a round that asked about the sessions `asked` and got
    /// every answer. One whose ended session was still among them was not asked about by name yet: the next round.
    fn ended(&mut self, asked: &[String]) -> Vec<lobby::RosterEntry> {
        let over: Vec<String> = self.ending.iter().filter(|(_, (.., sid))| !asked.contains(sid)).map(|(k, _)| k.clone()).collect();
        over.iter()
            .filter_map(|k| self.ending.remove(k))
            .map(|(_, name, session_id)| lobby::RosterEntry { session_id, name, alive: false, friends: vec![] })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Seen;
    use serde_json::json;

    #[test]
    fn a_game_that_fills_its_lobbies_fixes_their_size() {
        struct Fills;
        impl lobby::GameRules for Fills {
            fn fills_lobbies(&self, _mode: &str) -> bool {
                true
            }
            fn capacity(&self, _mode: &str) -> Option<usize> {
                Some(24)
            }
        }
        let p = config::LobbyPolicy { capacity: [("race".to_owned(), 8)].into(), default_capacity: Some(8), maxu: Some(2), ..Default::default() };
        let fixed = super::policy(&p, &Fills);
        assert_eq!((fixed.capacity("race", &Fills), fixed.maxu), (24, None));
        let free = super::policy(&p, &lobby::NoRules);
        assert_eq!((free.capacity("race", &lobby::NoRules), free.maxu), (8, Some(2)));
    }

    #[test]
    fn dead_only_when_the_same_boot_saw_it_alive() {
        let mut s = Seen::default();
        let alive = json!({"bootId": "b1", "sessions": [
            {"sessionId": "a", "name": "Ana", "alive": true, "friends": [{"sessionId": "b", "name": "Bia"}]},
            {"sessionId": "x", "alive": false, "friends": []}]});
        let e = s.entries(&alive);
        assert_eq!(e.len(), 1, "never-seen dead seat is skipped");
        assert_eq!(std::mem::take(&mut s.unknown), ["x"], "its player is asked about by name");
        assert_eq!((e[0].name.as_str(), e[0].friends.clone()), ("Ana", vec!["Bia".to_string()]));
        // Seat server restarted: "a" is unknown to b2; no kick, ever.
        let restarted = json!({"bootId": "b2", "sessions": [{"sessionId": "a", "alive": false, "friends": []}]});
        assert!(s.entries(&restarted).is_empty());
        assert_eq!(std::mem::take(&mut s.unknown), ["a"]);
        assert!(s.ended(&[]).is_empty());
    }

    #[test]
    fn a_seat_that_ended_is_dead_only_when_its_player_holds_no_other() {
        let asked = ["a".to_string()];
        let alive = |sid: &str, name: &str| json!({"bootId": "b1", "sessions": [{"sessionId": sid, "name": name, "alive": true, "friends": []}]});
        let gone = json!({"bootId": "b1", "sessions": [{"sessionId": "a", "alive": false, "friends": []}]});
        let dropped = || {
            let mut s = Seen::default();
            s.entries(&alive("a", "Ana"));
            assert!(s.entries(&gone).is_empty());
            assert_eq!(std::mem::take(&mut s.unknown), ["a"], "asked about by name");
            assert!(s.ended(&asked).is_empty(), "not before that answer");
            s
        };
        let nobody = json!({"bootId": "b1", "sessions": []});
        // None: reported dead, once.
        let mut s = dropped();
        assert!(s.entries(&nobody).is_empty());
        let e = s.ended(&[]);
        assert!(e.len() == 1 && !e[0].alive && e[0].name == "Ana");
        assert!(s.ended(&[]).is_empty());
        // A round that failed half-way asks about the session again: still not by name.
        let mut s = dropped();
        s.entries(&gone);
        assert!(s.ended(&asked).is_empty());
        s.entries(&nobody);
        assert_eq!(s.ended(&[]).len(), 1);
        // Another seat under the same gamertag.
        let mut s = dropped();
        assert_eq!(s.entries(&alive("a2", "ANA"))[0].session_id, "a2");
        assert!(s.ended(&[]).is_empty());
        // The seat server restarted meanwhile: its launcher may still come back.
        let mut s = dropped();
        s.entries(&json!({"bootId": "b2", "sessions": []}));
        assert!(s.ended(&[]).is_empty());
    }

    const SIGN_IN: &str = "/nn.npln.auth.v1.Auth/IssuePrearrangedUserToken";
    const WRITE: &str = "/nn.npln.gamesync.v1.Gamesync/WriteDocuments";

    /// One unary call on the Core from `peer`: the reply, or the gRPC status.
    fn unary(core: &lobby::Core, conn: u64, path: &str, bearer: Option<&str>, peer: &str, body: &[u8]) -> Result<Vec<u8>, u32> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let stream = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        core.open(&lobby::Call { conn, stream, path, authority: "x", bearer, peer: peer.parse().unwrap() }, tx);
        core.message(conn, stream, body);
        core.half_closed(conn, stream);
        let mut msg = Vec::new();
        while let Ok(out) = rx.try_recv() {
            match out {
                lobby::Out::Message(m) => msg = m,
                lobby::Out::End { grpc_status: 0, .. } => return Ok(msg),
                lobby::Out::End { grpc_status, .. } => return Err(grpc_status),
            }
        }
        panic!("{path}: no reply");
    }

    /// Bia's game signs in (a development ticket: this lobby has no keys); (user id, access token).
    fn sign_in(core: &lobby::Core, conn: u64, peer: &str) -> Result<(String, String), u32> {
        use lobby::wire::{self, Msg};
        let ticket = "npln1.eyJuYW1lIjoiQmlhIn0.sig"; // {"name":"Bia"}
        let body = Msg::new().bytes(1, "tenants/t").msg(3, &Msg::new().bytes(1, ticket)).into_bytes();
        let reply = unary(core, conn, SIGN_IN, None, peer, &body)?;
        let token = wire::bytes_field(&reply, 2).unwrap().unwrap();
        let user = wire::str_field(token, 1).unwrap().unwrap();
        Ok((user.rsplit('/').next().unwrap().to_owned(), wire::str_field(token, 2).unwrap().unwrap()))
    }

    async fn until(what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..100 {
            if ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("timed out: {what}");
    }

    /// The whole path: the Core bans a spoofer, the ban waits on disk while the seat server is
    /// away, reaches it when it answers, is kept there, and an admin unban comes back to the Core.
    #[tokio::test]
    async fn a_ban_reaches_the_seat_server_and_an_unban_comes_back() {
        use lobby::value::{Fields, Value};
        use lobby::wire::Msg;
        let queue = std::env::temp_dir().join(format!("npln-ban-queue-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&queue);
        /// A game whose members write their name into `docs/Profile/<user id>`.
        struct Profiles;
        impl lobby::GameRules for Profiles {
            fn name_field(&self, name: &str, writer: &str, _ussid: u32) -> Option<&'static str> {
                (name.strip_prefix("docs/Profile/")? == writer).then_some("name")
            }
        }
        let core = lobby::Core::with_rules(lobby::CoreConfig::default(), lobby::Policy::default(), std::sync::Arc::new(Profiles));

        let (uid, token) = sign_in(&core, 1, "203.0.113.2:5000").unwrap();
        let doc = Msg::new().bytes(1, format!("docs/Profile/{uid}")).msg(2, &Fields::new().with("name", Value::str("Ana")).encode());
        let body = Msg::new().msg(1, &Msg::new().msg(1, &Msg::new().msg(1, &doc))).into_bytes();
        assert_eq!(unary(&core, 2, WRITE, Some(&token), "203.0.113.2:5000", &body), Err(lobby::code::PERMISSION_DENIED));
        assert_eq!(core.pending_bans().len(), 1);

        // The seat server is bound but not answering yet: the ban is on disk meanwhile.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(super::ban_sync(core.clone(), url, "tok".into(), 1, Some(queue.clone())));
        until("the queue file", || std::fs::read_to_string(&queue).is_ok_and(|t| t.contains("\"Bia\""))).await;
        let queued = super::load_ban_queue(&queue);
        assert_eq!(queued, core.pending_bans(), "a restarted lobby would deliver the same ban");

        let key = ticket::Issuer::generate();
        let roster = seat::roster::Roster::new(seat::roster::Rules::default(), ticket::Issuer::new("k1", key));
        let registry = seat::registry::Registry::open(None, &[], 30).unwrap();
        let state = seat::http::AppState::new(roster, registry, vec!["tok".into()], None, seat::http::system_clock());
        let registry = state.registry().clone();
        tokio::spawn(async move {
            let app = seat::http::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
            axum::serve(listener, app).await.unwrap();
        });
        until("the seat server has the ban", || registry.banned_name("bia")).await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(registry.banned_ip("203.0.113.2", now) && !registry.banned_ip("203.0.113.2", now + 14 * 86_400 + 5));
        until("the queue is empty", || core.pending_bans().is_empty() && std::fs::read_to_string(&queue).is_ok_and(|t| t == "[]")).await;
        assert_eq!(sign_in(&core, 3, "198.51.100.9:5000").err(), Some(lobby::code::PERMISSION_DENIED));

        // The admin lifts the ban on the seat server: the lobby follows at its next refresh.
        assert_eq!(registry.unban("Bia").unwrap(), 2);
        until("the unban reaches the lobby", || sign_in(&core, 4, "203.0.113.2:5000").is_ok()).await;
        let _ = std::fs::remove_file(&queue);
    }

    #[test]
    fn a_player_the_seat_server_holds_no_seat_for_is_ended_after_the_grace_and_again_until_seated() {
        let mut s = Seen::default();
        let (t0, grace) = (std::time::Instant::now(), std::time::Duration::from_secs(120));
        let asked = vec!["Ana".to_string(), "Bia".to_string(), "acct:7".to_string()];
        let seated = |name: &str| lobby::RosterEntry { session_id: "s".into(), name: name.into(), alive: true, friends: vec![] };
        let ended = |v: Vec<lobby::RosterEntry>| v.into_iter().map(|e| (e.name, e.alive, e.session_id)).collect::<Vec<_>>();
        assert!(s.unseated(&asked, &[seated("Bia")], t0, grace).is_empty(), "nobody before the grace");
        let t = t0 + grace - std::time::Duration::from_secs(1);
        assert!(s.unseated(&asked, &[seated("Bia")], t, grace).is_empty(), "nor a second before it");
        // Ana has no seat: ended, as a seat no longer alive, by name. Bia is seated; "acct:7" is no gamertag.
        assert_eq!(ended(s.unseated(&asked, &[seated("Bia")], t0 + grace, grace)), [("Ana".to_string(), false, String::new())]);
        // Her game searches again with its old ticket: ended again at the next round, at once.
        assert_eq!(s.unseated(&asked, &[seated("Bia")], t0 + grace * 2, grace).len(), 1);
        // She updated and took a seat (any case of her name): never again, and a later gap starts a new grace.
        assert!(s.unseated(&asked, &[seated("Bia"), seated("ana")], t0 + grace * 3, grace).is_empty());
        assert!(s.unseated(&asked, &[seated("Bia")], t0 + grace * 4, grace).is_empty(), "a new grace");
        // One who is no longer asked about is forgotten after an hour.
        let later = t0 + grace * 4 + std::time::Duration::from_secs(3601);
        assert!(s.unseated(&[], &[], later, grace).is_empty());
        assert!(s.unseated(&asked, &[seated("Bia")], later, grace).is_empty(), "forgotten: a new grace");
    }

    #[test]
    fn a_player_seated_by_session_loses_their_old_count_and_a_seat_server_seating_nobody_ends_nobody() {
        let mut s = Seen::default();
        let (t0, grace) = (std::time::Instant::now(), std::time::Duration::from_secs(120));
        let seated = |name: &str| lobby::RosterEntry { session_id: "s".into(), name: name.into(), alive: true, friends: vec![] };
        let (ana, bia) = (vec!["Ana".to_string()], vec!["Bia".to_string()]);
        // Ana holds no seat for a while, then updates: the lobby knows her session, asks by it, not by name.
        assert!(s.unseated(&ana, &[seated("Bia")], t0, grace).is_empty());
        assert!(s.unseated(&bia, &[seated("ana"), seated("Bia")], t0 + grace / 2, grace).is_empty());
        // The seat server restarts long after: she is asked by name once, unanswered. A new grace, not the old one.
        assert!(s.unseated(&ana, &[seated("Bia")], t0 + grace * 3, grace).is_empty(), "no old count");
        // A seat server that seats nobody at all (Identity away): nobody is ended, however long.
        let both = vec!["Ana".to_string(), "Bia".to_string()];
        for k in 4..10 {
            assert!(s.unseated(&both, &[], t0 + grace * k, grace).is_empty(), "round {k}");
        }
        // It seats again: the grace starts from its last empty round.
        assert!(s.unseated(&both, &[seated("Bia")], t0 + grace * 10 - std::time::Duration::from_secs(1), grace).is_empty());
        assert_eq!(s.unseated(&both, &[seated("Bia")], t0 + grace * 11, grace).len(), 1);
    }
}