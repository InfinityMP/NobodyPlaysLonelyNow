// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `server seat`: load the key, build the roster, serve the seat API.

use std::sync::Arc;
use std::time::Duration;

use crate::http::{router, system_clock, AppState};
use crate::registry::Registry;
use crate::remote::Remote;
use crate::roster::{Roster, Rules, TicketFormat, Words};
use ticket::Issuer;

/// Print a new Ed25519 signing key: the private seed and the public entry.
pub fn keygen(kid: &str) {
    let key = Issuer::generate();
    let issuer = Issuer::new(kid, key.clone());
    println!("# private seed: save to the file named by [ticket] private_key_file; never share it");
    println!("{}", ticket::seed_b64(&key));
    println!("# public key: give lobbies this [ticket] public_keys entry");
    println!("{kid}:{}", issuer.public_key_b64());
}

/// What a game's own program changes in the seat server, beyond its config.
#[derive(Default, Clone)]
pub struct Options {
    /// Seats get tickets of the game's own format, for a lobby that reads another than this server's. Only players
    /// whose Identity Provider gives their account get a seat: the server must take its accounts from one.
    pub ticket_format: Option<TicketFormat>,
    /// What the game's released clients call a match that is being played, when that isn't the general words.
    pub words: Words,
}

/// Serve the seat API until Ctrl-C.
pub async fn serve(cfg: &config::ServerConfig) -> Result<(), Box<dyn std::error::Error>> {
    serve_with(cfg, Options::default()).await
}

/// [`serve`], with the game's own [`Options`].
pub async fn serve_with(cfg: &config::ServerConfig, options: Options) -> Result<(), Box<dyn std::error::Error>> {
    if options.ticket_format.is_some() && !cfg.identity.is_remote() {
        return Err("this game's tickets name the player's account: the server needs an Identity Provider ([identity] url)".into());
    }
    let key_file = cfg
        .ticket
        .private_key_file
        .as_ref()
        .ok_or("[ticket] private_key_file is required to run the seat server")?;
    let seed = std::fs::read_to_string(key_file)
        .map_err(|e| format!("reading {}: {e} (create one with `seat keygen`)", key_file.display()))?;
    if cfg.ticket.kid.is_empty() {
        return Err("[ticket] kid must be set".into());
    }
    let issuer = Issuer::from_seed_b64(cfg.ticket.kid.clone(), &seed)
        .map_err(|e| format!("{}: {e}", key_file.display()))?;
    let lobby_tokens: Vec<String> = match &cfg.seats.lobby_tokens_file {
        Some(p) => std::fs::read_to_string(p)
            .map_err(|e| format!("reading {}: {e}", p.display()))?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect(),
        None => vec![],
    };
    let s = &cfg.seats;
    let rules = Rules {
        capacity: s.capacity,
        max_queue: s.max_queue,
        seat_timeout_ms: s.seat_timeout_secs * 1000,
        queue_timeout_ms: s.queue_timeout_secs * 1000,
        heartbeat_ms: s.heartbeat_secs * 1000,
        queue_poll_ms: s.queue_poll_secs * 1000,
        ticket_ttl_secs: cfg.ticket.ttl_secs,
        server_name: cfg.server.name.clone(),
        lobby_endpoint: s.lobby_endpoint.clone(),
        // The lobby's certificate, if this machine has it: players' patches
        // trust it for this server. Unreadable or not a certificate: none.
        voice_port: cfg.lobby.voice_port,
        nat_port: cfg.lobby.nat_port,
        words: options.words,
        lobby_ca: std::fs::read_to_string(&cfg.tls.cert).ok().and_then(|p| crate::roster::lobby_ca_from_pem(&p)),
    };
    let public = format!("{}:{}", issuer.kid(), issuer.public_key_b64());
    let mut roster = Roster::new(rules, issuer);
    if let Some(format) = options.ticket_format {
        println!("tickets: the game's own format, naming each player's account ({} s)", cfg.ticket.ttl_secs);
        roster = roster.with_ticket_format(format);
    }
    let boot = roster.boot_id().to_string();
    let reg = &cfg.registry;
    let registry = Registry::open(reg.file.as_deref(), &reg.reserved_names, reg.expire_days.unwrap_or(config::SERVER_EXPIRE_DAYS)).map_err(|e| e.to_string())?;
    let profiles = registry.count();
    let db = registry.path().map(|p| p.display().to_string());
    let admin_token = match &reg.admin_token_file {
        Some(p) => Some(
            std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?.trim().to_string(),
        ),
        None => None,
    };
    let stats_token = match &s.stats_token_file {
        Some(p) => Some(std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?.trim().to_string()),
        None => None,
    };
    let policy = crate::privacy::Policy::load(&cfg.privacy)?;
    let announce = match crate::announce::Settings::from_config(cfg)? {
        Some(s) => Some((s.open()?, s)),
        None => None,
    };
    let mods = Arc::new(
        crate::modver::ModGate::new(s.min_mod_version.as_deref())?
            .with_server(crate::modver::server_floor())
            .allow_dev(s.allow_dev_mods),
    );
    if s.allow_dev_mods {
        println!("mods: development builds (\"dev\") get a seat whatever the minimum ([seats] allow_dev_mods)");
    }
    let latest_mod_url = s.latest_mod_url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    if let Some(min) = mods.min() {
        println!("mods: {} or newer get a seat", min.as_str());
    }
    if let Some(url) = latest_mod_url {
        println!("mods: only the newest release gets a seat ({url})");
        crate::modver::spawn_latest(mods.clone(), url.to_string());
    }
    let mut state = AppState::new(roster, registry, lobby_tokens.clone(), admin_token, system_clock())
        .with_privacy(policy)
        .with_stats_token(stats_token)
        .with_mod_gate(mods);
    let id = &cfg.identity;
    if id.is_remote() {
        let remote = Remote::new(&id.url, &id.internal_url, cfg.announce.endpoint.trim().trim_end_matches('/')).also_accept(&id.also_accept).also_issuer(&id.also_issuer);
        let remote = Arc::new(remote);
        if !remote.also_issuers().is_empty() {
            println!("identity: tokens signed as {} are taken too ([identity] also_issuer)", remote.also_issuers().join(", "));
        }
        if !remote.also_accepted().is_empty() {
            println!("identity: tokens for {} are taken too ([identity] also_accept)", remote.also_accepted().join(", "));
        }
        // Unreachable at start: seats wait for the keys, fetched again every 30 s until they come.
        match remote.refresh(state.now()).await {
            Ok(()) => println!("identity: players' accounts are {}'s; tokens for {}", remote.url(), remote.audience()),
            Err(e) => eprintln!("identity: {e}; trying again"),
        }
        let (r, clock) = (remote.clone(), state.clone());
        tokio::spawn(async move {
            let mut ok = r.privacy().is_some();
            loop {
                tokio::time::sleep(Duration::from_secs(if ok { 300 } else { 30 })).await;
                match r.refresh(clock.now()).await {
                    Ok(()) if !ok => {
                        println!("identity: {} reached", r.url());
                        ok = true;
                    }
                    Ok(()) => {}
                    Err(e) if ok => {
                        eprintln!("identity: {e}");
                        ok = false;
                    }
                    Err(_) => {}
                }
            }
        });
        state = state.with_remote(remote.clone());
        // Seated players the Identity Provider no longer lets play lose their seat.
        crate::recheck::spawn(state.clone(), remote);
    }

    // Sweep silent sessions even when no request arrives.
    let sweeper = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            let now = sweeper.now();
            sweeper.roster().lock().unwrap().sweep(now);
            sweeper.limiter().lock().unwrap().sweep(now);
            sweeper.presence().lock().unwrap().sweep(now);
            let reg = sweeper.registry().clone();
            let _ = tokio::task::spawn_blocking(move || {
                reg.sweep(now / 1000);
                reg.sweep_reports(now / 1000);
                reg.sweep_bans(now / 1000);
            })
            .await;
        }
    });

    let listener = tokio::net::TcpListener::bind(&s.bind).await?;
    println!(
        "seat server '{}' on http://{} — {} seats, queue {}, boot {boot}",
        cfg.server.name, s.bind, s.capacity, s.max_queue
    );
    println!("ticket key {public}; lobby roster {}", if lobby_tokens.is_empty() { "disabled" } else { "enabled" });
    let db = db.unwrap_or_else(|| "memory (no [registry] file!)".to_string());
    if state.remote().is_some() {
        println!("registry: this server's own bans in {db}");
    } else {
        println!("registry: {profiles} profiles in {db}");
        let p = state.privacy();
        println!(
            "privacy policy {} ({}), consent {}",
            &p.version[..12],
            cfg.privacy.file.as_ref().map_or("built-in".to_string(), |f| f.display().to_string()),
            if p.enforce { "enforced" } else { "not enforced" }
        );
    }
    if let Some((server, settings)) = announce {
        crate::announce::spawn(server, settings, state.clone());
    }
    axum::serve(listener, router(state).into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
