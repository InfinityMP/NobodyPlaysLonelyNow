//! `server identity`: load the key, open the registry, serve the Identity Provider until Ctrl-C.

use std::sync::Arc;
use std::time::Duration;

use crate::discord::DiscordLinks;
use crate::http::{system_clock, Accounts, NoSeats};
use crate::provider::{router, Provider};
use crate::registry::Registry;
use crate::token::Issuer;

pub async fn serve(cfg: &config::IdentityConfig) -> Result<(), Box<dyn std::error::Error>> {
    let t = &cfg.token;
    let seed = std::fs::read_to_string(&t.private_key_file)
        .map_err(|e| format!("reading {}: {e} (create one with `server keygen`)", t.private_key_file.display()))?;
    let issuer = Issuer::from_seed_b64(&cfg.identity.public_url, &t.kid, &seed, t.ttl_secs)
        .map_err(|e| format!("{}: {e}", t.private_key_file.display()))?;
    let reg = &cfg.registry;
    let registry = Registry::open(reg.file.as_deref(), &reg.reserved_names, reg.expire_days.unwrap_or(config::IDENTITY_EXPIRE_DAYS)).map_err(|e| e.to_string())?;
    let (profiles, db) = (registry.count(), registry.path().map(|p| p.display().to_string()));
    let token_in = |file: &Option<std::path::PathBuf>| match file {
        Some(p) => std::fs::read_to_string(p).map(|t| Some(t.trim().to_string())).map_err(|e| format!("reading {}: {e}", p.display())),
        None => Ok(None),
    };
    let (admin_token, stats_token) = (token_in(&reg.admin_token_file)?, token_in(&cfg.identity.stats_token_file)?);
    let policy = crate::privacy::Policy::load(&cfg.privacy)?;
    let discord = match &cfg.discord {
        Some(d) => Some(Arc::new(DiscordLinks::from_config(d)?)),
        None => None,
    };
    let accounts = Accounts::new(registry, admin_token, system_clock(), Arc::new(NoSeats))
        .with_privacy(policy)
        .with_games(cfg.games.clone())
        .with_game_aliases(cfg.game_aliases.clone())
        .with_stats_token(stats_token)
        .with_discord(discord);
    let key = format!("{}:{}", issuer.kid(), issuer.public_key_b64());
    let provider = Provider::new(accounts.clone(), issuer, cfg.identity.name.clone()).with_audiences(cfg.token.audiences.clone());

    // Sweep lapsed sign-ins, rate limits and unused profiles even when no request arrives.
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            let now = accounts.now();
            accounts.limiter().lock().unwrap().sweep(now);
            accounts.presence().lock().unwrap().sweep(now);
            let reg = accounts.registry().clone();
            let _ = tokio::task::spawn_blocking(move || {
                reg.sweep(now / 1000);
                reg.sweep_reports(now / 1000);
                reg.sweep_bans(now / 1000);
            })
            .await;
        }
    });

    let listener = tokio::net::TcpListener::bind(&cfg.identity.bind).await?;
    println!("Identity Provider '{}' on http://{}, issuer {}", cfg.identity.name, cfg.identity.bind, cfg.identity.public_url);
    println!("token key {key}; tokens last {} s", cfg.token.ttl_secs);
    match cfg.token.audiences.as_slice() {
        [] => println!("tokens for any server"),
        only => println!("tokens only for {}", only.join(", ")),
    }
    println!("registry: {profiles} profiles in {}", db.unwrap_or_else(|| "memory (no [registry] file!)".to_string()));
    match &cfg.discord {
        Some(d) => println!(
            "discord links: from the Discord bot (/identity/v1/discord/*); accounts {}+ days old; {}",
            d.min_account_age_days,
            if d.required { "REQUIRED to play" } else { "not required yet (untied gamertags still play)" }
        ),
        None => println!("discord links: off (gamertag and PIN)"),
    }
    let p = provider.accounts().privacy();
    println!(
        "privacy policy {} ({}), consent {}",
        &p.version[..12],
        cfg.privacy.file.as_ref().map_or("built-in".to_string(), |f| f.display().to_string()),
        if p.enforce { "enforced" } else { "not enforced" }
    );
    axum::serve(listener, router(provider).into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
