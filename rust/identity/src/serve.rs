// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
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
        .map_err(|e| format!("{}: {e}", t.private_key_file.display()))?
        .also_issuers(&cfg.identity.also_issuer);
    let issuer = t.also_keys.iter().filter_map(|k| k.split_once(':')).try_fold(issuer, |i, (kid, key)| {
        i.also_key(kid, key).map_err(|_| format!("[token] also_keys: {kid} is no other key's id with a base64url Ed25519 public key"))
    })?;
    let reg = &cfg.registry;
    let registry = Registry::open(reg.file.as_deref(), &reg.reserved_names, reg.expire_days.unwrap_or(config::IDENTITY_EXPIRE_DAYS)).map_err(|e| e.to_string())?;
    let (profiles, db) = (registry.count(), registry.path().map(|p| p.display().to_string()));
    let untied_now = registry.untied_count();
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
    let oauth = match &cfg.discord {
        Some(d) => crate::oauth::OAuth::from_config(d, &cfg.identity.public_url)?.map(|o| Arc::new(o.also_names(&cfg.identity.also_issuer))),
        None => None,
    };
    let apps = match &cfg.apps {
        Some(p) => Some(Arc::new(crate::apps::Apps::from_config(p)?)),
        None => None,
    };
    let accounts = Accounts::new(registry, admin_token, system_clock(), Arc::new(NoSeats))
        .with_privacy(policy)
        .with_games(cfg.games.clone())
        .with_game_aliases(cfg.game_aliases.clone())
        .with_stats_token(stats_token)
        .with_discord(discord)
        .with_oauth(oauth)
        .with_apps(apps);
    if let (Some(file), Some(apps)) = (cfg.apps.as_ref().and_then(|a| a.first_apps.as_ref()), accounts.apps()) {
        crate::first_apps::at_start(accounts.registry(), apps, file, accounts.now() / 1000);
    }
    let keys: Vec<String> = issuer.public_keys().into_iter().map(|(kid, key)| format!("{kid}:{key}")).collect();
    let snapshots = match &cfg.snapshots {
        Some(s) => crate::snapshots::Snapshots::from_config(s, system_clock())?,
        None => None,
    };
    match &snapshots {
        Some(s) => println!("snapshots: from {} into {} (at most {} bytes, one per game per server every {} s)", s.server_ids().join(", "), cfg.snapshots.as_ref().unwrap().dir.display(), s.max_bytes(), cfg.snapshots.as_ref().unwrap().min_interval_secs),
        None => println!("snapshots: off (no [[snapshots.server]])"),
    }
    let provider = Provider::new(accounts.clone(), issuer, cfg.identity.name.clone())
        .with_audiences(cfg.token.audiences.clone())
        .with_friend_ids_for(cfg.token.friend_ids_for.clone())
        .with_snapshots(snapshots);

    // Sweep lapsed sign-ins, rate limits and unused profiles even when no request arrives; and once a minute, while
    // Discord links are required, the gamertags left untied too long.
    let untied_hours = accounts.discord().filter(|d| d.required).map_or(0, |d| d.delete_untied_after_hours);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let mut ticks = 0u64;
        loop {
            tick.tick().await;
            ticks += 1;
            let now = accounts.now();
            accounts.limiter().lock().unwrap().sweep(now);
            accounts.presence().lock().unwrap().sweep(now);
            let reg = accounts.registry().clone();
            let untied = untied_hours > 0 && ticks % 12 == 1;
            let gone = tokio::task::spawn_blocking(move || {
                reg.sweep(now / 1000);
                reg.sweep_reports(now / 1000);
                reg.sweep_bans(now / 1000);
                if untied { reg.sweep_untied(now / 1000, untied_hours * 3600) } else { Vec::new() }
            })
            .await
            .unwrap_or_default();
            if !gone.is_empty() {
                for name in &gone {
                    accounts.presence().lock().unwrap().end_name(name);
                }
                accounts.friends_changed();
                let shown: Vec<&str> = gone.iter().take(30).map(String::as_str).collect();
                let more = if gone.len() > shown.len() { format!(" and {} more", gone.len() - shown.len()) } else { String::new() };
                eprintln!(
                    "identity: {} gamertag(s) deleted, not tied to a Discord account for {untied_hours} h: {}{more}",
                    gone.len(),
                    shown.join(", ")
                );
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(&cfg.identity.bind).await?;
    println!("Identity Provider '{}' on http://{}, issuer {}", cfg.identity.name, cfg.identity.bind, cfg.identity.public_url);
    if !cfg.identity.also_issuer.is_empty() {
        println!("identity: tokens it signed as {} still read as its own ([identity] also_issuer)", cfg.identity.also_issuer.join(", "));
    }
    println!("token key {}; tokens last {} s", keys[0], cfg.token.ttl_secs);
    if keys.len() > 1 {
        println!("also taken and published ([token] also_keys): {}", keys[1..].join(", "));
    }
    match cfg.token.audiences.as_slice() {
        [] => println!("tokens for any server"),
        only => println!("tokens only for {}", only.join(", ")),
    }
    match cfg.token.friend_ids_for.as_deref() {
        None => println!("friends' account ids: for every server ([token] friend_ids_for is not set)"),
        Some([]) => println!("friends' account ids: for no server"),
        Some(only) => println!("friends' account ids: only for {}", only.join(", ")),
    }
    println!("registry: {profiles} profiles in {}", db.unwrap_or_else(|| "memory (no [registry] file!)".to_string()));
    match &cfg.discord {
        Some(d) => println!(
            "discord links: from the Discord bot (/identity/v1/discord/*); accounts {}+ days old; {}; {} untied gamertag(s){}",
            d.min_account_age_days,
            if d.required { "REQUIRED to play" } else { "not required yet (untied gamertags still play)" },
            untied_now,
            match (d.required, d.delete_untied_after_hours) {
                (true, h) if h > 0 => format!(", deleted after {h} h untied"),
                _ => ", kept".to_string(),
            }
        ),
        None => println!("discord links: off (gamertag and PIN)"),
    }
    if provider.accounts().discord().is_some_and(|d| d.changes_refusal().is_some()) {
        println!("accounts are deleted and renamed, and other devices signed out, on the network's site alone");
    }
    if let Some(o) = provider.accounts().oauth() {
        println!(
            "discord sign-in: on, redirect {}; {}",
            o.redirect_uri,
            match &o.guild_id {
                Some(g) => format!("players join server {g}{}", if o.join_roles.is_empty() { String::new() } else { format!(" with {} role(s)", o.join_roles.len()) }),
                None => "no join (no oauth_bot_token_file)".to_string(),
            }
        );
    }
    match (&cfg.apps, provider.accounts().registry().apps()) {
        (Some(p), Ok(apps)) => println!(
            "apps: {} registered; players sign in to them at {}; {} operator(s), {}; passes that name no game {}; sign-ins that name no app {}; what is approved {}",
            apps.len(),
            p.site_url,
            p.operators.len(),
            if p.moderator_role.is_some() { "moderators by role" } else { "no moderators" },
            match p.unnamed_for.as_deref() {
                None => "still for any server".to_string(),
                Some([]) => "refused".to_string(),
                Some(only) => format!("only for {}", only.join(", ")),
            },
            if p.unnamed_sign_in { "still taken" } else { "refused" },
            if p.seal_key.is_some() { "needs its seal" } else { "on the lists at once (no seal_key)" }
        ),
        _ => println!("apps: off (passes for any game)"),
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
