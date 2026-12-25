// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of npln-protocol: https://github.com/anarqz/npln-protocol
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `server host`: a whole server in one command, for a PC or a VM.
//!
//! The first run creates everything in a data folder: the ticket signing
//! key, the lobby's tokens, its TLS certificate (self-signed, for the host
//! names the game asks for) and the SQLite registry. Every run writes
//! `server.toml` from `host.toml` (the address, name and seat count, which
//! flags and the product's environment variables update) and `server.local.toml`,
//! then runs the seat server and the lobby together in this process.

use std::io::{IsTerminal, Write as _};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use crate::{Game, NexGame};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// `server host --help`, with the product's variable names.
pub fn usage() -> String {
    let p = product::get();
    let e = p.env_prefix;
    format!(
        "\
usage: server host [--public-ip IPV4] [--name NAME] [--capacity N] [--turn-port PORT]
                  [--seat-bind ADDR:PORT] [--endpoint URL] [--identity URL]
                  [--beholder URL] [--region TAG] [--privacy FILE]
                  [--data DIR] [--init-only]

  --public-ip   the IPv4 address players reach this machine at (asked on the
                first run when omitted); env {e}_PUBLIC_IP
  --name        server name shown to players ({e}_NAME, default {id})
  --capacity    players seated at once; the rest queue ({e}_CAPACITY, 50)
  --turn-port   UDP port of the TURN relay ({e}_TURN_PORT, 3478)
  --seat-bind   where the seat API listens ({e}_SEAT_BIND, 0.0.0.0:7000)
  --endpoint    the address players add in the mod ({e}_ENDPOINT, default
                http://<public ip>:<seat port>), e.g. https://play.example.net behind
                a proxy; none: the default again
  --identity    use the accounts of this Identity Provider (https://...) instead
                of this server's own ({e}_IDENTITY); none: its own again. Players
                must then add this server by exactly the --endpoint address
  --beholder    list this server in that public server directory, e.g.
                https://beholder.example.net; the address players reach must
                then be public; none: not listed again
  --region      a short tag in the server list, e.g. eu-west; none: no tag
  --privacy     the server's privacy policy, a Markdown file in the data
                folder, e.g. privacy.md; none: the built-in policy again
  --data        data folder ({e}_DATA; default: {id}-data next to this program)
  --init-only   create the data folder and config, then exit
Settings are remembered in <data>/host.toml. <data>/server.local.toml, if there,
is merged into server.toml on every start: settings of your own go there.",
        id = p.id
    )
}

/// The host settings, kept in `<data>/host.toml`.
#[derive(Debug, Clone, PartialEq)]
struct Host {
    public_ip: Option<Ipv4Addr>,
    name: String,
    capacity: u32,
    turn_port: u16,
    seat_bind: String,
    /// The address players add in the mod; empty: `http://<public ip>:<seat port>`.
    endpoint: String,
    /// The Identity Provider whose accounts the players use; empty: this server's own.
    identity: String,
    beholder: String,
    region: String,
    privacy: String,
}

impl Default for Host {
    fn default() -> Self {
        Self { public_ip: None, name: product::get().id.into(), capacity: 50, turn_port: 3478, seat_bind: "0.0.0.0:7000".into(), endpoint: String::new(), identity: String::new(), beholder: String::new(), region: String::new(), privacy: String::new() }
    }
}

impl Host {
    fn load(path: &Path) -> Res<Self> {
        let mut h = Host::default();
        let Ok(text) = std::fs::read_to_string(path) else { return Ok(h) };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().trim_matches('"');
            match k.trim() {
                "public_ip" => h.public_ip = Some(v.parse().map_err(|_| format!("{}: bad public_ip", path.display()))?),
                "name" => h.name = v.into(),
                "capacity" => h.capacity = v.parse().map_err(|_| format!("{}: bad capacity", path.display()))?,
                "turn_port" => h.turn_port = v.parse().map_err(|_| format!("{}: bad turn_port", path.display()))?,
                "seat_bind" => h.seat_bind = v.into(),
                "endpoint" => h.endpoint = v.into(),
                "identity" => h.identity = v.into(),
                "beholder" => h.beholder = v.into(),
                "region" => h.region = v.into(),
                "privacy" => h.privacy = v.into(),
                _ => {}
            }
        }
        Ok(h)
    }

    fn save(&self, path: &Path) -> Res<()> {
        let ip = self.public_ip.map(|i| i.to_string()).unwrap_or_default();
        let text = format!(
            "# {} host settings (`server host --help`). server.toml is written from these on every start.\n\
             public_ip = \"{ip}\"\nname = \"{}\"\ncapacity = {}\nturn_port = {}\nseat_bind = \"{}\"\nendpoint = \"{}\"\nidentity = \"{}\"\n\
             beholder = \"{}\"\nregion = \"{}\"\nprivacy = \"{}\"\n",
            product::get().name,
            self.name, self.capacity, self.turn_port, self.seat_bind, self.endpoint, self.identity, self.beholder, self.region, self.privacy
        );
        std::fs::write(path, text)?;
        Ok(())
    }

    fn validate(&self) -> Res<()> {
        if self.name.is_empty()
            || self.name.len() > 32
            || !self.name.chars().all(|c| c.is_ascii_alphanumeric() || " _.-".contains(c))
        {
            return Err("the server name may use up to 32 letters, digits, spaces, _ . -".into());
        }
        if self.capacity == 0 {
            return Err("capacity must be at least 1".into());
        }
        if self.turn_port == 0 {
            return Err("turn-port must be a UDP port number".into());
        }
        self.seat_bind.parse::<std::net::SocketAddr>().map_err(|_| "seat-bind must look like 0.0.0.0:7000")?;
        let plain = |c: char| c.is_ascii_alphanumeric() || ":/.-_[]".contains(c);
        for (what, url) in [("endpoint", &self.endpoint), ("identity", &self.identity), ("beholder", &self.beholder)] {
            if !url.is_empty() && !(config::base_url(url) && url.chars().all(plain)) {
                return Err(format!("{what} must look like https://play.example.net, without a path").into());
            }
        }
        if self.region.len() > 16 || !self.region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err("the region may use up to 16 letters, digits and -".into());
        }
        if self.privacy.starts_with('.') || !self.privacy.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            return Err("privacy must be the name of a file in the data folder, like privacy.md".into());
        }
        Ok(())
    }

    fn check_privacy(&self, data: &Path) -> Res<()> {
        let file = data.join(&self.privacy);
        if !self.privacy.is_empty() && !std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Err(format!("{}: the privacy policy (--privacy) is missing or empty", file.display()).into());
        }
        Ok(())
    }

    fn check_listing(&self, ip: Ipv4Addr) -> Res<()> {
        if self.beholder.is_empty() {
            return Ok(());
        }
        if !gateway::turn::is_public(ip) {
            let var = product::get().env("PUBLIC_IP");
            return Err(format!(
                "{ip} is not a public address, and a listed server must be reachable from the internet: \
                 set --public-ip ({var}) to your public IPv4, or --beholder none"
            )
            .into());
        }
        if !seat::listing::valid_endpoint(&self.endpoint(ip)) {
            return Err(format!("{} can't be listed: the endpoint must be a public http(s)://host[:port]", self.endpoint(ip)).into());
        }
        Ok(())
    }

    fn port(&self) -> &str {
        self.seat_bind.rsplit(':').next().unwrap_or("7000")
    }

    /// What players add in the mod. Identity tokens are addressed to it.
    fn endpoint(&self, ip: Ipv4Addr) -> String {
        if self.endpoint.is_empty() { format!("http://{ip}:{}", self.port()) } else { self.endpoint.clone() }
    }
}

struct Opts {
    host: Host,
    data: PathBuf,
    init_only: bool,
}

fn parse(args: &[String]) -> Res<Opts> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let mut flags: Vec<(String, String)> = Vec::new();
    for k in ["PUBLIC_IP", "NAME", "CAPACITY", "TURN_PORT", "SEAT_BIND", "ENDPOINT", "IDENTITY"] {
        if let Some(v) = env(&product::get().env(k)) {
            flags.push((k.to_lowercase().replace('_', "-"), v));
        }
    }
    let mut data = env(&product::get().env("DATA")).map(PathBuf::from);
    let mut init_only = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{a} needs a value\n\n{}", usage()));
        match a.as_str() {
            "--public-ip" | "--name" | "--capacity" | "--turn-port" | "--seat-bind" | "--endpoint" | "--identity" | "--beholder" | "--region" | "--privacy" => {
                flags.push((a[2..].to_string(), value()?))
            }
            "--data" => data = Some(PathBuf::from(value()?)),
            "--init-only" => init_only = true,
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {a}\n\n{}", usage()).into()),
        }
    }
    let data = match data {
        Some(d) => d,
        None => std::env::current_exe()?.parent().ok_or("no program folder")?.join(format!("{}-data", product::get().id)),
    };
    std::fs::create_dir_all(data.join("keys"))?;
    let mut host = Host::load(&data.join("host.toml"))?;
    let or_none = |v: &str| if v.trim().eq_ignore_ascii_case("none") { String::new() } else { v.trim().to_string() };
    for (k, v) in flags {
        match k.as_str() {
            "public-ip" => host.public_ip = Some(v.trim().parse().map_err(|_| format!("--public-ip: {v:?} is not an IPv4 address"))?),
            "name" => host.name = v.trim().to_string(),
            "capacity" => host.capacity = v.trim().parse().map_err(|_| format!("--capacity: {v:?} is not a number"))?,
            "turn-port" => host.turn_port = v.trim().parse().map_err(|_| format!("--turn-port: {v:?} is not a port"))?,
            "seat-bind" => host.seat_bind = v.trim().to_string(),
            "endpoint" | "identity" | "beholder" => {
                let url = v.trim().trim_end_matches('/');
                let url = if url.eq_ignore_ascii_case("none") { String::new() } else { url.to_string() };
                *(match k.as_str() {
                    "endpoint" => &mut host.endpoint,
                    "identity" => &mut host.identity,
                    _ => &mut host.beholder,
                }) = url;
            }
            "region" => host.region = or_none(&v),
            "privacy" => host.privacy = or_none(&v),
            _ => unreachable!(),
        }
    }
    Ok(Opts { host, data, init_only })
}

/// This machine's LAN address: the source address of the default route.
/// (A UDP connect sends nothing.)
fn lan_ip() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

fn ask_public_ip() -> Res<Ipv4Addr> {
    let lan = lan_ip();
    if !std::io::stdin().is_terminal() {
        return Err(format!("set the address players reach this machine at: --public-ip <IPv4> (or {})", product::get().env("PUBLIC_IP")).into());
    }
    println!("Which IPv4 address do players reach this machine at?");
    println!("  - friends over the internet: your public IP (search \"what is my IP\"),");
    println!("    and forward the ports below on your router to this machine;");
    match lan {
        Some(ip) => println!("  - a LAN party: this machine's LAN address, {ip} (press Enter)."),
        None => println!("  - a LAN party: this machine's LAN address."),
    }
    loop {
        print!("address{}: ", lan.map(|i| format!(" [{i}]")).unwrap_or_default());
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            return Err("no address given".into());
        }
        let line = line.trim();
        match (line.is_empty(), lan) {
            (true, Some(ip)) => return Ok(ip),
            _ => match line.parse() {
                Ok(ip) => return Ok(ip),
                Err(_) => println!("{line:?} is not an IPv4 address (like 203.0.113.7)"),
            },
        }
    }
}

fn write_secret(path: &Path, bytes: &[u8]) -> Res<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(bytes)?;
    Ok(())
}

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A certificate and its key (PEM) for the hosts `names` ([`::lobby::GameRules::host_names`]: a game still asks for the
/// official names, its patch redirects the connection), and for this computer. Same profile as the built-in
/// certificate: RSA 2048, self-signed, its own CA. `title` is what it is called.
pub fn certificate(names: &[String], title: &str) -> Res<(String, String)> {
    use rsa::pkcs8::EncodePrivateKey;
    let key = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)?;
    let der = key.to_pkcs8_der()?;
    let pkcs8 = rustls_pki_types::PrivatePkcs8KeyDer::from(der.as_bytes().to_vec());
    let kp = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&pkcs8, &rcgen::PKCS_RSA_SHA256)?;
    let names: Vec<String> = names.iter().cloned().chain(["localhost".to_owned()]).collect();
    let mut p = rcgen::CertificateParams::new(names)?;
    p.distinguished_name = rcgen::DistinguishedName::new();
    p.distinguished_name.push(rcgen::DnType::CommonName, title);
    p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let now = time::OffsetDateTime::now_utc();
    p.not_before = now - time::Duration::days(1);
    p.not_after = now + time::Duration::days(3650);
    let cert = p.self_signed(&kp)?;
    Ok((cert.pem(), kp.serialize_pem()))
}

/// Create whatever is missing in the data folder; return the ticket public
/// key entry (`kid:base64url`).
fn ensure_keys(data: &Path, server_name: &str, hosts: &[String]) -> Res<String> {
    let keys = data.join("keys");
    let seed_file = keys.join("seat-ed25519.key");
    if !seed_file.exists() {
        let key = ticket::Issuer::generate();
        write_secret(&seed_file, format!("{}\n", ticket::seed_b64(&key)).as_bytes())?;
        println!("created the ticket signing key");
    }
    let seed = std::fs::read_to_string(&seed_file)?;
    let issuer = ticket::Issuer::from_seed_b64("k1", seed.trim()).map_err(|e| format!("{}: {e}", seed_file.display()))?;
    for (file, len) in [("lobby-tokens.txt", 32), ("admin-token.txt", 32)] {
        let p = keys.join(file);
        if !p.exists() {
            write_secret(&p, format!("{}\n", random_hex(len)).as_bytes())?;
        }
    }
    let secret = keys.join("lobby-token-secret");
    if !secret.exists() {
        let mut b = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
        write_secret(&secret, &b)?;
    }
    let (cert, key) = (keys.join("lobby-cert.pem"), keys.join("lobby-key.pem"));
    if !cert.exists() || !key.exists() {
        let (c, k) = certificate(hosts, &format!("{} lobby ({server_name})", product::get().id))?;
        write_secret(&key, k.as_bytes())?;
        std::fs::write(&cert, c)?;
        println!("created the lobby certificate");
    }
    Ok(format!("{}:{}", issuer.kid(), issuer.public_key_b64()))
}

/// `server nex`'s ports: the game server (TCP, and UDP for the NAT check, which also takes the next one), the second
/// server of the NAT check, and the relay.
const NEX_PORT: u16 = 44300;
const NEX_CHECK_PORT: u16 = 44302;
const NEX_RELAY_PORT: u16 = 12525;

const SERVER_TOML_HEADER: &str = "## Written by `server host` on every start, from host.toml (edit that, or pass flags) and
## server.local.toml (settings of your own): not this file. Paths are relative to this file.
";

fn server_toml(h: &Host, ip: Ipv4Addr, public_key: &str, nex: Option<&NexGame>) -> String {
    let mut toml = format!(
        r#"{SERVER_TOML_HEADER}[server]
name = "{name}"
bind = "0.0.0.0:8905"

[seats]
capacity = {capacity}
bind = "{seat_bind}"
lobby_endpoint = "{ip}:{game_port}"
lobby_tokens_file = "keys/lobby-tokens.txt"

[registry]
file = "registry.db"
reserved_names = []
expire_days = 30
admin_token_file = "keys/admin-token.txt"

[ticket]
kid = "k1"
private_key_file = "keys/seat-ed25519.key"
public_keys = ["{public_key}"]

[lobby]
host = "0.0.0.0"
public_host = "{ip}"
turn_port = {turn_port}
voice_port = 8907
video = true
relay_ports = "49152:49407"
require_ticket = true
roster_url = "http://{roster}"
roster_token_file = "keys/lobby-tokens.txt"
token_secret_file = "keys/lobby-token-secret"
ban_queue_file = "lobby-bans-pending.json"

[tls]
cert = "keys/lobby-cert.pem"
key = "keys/lobby-key.pem"
"#,
        name = h.name,
        capacity = h.capacity,
        seat_bind = h.seat_bind,
        turn_port = h.turn_port,
        game_port = if nex.is_some() { NEX_PORT } else { 8905 },
        // The lobby asks the seat server over loopback.
        roster = format!("127.0.0.1:{}", h.port()),
    );
    if let Some(game) = nex {
        toml += &format!(
            r#"
[nex]
access_key = "{}"
host = "0.0.0.0"
port = {NEX_PORT}
public_host = "{ip}"
nat_check = ["{ip}:{NEX_PORT}", "{ip}:{NEX_CHECK_PORT}"]
relay_port = {NEX_RELAY_PORT}
game_server = {}
"#,
            game.access_key, game.game_server
        );
    }
    if !h.privacy.is_empty() {
        toml += &format!("\n[privacy]\nfile = \"{}\"\n", h.privacy);
    }
    if !h.identity.is_empty() {
        toml += &format!("\n[identity]\nurl = \"{}\"\n", h.identity);
    }
    if !h.identity.is_empty() || !h.beholder.is_empty() {
        // Without a beholder_url this announces nothing: it is what players' identity tokens are addressed to.
        // [announce] stays the last table, so that an install script can append `beholder_url = ...` after --init-only.
        toml += &format!("\n[announce]\nendpoint = \"{}\"\n", h.endpoint(ip));
    }
    if !h.beholder.is_empty() {
        toml += &format!("beholder_url = \"{}\"\nregion = \"{}\"\n", h.beholder, h.region);
    }
    toml
}

fn merge(into: &mut toml::Table, from: toml::Table) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(toml::Value::Table(old)), toml::Value::Table(new)) => merge(old, new),
            (Some(slot), value) => *slot = value,
            (None, value) => {
                into.insert(key, value);
            }
        }
    }
}

fn with_local(generated: String, local: &Path) -> Res<String> {
    let text = match std::fs::read_to_string(local) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(generated),
        Err(e) => return Err(format!("{}: {e}", local.display()).into()),
    };
    let own: toml::Table = text.parse().map_err(|e| format!("{}: {e}", local.display()))?;
    let mut merged: toml::Table = generated.parse()?;
    merge(&mut merged, own);
    if let Some(announce) = merged.remove("announce") {
        merged.insert("announce".into(), announce);
    }
    Ok(format!("{SERVER_TOML_HEADER}{}", toml::to_string(&merged)?))
}

/// Prepare the data folder; returns the config path and the settings.
fn prepare(opts: &mut Opts, game: &Game) -> Res<PathBuf> {
    let (nex, hosts) = match game {
        Game::Npln(rules) => (None, rules.host_names()),
        Game::Nex(nex, _) => (Some(nex), ::lobby::HOST_NAMES.map(str::to_owned).into()),
    };
    if opts.host.public_ip.is_none() {
        opts.host.public_ip = Some(ask_public_ip()?);
    }
    opts.host.validate()?;
    opts.host.check_listing(opts.host.public_ip.unwrap())?;
    opts.host.check_privacy(&opts.data)?;
    opts.host.save(&opts.data.join("host.toml"))?;
    let public_key = ensure_keys(&opts.data, &opts.host.name, &hosts)?;
    let cfg = opts.data.join("server.toml");
    let toml = with_local(server_toml(&opts.host, opts.host.public_ip.unwrap(), &public_key, nex), &opts.data.join("server.local.toml"))?;
    write_secret(&cfg, toml.as_bytes())?;
    config::ServerConfig::load(&cfg).map_err(|e| format!("{}: {e}", cfg.display()))?;
    Ok(cfg)
}

pub(crate) async fn run(args: &[String], game: Game, seats: seat::Options) -> Res<()> {
    let mut opts = parse(args)?;
    let cfg_path = prepare(&mut opts, &game)?;
    let h = &opts.host;
    let ip = h.public_ip.unwrap();
    let port = h.port();
    println!("data folder: {}", opts.data.display());
    println!("players add this server in the {} mod: {}", product::get().name, h.endpoint(ip));
    if !h.identity.is_empty() {
        println!("players' accounts are {}'s: the server only works by exactly that address", h.identity);
    }
    if !h.beholder.is_empty() {
        println!("listed in the server list of {}", h.beholder);
    }
    let game_ports = match &game {
        Game::Npln(_) => format!("8905, 8906; UDP {}, 8907, 10025, 49152-49407", h.turn_port),
        Game::Nex(..) => format!("{NEX_PORT}; UDP {NEX_PORT}-{}, {NEX_RELAY_PORT}", NEX_CHECK_PORT + 1),
    };
    println!("open (and on a home router, forward to this machine): TCP {port}, {game_ports}");
    if opts.init_only {
        return Ok(());
    }
    println!("running; stop with Ctrl-C or by closing this window (players' seats are freed, gamertags are kept)");
    let cfg = config::ServerConfig::load(&cfg_path)?;
    crate::logging();
    let serve_game = async {
        match game {
            Game::Npln(rules) => crate::lobby::serve(&cfg, rules).await,
            Game::Nex(nex, own) => crate::nex::serve(&cfg, nex, own).await,
        }
    };
    tokio::select! {
        r = seat::serve_with(&cfg, seats) => r,
        r = serve_game => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_rules() -> Game {
        Game::Npln(std::sync::Arc::new(::lobby::NoRules))
    }

    #[test]
    fn host_settings_round_trip() {
        let dir = std::env::temp_dir().join(format!("npln-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Host { public_ip: Some("203.0.113.7".parse().unwrap()), name: "LAN party".into(), capacity: 8, turn_port: 3479, seat_bind: "127.0.0.1:7100".into(), endpoint: "https://play.example.net".into(), identity: "https://id.example.net".into(), beholder: "https://beholder.example.net".into(), region: "eu-west".into(), privacy: "privacy.md".into() };
        h.save(&dir.join("host.toml")).unwrap();
        assert_eq!(Host::load(&dir.join("host.toml")).unwrap(), h);
        let toml = server_toml(&h, "203.0.113.7".parse().unwrap(), "k1:abc", None);
        assert!(toml.contains("roster_url = \"http://127.0.0.1:7100\""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_are_checked() {
        let mut h = Host { public_ip: None, ..Host::default() };
        assert!(h.validate().is_ok());
        h.name = "a\"b".into();
        assert!(h.validate().is_err());
    }

    #[test]
    fn identity_is_kept_across_starts_until_none() {
        let dir = std::env::temp_dir().join(format!("npln-host-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |extra: &[&str]| {
            let args = ["--data", dir.to_str().unwrap(), "--public-ip", "198.51.100.4", "--seat-bind", "0.0.0.0:7001"];
            let args: Vec<String> = args.iter().chain(extra).map(|a| a.to_string()).collect();
            config::ServerConfig::load(prepare(&mut parse(&args).unwrap(), &no_rules()).unwrap()).unwrap()
        };
        assert!(!start(&[]).identity.is_remote());
        for extra in [&["--identity", "https://id.example.net/"][..], &[]] {
            let cfg = start(extra);
            assert_eq!(cfg.identity.url, "https://id.example.net");
            assert_eq!(cfg.announce.endpoint, "http://198.51.100.4:7001", "what tokens are addressed to");
            assert!(cfg.announce.beholder_url.is_empty(), "listed nowhere");
        }
        assert_eq!(start(&["--endpoint", "https://play.example.net/"]).announce.endpoint, "https://play.example.net");
        assert_eq!(start(&[]).announce.endpoint, "https://play.example.net");
        let text = std::fs::read_to_string(dir.join("server.toml")).unwrap();
        std::fs::write(dir.join("server.toml"), text + "beholder_url = \"https://beholder.example.net\"\n").unwrap();
        let listed = config::ServerConfig::load(dir.join("server.toml")).unwrap();
        assert_eq!(listed.announce.beholder_url, "https://beholder.example.net", "[announce] is the last table");
        assert_eq!(start(&["--endpoint", "none"]).announce.endpoint, "http://198.51.100.4:7001");
        let own = start(&["--identity", "none"]);
        assert!(!own.identity.is_remote() && own.announce.endpoint.is_empty());
        assert!(!start(&[]).identity.is_remote());
        for bad in ["id.example.net", "https://id.example.net/v1", "https://", "https://a\"b"] {
            assert!(Host { identity: bad.into(), ..Host::default() }.validate().is_err(), "{bad}");
            assert!(Host { endpoint: bad.into(), ..Host::default() }.validate().is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_a_loadable_config_and_keeps_keys() {
        let dir = std::env::temp_dir().join(format!("npln-host-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keys")).unwrap();
        let mut o = Opts { host: Host { public_ip: Some("198.51.100.4".parse().unwrap()), ..Host::default() }, data: dir.clone(), init_only: true };
        let cfg_path = prepare(&mut o, &no_rules()).unwrap();
        let cfg = config::ServerConfig::load(&cfg_path).unwrap();
        assert_eq!(cfg.seats.lobby_endpoint, "198.51.100.4:8905");
        assert!(cfg.lobby.require_ticket);
        let cert = std::fs::read(dir.join("keys/lobby-cert.pem")).unwrap();
        prepare(&mut o, &no_rules()).unwrap();
        assert_eq!(std::fs::read(dir.join("keys/lobby-cert.pem")).unwrap(), cert, "a restart keeps the certificate");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_nex_game_gets_its_own_server() {
        let dir = std::env::temp_dir().join(format!("npln-host-nex-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("keys")).unwrap();
        let host = Host { public_ip: Some("198.51.100.4".parse().unwrap()), identity: "https://id.example.net".into(), ..Host::default() };
        let mut o = Opts { host, data: dir.clone(), init_only: true };
        let game = NexGame { access_key: "0123abcd", game_server: 0x1234_5678, watch: None, kind: |_| "race", rooms: None, common_data: None, spoof_kick_default: false };
        let cfg = config::ServerConfig::load(prepare(&mut o, &Game::Nex(game, None)).unwrap()).unwrap();
        assert_eq!(cfg.seats.lobby_endpoint, "198.51.100.4:44300");
        let nex = cfg.nex.unwrap();
        assert_eq!((nex.access_key.as_str(), nex.game_server, nex.public_port), ("0123abcd", 0x1234_5678, 44300));
        assert_eq!(nex.nat_check.len(), 2);
        assert_eq!(nex.spoof_kick, None, "unset: the game's default says whether a game that claims another name is kicked");
        assert_eq!(cfg.announce.endpoint, "http://198.51.100.4:7000");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn own_settings_in_server_local_toml_survive_restarts() {
        let dir = std::env::temp_dir().join(format!("npln-host-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |extra: &[&str]| {
            let args = ["--data", dir.to_str().unwrap(), "--public-ip", "198.51.100.4"];
            let args: Vec<String> = args.iter().chain(extra).map(|a| a.to_string()).collect();
            prepare(&mut parse(&args).unwrap(), &no_rules()).map(|p| config::ServerConfig::load(p).unwrap())
        };
        assert!(start(&[]).unwrap().lobby.video);
        let own = "[registry]\nreserved_names = [\"admin\"]\n\n[lobby]\nvideo = false\n\n[seats]\ncapacity = 7\n";
        std::fs::write(dir.join("server.local.toml"), own).unwrap();
        for _ in 0..2 {
            let cfg = start(&["--capacity", "12"]).unwrap();
            assert_eq!(cfg.registry.reserved_names, ["admin"]);
            assert!(!cfg.lobby.video);
            assert_eq!(cfg.seats.capacity, 7, "server.local.toml wins over host.toml");
            assert_eq!(cfg.seats.lobby_endpoint, "198.51.100.4:8905", "the rest stays host.toml's");
        }
        assert!(std::fs::read_to_string(dir.join("server.toml")).unwrap().starts_with(SERVER_TOML_HEADER));
        std::fs::write(dir.join("server.local.toml"), "[privacy]\nenforce = true\n").unwrap();
        assert!(start(&["--identity", "https://id.example.net"]).unwrap().privacy.enforce);
        let text = std::fs::read_to_string(dir.join("server.toml")).unwrap();
        assert!(text.rsplit("\n[").next().unwrap().starts_with("announce]"), "[announce] stays the last table");
        std::fs::write(dir.join("server.toml"), text + "beholder_url = \"https://beholder.example.net\"\n").unwrap();
        assert_eq!(config::ServerConfig::load(dir.join("server.toml")).unwrap().announce.beholder_url, "https://beholder.example.net");
        std::fs::write(dir.join("server.local.toml"), "[lobby\n").unwrap();
        assert!(start(&[]).unwrap_err().to_string().contains("server.local.toml"));
        std::fs::write(dir.join("server.local.toml"), "[seats]\ncapacity = 0\n").unwrap();
        assert!(start(&[]).unwrap_err().to_string().contains("seats.capacity"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn listed_only_with_a_beholder_and_a_public_address() {
        let dir = std::env::temp_dir().join(format!("npln-host-listed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |args: &[&str]| {
            let args: Vec<String> = ["--data", dir.to_str().unwrap()].iter().chain(args).map(|a| a.to_string()).collect();
            prepare(&mut parse(&args).unwrap(), &no_rules()).map(|p| config::ServerConfig::load(p).unwrap())
        };
        let listed = start(&["--public-ip", "1.2.3.4", "--beholder", "https://beholder.example.net/", "--region", "eu-west"]).unwrap();
        assert_eq!(listed.announce.beholder_url, "https://beholder.example.net");
        assert_eq!(listed.announce.endpoint, "http://1.2.3.4:7000");
        assert_eq!(listed.announce.region, "eu-west");
        assert!(listed.announce.name.is_empty(), "the list shows [server] name");
        let again = start(&[]).unwrap();
        assert_eq!((again.announce.beholder_url.as_str(), again.announce.region.as_str()), ("https://beholder.example.net", "eu-west"));
        let both = start(&["--identity", "https://id.example.net"]).unwrap();
        assert_eq!((both.identity.url.as_str(), both.announce.beholder_url.as_str()), ("https://id.example.net", "https://beholder.example.net"));
        let text = std::fs::read_to_string(dir.join("server.toml")).unwrap();
        assert_eq!(text.matches("[announce]").count(), 1);
        for private in ["192.168.1.5", "10.0.0.2", "100.64.0.1", "127.0.0.1"] {
            let err = start(&["--public-ip", private]).unwrap_err().to_string();
            assert!(err.contains("not a public address"), "{private}: {err}");
        }
        assert!(start(&["--region", "eu west"]).unwrap_err().to_string().contains("region"));
        let off = start(&["--beholder", "none", "--identity", "none", "--region", "none", "--public-ip", "192.168.1.5"]).unwrap();
        assert!(off.announce.beholder_url.is_empty() && off.announce.endpoint.is_empty() && off.announce.region.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_privacy_policy_is_the_file_named_by_privacy() {
        let dir = std::env::temp_dir().join(format!("npln-host-privacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let start = |extra: &[&str]| {
            let args = ["--data", dir.to_str().unwrap(), "--public-ip", "198.51.100.4"];
            let args: Vec<String> = args.iter().chain(extra).map(|a| a.to_string()).collect();
            prepare(&mut parse(&args).unwrap(), &no_rules()).map(|p| config::ServerConfig::load(p).unwrap())
        };
        std::fs::write(dir.join("privacy.md"), "# Privacy\n").unwrap();
        assert!(start(&[]).unwrap().privacy.file.is_none(), "only when asked");
        assert_eq!(start(&["--privacy", "privacy.md"]).unwrap().privacy.file, Some(dir.join("privacy.md")));
        assert_eq!(start(&[]).unwrap().privacy.file, Some(dir.join("privacy.md")), "kept across starts");
        assert!(start(&["--privacy", "policy.md"]).unwrap_err().to_string().contains("missing or empty"));
        std::fs::write(dir.join("privacy.md"), "").unwrap();
        assert!(start(&[]).unwrap_err().to_string().contains("missing or empty"));
        for bad in ["../privacy.md", "/etc/passwd", ".privacy.md", "my privacy.md"] {
            assert!(start(&["--privacy", bad]).unwrap_err().to_string().contains("a file in the data folder"), "{bad}");
        }
        assert!(start(&["--privacy", "none"]).unwrap().privacy.file.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
