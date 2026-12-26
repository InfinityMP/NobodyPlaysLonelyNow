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
//!   server identity [config/identity.toml] the Identity Provider: the gamertags,
//!                                       PINs and friends game servers trust; the program of its
//!                                       own repository (`identity-server serve`) does the same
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
pub mod seats;

pub use seats::Watch;
pub use ::nex::types::MatchmakeSession;
pub use ::nex::{NameCheck, Named};
pub use npln::{certificate, serve_core as serve_lobby, Voice};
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

const USAGE: &str = "usage: server --version | server host [options] (see server host --help) | server <seat|lobby|nex> [config.toml] | server identity [identity.toml] | server keygen [kid] | server admin <list|register|reset-pin|release|unlink-discord> [name] [--config file] | server admin <reports [open|closed|all]|close-report <id> [outcome...]|delete-report <id>> [--config file] | server admin <bans|unban <name|ip>|ban <name|ip> [reason...]> [--config file]";

/// Run the server program for `product`, with the game's `rules`, on the process's arguments. Returns when the
/// command is done; exits the process on a usage error or a failure.
pub async fn run(product: product::Product, rules: std::sync::Arc<dyn ::lobby::GameRules>) {
    run_game(product, Game::Npln(rules), seat::Options::default()).await
}

/// [`run`] for a game that speaks NEX.
pub async fn run_nex(product: product::Product, game: NexGame) {
    run_game(product, Game::Nex(game, None), seat::Options::default()).await
}

/// [`run_nex`] for a game that answers some calls itself: those of protocols the server does not speak.
pub async fn run_nex_with(product: product::Product, game: NexGame, own: Box<dyn ::nex::Extension>) {
    run_game(product, Game::Nex(game, Some(own)), seat::Options::default()).await
}

/// What a server program serves.
pub enum Game {
    Npln(std::sync::Arc<dyn ::lobby::GameRules>),
    /// With the calls it answers itself, if any ([`run_nex_with`]).
    Nex(NexGame, Option<Box<dyn ::nex::Extension>>),
}

/// [`run`] for any game, with what it changes in the seat server.
pub async fn run_game(product: product::Product, game: Game, seats: seat::Options) {
    product::install(product);
    seat::name_identity();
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
        None => host::run(&[], game, seats).await,
        Some("host") => host::run(&args[1..], game, seats).await,
        Some("keygen") => {
            seat::keygen(arg.unwrap_or("k1"));
            Ok(())
        }
        Some("admin") => admin(&args[1..]).await,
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
            Ok(cfg) if cmd != Some("lobby") => seat::serve_with(&cfg, seats).await,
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
    let (file, rest) = identity::admin::args(args, "config/server.toml")?;
    // A seat server's config, or an Identity Provider's: the same admin calls under its own prefix.
    match config::ServerConfig::load(&file) {
        Ok(cfg) => identity::admin::run(&cfg.registry, &cfg.seats.bind, "/seat/v1", &rest, USAGE).await,
        Err(seat_err) => match config::IdentityConfig::load(&file) {
            Ok(cfg) => identity::admin::run(&cfg.registry, &cfg.identity.bind, identity::provider::PREFIX, &rest, USAGE).await,
            Err(_) => Err(seat_err.into()),
        },
    }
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
