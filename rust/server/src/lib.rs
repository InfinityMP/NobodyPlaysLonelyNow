// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The server program of a game on the NPLN protocol, as a library: a game's own binary calls [`run`] with its
//! product identity and its rules, and is then `server` (`server.exe` on Windows). One VM can run both parts:
//!
//!   server seat  [config/server.toml]   seats, queue and signed tickets (HTTP); `server server`
//!                                       is the same (older units and docs)
//!   server lobby [config/server.toml]   the game-facing lobby (matches)
//!   server nex   [config/server.toml]   the lobby of a game that speaks NEX ([nex])
//!   server host [--public-ip IP] ...    both parts in one process, set up
//!                                       on first run (also: no arguments)
//!   server beholder [config/beholder.toml] the public server directory
//!   server identity [config/identity.toml] the Identity Provider: the gamertags,
//!                                       PINs and friends game servers trust
//!   server keygen [kid]                 print a new ticket (or identity token)
//!                                       signing key
//!   server admin <list|register|reset-pin|release|unlink-discord> [name] [--config config.toml]
//!   server admin reports [open|closed|all] | close-report <id> [outcome...] | delete-report <id>
//!   server admin bans | unban <name|ip> | ban <name|ip> [reason...]
//!                                       manage registered profiles on the
//!                                       running server (same machine)

mod host;
mod lobby;
mod nex;

pub use ::nex::seats::Watch;
pub use ::nex::types::MatchmakeSession;
pub use ::nex::{NameCheck, Named};
pub use host::certificate;
pub use lobby::{serve_core as serve_lobby, Voice};
pub use nex::Follow;

/// A game that speaks NEX: `server nex` serves it, and `server host` runs that in place of the lobby.
pub struct NexGame {
    pub access_key: &'static str,
    /// Its server id, which relayed packets carry.
    pub game_server: u32,
    /// Told of every player who looks for others.
    pub watch: Option<Watch>,
    /// What a status page calls a room a search opened, in one word (`race`). One opened for friends is `friend`.
    pub kind: fn(&MatchmakeSession) -> &'static str,
    /// Shown every room each time the seat server is told of them (every `[lobby] roster_secs`, and when somebody
    /// signs in): a game's rules can see who plays with whom, and for how long.
    pub rooms: Option<Look>,
    /// Checks what a player's game uploads for others to show it with (Ranking UploadCommonData) against its gamertag:
    /// what the check gives back is kept, so others only ever see the gamertag. A game that claims another name is
    /// kicked at once, or only logged ([`::nex::service::Service::check_names`]), as `[nex] spoof_kick` says.
    /// None: uploads are kept as they come.
    pub common_data: Option<NameCheck>,
    /// Whether such a game is kicked where `[nex] spoof_kick` is unset: false while the game's released clients may
    /// still send another name than the gamertag, so that hosts who never set it kick nobody.
    pub spoof_kick_default: bool,
}

/// A room as [`NexGame::rooms`] is shown it.
pub struct RoomNow<'a> {
    pub session: &'a MatchmakeSession,
    /// Opened for those its owner brings (friends, a code), not by a search.
    pub made: bool,
    /// The gamertags of its players who have a seat here, once each.
    pub players: Vec<String>,
}

/// See [`NexGame::rooms`].
pub type Look = Box<dyn Fn(&[RoomNow<'_>]) + Send + Sync>;

/// What a server is built on, said at its start and with `--version`: where its players find the source.
pub const ATTRIBUTION: &str = "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow";
/// Its license, on the next line.
pub const LICENSE_NOTICE: &str =
    "Free software under the GNU AGPL, version 3 or later, with additional terms (ADDITIONAL-TERMS.md); no warranty.";

const USAGE: &str = "usage: server --version | server host [options] (see server host --help) | server <seat|lobby|nex> [config.toml] | server beholder [beholder.toml] | server identity [identity.toml] | server keygen [kid] | server admin <list|register|reset-pin|release|unlink-discord> [name] [--config file] | server admin <reports [open|closed|all]|close-report <id> [outcome...]|delete-report <id>> [--config file] | server admin <bans|unban <name|ip>|ban <name|ip> [reason...]> [--config file]";

/// Run the server program for `product`, with the game's `rules`, on the process's arguments. Returns when the
/// command is done; exits the process on a usage error or a failure.
pub async fn run(product: product::Product, rules: std::sync::Arc<dyn ::lobby::GameRules>) {
    run_game(product, Game::Npln(rules)).await
}

/// [`run`] for a game that speaks NEX.
pub async fn run_nex(product: product::Product, game: NexGame) {
    run_game(product, Game::Nex(game, None)).await
}

/// [`run_nex`] for a game that answers some calls itself: those of protocols the server does not speak.
pub async fn run_nex_with(product: product::Product, game: NexGame, own: Box<dyn ::nex::Extension>) {
    run_game(product, Game::Nex(game, Some(own))).await
}

pub(crate) enum Game {
    Npln(std::sync::Arc<dyn ::lobby::GameRules>),
    Nex(NexGame, Option<Box<dyn ::nex::Extension>>),
}

async fn run_game(product: product::Product, game: Game) {
    product::install(product);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str);
    let arg = args.get(1).map(String::as_str);
    if matches!(cmd, Some("--version") | Some("version")) {
        // The game's own name and release first: a program built on NobodyPlaysLonelyNow is marked as its own
        // (ADDITIONAL-TERMS.md, section 2.1).
        let p = product::get();
        println!("{} server {}\nNobodyPlaysLonelyNow server {}\n{ATTRIBUTION}\n{LICENSE_NOTICE}", p.name, p.version, env!("CARGO_PKG_VERSION"));
        return;
    }
    // Every command that serves says what it is built on.
    if !matches!(cmd, Some("admin") | Some("keygen")) {
        eprintln!("{ATTRIBUTION}\n{LICENSE_NOTICE}");
    }
    let result: Result<(), Box<dyn std::error::Error>> = match cmd {
        // No arguments (e.g. double-clicked): host a server.
        None => host::run(&[], game).await,
        Some("host") => host::run(&args[1..], game).await,
        Some("keygen") => {
            seat::keygen(arg.unwrap_or("k1"));
            Ok(())
        }
        Some("admin") => admin(&args[1..]).await,
        Some("beholder") => match config::BeholderConfig::load(arg.unwrap_or("config/beholder.toml")) {
            Ok(b) => beholder::http::serve(&b.bind, b.trust_cf_connecting_ip).await,
            Err(e) => Err(e.into()),
        },
        Some("identity") => match config::IdentityConfig::load(arg.unwrap_or("config/identity.toml")) {
            Ok(cfg) => identity::serve::serve(&cfg).await,
            Err(e) => Err(e.into()),
        },
        Some("seat") | Some("server") | Some("lobby") | Some("nex") => match config::ServerConfig::load(arg.unwrap_or("config/server.toml")) {
            Ok(cfg) if cmd == Some("nex") => {
                logging();
                match game {
                    Game::Nex(game, own) => nex::serve(&cfg, game, own).await,
                    Game::Npln(_) => Err("this game speaks no NEX: server lobby".into()),
                }
            }
            Ok(cfg) if cmd != Some("lobby") => seat::serve(&cfg).await,
            Ok(cfg) => match game {
                Game::Npln(rules) => {
                    logging();
                    lobby::serve(&cfg, rules).await
                }
                Game::Nex(..) => Err("this game has no lobby: server nex".into()),
            },
            Err(e) => Err(e.into()),
        },
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("server: {e}");
        // Double-clicked (no arguments): keep the window open to read it.
        if cmd.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            eprintln!("press Enter to close");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
        std::process::exit(1);
    }
}

/// Profile admin over the server's loopback admin API.
async fn admin(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg_path = "config/server.toml".to_string();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--config" {
            cfg_path = it.next().ok_or("--config needs a file")?.clone();
        } else {
            rest.push(a.as_str());
        }
    }
    // A seat server's config, or an Identity Provider's: the same admin calls under its own prefix.
    let (registry, bind, prefix) = match config::ServerConfig::load(&cfg_path) {
        Ok(cfg) => (cfg.registry, cfg.seats.bind, "/seat/v1"),
        Err(seat_err) => match config::IdentityConfig::load(&cfg_path) {
            Ok(cfg) => (cfg.registry, cfg.identity.bind, identity::provider::PREFIX),
            Err(_) => return Err(seat_err.into()),
        },
    };
    let token_file = registry.admin_token_file.as_ref().ok_or("set [registry] admin_token_file in the config")?;
    let token = std::fs::read_to_string(token_file)?.trim().to_string();
    // The admin API answers loopback only; a 0.0.0.0 bind is reached on
    // 127.0.0.1 (Windows can't connect to 0.0.0.0).
    let mut addr: std::net::SocketAddr = bind.parse().map_err(|_| "bad bind address in the config")?;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let base = format!("http://{addr}{prefix}/admin/profiles");
    let reports = format!("http://{addr}{prefix}/admin/reports");
    let bans = format!("http://{addr}{prefix}/admin/bans");
    let http = reqwest::Client::new();
    let id = |s: &str| s.parse::<i64>().map_err(|_| format!("not a report id: {s}"));
    let res = match rest.as_slice() {
        ["list"] => http.get(&base).bearer_auth(&token).send().await?,
        ["bans"] => http.get(&bans).bearer_auth(&token).send().await?,
        ["unban", target] => {
            http.post(&bans).bearer_auth(&token).json(&serde_json::json!({"action": "unban", "target": target})).send().await?
        }
        ["ban", target, reason @ ..] => {
            let body = serde_json::json!({"action": "ban", "target": target, "reason": reason.join(" ")});
            http.post(&bans).bearer_auth(&token).json(&body).send().await?
        }
        ["reports"] => http.get(&reports).bearer_auth(&token).send().await?,
        ["reports", status] => http.get(&reports).query(&[("status", status)]).bearer_auth(&token).send().await?,
        ["close-report", n, outcome @ ..] => {
            let body = serde_json::json!({"action": "close", "id": id(n)?, "outcome": outcome.join(" ")});
            http.post(&reports).bearer_auth(&token).json(&body).send().await?
        }
        ["delete-report", n] => {
            http.post(&reports).bearer_auth(&token).json(&serde_json::json!({"action": "delete", "id": id(n)?})).send().await?
        }
        [action @ ("register" | "reset-pin" | "release" | "unlink-discord"), name] => {
            http.post(&base).bearer_auth(&token).json(&serde_json::json!({"action": action, "name": name})).send().await?
        }
        _ => return Err(USAGE.into()),
    };
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("{status}: {}", body["error"]["message"].as_str().unwrap_or("error")).into());
    }
    if let Some(list) = body["bans"].as_array() {
        if list.is_empty() {
            println!("no bans");
        }
        for b in list {
            let when = |k: &str| b[k].as_u64().map(utc).unwrap_or_default();
            let (kind, value, name) = (b["kind"].as_str().unwrap_or(""), b["value"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or(""));
            let what = match kind {
                "ip" if name.is_empty() => format!("ip   {value}"),
                "ip" => format!("ip   {value} (with {name})"),
                _ => format!("name {name}"),
            };
            let ends = if b["expires"].is_null() { "permanent".to_string() } else { format!("until {}", when("expires")) };
            println!("{what}  banned {}  {ends}  {}", when("created"), b["reason"].as_str().unwrap_or(""));
            if let Some(d) = b["detail"].as_str().filter(|d| !d.is_empty()) {
                println!("    {d}");
            }
        }
    } else if let Some(list) = body["reports"].as_array() {
        if list.is_empty() {
            println!("no reports");
        }
        for r in list {
            let when = |k: &str| r[k].as_u64().map(utc).unwrap_or_default();
            println!(
                "#{} {} [{}] {} reported {} (registered {}) for {} ({})",
                r["id"],
                when("created"),
                r["status"].as_str().unwrap_or(""),
                r["reporter"].as_str().unwrap_or(""),
                r["reported"].as_str().unwrap_or(""),
                when("reportedCreated"),
                r["reason"].as_str().unwrap_or(""),
                r["kind"].as_str().unwrap_or("voice"),
            );
            if let Some(d) = r["details"].as_str().filter(|d| !d.is_empty()) {
                println!("    \"{}\"", d.replace('\n', "\n    "));
            }
            if let Some(o) = r["outcome"].as_str() {
                println!("    closed {}: {o}", when("closed"));
            }
        }
    } else if let Some(list) = body["profiles"].as_array() {
        for p in list {
            println!(
                "{:<16} last seen {}{}",
                p["name"].as_str().unwrap_or(""),
                p["lastSeen"],
                if p["reserved"].as_bool() == Some(true) { "  (reserved)" } else { "" }
            );
        }
    } else if let Some(pin) = body["pin"].as_str() {
        println!("{}: PIN {pin}  (give it to the player; it is not shown again)", body["name"].as_str().unwrap_or(""));
    } else {
        println!("done");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(super::utc(1_795_478_400 + 3_660), "2026-11-24 01:01 UTC");
    }
}

/// Seconds since 1970 as `YYYY-MM-DD HH:MM UTC`.
fn utc(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// The lobby Core logs through `tracing`; RUST_LOG overrides (e.g. lobby=debug).
fn logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    use std::io::IsTerminal;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
}
