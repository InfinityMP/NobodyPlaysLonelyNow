// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What an Identity Provider reads at its start: `config/identity.toml`, and the settings about accounts that a game server with
//! accounts of its own has too. Path fields resolve relative to the file's directory, so configs are portable.

use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ConfigError {
    Read(std::io::Error),
    Parse(toml::de::Error),
    Invalid(&'static str),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Read(e) => write!(f, "reading config: {e}"),
            ConfigError::Parse(e) => write!(f, "parsing config: {e}"),
            ConfigError::Invalid(m) => write!(f, "invalid config: {m}"),
        }
    }
}
impl std::error::Error for ConfigError {}

/// `http(s)://host[:port]`, no path.
pub fn base_url(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or("");
    !rest.is_empty() && !rest.contains('/') && !rest.contains('@')
}

/// The server's privacy policy (`GET /privacy`) and whether consent gates play.
#[derive(Debug, Default, Deserialize)]
pub struct PrivacyCfg {
    /// Markdown file served at `GET /privacy`; its SHA-256 is the policy version. Absent: the
    /// built-in policy for self-hosted servers.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// Refuse seats, friends and reports (403 PRIVACY_REQUIRED) until the profile accepted the
    /// current version. Off: launchers that only ask locally keep working.
    #[serde(default)]
    pub enforce: bool,
}

/// `server identity [config/identity.toml]`: the Identity Provider, the home of a network's gamertags, PINs and
/// friends that its game servers trust (docs/identity-provider.md).
#[derive(Debug, Deserialize)]
pub struct IdentityConfig {
    pub identity: Identity,
    pub token: IdentityToken,
    #[serde(default)]
    pub registry: RegistryCfg,
    #[serde(default)]
    pub privacy: PrivacyCfg,
    /// The names players read of the network's games, by game id: `starfoxmp = "SpaceAnimalsMP"`. Friends lists carry them,
    /// so a mod can name a game it has never heard of. A game left out is told by its id alone.
    #[serde(default)]
    pub games: std::collections::BTreeMap<String, String>,
    /// Other ids of those games: `spaceanimalsmp = "starfoxmp"`. A game that changes its id stays one game for friends and
    /// invitations, whichever id a player's mod sends; what the Identity Provider keeps and tells is the id on the right.
    #[serde(default)]
    pub game_aliases: std::collections::BTreeMap<String, String>,
    /// Discord links: a gamertag plays only once the network's Discord bot has tied it to a Discord account (the
    /// player's `/link` there), and only while that account stays in the Discord server. Absent: a gamertag and its PIN
    /// are enough, as before.
    #[serde(default)]
    pub discord: Option<DiscordCfg>,
    /// Game servers' stats snapshots (identity::snapshots): the network's own servers upload what their games keep
    /// (ratings, records) and this Identity Provider keeps the latest of each. Absent, or no `[[snapshots.server]]`:
    /// nobody may upload.
    #[serde(default)]
    pub snapshots: Option<SnapshotsCfg>,
    /// Apps (identity::apps): whoever brings a game to this network registers it, on the network's own site, and passes
    /// that name a game are signed for registered ones alone. Absent: any game, as before.
    #[serde(default)]
    pub apps: Option<AppsCfg>,
}

/// `[apps]` (docs/identity-provider.md, "Apps"). Needs `[discord]` with sign-in: an app belongs to a gamertag tied to
/// Discord, and players say yes to it on the site.
#[derive(Debug, Deserialize)]
pub struct AppsCfg {
    /// The network's site, http(s)://host[:port]: a sign-in begun with an app's key goes on at `{site_url}/authorize`.
    pub site_url: String,
    /// File with the token the site sends (at least 32 characters). It opens the calls under `/identity/v1/site/` and
    /// nothing else.
    pub site_token_file: PathBuf,
    /// Who runs the network, by Discord id: they alone approve apps and ban them and their developers.
    #[serde(default)]
    pub operators: Vec<String>,
    /// The role, in the Discord server of `[discord] guild_id`, whose members may pause an app and decide appeals. Asked
    /// of Discord itself, never of the site. Absent: the operators alone.
    #[serde(default)]
    pub moderator_role: Option<String>,
    /// Released mods from before apps name no game when they ask for a pass. Absent: they still get one, for any server,
    /// and are counted (`GET admin/usage`). A list: only for these servers, `rooms` for the rooms players host. Empty: for
    /// none. As long as it is absent, an app that names no game plays on whatever becomes of it: write the list.
    #[serde(default)]
    pub unnamed_for: Option<Vec<String>>,
    /// Those mods name no app when they begin a sign-in either, and get a device's own key. false: every sign-in names its
    /// app (403 `APP_REQUIRED`). Until then they are counted.
    #[serde(default = "yes")]
    pub unnamed_sign_in: bool,
    /// The public half of the key that seals what operators approve (docs/identity-provider.md, "The seal"): players get a
    /// version once it has its seal. Absent: as soon as it is approved.
    #[serde(default)]
    pub seal_key: Option<String>,
    /// Players who may play an app that isn't approved yet, beside its developer.
    #[serde(default = "d_app_testers")]
    pub testers: usize,
    /// Apps one developer may have.
    #[serde(default = "d_apps_each")]
    pub per_developer: usize,
    /// The games the network has already when it turns this on ([`FirstApps`]): entered at start, unless their id is taken.
    #[serde(default)]
    pub first_apps: Option<PathBuf>,
}

/// `[apps] first_apps`: apps of one developer (docs/identity-provider.md, "Apps").
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstApps {
    /// A gamertag tied to a Discord account.
    pub owner: String,
    pub app: Vec<FirstApp>,
}

/// `[[app]]`: as on the site (identity::apps).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstApp {
    pub id: String,
    #[serde(default = "d_app_kind")]
    pub kind: String,
    pub name: String,
    pub description: String,
    pub contact: String,
    #[serde(default)]
    pub rooms: bool,
    #[serde(default = "d_app_servers")]
    pub servers: String,
    #[serde(default)]
    pub game_source: String,
    #[serde(default)]
    pub server_source: String,
    #[serde(default)]
    pub records: String,
    /// `mod` or `recomp`.
    #[serde(default = "d_app_form")]
    pub form: String,
    /// The game's number on SteamGridDB.
    #[serde(default)]
    pub steamgriddb: u64,
    /// Who made it; none: its developer.
    #[serde(default)]
    pub authors: Vec<FirstAuthor>,
    /// Its picture, relative to the file.
    #[serde(default)]
    pub image: Option<PathBuf>,
    /// Public at once; else in test.
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub server: Vec<FirstServer>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstAuthor {
    pub name: String,
    #[serde(default)]
    pub link: String,
}

/// `[[app.server]]`: one that has its key already.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstServer {
    pub name: String,
    pub address: String,
    pub public_key: String,
}

impl FirstApps {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let mut file: FirstApps = parse(path)?;
        for a in &mut file.app {
            a.image = a.image.take().map(|p| resolve(path.parent().unwrap_or(Path::new(".")), &p));
        }
        Ok(file)
    }
}

fn d_app_kind() -> String { "game".into() }
fn d_app_form() -> String { "mod".into() }
fn d_app_servers() -> String { "none".into() }

fn yes() -> bool { true }
fn d_app_testers() -> usize { 25 }
fn d_apps_each() -> usize { 10 }

/// `[snapshots]`: where uploads go and who may send them.
#[derive(Debug, Deserialize)]
pub struct SnapshotsCfg {
    /// The folder they are kept in: `<dir>/<game>/<server>.json`, the latest one only.
    pub dir: PathBuf,
    /// The largest upload, in bytes, after any gzip is undone (default 5 MiB).
    #[serde(default = "d_snapshot_max")]
    pub max_bytes: usize,
    /// The least time between two uploads of one game from one server (default 570 s: a 10-minute job that runs a
    /// little early is still taken; one sooner is refused with 429).
    #[serde(default = "d_snapshot_gap")]
    pub min_interval_secs: u64,
    /// The servers that may upload, each with its own token. Only the network's own: a server not listed (a community
    /// one) is refused, and keeps its stats on its own Identity Provider.
    #[serde(default)]
    pub server: Vec<SnapshotServer>,
}

/// `[[snapshots.server]]`
#[derive(Debug, Deserialize)]
pub struct SnapshotServer {
    /// Its name in file names and logs, e.g. `mkwmp-sao-1` (1-32 of a-z 0-9 -).
    pub id: String,
    /// File with the token it sends (`Authorization: Bearer`), at least 32 characters.
    pub token_file: PathBuf,
    /// The game ids it may upload for.
    pub games: Vec<String>,
}

fn d_snapshot_max() -> usize { 5 * 1024 * 1024 }
fn d_snapshot_gap() -> u64 { 570 }

/// `[discord]` (docs/identity-provider.md, "Discord links"). The network's Discord bot calls the Identity Provider
/// (`/identity/v1/discord/*`, bearer = the link token) to tie and untie gamertags. With `oauth_client_id`, players also
/// sign in with Discord, and only then does the Identity Provider call Discord (the login, and the join).
#[derive(Debug, Deserialize)]
pub struct DiscordCfg {
    /// File with the token the Discord bot sends (a long random string, the same one the bot is given).
    pub link_token_file: PathBuf,
    /// The invitation to the Discord server, named in the refusals players read.
    #[serde(default)]
    pub invite_url: Option<String>,
    /// A Discord account younger than this ties no gamertag (the bot checks it too).
    #[serde(default = "d_discord_age")]
    pub min_account_age_days: u64,
    /// true: a gamertag not tied to a Discord account signs in nowhere and gets no tokens. false: the links are
    /// taken, and a banned Discord account is refused, but untied gamertags still play (the grace period).
    #[serde(default)]
    pub required: bool,
    /// While `required`: a gamertag not tied to a Discord account for this many hours (since it was made, untied, or
    /// this setting's column was added) is deleted, so names aren't hoarded. 0: never.
    #[serde(default)]
    pub delete_untied_after_hours: u64,
    /// What a gamertag that is not tied reads in the game (at most 200 characters). Unset: "type /link in our Discord
    /// server", with `invite_url`.
    #[serde(default)]
    pub required_message: Option<String>,
    /// true: deleting an account, renaming it and signing out another device happen on the network's own site alone (or
    /// through its bot: the calls with the link token). The same asked of the Identity Provider by a game or a launcher is
    /// refused, whatever key it holds, so no program can take an account away from its player. Only with `required`.
    #[serde(default)]
    pub changes_on_site_only: bool,
    /// What a player reads then (at most 200 characters): say where the site is. Unset: that it is done there.
    #[serde(default)]
    pub changes_message: Option<String>,
    /// true: every client gets players' pictures at addresses of the Identity Provider's own, which tell nothing. false:
    /// only games that sign in as apps do, and everybody else Discord's, which hold the player's Discord id: games and
    /// launchers released before there were others load a picture from Discord's CDN alone, and would show none.
    #[serde(default)]
    pub own_pictures: bool,
    /// Sign in with Discord (identity::oauth): the Discord application's id. Unset: off. Its redirect, registered in
    /// Discord's developer portal, is `{identity.public_url}/discord/callback`.
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    /// File with that application's client secret (needed with `oauth_client_id`).
    #[serde(default)]
    pub oauth_client_secret_file: Option<PathBuf>,
    /// File with the token of that application's own bot, in the Discord server with Create Instant Invite (and
    /// Manage Roles for `oauth_join_roles`): it adds players who sign in to the server (guilds.join). Unset: no join.
    #[serde(default)]
    pub oauth_bot_token_file: Option<PathBuf>,
    /// The Discord server players join (needed with `oauth_bot_token_file`).
    #[serde(default)]
    pub guild_id: Option<String>,
    /// Role ids a player gets when they sign in (the server's Member role), so the bot's role check keeps their tie.
    #[serde(default)]
    pub oauth_join_roles: Vec<String>,
    /// Statements a player agrees to on the sign-in page, each a box to tick (the server's rules).
    #[serde(default)]
    pub oauth_agreement: Vec<String>,
    /// Shown above the agreement on the sign-in page.
    #[serde(default)]
    pub oauth_agreement_intro: Option<String>,
    /// Rules quoted on the sign-in page, one each.
    #[serde(default)]
    pub oauth_rules: Vec<String>,
    /// Where all the rules are (https), linked from the sign-in page.
    #[serde(default)]
    pub oauth_rules_url: Option<String>,
    /// A channel (hidden, say) where the application's bot posts `npln tied <discord id> <gamertag> <signin|link>`
    /// whenever a sign-in ties a gamertag, for the server's own bot to act on (a welcome). Needs
    /// `oauth_bot_token_file`, with View Channel and Send Messages there. Unset: nothing posted.
    #[serde(default)]
    pub oauth_events_channel: Option<String>,
}

fn d_discord_age() -> u64 { 7 }

/// A Discord id (a snowflake): 17 to 20 digits.
pub fn snowflake(id: &str) -> bool {
    (17..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// A game's name, at most this many bytes (the mods keep it in a fixed buffer).
pub const GAME_NAME_MAX: usize = 48;

/// Plain text: released mods read a friends list without a full JSON parser, so nothing that JSON escapes and no brace.
fn game_name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= GAME_NAME_MAX && name.trim() == name && !name.chars().any(|c| c.is_control() || "\"\\{}".contains(c))
}

#[derive(Debug, Deserialize)]
pub struct Identity {
    /// The name players read, e.g. "Infinity Official".
    pub name: String,
    /// HTTP bind (what the Cloudflare tunnel or the reverse proxy points at).
    #[serde(default = "d_identity_bind")]
    pub bind: String,
    /// The public URL players and game servers reach this Identity Provider at (http(s)://host[:port], no path).
    /// Every token names it as its issuer; game servers trust that URL.
    pub public_url: String,
    /// Its earlier public URLs (after a move): tokens it signed under them still read as its own, e.g. when a server
    /// asks whether its seated players still play. It signs only as `public_url`.
    #[serde(default)]
    pub also_issuer: Vec<String>,
    /// File with the token of `GET /identity/v1/admin/stats` (loopback only): how many are registered, online and in
    /// which game, no names. It opens nothing else, so a status page needs no admin token. Absent: only the admin token reads it.
    #[serde(default)]
    pub stats_token_file: Option<PathBuf>,
}

fn d_identity_bind() -> String { "127.0.0.1:7999".into() }

#[derive(Debug, Deserialize)]
pub struct IdentityToken {
    /// Key id stamped in the identity tokens.
    pub kid: String,
    /// File holding the base64url Ed25519 seed (`server keygen`).
    pub private_key_file: PathBuf,
    /// How long a token lasts; the launcher asks for a new one as needed.
    #[serde(default = "d_identity_ttl")]
    pub ttl_secs: u64,
    /// The only servers players get tokens for: each one's public seat endpoint, exactly as its `[beholder] endpoint`
    /// (the audience its tokens must name). Empty: any server may take this Identity Provider's accounts.
    #[serde(default)]
    pub audiences: Vec<String>,
    /// Other keys to publish and take beside the one it signs with, each `kid:base64url-public-key` (as `server keygen`
    /// prints it): the next one before it is used, the last one until its tokens have run out.
    #[serde(default)]
    pub also_keys: Vec<String>,
    /// The only servers that learn the account ids of a player's friends (`friendAccounts` of `GET friends/names`), by
    /// their public seat endpoint. The others get names, and ask who is a friend of whom among their own players
    /// (`POST seats/friends`). Absent: every server learns them.
    #[serde(default)]
    pub friend_ids_for: Option<Vec<String>>,
}

fn d_identity_ttl() -> u64 { 600 }

impl IdentityConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let mut cfg: IdentityConfig = parse(path)?;
        let base = path.parent().unwrap_or(Path::new("."));
        cfg.token.private_key_file = resolve(base, &cfg.token.private_key_file);
        cfg.identity.stats_token_file = cfg.identity.stats_token_file.map(|p| resolve(base, &p));
        cfg.registry.file = cfg.registry.file.map(|p| resolve(base, &p));
        cfg.registry.admin_token_file = cfg.registry.admin_token_file.map(|p| resolve(base, &p));
        cfg.privacy.file = cfg.privacy.file.map(|p| resolve(base, &p));
        if let Some(s) = cfg.snapshots.as_mut() {
            s.dir = resolve(base, &s.dir);
            let server_ok = |id: &str| (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            let game_ok = |id: &str| (1..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !(1024..=64 * 1024 * 1024).contains(&s.max_bytes) {
                return Err(ConfigError::Invalid("snapshots.max_bytes must be 1024..67108864"));
            }
            if !(60..=86_400).contains(&s.min_interval_secs) {
                return Err(ConfigError::Invalid("snapshots.min_interval_secs must be 60..86400"));
            }
            let mut seen = std::collections::BTreeSet::new();
            for srv in &mut s.server {
                srv.token_file = resolve(base, &srv.token_file);
                if !server_ok(&srv.id) || !seen.insert(srv.id.clone()) {
                    return Err(ConfigError::Invalid("snapshots.server: each id 1-32 of a-z 0-9 -, no two alike"));
                }
                if srv.games.is_empty() || !srv.games.iter().all(|g| game_ok(g)) {
                    return Err(ConfigError::Invalid("snapshots.server: games = [ids of 1-24 of a-z 0-9 -], at least one"));
                }
            }
        }
        if let Some(d) = cfg.discord.as_mut() {
            d.link_token_file = resolve(base, &d.link_token_file);
            d.oauth_client_secret_file = d.oauth_client_secret_file.take().map(|p| resolve(base, &p));
            d.oauth_bot_token_file = d.oauth_bot_token_file.take().map(|p| resolve(base, &p));
            if d.oauth_agreement.len() > 8 || d.oauth_agreement.iter().any(|s| s.trim().is_empty() || s.len() > 300) {
                return Err(ConfigError::Invalid("discord.oauth_agreement: at most 8 statements of 1..300 characters"));
            }
            if d.oauth_rules.len() > 12 || d.oauth_rules.iter().chain(d.oauth_agreement_intro.iter()).any(|s| s.trim().is_empty() || s.len() > 600) {
                return Err(ConfigError::Invalid("discord.oauth_rules and oauth_agreement_intro: at most 12 rules, each 1..600 characters"));
            }
            if !d.oauth_rules_url.as_deref().is_none_or(|u| u.starts_with("https://") && u.len() <= 200) {
                return Err(ConfigError::Invalid("discord.oauth_rules_url must be https://... (at most 200 characters)"));
            }
            if !d.invite_url.as_deref().is_none_or(|u| u.starts_with("https://") && u.len() <= 80) {
                return Err(ConfigError::Invalid("discord.invite_url must be https://... (at most 80 characters)"));
            }
            if d.min_account_age_days > 3650 {
                return Err(ConfigError::Invalid("discord.min_account_age_days must be 0..3650"));
            }
            if d.delete_untied_after_hours > 8760 {
                return Err(ConfigError::Invalid("discord.delete_untied_after_hours must be 0..8760"));
            }
            if d.required_message.as_deref().is_some_and(|m| m.trim().is_empty() || m.len() > 200) {
                return Err(ConfigError::Invalid("discord.required_message must be 1..200 characters"));
            }
            if d.changes_message.as_deref().is_some_and(|m| m.trim().is_empty() || m.len() > 200) {
                return Err(ConfigError::Invalid("discord.changes_message must be 1..200 characters"));
            }
            if d.changes_on_site_only && !d.required {
                return Err(ConfigError::Invalid("discord.changes_on_site_only needs required = true (an untied player has no Discord to sign in there with)"));
            }
        }
        if let Some(p) = cfg.apps.as_mut() {
            p.site_token_file = resolve(base, &p.site_token_file);
            p.first_apps = p.first_apps.take().map(|f| resolve(base, &f));
            p.site_url = p.site_url.trim().trim_end_matches('/').to_string();
            if !base_url(&p.site_url) {
                return Err(ConfigError::Invalid("apps.site_url must be http(s)://host[:port], no path"));
            }
            if !cfg.discord.as_ref().is_some_and(|d| d.oauth_client_id.is_some()) {
                return Err(ConfigError::Invalid("[apps] needs [discord] with oauth_client_id (an app belongs to a gamertag tied to Discord)"));
            }
            if !p.operators.iter().chain(&p.moderator_role).all(|id| snowflake(id)) {
                return Err(ConfigError::Invalid("apps.operators and apps.moderator_role: Discord ids"));
            }
            if p.moderator_role.is_some() && !cfg.discord.as_ref().is_some_and(|d| d.oauth_bot_token_file.is_some()) {
                return Err(ConfigError::Invalid("apps.moderator_role needs discord.oauth_bot_token_file (the bot reads who has the role)"));
            }
            if !p.unnamed_for.iter().flatten().all(|a| a == "rooms" || base_url(a)) {
                return Err(ConfigError::Invalid("apps.unnamed_for: each one http(s)://host[:port], no path, as the server's endpoint, or rooms"));
            }
            if p.testers > 1000 || !(1..=100).contains(&p.per_developer) {
                return Err(ConfigError::Invalid("apps.testers must be 0..1000 and apps.per_developer 1..100"));
            }
        }
        if !base_url(&cfg.identity.public_url) {
            return Err(ConfigError::Invalid("identity.public_url must be http(s)://host[:port], no path"));
        }
        for a in &mut cfg.identity.also_issuer {
            *a = a.trim().trim_end_matches('/').to_string();
        }
        if !cfg.identity.also_issuer.iter().all(|a| base_url(a)) {
            return Err(ConfigError::Invalid("identity.also_issuer: each one http(s)://host[:port], no path"));
        }
        if cfg.token.kid.is_empty() {
            return Err(ConfigError::Invalid("token.kid must be set"));
        }
        if !(60..=86_400).contains(&cfg.token.ttl_secs) {
            return Err(ConfigError::Invalid("token.ttl_secs must be 60..86400"));
        }
        if !cfg.token.audiences.iter().all(|a| base_url(a)) {
            return Err(ConfigError::Invalid("token.audiences: each one http(s)://host[:port], no path, as the server's endpoint"));
        }
        if !cfg.token.friend_ids_for.iter().flatten().all(|a| base_url(a)) {
            return Err(ConfigError::Invalid("token.friend_ids_for: each one http(s)://host[:port], no path, as the server's endpoint"));
        }
        if !cfg.token.also_keys.iter().all(|k| k.split_once(':').is_some_and(|(kid, key)| !kid.is_empty() && !key.is_empty())) {
            return Err(ConfigError::Invalid("token.also_keys: each one kid:base64url-public-key"));
        }
        let id_ok = |id: &str| (1..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !cfg.games.iter().all(|(id, name)| id_ok(id) && game_name_ok(name)) {
            return Err(ConfigError::Invalid(
                "games: id (1-24 of a-z 0-9 -) = \"name\" (1-48 bytes, no quotes, backslashes, braces or spaces around it)",
            ));
        }
        if !cfg.game_aliases.iter().all(|(alias, id)| id_ok(alias) && id_ok(id) && !cfg.game_aliases.contains_key(id)) {
            return Err(ConfigError::Invalid("game_aliases: other id = \"id\" (both 1-24 of a-z 0-9 -, and the id is no alias itself)"));
        }
        Ok(cfg)
    }
}

/// Registered profiles (name + PIN). The only state kept across restarts.
#[derive(Debug, Deserialize)]
pub struct RegistryCfg {
    /// SQLite database of profiles (hashed PINs); an old .json is imported once. Absent: in memory only.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// Names only the admin can register (`server admin register <name>`).
    #[serde(default)]
    pub reserved_names: Vec<String>,
    /// Unused names become free after this many days (0 = never). Absent: [`SERVER_EXPIRE_DAYS`] for a game server's
    /// own accounts, [`IDENTITY_EXPIRE_DAYS`] for an Identity Provider's.
    #[serde(default)]
    pub expire_days: Option<u64>,
    /// File with the token `server admin` sends (loopback only).
    #[serde(default)]
    pub admin_token_file: Option<PathBuf>,
}

pub const SERVER_EXPIRE_DAYS: u64 = 30;
/// Longer: an Identity Provider's account is the player's in every game, and what those games keep for them hangs on it.
pub const IDENTITY_EXPIRE_DAYS: u64 = 365;

impl Default for RegistryCfg {
    fn default() -> Self {
        Self { file: None, reserved_names: vec![], expire_days: None, admin_token_file: None }
    }
}

// ---- helpers --------------------------------------------------------------

/// The whole file as `T`.
pub fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(ConfigError::Read)?;
    toml::from_str(&text).map_err(ConfigError::Parse)
}

/// `p` as it is written in a file of the folder `base`.
pub fn resolve(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    #[test]
    fn identity_config_loads_and_resolves_paths() {
        let cfg = IdentityConfig::load(format!("{REPO}/config/identity.toml")).unwrap();
        assert_eq!(cfg.identity.bind, "127.0.0.1:7999");
        assert_eq!(cfg.identity.public_url, "http://127.0.0.1:7999");
        assert_eq!((cfg.token.kid.as_str(), cfg.token.ttl_secs), ("id1", 600));
        assert!(cfg.token.private_key_file.ends_with("identity-ed25519.key"));
        assert!(cfg.registry.file.unwrap().ends_with("identity.db"));
        assert_eq!(cfg.registry.expire_days, Some(IDENTITY_EXPIRE_DAYS));
        assert_eq!(cfg.games["starfoxmp"], "SpaceAnimalsMP");
        assert_eq!(cfg.game_aliases["spaceanimalsmp"], "starfoxmp");
        assert!(cfg.discord.is_none(), "the example keeps gamertag and PIN alone");
        let p = std::env::temp_dir().join("npln_bad_identity.toml");
        std::fs::write(&p, "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net/v1\"\n[token]\nkid=\"k\"\nprivate_key_file=\"k\"\n").unwrap();
        assert!(matches!(IdentityConfig::load(&p), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn discord_section_is_checked_and_its_file_resolves() {
        let load = |discord: &str| {
            let p = std::env::temp_dir().join("npln_identity_discord.toml");
            let base = "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net\"\n[token]\nkid=\"k\"\nprivate_key_file=\"k\"\n";
            std::fs::write(&p, format!("{base}[discord]\n{discord}")).unwrap();
            IdentityConfig::load(&p)
        };
        let ok = "link_token_file=\"link.txt\"\n";
        let d = load(ok).unwrap().discord.unwrap();
        assert_eq!((d.min_account_age_days, d.required, d.invite_url.as_deref()), (7, false, None));
        assert!(d.link_token_file.is_absolute() && d.link_token_file.ends_with("link.txt"));
        let d = load(&format!("{ok}invite_url=\"https://discord.gg/x\"\nrequired=true\nmin_account_age_days=30\n")).unwrap().discord.unwrap();
        assert_eq!((d.min_account_age_days, d.required), (30, true));
        for bad in [format!("{ok}invite_url=\"http://discord.gg/x\"\n"), format!("{ok}min_account_age_days=4000\n"), "required=true\n".to_string()] {
            assert!(load(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn apps_section_is_checked_and_needs_sign_in_with_discord() {
        let load = |discord: &str, apps: &str| {
            let p = std::env::temp_dir().join("npln_identity_apps.toml");
            let head = "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net\"\n[token]\nkid=\"id1\"\nprivate_key_file=\"k\"\n[registry]\n";
            std::fs::write(&p, format!("{head}{discord}{apps}")).unwrap();
            IdentityConfig::load(&p)
        };
        let discord = "[discord]\nlink_token_file=\"l\"\noauth_client_id=\"1561214669320880001\"\noauth_client_secret_file=\"s\"\n";
        let apps = "[apps]\nsite_url=\"https://play.example.net/\"\nsite_token_file=\"t.txt\"\n";
        assert!(load(discord, "").unwrap().apps.is_none());
        let a = load(discord, apps).unwrap().apps.unwrap();
        assert_eq!((a.site_url.as_str(), a.testers, a.per_developer, a.unnamed_for), ("https://play.example.net", 25, 10, None));
        assert!(a.unnamed_sign_in);
        let only = load(discord, &format!("{apps}unnamed_for=[\"rooms\", \"https://old.example:8000\"]\nunnamed_sign_in=false\n")).unwrap().apps.unwrap();
        assert!(only.unnamed_for.is_some_and(|l| l.len() == 2) && !only.unnamed_sign_in);
        assert!(a.site_token_file.is_absolute());
        assert!(load("", apps).is_err(), "without Discord");
        for bad in ["operators=[\"alex\"]", "moderator_role=\"mods\"", "moderator_role=\"1561214669320880777\"", "unnamed_for=[\"play.example.net\"]", "per_developer=0"] {
            assert!(load(discord, &format!("{apps}{bad}\n")).is_err(), "{bad}");
        }
        assert!(load(discord, "[apps]\nsite_url=\"https://play.example.net/apps\"\nsite_token_file=\"t\"\n").is_err());
    }

    #[test]
    fn snapshots_section_is_checked_and_its_files_resolve() {
        let load = |snap: &str| {
            let p = std::env::temp_dir().join("npln_identity_snapshots.toml");
            let base = "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net\"\n[token]\nkid=\"k\"\nprivate_key_file=\"k\"\n";
            std::fs::write(&p, format!("{base}{snap}")).unwrap();
            IdentityConfig::load(&p)
        };
        assert!(load("").unwrap().snapshots.is_none());
        let server = "[[snapshots.server]]\nid=\"mkwmp-sao-1\"\ntoken_file=\"t.txt\"\ngames=[\"mkwmp\"]\n";
        let s = load(&format!("[snapshots]\ndir=\"snaps\"\n{server}")).unwrap().snapshots.unwrap();
        assert_eq!((s.max_bytes, s.min_interval_secs), (5 * 1024 * 1024, 570));
        assert!(s.dir.is_absolute() && s.server[0].token_file.is_absolute());
        for bad in [
            format!("[snapshots]\ndir=\"s\"\nmin_interval_secs=10\n{server}"),
            format!("[snapshots]\ndir=\"s\"\nmax_bytes=10\n{server}"),
            format!("[snapshots]\ndir=\"s\"\n{server}{server}"),
            "[snapshots]\ndir=\"s\"\n[[snapshots.server]]\nid=\"Bad Id\"\ntoken_file=\"t\"\ngames=[\"mkwmp\"]\n".to_string(),
            "[snapshots]\ndir=\"s\"\n[[snapshots.server]]\nid=\"a\"\ntoken_file=\"t\"\ngames=[]\n".to_string(),
        ] {
            assert!(load(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn games_have_ids_and_plain_names() {
        let load = |games: &str| {
            let p = std::env::temp_dir().join("npln_identity_games.toml");
            let base = "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net\"\n[token]\nkid=\"k\"\nprivate_key_file=\"k\"\n";
            std::fs::write(&p, format!("{base}{games}")).unwrap();
            IdentityConfig::load(&p)
        };
        assert!(load("").unwrap().games.is_empty());
        assert_eq!(load("[games]\nforzamp = \"Força\"\n").unwrap().games["forzamp"], "Força");
        let long = format!("[games]\na = \"{}\"\n", "x".repeat(GAME_NAME_MAX + 1));
        let bad = ["[games]\nForza = \"x\"\n", "[games]\na = \"\"\n", "[games]\na = \" x\"\n", "[games]\na = \"x}\"\n",
            "[games]\na = 'say \"x\"'\n", "[games]\na = \"x\\ny\"\n", &long,
            "[game_aliases]\nNew = \"old\"\n", "[game_aliases]\nnew = \"Old\"\n",
            "[game_aliases]\nnew = \"new\"\n", "[game_aliases]\na = \"b\"\nb = \"c\"\n"];
        for b in bad {
            assert!(matches!(load(b), Err(ConfigError::Invalid(_))), "{b}");
        }
    }

    #[test]
    fn token_audiences_are_server_endpoints() {
        let load = |audiences: &str| {
            let p = std::env::temp_dir().join("npln_identity_audiences.toml");
            let base = "[identity]\nname=\"x\"\npublic_url=\"https://id.example.net\"\n[token]\nkid=\"k\"\nprivate_key_file=\"k\"\n";
            std::fs::write(&p, format!("{base}{audiences}")).unwrap();
            IdentityConfig::load(&p)
        };
        assert!(load("").unwrap().token.audiences.is_empty(), "absent: any server");
        let only = load("audiences = [\"http://203.0.113.5:7000\", \"https://play.example.net\"]\n").unwrap();
        assert_eq!(only.token.audiences, ["http://203.0.113.5:7000", "https://play.example.net"]);
        for bad in ["audiences = [\"203.0.113.5:7000\"]\n", "audiences = [\"http://203.0.113.5:7000/\"]\n", "audiences = [\"\"]\n"] {
            assert!(matches!(load(bad), Err(ConfigError::Invalid(_))), "{bad}");
        }
    }
}
