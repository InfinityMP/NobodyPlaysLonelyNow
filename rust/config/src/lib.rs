// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Typed config for the npln server services. Mirrors `config/server.toml`.
//! Path fields resolve relative to the file's directory so configs are
//! portable.

use serde::Deserialize;
use std::path::{Path, PathBuf};

pub use identity_config::*;

// ---- server ---------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ServerConfig {
    pub server: Server,
    pub seats: Seats,
    #[serde(default)]
    pub ticket: Ticket,
    #[serde(default)]
    pub registry: RegistryCfg,
    pub lobby: Lobby,
    /// `server nex`.
    #[serde(default)]
    pub nex: Option<Nex>,
    pub tls: Tls,
    #[serde(default)]
    pub privacy: PrivacyCfg,
    #[serde(default)]
    pub announce: AnnounceCfg,
    #[serde(default)]
    pub identity: RemoteIdentity,
}

/// Whose accounts the game server's players use. Unset: its own (local identity). Set: an Identity Provider's
/// (docs/remote-identity.md); the server still keeps its own bans in `[registry]`.
#[derive(Debug, Default, Deserialize)]
pub struct RemoteIdentity {
    /// The Identity Provider's public URL, its tokens' issuer (http(s)://host[:port], no path). Requires
    /// `[announce] endpoint`: the server takes tokens addressed to it.
    #[serde(default)]
    pub url: String,
    /// Where this server calls the Identity Provider, when it can reach it more directly (e.g.
    /// http://127.0.0.1:7999 on the same machine: on loopback the Identity Provider believes the player's address
    /// this server forwards, for its per-address limits). Empty: `url`.
    #[serde(default)]
    pub internal_url: String,
    /// Other addresses of this server whose tokens it takes too, besides `[announce] endpoint`: the address it had
    /// before it moved, which players still have in their settings (each http(s)://host[:port], no path).
    #[serde(default)]
    pub also_accept: Vec<String>,
    /// The Identity Provider's other public URLs whose tokens it takes too, besides `url`: the one it had before it
    /// moved (or, before the move, the one it moves to). Same keys, another name in the tokens' issuer.
    #[serde(default)]
    pub also_issuer: Vec<String>,
}

impl RemoteIdentity {
    pub fn is_remote(&self) -> bool {
        !self.url.is_empty()
    }
}

/// Announcing this seat server to a beholder.
#[derive(Debug, Default, Deserialize)]
pub struct AnnounceCfg {
    /// Beholder base URL, e.g. https://beholder.example.net. Empty: don't announce.
    #[serde(default)]
    pub beholder_url: String,
    /// Public seat API base URL players use (http(s)://host[:port], no path). Required to announce.
    #[serde(default)]
    pub endpoint: String,
    /// Name in the server list. Empty: [server] name.
    #[serde(default)]
    pub name: String,
    /// Short region tag, [A-Za-z0-9-], up to 16 (e.g. sa-east).
    #[serde(default)]
    pub region: String,
    /// The announce key (base64url Ed25519 seed), made on first start. Absent:
    /// beholder-ed25519.key next to [ticket] private_key_file.
    #[serde(default)]
    pub key_file: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
pub struct Server {
    pub name: String,
    pub bind: String,
}

#[derive(Debug, Deserialize)]
pub struct Seats {
    /// Players seated at once; everyone past it queues.
    pub capacity: usize,
    /// HTTP bind of the seat API (what the Cloudflare tunnel points at).
    pub bind: String,
    #[serde(default = "d_max_queue")]
    pub max_queue: usize,
    #[serde(default = "d_heartbeat")]
    pub heartbeat_secs: u64,
    #[serde(default = "d_seat_timeout")]
    pub seat_timeout_secs: u64,
    #[serde(default = "d_queue_poll")]
    pub queue_poll_secs: u64,
    #[serde(default = "d_queue_timeout")]
    pub queue_timeout_secs: u64,
    /// NPLN endpoint (`host:port`) handed to seated players: the lobby.
    pub lobby_endpoint: String,
    /// File with one bearer token per line accepted on the lobby roster
    /// route. Absent: the route is disabled.
    #[serde(default)]
    pub lobby_tokens_file: Option<PathBuf>,
    /// File with the token of `GET /seat/v1/lobbies` (loopback only): the live lobbies with their players' gamertags,
    /// for a status page on this machine. Absent: only the admin token reads them.
    #[serde(default)]
    pub stats_token_file: Option<PathBuf>,
    /// The oldest mod (`X.Y.Z` or `X.Y.Z-rc.N`) that gets a seat; older ones, and mods that do not say their version,
    /// are refused with `UPDATE_REQUIRED`. Offline play is never touched. Absent: none.
    #[serde(default)]
    pub min_mod_version: Option<String>,
    /// A GitHub "latest release" API URL (`https://api.github.com/repos/<owner>/<repo>/releases/latest`): its tag
    /// (`v<version>`), read every 10 minutes, is the oldest mod that gets a seat, so that only the newest release plays
    /// online. With [`Seats::min_mod_version`] too, the higher of the two. Absent: not followed.
    #[serde(default)]
    pub latest_mod_url: Option<String>,
    /// Development builds of the mod (version "dev") get a seat whatever the minimum: for test hosts only.
    #[serde(default)]
    pub allow_dev_mods: bool,
}

fn d_max_queue() -> usize { 500 }
fn d_heartbeat() -> u64 { 20 }
fn d_seat_timeout() -> u64 { 60 }
fn d_queue_poll() -> u64 { 5 }
fn d_queue_timeout() -> u64 { 30 }
fn d_ttl() -> u64 { 12 * 3600 }

#[derive(Debug, Deserialize)]
pub struct Ticket {
    /// Key id stamped in tickets this server signs.
    #[serde(default)]
    pub kid: String,
    /// File holding the base64url Ed25519 seed (`seat keygen`). Seat server only.
    #[serde(default)]
    pub private_key_file: Option<PathBuf>,
    /// `kid:base64url-public-key` entries a lobby trusts.
    #[serde(default)]
    pub public_keys: Vec<String>,
    #[serde(default = "d_ttl")]
    pub ttl_secs: u64,
}

impl Default for Ticket {
    fn default() -> Self {
        Self { kid: String::new(), private_key_file: None, public_keys: vec![], ttl_secs: d_ttl() }
    }
}

/// The game-facing lobby (`server lobby`). Lobbies themselves are unlimited:
/// they open and close with the players.
#[derive(Debug, Deserialize)]
pub struct Lobby {
    /// Address every lobby listener binds to.
    #[serde(default = "d_host")]
    pub host: String,
    /// IPv4 clients reach this server at (TURN relay addresses, ICE set).
    #[serde(default = "d_public_host")]
    pub public_host: String,
    /// NPLN (TLS + h2).
    #[serde(default = "d_npln")]
    pub npln_port: u16,
    /// Gamesync (TLS or h2c, sniffed). 0 = none.
    #[serde(default = "d_gamesync")]
    pub gamesync_port: u16,
    /// TURN relay (UDP). 0 = off.
    #[serde(default = "d_turn")]
    pub turn_port: u16,
    /// Pia NAT probe responder (UDP). 0 = off.
    #[serde(default = "d_nat")]
    pub nat_port: u16,
    /// Voice chat relay (UDP). 0 = voice off.
    #[serde(default = "d_voice")]
    pub voice_port: u16,
    /// Chat-room video on the voice relay. false = the relay
    /// drops every picture.
    #[serde(default = "d_true")]
    pub video: bool,
    /// Video egress per second before senders are told to lower their frame rate (bytes).
    #[serde(default = "d_video_budget")]
    pub video_budget: usize,
    /// "lo:hi" UDP range for TURN relay sockets (open it in the firewall).
    #[serde(default)]
    pub relay_ports: Option<String>,
    /// Refuse sign-ins without a valid seat ticket.
    #[serde(default)]
    pub require_ticket: bool,
    /// Seat server base URL for the roster call (e.g. http://127.0.0.1:7000).
    #[serde(default)]
    pub roster_url: Option<String>,
    /// One lobby token (a line of the seat server's lobby_tokens_file).
    #[serde(default)]
    pub roster_token_file: Option<PathBuf>,
    /// Seconds between roster syncs (seat liveness, mutual friends, counts).
    #[serde(default = "d_roster_secs")]
    pub roster_secs: u64,
    /// Seconds a player online in the lobby may hold no seat on the seat server's current boot before the lobby
    /// ends their search, as if their seat had ended, and does so again at each roster sync until they hold one. For a
    /// game that outlived a seat server restart the seat now refuses (a raised `[seats] min_mod_version`): its old
    /// ticket still signs in, and without this it would play on, and host, until it quits. Only players the seat
    /// server is asked about by gamertag. None = never (the lobby leaves them be).
    #[serde(default)]
    pub unseated_grace_secs: Option<u64>,
    /// Gamesync host advertised in match assignments: a dotted name the game
    /// patch redirects here and the TLS certificate covers.
    #[serde(default = "d_gamesync_host")]
    pub gamesync_host: String,
    /// At least 32 random bytes (`head -c 32 /dev/urandom`): the key of the
    /// lobby's access tokens, so a restart keeps running games. None =
    /// random per process.
    #[serde(default)]
    pub token_secret_file: Option<PathBuf>,
    /// Seconds an access token lasts: 60 to 43200 (12 h). Short only to see a game refresh its token.
    #[serde(default = "d_token_ttl")]
    pub token_ttl_secs: u64,
    /// Where bans the lobby made (name spoofing) wait until the seat server has them, so a
    /// restart while the seat server is unreachable loses none. None = kept in memory only.
    #[serde(default)]
    pub ban_queue_file: Option<PathBuf>,
    /// Ban a game that claims another name than its seat ticket's. Off: the lobby only logs
    /// "name spoofing (would ban)", so the rule can be watched on real races first.
    #[serde(default)]
    pub ban_enforce: bool,
    /// With bans off: kick a game that claims another name than its seat ticket's, at once
    /// (its seats leave, its connections end; it may sign in again). On unless set false.
    #[serde(default = "d_true")]
    pub spoof_kick: bool,
    /// Flooding: a player whose calls (every method, all its connections) stay over 10/s, after a burst of 300, for
    /// 30 s. "watch" (the default): only logged, "flooding (watch only): would kick" and "flooding ended" with the
    /// numbers; "enforce": calls over the budget refused, the player kicked and timed out (10 minutes, then 1 hour,
    /// then 24 hours for staff to review); "off".
    #[serde(default)]
    pub flood: FloodSetting,
    /// Matchmaking policy overrides; unset = the lobby's tested defaults.
    #[serde(default)]
    pub policy: LobbyPolicy,
}

/// `[lobby] flood`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FloodSetting {
    Off,
    #[default]
    Watch,
    Enforce,
}

#[derive(Debug, Default, Deserialize)]
pub struct LobbyPolicy {
    /// Players per lobby by mode, e.g. { race = 12, versus = 8 }.
    #[serde(default)]
    pub capacity: std::collections::HashMap<String, usize>,
    pub default_capacity: Option<usize>,
    /// Players needed before a lobby starts.
    pub min_start: Option<usize>,
    /// Seconds a lobby keeps gathering once min_start is reached.
    pub gather_secs: Option<f64>,
    pub leave_grace_secs: Option<f64>,
    pub connect_timeout_secs: Option<f64>,
    /// `__gs/f` maxu; unset = the lobby capacity (fallback to try: 2).
    pub maxu: Option<u32>,
    /// Friends may join a matchmade lobby between events (unverified).
    pub friend_join_public: Option<bool>,
    /// Lobbies between events take new players (unverified).
    pub rejoin: Option<bool>,
    /// Seconds after a match's final verdict a lobby between events takes new players, also where the game fills its
    /// lobbies (unset = the game's own number, else none; 0 = the whole time between events).
    pub rejoin_window_secs: Option<f64>,
    /// Seconds after a match's start a lobby of a game that fills its lobbies takes new players (unset = 5; 0 = none
    /// during a match; a large number, e.g. 900 = the whole match: mid-race joins).
    pub join_at_start_secs: Option<f64>,
    /// Seconds between two waiting searches seated into one lobby (unset or 0 = no limit; 20 = one per verdict or
    /// match start). Several at once made the members already there drop about a minute later.
    pub late_join_spacing_secs: Option<f64>,
    /// Newcomers between events in a lobby that fills (unset = true). False: they wait for the next match's start.
    pub intermission_joins: Option<bool>,
    /// A new matchmade lobby's mesh host is its steadiest measured connection (unset = false: its first arrival).
    pub host_by_connection: Option<bool>,
    /// Seconds after assignment an open lobby still takes players (0 = never).
    pub join_window_secs: Option<f64>,
}

fn d_roster_secs() -> u64 { 15 }
fn d_token_ttl() -> u64 { 12 * 3600 }
fn d_nex_port() -> u16 { 44300 }
fn d_nex_connections() -> usize { 512 }
fn d_loopback() -> std::net::IpAddr { std::net::Ipv4Addr::LOCALHOST.into() }
fn d_gamesync_host() -> String { "gamesync.npln.nintendo.net".into() }

fn d_host() -> String { "127.0.0.1".into() }
fn d_public_host() -> String { "127.0.0.1".into() }
fn d_npln() -> u16 { 8905 }
fn d_gamesync() -> u16 { 8906 }
fn d_turn() -> u16 { 3478 }
fn d_nat() -> u16 { 10025 }
fn d_voice() -> u16 { 8907 }
fn d_true() -> bool { true }
fn d_video_budget() -> usize { 8 << 20 }

impl Lobby {
    /// `relay_ports` parsed; Err on a malformed range.
    pub fn relay_range(&self) -> Result<Option<(u16, u16)>, ConfigError> {
        let Some(r) = &self.relay_ports else { return Ok(None) };
        let bad = ConfigError::Invalid("lobby.relay_ports must be \"lo:hi\" with 0 < lo <= hi");
        let (lo, hi) = r.split_once(':').ok_or(bad)?;
        match (lo.trim().parse::<u16>(), hi.trim().parse::<u16>()) {
            (Ok(lo), Ok(hi)) if 0 < lo && lo <= hi => Ok(Some((lo, hi))),
            _ => Err(ConfigError::Invalid("lobby.relay_ports must be \"lo:hi\" with 0 < lo <= hi")),
        }
    }
}

/// `server nex`: the game server of a game that speaks NEX. Players need a seat: tickets are checked with `[ticket]
/// public_keys`, and the seats with `[lobby] roster_url` and `roster_token_file`.
#[derive(Debug, Deserialize)]
pub struct Nex {
    /// The game's access key.
    pub access_key: String,
    #[serde(default = "d_loopback")]
    pub host: std::net::IpAddr,
    #[serde(default = "d_nex_port")]
    pub port: u16,
    /// IPv4 and TCP port players reach this server at (0: `port`).
    pub public_host: std::net::Ipv4Addr,
    #[serde(default)]
    pub public_port: u16,
    /// The two servers of the UDP NAT check, as ip:port (empty: none here). Each also takes the next port, or 10125
    /// beside 10025. Two public addresses tell the most; a game that is told the ports needs only one.
    #[serde(default)]
    pub nat_check: Vec<std::net::SocketAddrV4>,
    /// UDP relay for players who cannot reach each other (0: off).
    #[serde(default)]
    pub relay_port: u16,
    /// The game's server id, which its relayed packets carry.
    #[serde(default)]
    pub game_server: u32,
    /// Tests on one computer only: the address players are told they are seen from, in place of the real one.
    #[serde(default)]
    pub test_public_ip: Option<std::net::Ipv4Addr>,
    /// What friends who never played here are shown with: the common data the game would upload (hexadecimal).
    #[serde(default)]
    pub no_common_data: String,
    #[serde(default = "d_nex_connections")]
    pub max_connections: usize,
    /// For a game with a name check (`NexGame::common_data`): kick a game that shows its player by another name than
    /// its ticket's gamertag, at once (out of its rooms, its connection ended; it may sign in again). Off: only logged,
    /// "name spoofing (logged only)". Others are shown the gamertag either way. Unset: the game's own default
    /// (`NexGame::spoof_kick_default`), so a host who never sets it gets what the game's release expects.
    #[serde(default)]
    pub spoof_kick: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct Tls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl ServerConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let mut cfg: ServerConfig = parse(path)?;
        let base = path.parent().unwrap_or(Path::new("."));
        cfg.tls.cert = resolve(base, &cfg.tls.cert);
        cfg.tls.key = resolve(base, &cfg.tls.key);
        cfg.ticket.private_key_file = cfg.ticket.private_key_file.map(|p| resolve(base, &p));
        cfg.seats.lobby_tokens_file = cfg.seats.lobby_tokens_file.map(|p| resolve(base, &p));
        cfg.seats.stats_token_file = cfg.seats.stats_token_file.map(|p| resolve(base, &p));
        cfg.registry.file = cfg.registry.file.map(|p| resolve(base, &p));
        cfg.registry.admin_token_file = cfg.registry.admin_token_file.map(|p| resolve(base, &p));
        cfg.privacy.file = cfg.privacy.file.map(|p| resolve(base, &p));
        cfg.announce.key_file = cfg.announce.key_file.map(|p| resolve(base, &p));
        if !cfg.announce.beholder_url.is_empty() && cfg.announce.endpoint.is_empty() {
            return Err(ConfigError::Invalid("announce.endpoint must be set to announce to a beholder"));
        }
        let id = &mut cfg.identity;
        id.url = id.url.trim().trim_end_matches('/').to_string();
        id.internal_url = id.internal_url.trim().trim_end_matches('/').to_string();
        for a in &mut id.also_accept {
            *a = a.trim().trim_end_matches('/').to_string();
        }
        if !id.also_accept.iter().all(|a| base_url(a)) {
            return Err(ConfigError::Invalid("identity.also_accept: each one http(s)://host[:port], no path, as players have it"));
        }
        for a in &mut id.also_issuer {
            *a = a.trim().trim_end_matches('/').to_string();
        }
        if !id.also_issuer.iter().all(|a| base_url(a)) {
            return Err(ConfigError::Invalid("identity.also_issuer: each one http(s)://host[:port], no path"));
        }
        if id.is_remote() {
            if !base_url(&id.url) || !(id.internal_url.is_empty() || base_url(&id.internal_url)) {
                return Err(ConfigError::Invalid("identity.url and internal_url must be http(s)://host[:port], no path"));
            }
            if cfg.announce.endpoint.trim().is_empty() {
                return Err(ConfigError::Invalid("announce.endpoint must be set: identity tokens are addressed to it"));
            }
        } else if !id.internal_url.is_empty() {
            return Err(ConfigError::Invalid("identity.internal_url needs identity.url"));
        } else if !id.also_accept.is_empty() {
            return Err(ConfigError::Invalid("identity.also_accept needs identity.url"));
        } else if !id.also_issuer.is_empty() {
            return Err(ConfigError::Invalid("identity.also_issuer needs identity.url"));
        }
        if cfg.seats.capacity == 0 {
            return Err(ConfigError::Invalid("seats.capacity must be > 0"));
        }
        if cfg.seats.seat_timeout_secs <= cfg.seats.heartbeat_secs {
            return Err(ConfigError::Invalid("seats.seat_timeout_secs must exceed heartbeat_secs"));
        }
        cfg.lobby.roster_token_file = cfg.lobby.roster_token_file.map(|p| resolve(base, &p));
        cfg.lobby.token_secret_file = cfg.lobby.token_secret_file.map(|p| resolve(base, &p));
        cfg.lobby.ban_queue_file = cfg.lobby.ban_queue_file.map(|p| resolve(base, &p));
        cfg.lobby.relay_range()?;
        if let Some(nex) = &mut cfg.nex {
            if nex.access_key.is_empty() {
                return Err(ConfigError::Invalid("nex.access_key must be set"));
            }
            if nex.relay_port != 0 && nex.game_server == 0 {
                return Err(ConfigError::Invalid("nex.relay_port needs nex.game_server"));
            }
            if nex.public_port == 0 {
                nex.public_port = nex.port;
            }
        }
        if !(60..=d_token_ttl()).contains(&cfg.lobby.token_ttl_secs) {
            return Err(ConfigError::Invalid("lobby.token_ttl_secs must be 60 to 43200"));
        }
        if cfg.lobby.public_host.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(ConfigError::Invalid("lobby.public_host must be an IPv4 address"));
        }
        if cfg.lobby.host.parse::<std::net::IpAddr>().is_err() {
            return Err(ConfigError::Invalid("lobby.host must be an IP address"));
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    #[test]
    fn server_config_loads_and_resolves_paths() {
        let cfg = ServerConfig::load(format!("{REPO}/config/server.toml")).unwrap();
        assert_eq!(cfg.seats.capacity, 50);
        assert_eq!(cfg.seats.heartbeat_secs, 20);
        assert!(cfg.ticket.private_key_file.unwrap().ends_with("seat-ed25519.key"));
        assert_eq!((cfg.lobby.npln_port, cfg.lobby.gamesync_port), (8905, 8906));
        assert_eq!(cfg.lobby.relay_range().unwrap(), None);
        assert_eq!(cfg.lobby.voice_port, 8907);
        assert!(cfg.lobby.require_ticket, "the example asks for seat tickets, as `server host` writes");
        assert!(cfg.tls.cert.ends_with("capture-cert.pem"));
    }

    #[test]
    fn privacy_and_announce_defaults() {
        let cfg = ServerConfig::load(format!("{REPO}/config/server.toml")).unwrap();
        assert!(!cfg.privacy.enforce && cfg.privacy.file.is_none());
        assert!(cfg.announce.beholder_url.is_empty());
    }

    #[test]
    fn remote_identity_needs_the_server_s_endpoint() {
        const BASE: &str = concat!(
            "[server]\nname=\"x\"\nbind=\"x\"\n[seats]\ncapacity=5\nbind=\"x\"\nlobby_endpoint=\"x\"\n",
            "[lobby]\n[tls]\ncert=\"c\"\nkey=\"k\"\n");
        let load = |extra: &str| {
            let p = std::env::temp_dir().join("npln_remote_identity.toml");
            std::fs::write(&p, format!("{BASE}{extra}")).unwrap();
            ServerConfig::load(&p)
        };
        assert!(!load("").unwrap().identity.is_remote());
        assert!(matches!(load("[identity]\nurl=\"https://id.example.net\"\n"), Err(ConfigError::Invalid(_))));
        let ok = concat!(
            "[identity]\nurl=\"https://id.example.net/\"\ninternal_url=\"http://127.0.0.1:7999\"\n",
            "[announce]\nendpoint=\"https://play.example.net:8001\"\n");
        let cfg = load(ok).unwrap();
        assert_eq!((cfg.identity.url.as_str(), cfg.identity.internal_url.as_str()), ("https://id.example.net", "http://127.0.0.1:7999"));
        assert!(cfg.identity.also_accept.is_empty(), "absent: only its endpoint");
        let bad = "[identity]\nurl=\"https://id.example.net/v1\"\n[announce]\nendpoint=\"https://play.example.net\"\n";
        assert!(matches!(load(bad), Err(ConfigError::Invalid(_))));
        // Its other addresses: whole ones, and only where an Identity Provider's tokens are taken.
        let also = |list: &str| load(&format!("[identity]\nurl=\"https://id.example.net\"\nalso_accept=[{list}]\n[announce]\nendpoint=\"https://play.example.net\"\n"));
        assert_eq!(also("\"http://203.0.113.5:7000/\"").unwrap().identity.also_accept, ["http://203.0.113.5:7000"]);
        for bad in ["\"203.0.113.5:7000\"", "\"http://203.0.113.5:7000/seat\"", "\"\""] {
            assert!(matches!(also(bad), Err(ConfigError::Invalid(_))), "{bad}");
        }
        assert!(matches!(load("[identity]\nalso_accept=[\"http://203.0.113.5:7000\"]\n"), Err(ConfigError::Invalid(_))));
        // The Identity Provider's other names: whole URLs, and only with an Identity Provider.
        assert!(cfg.identity.also_issuer.is_empty());
        let iss = |list: &str| load(&format!("[identity]\nurl=\"https://id.example.net\"\nalso_issuer=[{list}]\n[announce]\nendpoint=\"https://play.example.net\"\n"));
        assert_eq!(iss("\"https://id.example.org/\"").unwrap().identity.also_issuer, ["https://id.example.org"]);
        for bad in ["\"id.example.org\"", "\"https://id.example.org/v1\"", "\"\""] {
            assert!(matches!(iss(bad), Err(ConfigError::Invalid(_))), "{bad}");
        }
        assert!(matches!(load("[identity]\nalso_issuer=[\"https://id.example.org\"]\n"), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn zero_capacity_is_rejected() {
        let p = std::env::temp_dir().join("npln_bad_server.toml");
        std::fs::write(&p, concat!(
            "[server]\nname=\"x\"\nbind=\"x\"\n[seats]\ncapacity=0\nbind=\"x\"\nlobby_endpoint=\"x\"\n",
            "[lobby]\n",
            "[tls]\ncert=\"c\"\nkey=\"k\"\n")).unwrap();
        assert!(matches!(ServerConfig::load(&p), Err(ConfigError::Invalid(_))));
    }
}
