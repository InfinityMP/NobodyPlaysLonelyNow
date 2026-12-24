// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! An Identity Provider to try a site's pages with, on one PC: apps are on, nothing is kept, and Discord is made up. The
//! access token of somebody's Discord sign-in is `access-<Discord id>`.
//!
//! ```text
//! cargo run -p identity --example site -- 127.0.0.1:7471 http://127.0.0.1:7472 [apps.toml]
//! ```
//!
//! The first argument is where it listens, the second the site that asks players for their yes, the third a file of apps to
//! begin with (`[apps] first_apps`), whose owner is somebody here. With `SEAL_KEY` in the environment, what is approved needs a
//! seal by that key (`[apps] seal_key`). It tells of the accounts and the site's tokens when it
//! starts. Only for trying: whoever reaches it can be anybody.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::SigningKey;
use identity::apps::Apps;
use identity::discord::DiscordLinks;
use identity::http::{Accounts, NoSeats};
use identity::oauth::{BoxFut, DiscordApi, DiscordUser, OAuth, RulesPage};
use identity::privacy::Policy;
use identity::provider::{router, Provider};
use identity::registry::Registry;
use identity::token::Issuer;

const SITE_TOKEN: &str = "made-up-token-of-the-site-0123456789";
const LINK_TOKEN: &str = "made-up-token-of-the-bot-0123456789";
const MODERATORS: &str = "175928847299110001";
/// Accounts made in 2016; the last one has no gamertag yet.
const PEOPLE: [(&str, &str); 5] =
    [("175928847299117063", "Dev"), ("175928847299117064", "Ann"), ("175928847299117065", "Boss"), ("175928847299117066", "Mod"), ("175928847299117067", "Newcomer")];

struct MadeUp;

impl DiscordApi for MadeUp {
    fn exchange(&self, _: &str, _: &str) -> BoxFut<Result<String, String>> {
        Box::pin(async { Err("this Discord is made up: sign in on the site".into()) })
    }
    fn me(&self, access: &str) -> BoxFut<Result<DiscordUser, String>> {
        let id = access.strip_prefix("access-").map(str::to_string);
        Box::pin(async move { id.map(|id| DiscordUser { id, username: "someone".into(), ..DiscordUser::default() }).ok_or("HTTP 401".into()) })
    }
    fn join(&self, _: &str, _: &str, _: &str, _: &[String]) -> BoxFut<Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn picture(&self, url: &str) -> BoxFut<Result<Vec<u8>, String>> {
        let picture = face(url.bytes().fold(7, |h: u32, b| h.wrapping_mul(31).wrapping_add(b.into())));
        Box::pin(async move { Ok(picture) })
    }
    fn roles(&self, _: &str, user: &str) -> BoxFut<Result<Vec<String>, String>> {
        let roles = if user == PEOPLE[3].0 { vec![MODERATORS.to_string()] } else { vec![] };
        Box::pin(async move { Ok(roles) })
    }
}

/// A PNG of 64 by 64: a disc on a plain ground, in colours of this number.
fn face(n: u32) -> Vec<u8> {
    use std::io::Write;
    let colour = |n: u32| [(n >> 16) as u8 | 0x40, (n >> 8) as u8 | 0x40, n as u8 | 0x40];
    let mut lines = Vec::new();
    for y in 0..64i32 {
        lines.push(0); // no filter
        for x in 0..64i32 {
            lines.extend(colour(if (x - 32).pow(2) + (y - 32).pow(2) < 400 { n } else { !n }));
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&lines).unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", [&[0, 0, 0, 64, 0, 0, 0, 64][..], &[8, 2, 0, 0, 0]].concat()), (b"IDAT", z.finish().unwrap()), (b"IEND", Vec::new())] {
        let body = [&kind[..], &data].concat();
        let mut crc = flate2::Crc::new();
        crc.update(&body);
        png.extend((data.len() as u32).to_be_bytes());
        png.extend(&body);
        png.extend(crc.sum().to_be_bytes());
    }
    png
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let at: SocketAddr = args.next().unwrap_or("127.0.0.1:7471".into()).parse().expect("where to listen, like 127.0.0.1:7471");
    let site = args.next().unwrap_or("http://127.0.0.1:7472".into());
    let home = matches!(at.ip(), std::net::IpAddr::V4(ip) if ip.is_loopback() || ip.is_private());
    assert!(home, "anybody can be anybody here: this PC or the home network only, like 127.0.0.1:7471 or 192.168.1.20:7471");
    let url = format!("http://{at}");

    let registry = Registry::open(None, &[], 365).unwrap();
    for (id, name) in &PEOPLE[..4] {
        registry.register_discord(name, id, now_ms() / 1000).unwrap();
    }
    for (from, to) in [("Ann", "Boss"), ("Dev", "Ann")] {
        registry.request_friend(from, to, now_ms() / 1000).unwrap();
        registry.accept_friend(to, from, now_ms() / 1000).unwrap();
    }
    if let Some(file) = args.next() {
        let file = config::FirstApps::load(file).expect("the file of apps");
        let entered = identity::first_apps::enter(&registry, &file, now_ms() / 1000).expect("the apps of that file");
        entered.iter().for_each(|line| println!("{line}"));
    }
    let rules = RulesPage { intro: Some("The short version of our rules:".into()), rules: vec!["Be kind.".into(), "Play fair.".into()], url: Some("https://rules.example.net".into()) };
    let oauth = OAuth::new("175928847299110002", &url, Some("175928847299110003".into()), vec![], vec!["I'll be kind, and I'll play fair.".into()], Arc::new(MadeUp));
    let links = DiscordLinks { token: LINK_TOKEN.into(), min_account_age_days: 7, required: true, ..DiscordLinks::default() };
    let mut apps = Apps::default();
    (apps.token, apps.site) = (SITE_TOKEN.into(), site.clone());
    (apps.operators, apps.moderator_role) = (vec![PEOPLE[2].0.into()], Some(MODERATORS.into()));
    (apps.testers, apps.per_developer) = (25, 10);
    apps.seal_key = std::env::var("SEAL_KEY").ok();
    let accounts = Accounts::new(registry, None, Arc::new(now_ms), Arc::new(NoSeats))
        .with_privacy(Policy::new("Nothing is kept: it all goes when this program ends.", true))
        .with_discord(Some(Arc::new(links)))
        .with_oauth(Some(Arc::new(oauth.with_rules_page(rules))))
        .with_apps(Some(Arc::new(apps)));
    let provider = Provider::new(accounts, Issuer::new(&url, "id1", SigningKey::from_bytes(&[7; 32]), 600), "Made-up network");

    println!("Identity Provider on {url}, for the site {site}\nthe site's token: {SITE_TOKEN}\nthe bot's token:  {LINK_TOKEN}");
    for ((id, name), who) in PEOPLE.iter().zip(["", "", ": looks after every app", ": a moderator", ": without a gamertag"]) {
        println!("{id} {name}{who}");
    }
    let listener = tokio::net::TcpListener::bind(at).await.unwrap();
    axum::serve(listener, router(provider).into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
}