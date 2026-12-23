// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Registered profiles: a name belongs to whoever registered it, proven by a
//! 6-digit PIN. The only state the seat server keeps across restarts, in one
//! SQLite database (WAL, one row per profile). PINs are stored as Argon2id
//! hashes; names unused for `expire_days` become free again, except reserved
//! ones (claimed by the admin, never by the API).
//!
//! Hashing (the slow part) never runs under the database lock; callers run
//! these methods on a blocking thread with a bounded number at once (see
//! http.rs), since each hash takes 8 MiB.
//!
//! An old `registry.json` (the previous format) next to the database, or
//! configured as the file, is imported once and renamed `*.json.imported`.
//!
//! Every profile has an account id (`uid`): 128 random bits as hex, made when it is registered, kept for its life and
//! never given to another. A name that was freed and registered again is a new profile with a new one, so a game server
//! that keeps data for a player keeps it under the uid, not the name.
//!
//! Friendships live here too, one row per pair: `pending` (a request from
//! `requester` to `addressee`) or `accepted` (mutual). Every way a profile
//! goes away (owner delete, admin release, expiry sweep, takeover of an
//! expired name) deletes its row, and the foreign keys cascade its
//! friendships and requests with it.
//!
//! Voice-chat abuse reports live here too, for the server host to review
//! (`server admin reports`). A profile has at most one open report (a partial
//! unique index). Reports are not tied to the profiles by foreign keys: one
//! about a player stays when that player goes away, for review. Both sides are
//! a name key plus that profile's `created`, so a later owner of the same
//! gamertag is someone else: they don't see, block or withdraw the old owner's
//! report. The reporter deleting their profile deletes the reports they filed.
//! Every report is deleted `REPORT_KEEP_DAYS` after it was filed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use argon2::password_hash::{rand_core::OsRng as HashRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;

use crate::names;
use crate::pictures::Face;

const DAY: u64 = 86_400;
/// last_seen is rewritten at most this often per name (fewer writes).
const SEEN_GRANULARITY: u64 = DAY;
/// A gamertag may be renamed once per this long.
pub const RENAME_EVERY: u64 = 60 * DAY;
/// A name given up by a rename or a delete stays the account's for this long: nobody else registers it, and signing in
/// to a deleted one answers `ACCOUNT_DELETED`.
pub const NAME_HOLD: u64 = 60 * DAY;

#[derive(Debug, PartialEq, Eq)]
pub enum RegistryError {
    Invalid(String),
    Taken,
    Reserved,
    NotFound,
    WrongPin,
    /// A friend request or answer that can't be done: (code, message).
    Friend(&'static str, String),
    /// A report that can't be filed or found: (code, message).
    Report(&'static str, String),
    /// The name (or the caller's address) is banned from this server.
    Banned,
    /// A Discord account and a gamertag that can't be tied: (code, message).
    Discord(&'static str, String),
    /// The account was deleted (within [`NAME_HOLD`]): signing in with its Discord account brings it back.
    AccountDeleted,
    /// Asked with a play key, which plays its game and does nothing to the account ([`Registry::add_play_key`]).
    PlayKey,
    /// The account of an app's developer: deleted on the site alone, by a Discord sign-in just made, as everything about an app.
    HasApps,
    /// Renamed less than [`RENAME_EVERY`] ago: the next rename is allowed from then (seconds).
    RenameTooSoon(u64),
    Io(String),
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::Invalid(m) => f.write_str(m),
            RegistryError::Taken => f.write_str("that gamertag is already registered"),
            RegistryError::Reserved => f.write_str("that gamertag is reserved"),
            RegistryError::NotFound => f.write_str("that gamertag is not registered yet"),
            RegistryError::WrongPin => f.write_str("wrong PIN for that gamertag"),
            RegistryError::Banned => f.write_str(&ban_message()),
            RegistryError::Friend(_, m) | RegistryError::Report(_, m) | RegistryError::Discord(_, m) => f.write_str(m),
            RegistryError::AccountDeleted => f.write_str("this account was deleted; sign in with Discord to bring it back"),
            RegistryError::PlayKey => f.write_str("a game can't change your account: its key only plays"),
            RegistryError::HasApps => f.write_str("this account has apps: delete it on the site, which says what becomes of them"),
            RegistryError::RenameTooSoon(_) => f.write_str("a gamertag can be renamed once every 60 days"),
            RegistryError::Io(m) => write!(f, "registry: {m}"),
        }
    }
}

impl From<rusqlite::Error> for RegistryError {
    fn from(e: rusqlite::Error) -> Self {
        RegistryError::Io(e.to_string())
    }
}

pub struct Registry {
    pub(crate) db: Mutex<Connection>,
    path: Option<PathBuf>,
    reserved: Vec<String>, // name keys
    expire_secs: u64,
}

fn hasher() -> Argon2<'static> {
    // ~8 MiB, 2 passes: slow enough for a leaked file, cheap on a 1 GB VM.
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(8 * 1024, 2, 1, None).expect("argon2 params"))
}

pub fn new_pin() -> String {
    format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000u32))
}

/// [`Registry::account_history`]: (account id, names given up as (name, when, why), why it is put away if it is).
pub type AccountHistory = (String, Vec<(String, u64, String)>, Option<String>);

/// A new account id: 32 lower-case hex digits, as `lower(hex(randomblob(16)))` makes them.
fn random_uid() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hash_pin(pin: &str) -> String {
    let salt = SaltString::generate(&mut HashRng);
    hasher().hash_password(pin.as_bytes(), &salt).expect("argon2 hash").to_string()
}

fn pin_ok(pin: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| hasher().verify_password(pin.as_bytes(), &h).is_ok())
}

pub fn valid_pin(pin: &str) -> bool {
    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Device keys a gamertag holds at most; one more drops the one unused the longest.
pub const MAX_DEVICES: usize = 32;

/// Play keys a gamertag holds at most for one game, and in all; one more drops the one unused the longest.
pub const MAX_PLAY_KEYS_PER_GAME: usize = 8;
pub const MAX_PLAY_KEYS: usize = 128;

/// A device key, `d.<id>.<secret>` (8 and 32 hex digits): what a Discord sign-in gives the device it ran on, which
/// it sends where a PIN goes. 128 random bits, so stored as a SHA-256 (no Argon2: nothing to guess).
fn parse_device_key(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("d.")?;
    let (id, secret) = rest.split_once('.')?;
    let hex = |t: &str, n: usize| t.len() == n && t.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    (hex(id, 8) && hex(secret, 32)).then_some((id, secret))
}

fn sha_hex(s: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A new key of that form: (its id, its secret, the key).
fn new_key() -> (String, String, String) {
    let mut b = [0u8; 20];
    rand::rngs::OsRng.fill(&mut b);
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let (id, secret) = hex.split_at(8);
    (id.into(), secret.into(), format!("d.{id}.{secret}"))
}

/// What a sign-in by a device key is bound to (as a PIN sign-in is bound to the PIN's hash): it ends with the key.
fn device_cred(id: &str, hash: &str) -> String {
    format!("device:{id}:{hash}")
}

/// The same for a play key.
fn play_cred(game: &str, id: &str, hash: &str) -> String {
    format!("play:{game}:{id}:{hash}")
}

/// Where a play key names its game: it plays every one.
const EVERY_GAME: &str = "*";

/// A key that signs its player in to play and nothing more ([`Registry::add_play_key`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayKey {
    pub id: String,
    /// The one game it plays (`None`: every game).
    pub game: Option<String>,
    /// The id of the device it was made on (`None`: one signed in with the PIN).
    pub device: Option<String>,
    /// The app its player gave it to on the network's site ([`Registry::add_app_key`]); `None`: a launcher made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// What that app called the device then.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The id of the launcher's play key that made it, and ends it too; `None`: none did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub created: u64,
    pub last_seen: u64,
}

/// A device that signed in with Discord.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    /// What the game called it ("Windows PC", "Steam Deck").
    pub label: String,
    pub created: u64,
    pub last_seen: u64,
}

/// One row, as stored.
struct Row {
    name: String,
    pin_hash: String,
    last_seen: u64,
    /// [`STAYS`].
    stays: bool,
}

/// What a row of `profiles` is when it never lapses: the account of a public app's developer. Players would lose the app with it,
/// while whoever made it may not play for years.
const STAYS: &str = "EXISTS (SELECT 1 FROM apps WHERE apps.owner = profiles.uid AND apps.public IS NOT NULL)";

#[derive(Deserialize)]
struct JsonProfile {
    name: String,
    pin_hash: String,
    created: u64,
    last_seen: u64,
}

#[derive(Deserialize)]
struct JsonFile {
    profiles: Vec<JsonProfile>,
}

/// Who may see a profile's friends list: anyone (also signed out, on a website), any signed-in player, or only its owner.
pub const FRIENDS_VISIBILITY: [&str; 3] = ["everyone", "members", "me"];

const SCHEMA: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    CREATE TABLE IF NOT EXISTS profiles (
        key       TEXT PRIMARY KEY,   -- lower-case name
        name      TEXT NOT NULL,      -- spelling as registered
        pin_hash  TEXT NOT NULL,      -- Argon2id PHC string
        created   INTEGER NOT NULL,
        last_seen INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS profiles_last_seen ON profiles(last_seen);
    CREATE TABLE IF NOT EXISTS friendships (
        requester TEXT NOT NULL REFERENCES profiles(key) ON DELETE CASCADE,
        addressee TEXT NOT NULL REFERENCES profiles(key) ON DELETE CASCADE,
        status    TEXT NOT NULL CHECK (status IN ('pending', 'accepted')),
        created   INTEGER NOT NULL,
        updated   INTEGER NOT NULL,
        PRIMARY KEY (requester, addressee)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS friendships_addressee ON friendships(addressee);
    CREATE TABLE IF NOT EXISTS reports (
        id               INTEGER PRIMARY KEY AUTOINCREMENT,  -- never reused
        reporter         TEXT NOT NULL,     -- name key
        reporter_created INTEGER NOT NULL,  -- with the key: this owner of the name
        reporter_name    TEXT NOT NULL,
        reported         TEXT NOT NULL,     -- name key
        reported_name    TEXT NOT NULL,
        reported_created INTEGER NOT NULL,  -- tells a later owner of the name apart
        reason           TEXT NOT NULL,
        details          TEXT NOT NULL,
        created          INTEGER NOT NULL,
        status           TEXT NOT NULL CHECK (status IN ('open', 'closed')),
        closed           INTEGER,
        outcome          TEXT
    );
    CREATE UNIQUE INDEX IF NOT EXISTS reports_one_open ON reports(reporter, reporter_created) WHERE status = 'open';
    CREATE INDEX IF NOT EXISTS reports_created ON reports(created);
    CREATE TABLE IF NOT EXISTS bans (
        id      INTEGER PRIMARY KEY AUTOINCREMENT,  -- never reused
        kind    TEXT NOT NULL CHECK (kind IN ('name', 'ip')),
        value   TEXT NOT NULL,     -- name key, or the address in canonical form
        name    TEXT NOT NULL,     -- the banned profile's spelling (for an address: the profile it was banned with)
        reason  TEXT NOT NULL,
        detail  TEXT NOT NULL,
        created INTEGER NOT NULL,  -- an address ban ends IP_BAN_DAYS after it
        UNIQUE (kind, value)
    );
";

/// What [`Registry::link_check`] found.
enum Linkable {
    /// Tied to that Discord account already: its spelling.
    Already(String),
    Row(Row),
}

fn discord_has(name: &str) -> RegistryError {
    RegistryError::Discord("DISCORD_HAS_GAMERTAG", format!("this Discord account already has a gamertag: {name}"))
}

/// What a banned profile or address is told (the launcher shows it as is).
pub fn ban_message() -> String {
    format!("This profile is banned from {} servers.", product::get().name)
}
/// An address ban ends this long after it was made (addresses change hands); a name ban never ends.
pub const IP_BAN_DAYS: u64 = 14;

/// One ban. Not tied to the profile row: it outlives the profile (expiry, delete, release), so
/// the name can never be registered again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ban {
    pub id: i64,
    /// `name` or `ip`.
    pub kind: String,
    /// The name key, or the address.
    pub value: String,
    /// The banned profile (for an address: the profile it was banned with).
    pub name: String,
    pub reason: String,
    pub detail: String,
    pub created: u64,
    /// When an address ban ends (seconds); `None`: permanent (names).
    pub expires: Option<u64>,
}

/// An address as bans compare it: parsed, an IPv4-mapped IPv6 address as IPv4. `None`: not an
/// address, or one that is never banned (loopback: the tunnel and the admin; unspecified).
pub fn ip_key(ip: &str) -> Option<String> {
    let ip = ip.trim().parse::<std::net::IpAddr>().ok()?.to_canonical();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

/// Why a player is reported (the launcher offers these).
pub const REPORT_REASONS: [&str; 6] = ["harassment", "hate", "sexual", "threats", "disruption", "other"];
/// What a report is about; `voice` when the client doesn't say.
pub const REPORT_KINDS: [&str; 2] = ["voice", "camera"];
/// Longest free-text part of a report, in characters.
pub const REPORT_DETAILS_MAX: usize = 500;
/// Every report (open or closed) is deleted this long after it was filed.
pub const REPORT_KEEP_DAYS: u64 = 90;

/// One stored report.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub id: i64,
    pub reporter: String,
    pub reported: String,
    /// When the reported profile was registered (seconds).
    pub reported_created: u64,
    pub reason: String,
    pub details: String,
    pub created: u64,
    pub status: String,
    pub closed: Option<u64>,
    pub outcome: Option<String>,
    pub kind: String,
}

fn report_err(code: &'static str, msg: impl Into<String>) -> RegistryError {
    RegistryError::Report(code, msg.into())
}

/// Printable text only, trimmed and cut to `max` characters.
pub(crate) fn clean_text(s: &str, max: usize) -> String {
    let t: String = s.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect();
    t.trim().chars().take(max).collect()
}

/// Accepted friends per profile.
pub const MAX_FRIENDS: usize = 100;
/// Requests a profile may have waiting for an answer.
pub const MAX_OUTGOING: usize = 50;

/// What a request did.
#[derive(Debug, PartialEq, Eq)]
pub enum Requested {
    /// Waiting for them to accept.
    Pending,
    /// They had asked you already: you're friends now.
    Accepted,
}

/// One profile's friends and requests (display spellings).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FriendLists {
    pub friends: Vec<String>,
    /// (name, since) asking you.
    pub incoming: Vec<(String, u64)>,
    /// (name, since) you asked.
    pub outgoing: Vec<(String, u64)>,
    /// Friends tied to a Discord account, by display name.
    pub discord: std::collections::HashMap<String, Face>,
}

fn friend_err(code: &'static str, msg: impl Into<String>) -> RegistryError {
    RegistryError::Friend(code, msg.into())
}

impl Registry {
    /// Open (or create) the database at `path`; `None`: in memory (tests).
    /// A `.json` path means the old format: the database goes next to it
    /// (`.db`) and the JSON is imported.
    pub fn open(path: Option<&Path>, reserved: &[String], expire_days: u64) -> Result<Self, RegistryError> {
        let (db_path, json) = match path {
            None => (None, None),
            Some(p) if p.extension().is_some_and(|e| e == "json") => (Some(p.with_extension("db")), Some(p.to_path_buf())),
            Some(p) => (Some(p.to_path_buf()), Some(p.with_extension("json"))),
        };
        let conn = match &db_path {
            Some(p) => Connection::open(p).map_err(|e| RegistryError::Io(format!("{}: {e}", p.display())))?,
            None => Connection::open_in_memory()?,
        };
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Per connection, and a no-op inside a transaction: set it first.
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA)?;
        // Databases made before reports had a kind (1.2.0) get the column, every row a voice report.
        let has_kind: bool =
            conn.query_row("SELECT COUNT(*) FROM pragma_table_info('reports') WHERE name = 'kind'", [], |r| r.get::<_, i64>(0))? > 0;
        if !has_kind {
            conn.execute_batch("ALTER TABLE reports ADD COLUMN kind TEXT NOT NULL DEFAULT 'voice';")?;
        }
        // Consent to the server's privacy policy (1.3.1): the SHA-256 of the text accepted, and when.
        let has_privacy: bool = conn
            .query_row("SELECT COUNT(*) FROM pragma_table_info('profiles') WHERE name = 'privacy_version'", [], |r| r.get::<_, i64>(0))?
            > 0;
        if !has_privacy {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN privacy_version TEXT; ALTER TABLE profiles ADD COLUMN privacy_at INTEGER;")?;
        }
        // The account id. Rows without one (older databases, or written by an older version since) get one now.
        let has_uid: bool =
            conn.query_row("SELECT COUNT(*) FROM pragma_table_info('profiles') WHERE name = 'uid'", [], |r| r.get::<_, i64>(0))? > 0;
        if !has_uid {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN uid TEXT;")?;
        }
        conn.execute_batch(
            "UPDATE profiles SET uid = lower(hex(randomblob(16))) WHERE uid IS NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS profiles_uid ON profiles(uid);",
        )?;
        // The Discord account a gamertag belongs to (`[discord]`), one gamertag per Discord account; and on a name ban,
        // the banned profile's Discord account, which then makes no other gamertag.
        let has_col = |table: &str, col: &str| -> Result<bool, rusqlite::Error> {
            conn.query_row(&format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"), [col], |r| r.get::<_, i64>(0))
                .map(|n| n > 0)
        };
        if !has_col("profiles", "discord_id")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN discord_id TEXT;")?;
        }
        if !has_col("bans", "discord_id")? {
            conn.execute_batch("ALTER TABLE bans ADD COLUMN discord_id TEXT;")?;
        }
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS profiles_discord ON profiles(discord_id) WHERE discord_id IS NOT NULL;
             CREATE INDEX IF NOT EXISTS bans_discord ON bans(discord_id) WHERE discord_id IS NOT NULL;",
        )?;
        // Since when a gamertag has had no Discord account (made, untied): `[discord] delete_untied_after_hours` counts
        // from it. Gamertags already untied when the column is added count from then.
        if !has_col("profiles", "untied_since")? {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN untied_since INTEGER;")?;
            conn.execute("UPDATE profiles SET untied_since = ?1 WHERE discord_id IS NULL", [now])?;
        }
        // The avatar of the Discord account a gamertag is tied to, as the bot sends it (a hash, never a picture), so
        // friends lists can link to Discord's own copy. Cleared when the gamertag is untied.
        if !has_col("profiles", "discord_avatar")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN discord_avatar TEXT;")?;
        }
        // That picture's name in the addresses of our own (`crate::pictures`): a random one, another whenever the picture is
        // another, none for a gamertag that isn't tied. The database sees to it itself, whatever changes the row.
        if !has_col("profiles", "picture")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN picture TEXT;")?;
        }
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS profiles_picture ON profiles(picture) WHERE picture IS NOT NULL;
             CREATE TRIGGER IF NOT EXISTS picture_of_a_new_profile AFTER INSERT ON profiles WHEN NEW.discord_id IS NOT NULL
             BEGIN UPDATE profiles SET picture = lower(hex(randomblob(16))) WHERE key = NEW.key; END;
             CREATE TRIGGER IF NOT EXISTS picture_of_a_changed_profile AFTER UPDATE OF discord_id, discord_avatar ON profiles
             WHEN NEW.discord_id IS NOT OLD.discord_id OR NEW.discord_avatar IS NOT OLD.discord_avatar
             BEGIN UPDATE profiles SET picture = CASE WHEN NEW.discord_id IS NULL THEN NULL ELSE lower(hex(randomblob(16))) END WHERE key = NEW.key; END;
             UPDATE profiles SET picture = lower(hex(randomblob(16))) WHERE discord_id IS NOT NULL AND picture IS NULL;",
        )?;
        // The Discord server's rules, as agreed to on the Discord sign-in page (`[discord] oauth_agreement`): the
        // SHA-256 of their text, and when. Gone with the profile.
        if !has_col("profiles", "rules_version")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN rules_version TEXT; ALTER TABLE profiles ADD COLUMN rules_at INTEGER;")?;
        }
        // Who sees a profile's friends list ([`FRIENDS_VISIBILITY`]): the player's own choice, "members" until they make one.
        if !has_col("profiles", "friends_visible")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN friends_visible TEXT NOT NULL DEFAULT 'members';")?;
        }
        // Renames ([`Registry::rename`]: once per [`RENAME_EVERY`]) and the Discord account a gamertag was last tied to
        // (kept when untied), so an account that leaves the Discord server is kept like a deleted one, not erased.
        if !has_col("profiles", "renamed_at")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN renamed_at INTEGER;")?;
        }
        if !has_col("profiles", "discord_ever")? {
            conn.execute_batch(
                "ALTER TABLE profiles ADD COLUMN discord_ever TEXT;
                 UPDATE profiles SET discord_ever = discord_id WHERE discord_id IS NOT NULL;",
            )?;
        }
        // Accounts are never erased once they played (deleted, inactive, left the Discord server): what moderation needs
        // stays (the account id, its names, its Discord account, when; bans and reports are their own tables) so a
        // cheater can't run away, and signing in with that Discord account again brings the account back. Every name an
        // account gave up is kept, and held from others for [`NAME_HOLD`] after a rename or a delete.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS deleted_accounts (
                 uid        TEXT PRIMARY KEY,
                 key        TEXT NOT NULL,      -- its last gamertag
                 name       TEXT NOT NULL,
                 discord_id TEXT,               -- the Discord account it was (last) tied to
                 created    INTEGER NOT NULL,
                 deleted    INTEGER NOT NULL,
                 why        TEXT NOT NULL       -- deleted | inactive | untied
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS deleted_accounts_key ON deleted_accounts(key);
             CREATE INDEX IF NOT EXISTS deleted_accounts_discord ON deleted_accounts(discord_id) WHERE discord_id IS NOT NULL;
             CREATE TABLE IF NOT EXISTS name_history (
                 uid   TEXT NOT NULL,
                 key   TEXT NOT NULL,
                 name  TEXT NOT NULL,
                 until INTEGER NOT NULL,        -- when the account gave it up
                 why   TEXT NOT NULL            -- renamed | deleted | inactive | untied
             );
             CREATE INDEX IF NOT EXISTS name_history_key ON name_history(key);
             CREATE INDEX IF NOT EXISTS name_history_uid ON name_history(uid);",
        )?;
        // Device keys (Discord sign-in): each device its own, beside the PIN. Gone with the profile.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS device_keys (
                 key       TEXT NOT NULL REFERENCES profiles(key) ON DELETE CASCADE,
                 id        TEXT NOT NULL,
                 hash      TEXT NOT NULL,      -- SHA-256 of the secret
                 label     TEXT NOT NULL,
                 created   INTEGER NOT NULL,
                 last_seen INTEGER NOT NULL,
                 PRIMARY KEY (key, id)
             ) WITHOUT ROWID;",
        )?;
        // Play keys: what a launcher hands a game instead of the player's own key ([`Registry::add_play_key`]). In a
        // table of their own, so a version from before them takes none of them for a device key; they follow a rename by
        // themselves, so it can still rename an account that has some.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS play_keys (
                 key       TEXT NOT NULL REFERENCES profiles(key) ON DELETE CASCADE ON UPDATE CASCADE,
                 id        TEXT NOT NULL,
                 hash      TEXT NOT NULL,      -- SHA-256 of the secret
                 game      TEXT NOT NULL,
                 device    TEXT NOT NULL,      -- the device key it was made with; '' the PIN
                 created   INTEGER NOT NULL,
                 last_seen INTEGER NOT NULL,
                 PRIMARY KEY (key, id)
             ) WITHOUT ROWID;",
        )?;
        // The app a player gave a play key to on the network's site ('': a launcher made it), and what it called the device.
        if !has_col("play_keys", "app")? {
            conn.execute_batch("ALTER TABLE play_keys ADD COLUMN app TEXT NOT NULL DEFAULT ''; ALTER TABLE play_keys ADD COLUMN label TEXT NOT NULL DEFAULT '';")?;
        }
        // The play key it was made with ('': none), and goes with, whatever ends that one.
        if !has_col("play_keys", "parent")? {
            conn.execute_batch("ALTER TABLE play_keys ADD COLUMN parent TEXT NOT NULL DEFAULT '';")?;
        }
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS play_keys_end_together AFTER DELETE ON play_keys
             BEGIN DELETE FROM play_keys WHERE key = OLD.key AND parent = OLD.id; END;",
        )?;
        conn.execute_batch(crate::apps::SCHEMA)?;
        let r = Self {
            db: Mutex::new(conn),
            path: db_path,
            reserved: reserved.iter().map(|n| names::key(n)).collect(),
            expire_secs: expire_days * DAY,
        };
        if let Some(j) = json.filter(|j| j.exists()) {
            r.import_json(&j)?;
        }
        Ok(r)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// One-time import of the old JSON file; renamed afterwards so it never
    /// runs twice. Rows already in the database win.
    fn import_json(&self, file: &Path) -> Result<(), RegistryError> {
        let text = std::fs::read_to_string(file).map_err(|e| RegistryError::Io(format!("{}: {e}", file.display())))?;
        let f: JsonFile = serde_json::from_str(&text).map_err(|e| RegistryError::Io(format!("{}: {e}", file.display())))?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        for p in &f.profiles {
            tx.execute(
                "INSERT OR IGNORE INTO profiles (key, name, pin_hash, created, last_seen, uid) VALUES (?1, ?2, ?3, ?4, ?5, lower(hex(randomblob(16))))",
                params![names::key(&p.name), p.name, p.pin_hash, p.created as i64, p.last_seen as i64],
            )?;
        }
        tx.commit()?;
        let done = file.with_extension("json.imported");
        std::fs::rename(file, &done).map_err(|e| RegistryError::Io(format!("{}: {e}", file.display())))?;
        eprintln!("registry: imported {} profiles from {} (now {})", f.profiles.len(), file.display(), done.display());
        Ok(())
    }

    pub fn is_reserved(&self, name: &str) -> bool {
        self.reserved.contains(&names::key(name))
    }

    /// The operator reserved it: it never lapses.
    fn keeps(&self, key: &str) -> bool {
        self.reserved.iter().any(|r| r == key)
    }

    fn expired_at(&self, key: &str, row: &Row, now: u64) -> bool {
        self.expire_secs > 0 && !row.stays && !self.keeps(key) && now.saturating_sub(row.last_seen) > self.expire_secs
    }

    /// Puts the account of this gamertag away if it is unused past the expiry: somebody else wants the name.
    fn retire_expired(&self, db: &Connection, key: &str, now: u64) -> Result<(), RegistryError> {
        let cutoff = now.saturating_sub(self.expire_secs) as i64;
        let expired = format!("SELECT EXISTS (SELECT 1 FROM profiles WHERE key = ?1 AND last_seen < ?2 AND NOT {STAYS})");
        if self.expire_secs > 0 && !self.keeps(key) && db.query_row(&expired, params![key, cutoff], |r| r.get(0))? {
            Self::retire(db, key, now, "inactive")?;
        }
        Ok(())
    }

    /// This account was used.
    pub(crate) fn seen(&self, uid: &str, now: u64) {
        if let Err(e) = self.db.lock().unwrap().execute("UPDATE profiles SET last_seen = MAX(last_seen, ?2) WHERE uid = ?1", params![uid, now as i64]) {
            eprintln!("identity: when {uid} was last seen: {e}");
        }
    }

    fn row(db: &Connection, key: &str) -> Result<Option<Row>, RegistryError> {
        Ok(db
            .query_row(&format!("SELECT name, pin_hash, last_seen, {STAYS} FROM profiles WHERE key = ?1"), [key], |r| {
                Ok(Row { name: r.get(0)?, pin_hash: r.get(1)?, last_seen: r.get::<_, i64>(2)? as u64, stays: r.get(3)? })
            })
            .optional()?)
    }

    /// The live (unexpired) row for `name`.
    fn live(&self, name: &str, now: u64) -> Result<Option<Row>, RegistryError> {
        let key = names::key(name);
        let row = Self::row(&self.db.lock().unwrap(), &key)?;
        Ok(row.filter(|r| !self.expired_at(&key, r, now)))
    }

    pub fn exists(&self, name: &str, now: u64) -> bool {
        self.live(name, now).ok().flatten().is_some()
    }

    /// Register a free name; returns its PIN (shown once). `admin` may take
    /// reserved names.
    pub fn register(&self, name: &str, now: u64, admin: bool) -> Result<String, RegistryError> {
        self.register_with(name, None, now, admin)
    }

    /// Register a free name with the PIN the caller already has (a launcher
    /// restoring a profile that expired), or a new one. Choosing the PIN gives
    /// nothing away: whoever registers a free name picks who can use it.
    pub fn register_with(&self, name: &str, pin: Option<&str>, now: u64, admin: bool) -> Result<String, RegistryError> {
        self.insert(name, pin, now, admin, None)
    }

    /// Register a free name already tied to a Discord account (the bot, for a player who has no gamertag yet); returns
    /// its PIN (shown once). `DISCORD_HAS_GAMERTAG` if that account has one; `Banned` if it is banned.
    pub fn register_discord(&self, name: &str, discord: &str, now: u64) -> Result<String, RegistryError> {
        if self.banned_discord(discord) {
            return Err(RegistryError::Banned);
        }
        if let Some(has) = self.name_of_discord(discord) {
            return Err(discord_has(&has));
        }
        self.insert(name, None, now, false, Some(discord))
    }

    /// The account a Discord account had before it was deleted (or put away), the latest: (uid, created).
    fn deleted_of_discord(db: &Connection, discord: &str) -> Option<(String, i64)> {
        db.query_row(
            "SELECT uid, created FROM deleted_accounts WHERE discord_id = ?1 ORDER BY deleted DESC LIMIT 1",
            [discord],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// The account that holds `key` ([`NAME_HOLD`] after giving it up by a rename or a delete), if any.
    fn holder(db: &Connection, key: &str, now: u64) -> Option<String> {
        let since = now.saturating_sub(NAME_HOLD) as i64;
        db.query_row(
            "SELECT uid FROM name_history WHERE key = ?1 AND until > ?2 AND why IN ('renamed', 'deleted') ORDER BY until DESC LIMIT 1",
            params![key, since],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// What the account is called now that gave up `name` by a rename and still holds it ([`NAME_HOLD`]): who signs in
    /// under it may not have heard. `None`: nobody's old name.
    pub fn renamed_to(&self, name: &str, now: u64) -> Option<String> {
        let key = names::key(name);
        let db = self.db.lock().unwrap();
        let live = |by: &str, v: &str| db.query_row(&format!("SELECT name FROM profiles WHERE {by} = ?1"), [v], |r| r.get(0)).optional().ok().flatten();
        match live("key", &key) {
            Some(_) => None,
            None => live("uid", &Self::holder(&db, &key, now)?),
        }
    }

    /// Put an account away for good, keeping what moderation needs ([`Registry::open`]'s `deleted_accounts`): its
    /// friendships and device keys go, the reports and bans stay. `why`: deleted | inactive | untied.
    fn retire(db: &Connection, key: &str, now: u64, why: &str) -> Result<bool, RegistryError> {
        let row: Option<(String, String, i64, Option<String>)> = db
            .query_row(
                "SELECT uid, name, created, COALESCE(discord_id, discord_ever) FROM profiles WHERE key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((uid, name, created, discord)) = row else { return Ok(false) };
        db.execute(
            "INSERT OR REPLACE INTO deleted_accounts (uid, key, name, discord_id, created, deleted, why) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![uid, key, name, discord, created, now as i64, why],
        )?;
        db.execute("INSERT INTO name_history (uid, key, name, until, why) VALUES (?1, ?2, ?3, ?4, ?5)", params![uid, key, name, now as i64, why])?;
        db.execute("DELETE FROM app_testers WHERE uid = ?1", [&uid])?;
        Ok(db.execute("DELETE FROM profiles WHERE key = ?1", [key])? > 0)
    }

    fn insert(&self, name: &str, pin: Option<&str>, now: u64, admin: bool, discord: Option<&str>) -> Result<String, RegistryError> {
        names::validate(name).map_err(|e| RegistryError::Invalid(e.to_string()))?;
        if pin.is_some_and(|p| !valid_pin(p)) {
            return Err(RegistryError::Invalid("a PIN is 6 digits".into()));
        }
        if self.banned_name(name) {
            return Err(RegistryError::Banned); // nobody registers a banned name, the admin included
        }
        if self.is_reserved(name) && !admin {
            return Err(RegistryError::Reserved);
        }
        if self.exists(name, now) {
            return Err(RegistryError::Taken);
        }
        let pin = pin.map(str::to_string).unwrap_or_else(new_pin);
        let hash = hash_pin(&pin); // outside the lock
        let key = names::key(name);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        // Take over an expired row: put it away first (its friendships and requests go with it; an in-place update
        // wouldn't cascade).
        self.retire_expired(&tx, &key, now)?;
        // A Discord account whose account was put away gets that account back (its id, so its record follows it).
        let restore = discord.and_then(|d| Self::deleted_of_discord(&tx, d));
        // A name another account gave up lately is still theirs (its own account may take it back).
        if let Some(holder) = Self::holder(&tx, &key, now) {
            if restore.as_ref().is_none_or(|(uid, _)| *uid != holder) && !admin {
                return Err(RegistryError::Taken);
            }
        }
        let (uid, created) = match &restore {
            Some((uid, created)) => (uid.clone(), *created),
            None => (random_uid(), now as i64),
        };
        // A row that's still here is live: another registration won the race.
        let untied_since = discord.is_none().then_some(now as i64);
        let n = match tx.execute(
            "INSERT OR IGNORE INTO profiles (key, name, pin_hash, created, last_seen, uid, discord_id, discord_ever, untied_since)
             VALUES (?1, ?2, ?3, ?4, ?7, ?8, ?5, ?5, ?6)",
            params![key, name, hash, created, discord, untied_since, now as i64, uid],
        ) {
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => {
                return Err(discord_has("another gamertag")); // tied by a race since the check
            }
            r => r?,
        };
        if n == 0 {
            return Err(RegistryError::Taken);
        }
        if let Some((uid, _)) = &restore {
            tx.execute("DELETE FROM deleted_accounts WHERE uid = ?1", [uid])?;
            eprintln!("registry: {name}: an account put away came back (Discord sign-in)");
        }
        tx.commit()?;
        Ok(pin)
    }

    /// Check a PIN or a device key: the player themselves, so no play key (`PlayKey`). On success returns the registered
    /// spelling and marks the profile as used.
    pub fn login(&self, name: &str, pin: &str, now: u64) -> Result<String, RegistryError> {
        match self.login_cred(name, pin, now)? {
            (_, cred) if Self::plays_only(&cred) => Err(RegistryError::PlayKey),
            (name, _) => Ok(name),
        }
    }

    /// [`Self::login`] with a play key too; also what the sign-in is bound to (see [`Self::cred_live`]).
    pub fn login_cred(&self, name: &str, secret: &str, now: u64) -> Result<(String, String), RegistryError> {
        if self.banned_name(name) {
            return Err(RegistryError::Banned);
        }
        let row = self.live(name, now)?.ok_or_else(|| self.missing(name, now))?;
        let cred = self.check_secret(&row, &names::key(name), secret, now)?;
        if now.saturating_sub(row.last_seen) >= SEEN_GRANULARITY {
            let db = self.db.lock().unwrap();
            db.execute("UPDATE profiles SET last_seen = ?2 WHERE key = ?1", params![names::key(name), now as i64])?;
        }
        Ok((row.name, cred))
    }

    /// The PIN, a device key or a play key of `row`: what a sign-in with it is bound to, else `WrongPin`.
    fn check_secret(&self, row: &Row, key: &str, secret: &str, now: u64) -> Result<String, RegistryError> {
        let Some((id, s)) = parse_device_key(secret) else {
            let right = valid_pin(secret) && pin_ok(secret, &row.pin_hash);
            return if right { Ok(row.pin_hash.clone()) } else { Err(RegistryError::WrongPin) };
        };
        let hash = sha_hex(s);
        let db = self.db.lock().unwrap();
        for table in ["device_keys", "play_keys"] {
            let game = if table == "play_keys" { "game" } else { "''" };
            let found: Option<(String, i64)> = db
                .query_row(&format!("SELECT {game}, last_seen FROM {table} WHERE key = ?1 AND id = ?2 AND hash = ?3"), params![key, id, hash], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((game, seen)) = found else { continue };
            if now.saturating_sub(seen as u64) >= SEEN_GRANULARITY {
                db.execute(&format!("UPDATE {table} SET last_seen = ?3 WHERE key = ?1 AND id = ?2"), params![key, id, now as i64])?;
            }
            return Ok(if game.is_empty() { device_cred(id, &hash) } else { play_cred(&game, id, &hash) });
        }
        Err(RegistryError::WrongPin)
    }
    /// Whether a sign-in bound to `cred` ([`Self::login_cred`]) still holds: the PIN unchanged, the device key kept.
    pub fn cred_live(&self, name: &str, cred: &str) -> bool {
        let db = self.db.lock().unwrap();
        Self::cred_row(&db, &names::key(name), cred).is_some()
    }

    /// (created, uid) of the profile `key` while `cred` signs it in.
    fn cred_row(db: &Connection, key: &str, cred: &str) -> Option<(i64, String)> {
        db.query_row(
            "SELECT created, uid FROM profiles p WHERE key = ?1 AND (pin_hash = ?2
                 OR EXISTS (SELECT 1 FROM device_keys d WHERE d.key = p.key AND 'device:' || d.id || ':' || d.hash = ?2)
                 OR EXISTS (SELECT 1 FROM play_keys g WHERE g.key = p.key AND 'play:' || g.game || ':' || g.id || ':' || g.hash = ?2))",
            params![key, cred],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Why a sign-in found no profile for `name`: `AccountDeleted` while a deleted account holds it, else `NotFound`.
    fn missing(&self, name: &str, now: u64) -> RegistryError {
        let db = self.db.lock().unwrap();
        let since = now.saturating_sub(NAME_HOLD) as i64;
        let deleted: bool = db
            .query_row(
                "SELECT COUNT(*) FROM name_history h WHERE key = ?1 AND until > ?2 AND why = 'deleted'
                     AND NOT EXISTS (SELECT 1 FROM profiles p WHERE p.uid = h.uid)",
                params![names::key(name), since],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if deleted { RegistryError::AccountDeleted } else { RegistryError::NotFound }
    }

    /// The owner deletes their account (with its PIN or a device key, never a play key): it is put away
    /// ([`Self::retire`]), its name held for [`NAME_HOLD`]; signing in with its Discord account brings it back.
    pub fn delete(&self, name: &str, pin: &str, now: u64) -> Result<(), RegistryError> {
        let row = self.live(name, now)?.ok_or(RegistryError::NotFound)?;
        let key = names::key(name);
        let cred = self.check_secret(&row, &key, pin, now)?;
        if Self::plays_only(&cred) {
            return Err(RegistryError::PlayKey);
        }
        // Only the row whose secret was checked (not a re-registration since).
        let db = self.db.lock().unwrap();
        if Self::cred_row(&db, &key, &cred).is_some() {
            if db.query_row("SELECT EXISTS (SELECT 1 FROM apps a JOIN profiles p ON p.uid = a.owner WHERE p.key = ?1)", [&key], |r| r.get(0))? {
                return Err(RegistryError::HasApps);
            }
            Self::retire(&db, &key, now, "deleted")?;
        }
        Ok(())
    }

    /// A new device key for `name` (a Discord sign-in on a device), shown once. Past [`MAX_DEVICES`], the key unused
    /// the longest goes, and the play keys made with it.
    pub fn add_device(&self, name: &str, label: &str, now: u64) -> Result<String, RegistryError> {
        let key = names::key(name);
        let (id, secret, device_key) = new_key();
        let label: String = clean_text(label, 40).replace('\n', " ");
        let label = if label.is_empty() { "Device".to_string() } else { label };
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if tx.query_row("SELECT COUNT(*) FROM profiles WHERE key = ?1", [&key], |r| r.get::<_, i64>(0))? == 0 {
            return Err(RegistryError::NotFound);
        }
        tx.execute(
            "DELETE FROM device_keys WHERE key = ?1 AND id IN
                 (SELECT id FROM device_keys WHERE key = ?1 ORDER BY last_seen DESC, created DESC LIMIT -1 OFFSET ?2)",
            params![key, (MAX_DEVICES - 1) as i64],
        )?;
        tx.execute(
            "INSERT INTO device_keys (key, id, hash, label, created, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![key, id, sha_hex(&secret), label, now as i64],
        )?;
        Self::drop_orphans(&tx, &key)?;
        tx.commit()?;
        Ok(device_key)
    }

    /// The play keys whose device is gone go too.
    fn drop_orphans(db: &Connection, key: &str) -> Result<usize, RegistryError> {
        Ok(db.execute(
            "DELETE FROM play_keys WHERE key = ?1 AND device <> '' AND device NOT IN (SELECT id FROM device_keys WHERE key = ?1)",
            [key],
        )?)
    }

    /// A new key that plays `game` (`None`: every game) as `name` and does nothing to the account: what a launcher gives
    /// a game, or all of them, instead of the player's own key. It has the form of a device key, so every game that takes one takes it. It belongs to
    /// the device whose sign-in (`cred`) asked, and ends with that: with the device's key, or, for a device signed in
    /// with the PIN, when the PIN changes.
    ///
    /// The play key that a player gave a launcher on the network's site ([`Self::add_app_key`]) makes them too, for one game
    /// each: they are that launcher's as well, and end with its key; one for a game takes the place of the one before. Any
    /// other play key makes none (`PlayKey`).
    /// `NotFound`: that sign-in is over. Answers the key's id and the key, shown once.
    pub fn add_play_key(&self, name: &str, cred: &str, game: Option<&str>, now: u64) -> Result<(String, String), RegistryError> {
        let key = names::key(name);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if Self::cred_row(&tx, &key, cred).is_none() {
            return Err(RegistryError::NotFound);
        }
        let (mut app, mut label, mut parent) = (String::new(), String::new(), "");
        if let Some(id) = Self::play_key_of_cred(cred) {
            let of: Option<(String, String)> =
                tx.query_row("SELECT app, label FROM play_keys WHERE key = ?1 AND id = ?2 AND app <> ''", params![key, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (Some(of), Some(_), None) = (of, game, Self::game_of_cred(cred)) else { return Err(RegistryError::PlayKey) };
            ((app, label), parent) = (of, id);
        }
        let made = Self::insert_play_key(&tx, &key, game, Self::device_of_cred(cred).unwrap_or(""), parent, (&app, &label), now)?;
        tx.commit()?;
        Ok(made)
    }

    /// A play key that `name` themselves gives an app, on the network's site ([`crate::apps`]): for `game`, or for every
    /// game (`None`: a launcher). It belongs to no device, so it ends when its player ends it, or with a new PIN.
    pub fn add_app_key(&self, name: &str, app: &str, game: Option<&str>, label: &str, now: u64) -> Result<(String, String), RegistryError> {
        let key = names::key(name);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if tx.query_row("SELECT COUNT(*) FROM profiles WHERE key = ?1", [&key], |r| r.get::<_, i64>(0))? == 0 {
            return Err(RegistryError::NotFound);
        }
        let label = clean_text(label, 40).replace('\n', " ");
        let made = Self::insert_play_key(&tx, &key, game, "", "", (app, &label), now)?;
        tx.commit()?;
        Ok(made)
    }

    /// The app that the player gave the play key behind `cred` to; `None`: none did.
    pub fn app_of_cred(&self, name: &str, cred: &str) -> Option<String> {
        let id = Self::play_key_of_cred(cred)?;
        let db = self.db.lock().unwrap();
        db.query_row("SELECT app FROM play_keys WHERE key = ?1 AND id = ?2 AND app <> ''", params![names::key(name), id], |r| r.get(0)).optional().ok().flatten()
    }

    fn insert_play_key(tx: &Connection, key: &str, game: Option<&str>, device: &str, parent: &str, (app, label): (&str, &str), now: u64) -> Result<(String, String), RegistryError> {
        let game = game.unwrap_or(EVERY_GAME);
        let (id, secret, play_key) = new_key();
        // Room is made among the player's own, or among those of the same launcher: none pushes out another's.
        let per_game = if parent.is_empty() { MAX_PLAY_KEYS_PER_GAME } else { 1 };
        for (same, keep) in [("game = ?3", per_game), ("?3 = ?3", MAX_PLAY_KEYS)] {
            tx.execute(
                &format!(
                    "DELETE FROM play_keys WHERE key = ?1 AND id IN
                         (SELECT id FROM play_keys WHERE key = ?1 AND parent = ?4 AND {same} ORDER BY last_seen DESC, created DESC LIMIT -1 OFFSET ?2)"
                ),
                params![key, (keep - 1) as i64, game, parent],
            )?;
        }
        tx.execute(
            "INSERT INTO play_keys (key, id, hash, game, device, app, label, created, last_seen, parent) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
            params![key, id, sha_hex(&secret), game, device, app, label, now as i64, parent],
        )?;
        Ok((id, play_key))
    }

    /// The play keys of `name`, the latest used first.
    pub fn play_keys(&self, name: &str) -> Vec<PlayKey> {
        let db = self.db.lock().unwrap();
        let Ok(mut st) = db.prepare("SELECT id, game, device, created, last_seen, app, label, parent FROM play_keys WHERE key = ?1 ORDER BY last_seen DESC, created DESC, id") else {
            return vec![];
        };
        st.query_map([names::key(name)], |r| {
            Ok(PlayKey {
                id: r.get(0)?,
                game: Some(r.get::<_, String>(1)?).filter(|g| g != EVERY_GAME),
                device: Some(r.get::<_, String>(2)?).filter(|d| !d.is_empty()),
                app: Some(r.get::<_, String>(5)?).filter(|a| !a.is_empty()),
                label: r.get(6)?,
                parent: Some(r.get::<_, String>(7)?).filter(|p| !p.is_empty()),
                created: r.get::<_, i64>(3)? as u64,
                last_seen: r.get::<_, i64>(4)? as u64,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// A play key of `name` ends, and those that it made, for whoever signed in with `cred`: a play key ends itself and those
    /// that it made, no other (`PlayKey`). `NotFound`: no such key.
    pub fn end_play_key(&self, name: &str, cred: &str, id: &str) -> Result<(), RegistryError> {
        let own = Self::play_key_of_cred(cred);
        match self.play_keys(name).iter().find(|k| k.id == id) {
            None => Err(RegistryError::NotFound),
            Some(k) if own.is_some_and(|own| own != id && k.parent.as_deref() != Some(own)) => Err(RegistryError::PlayKey),
            Some(_) => self.remove_play_key(name, id),
        }
    }

    /// A play key of `name` ends, and those that it made. `NotFound`: no such key.
    pub fn remove_play_key(&self, name: &str, id: &str) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        match db.execute("DELETE FROM play_keys WHERE key = ?1 AND id = ?2", params![names::key(name), id])? {
            0 => Err(RegistryError::NotFound),
            _ => Ok(()),
        }
    }
    /// The devices that signed `name` in with Discord, the latest used first.
    pub fn devices(&self, name: &str) -> Vec<Device> {
        let db = self.db.lock().unwrap();
        let Ok(mut st) = db.prepare("SELECT id, label, created, last_seen FROM device_keys WHERE key = ?1 ORDER BY last_seen DESC, created DESC") else {
            return vec![];
        };
        st.query_map([names::key(name)], |r| {
            Ok(Device { id: r.get(0)?, label: r.get(1)?, created: r.get::<_, i64>(2)? as u64, last_seen: r.get::<_, i64>(3)? as u64 })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// A device of `name` signs out for good: its key no longer signs in, nor do the play keys made with it.
    /// `NotFound`: no such device.
    pub fn remove_device(&self, name: &str, id: &str) -> Result<(), RegistryError> {
        let key = names::key(name);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if tx.execute("DELETE FROM device_keys WHERE key = ?1 AND id = ?2", params![key, id])? == 0 {
            return Err(RegistryError::NotFound);
        }
        Self::drop_orphans(&tx, &key)?;
        tx.commit()?;
        Ok(())
    }

    /// Every device and every game of `name` signs out for good: how many there were. What still signs in is the PIN.
    pub fn remove_all_devices(&self, name: &str) -> Result<usize, RegistryError> {
        let key = names::key(name);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        // A launcher counts once, whatever it made for its games.
        tx.execute("DELETE FROM play_keys WHERE key = ?1 AND parent <> ''", [&key])?;
        let n = tx.execute("DELETE FROM device_keys WHERE key = ?1", [&key])? + tx.execute("DELETE FROM play_keys WHERE key = ?1", [&key])?;
        tx.commit()?;
        Ok(n)
    }
    /// The device id a sign-in bound to `cred` came from (`None`: the PIN, or a play key).
    pub fn device_of_cred(cred: &str) -> Option<&str> {
        cred.strip_prefix("device:").and_then(|r| r.split(':').next())
    }

    /// The id of the play key a sign-in bound to `cred` came from (`None`: the PIN, or a device key).
    pub fn play_key_of_cred(cred: &str) -> Option<&str> {
        cred.strip_prefix("play:").and_then(|r| r.split(':').nth(1))
    }

    /// Whether a sign-in bound to `cred` came from a play key; else it is the player's own, by PIN or device key.
    pub fn plays_only(cred: &str) -> bool {
        cred.starts_with("play:")
    }

    /// Whether a sign-in bound to `cred` may end a friendship: the player's own, and a launcher's that they signed in to on the
    /// network's site. A game's may not, or any mod could empty somebody's list for good.
    pub fn ends_friendships(&self, name: &str, cred: &str) -> bool {
        !Self::plays_only(cred) || (Self::game_of_cred(cred).is_none() && self.app_of_cred(name, cred).is_some())
    }

    /// The one game a sign-in bound to `cred` plays (`None`: every game).
    pub fn game_of_cred(cred: &str) -> Option<&str> {
        cred.strip_prefix("play:").and_then(|r| r.split(':').next()).filter(|g| *g != EVERY_GAME)
    }

    /// Admin: a new PIN for an existing name. The play keys made by the old one end with it.
    pub fn reset_pin(&self, name: &str) -> Result<String, RegistryError> {
        if Self::row(&self.db.lock().unwrap(), &names::key(name))?.is_none() {
            return Err(RegistryError::NotFound);
        }
        let pin = new_pin();
        let hash = hash_pin(&pin);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if tx.execute("UPDATE profiles SET pin_hash = ?2 WHERE key = ?1", params![names::key(name), hash])? == 0 {
            return Err(RegistryError::NotFound);
        }
        tx.execute("DELETE FROM play_keys WHERE key = ?1 AND device = ''", [names::key(name)])?;
        tx.commit()?;
        Ok(pin)
    }

    /// `name` agreed to the rules of version `version` (the SHA-256 of their text) at `now` (seconds).
    pub fn set_rules(&self, name: &str, version: &str, now: u64) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        match db.execute("UPDATE profiles SET rules_version = ?2, rules_at = ?3 WHERE key = ?1", params![names::key(name), version, now as i64])? {
            0 => Err(RegistryError::NotFound),
            _ => Ok(()),
        }
    }

    /// The version of the rules `name` agreed to, and when. `None`: never (or no such profile).
    pub fn rules_of(&self, name: &str) -> Option<(String, u64)> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT rules_version, rules_at FROM profiles WHERE key = ?1 AND rules_version IS NOT NULL", [names::key(name)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })
        .optional()
        .ok()
        .flatten()
    }

    /// The Discord account a gamertag is tied to, and its picture. `None`: not tied.
    pub fn face_of(&self, name: &str) -> Option<Face> {
        self.face_where("key = ?1", &names::key(name))
    }

    /// The same by the picture's name, while the gamertag that has it stands.
    pub fn face_of_picture(&self, picture: &str) -> Option<Face> {
        let face = self.face_where("picture = ?1 AND NOT EXISTS (SELECT 1 FROM bans WHERE kind = 'name' AND value = profiles.key)", picture)?;
        (!self.banned_discord(&face.discord)).then_some(face)
    }

    fn face_where(&self, which: &str, is: &str) -> Option<Face> {
        let db = self.db.lock().unwrap();
        db.query_row(&format!("SELECT discord_id, discord_avatar, picture FROM profiles WHERE discord_id IS NOT NULL AND {which}"), [is], |r| {
            Ok(Face { discord: r.get(0)?, avatar: r.get(1)?, picture: r.get(2)? })
        })
        .optional()
        .ok()
        .flatten()
    }

    pub fn discord_of(&self, name: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT discord_id FROM profiles WHERE key = ?1", [names::key(name)], |r| r.get(0)).optional().ok().flatten().flatten()
    }

    /// Who sees `name`'s friends list: one of [`FRIENDS_VISIBILITY`] ("members" for no such profile).
    pub fn friends_visible(&self, name: &str) -> String {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT friends_visible FROM profiles WHERE key = ?1", [names::key(name)], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|v| FRIENDS_VISIBILITY.contains(&v.as_str()))
            .unwrap_or_else(|| "members".to_string())
    }

    /// Set who sees `name`'s friends list. `Invalid` for a value not in [`FRIENDS_VISIBILITY`].
    pub fn set_friends_visible(&self, name: &str, visible: &str) -> Result<(), RegistryError> {
        if !FRIENDS_VISIBILITY.contains(&visible) {
            return Err(RegistryError::Invalid(format!("friendsVisibility is one of {}", FRIENDS_VISIBILITY.join(", "))));
        }
        let db = self.db.lock().unwrap();
        match db.execute("UPDATE profiles SET friends_visible = ?2 WHERE key = ?1", params![names::key(name), visible])? {
            0 => Err(RegistryError::NotFound),
            _ => Ok(()),
        }
    }

    /// A gamertag as registered (its spelling), whatever case it is asked in. `None`: no such profile.
    pub fn spelling(&self, name: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT name FROM profiles WHERE key = ?1", [names::key(name)], |r| r.get(0)).optional().ok().flatten()
    }

    /// The gamertag of a Discord account, as registered.
    pub fn name_of_discord(&self, discord: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT name FROM profiles WHERE discord_id = ?1", [discord], |r| r.get(0)).optional().ok().flatten()
    }

    /// Tie a gamertag registered before `[discord]` to the Discord account of whoever proves it is theirs with its PIN.
    /// Returns the registered spelling. The gamertag counts as used.
    pub fn link_discord(&self, name: &str, pin: &str, discord: &str, now: u64) -> Result<String, RegistryError> {
        let row = match self.link_check(name, discord, now)? {
            Linkable::Already(name) => return Ok(name),
            Linkable::Row(row) => row,
        };
        if !valid_pin(pin) || !pin_ok(pin, &row.pin_hash) {
            return Err(RegistryError::WrongPin);
        }
        self.tie(name, &row.name, &row.pin_hash, discord, now)
    }

    /// [`Self::link_discord`] for a sign-in that proved the PIN earlier (Link Discord in the game, through the
    /// browser): `pin_hash` is what [`Self::pin_hash`] said then. Refused with `NotFound` when the PIN changed since.
    pub fn link_discord_proven(&self, name: &str, pin_hash: &str, discord: &str, now: u64) -> Result<String, RegistryError> {
        let row = match self.link_check(name, discord, now)? {
            Linkable::Already(name) => return Ok(name),
            Linkable::Row(row) => row,
        };
        if row.pin_hash != pin_hash {
            return Err(RegistryError::NotFound);
        }
        self.tie(name, &row.name, &row.pin_hash, discord, now)
    }

    /// Whether `name` may be tied to `discord`: the same tie already, or its row.
    fn link_check(&self, name: &str, discord: &str, now: u64) -> Result<Linkable, RegistryError> {
        if self.banned_name(name) || self.banned_discord(discord) {
            return Err(RegistryError::Banned);
        }
        let row = self.live(name, now)?.ok_or(RegistryError::NotFound)?;
        // Before the PIN: a tied gamertag can't be tied again, so /link never tells whether a PIN is right for one.
        match (self.discord_of(name), self.name_of_discord(discord)) {
            (Some(d), _) if d == discord => Ok(Linkable::Already(row.name)),
            (Some(_), _) => Err(RegistryError::Discord("GAMERTAG_HAS_DISCORD", format!("{} belongs to another Discord account", row.name))),
            (None, Some(has)) => Err(discord_has(&has)),
            (None, None) => Ok(Linkable::Row(row)),
        }
    }

    fn tie(&self, name: &str, spelling: &str, pin_hash: &str, discord: &str, now: u64) -> Result<String, RegistryError> {
        let db = self.db.lock().unwrap();
        // Only the row whose PIN was checked, and only if nobody tied it since.
        match db.execute(
            "UPDATE profiles SET discord_id = ?3, discord_ever = ?3, last_seen = ?4, untied_since = NULL, discord_avatar = NULL
             WHERE key = ?1 AND pin_hash = ?2 AND discord_id IS NULL",
            params![names::key(name), pin_hash, discord, now as i64],
        ) {
            Ok(0) => Err(RegistryError::NotFound),
            Ok(_) => Ok(spelling.to_string()),
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => Err(discord_has("another gamertag")),
            Err(e) => Err(e.into()),
        }
    }

    /// Admin: untie a gamertag from its Discord account (that account may then tie another).
    pub fn unlink_discord(&self, name: &str, now: u64) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        match db.execute(
            "UPDATE profiles SET discord_id = NULL, untied_since = ?2, discord_avatar = NULL WHERE key = ?1 AND discord_id IS NOT NULL",
            params![names::key(name), now as i64],
        )? {
            0 => Err(RegistryError::NotFound),
            _ => Ok(()),
        }
    }

    /// Untie whatever gamertag a Discord account has (it left the Discord server, lost its role, or asked): that
    /// gamertag's spelling. `NotFound`: it had none.
    pub fn unlink_discord_id(&self, discord: &str, now: u64) -> Result<String, RegistryError> {
        let db = self.db.lock().unwrap();
        let name: Option<String> = db.query_row("SELECT name FROM profiles WHERE discord_id = ?1", [discord], |r| r.get(0)).optional()?;
        let name = name.ok_or(RegistryError::NotFound)?;
        db.execute(
            "UPDATE profiles SET discord_id = NULL, untied_since = ?2, discord_avatar = NULL WHERE discord_id = ?1",
            params![discord, now as i64],
        )?;
        Ok(name)
    }

    /// The bot's word on Discord accounts' avatars, (Discord id, avatar or `None`): kept for the gamertags tied to them,
    /// ignored for accounts with none. How many gamertags' avatars changed.
    pub fn set_discord_avatars(&self, avatars: &[(String, Option<String>)]) -> Result<usize, RegistryError> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let mut changed = 0;
        {
            let mut st = tx.prepare(
                "UPDATE profiles SET discord_avatar = ?2 WHERE discord_id = ?1 AND discord_avatar IS NOT ?2",
            )?;
            for (id, avatar) in avatars {
                changed += st.execute(params![id, avatar])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// The account tied to a Discord account, deleted at that account's request (the bot): put away as an owner delete
    /// does. `name` must be its gamertag (`NotFound` otherwise).
    pub fn delete_discord(&self, discord: &str, name: &str, now: u64) -> Result<String, RegistryError> {
        let db = self.db.lock().unwrap();
        let key = names::key(name);
        let spelling: Option<String> = db
            .query_row("SELECT name FROM profiles WHERE key = ?1 AND discord_id = ?2", params![key, discord], |r| r.get(0))
            .optional()?;
        let spelling = spelling.ok_or(RegistryError::NotFound)?;
        Self::retire(&db, &key, now, "deleted")?;
        Ok(spelling)
    }

    /// The gamertags no Discord account has had for `after_secs` (`[discord] delete_untied_after_hours`), but for
    /// reserved names and [`STAYS`]: one never tied is erased (its name free, the reports it filed gone); one that was tied (its
    /// player left the Discord server or lost the role) is put away like a deleted account, so leaving is no way out of a record.
    /// Returns their spellings. A name ban stays (its own table), so a banned name is still refused.
    pub fn sweep_untied(&self, now: u64, after_secs: u64) -> Vec<String> {
        if after_secs == 0 {
            return Vec::new();
        }
        let cutoff = now.saturating_sub(after_secs) as i64;
        let db = self.db.lock().unwrap();
        let rows: Vec<(String, String, i64, bool)> = db
            .prepare(
                &format!(
                    "SELECT key, name, created, discord_ever IS NOT NULL FROM profiles
                     WHERE discord_id IS NULL AND untied_since IS NOT NULL AND untied_since < ?1 AND NOT {STAYS}"
                ),
            )
            .and_then(|mut st| st.query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
            .unwrap_or_default();
        let mut gone = Vec::new();
        for (key, name, created, was_tied) in rows.into_iter().filter(|(k, ..)| !self.reserved.contains(k)) {
            let done = if was_tied {
                Self::retire(&db, &key, now, "untied").unwrap_or(false)
            } else {
                let n = db
                    .execute("DELETE FROM profiles WHERE key = ?1 AND discord_id IS NULL AND untied_since < ?2", params![key, cutoff])
                    .unwrap_or(0);
                if n > 0 {
                    let _ = db.execute("DELETE FROM reports WHERE reporter = ?1 AND reporter_created = ?2", params![key, created]);
                }
                n > 0
            };
            if done {
                gone.push(name);
            }
        }
        gone
    }

    /// How many gamertags have no Discord account (made or untied, not tied since).
    pub fn untied_count(&self) -> usize {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM profiles WHERE discord_id IS NULL", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize
    }

    /// Every Discord account tied to a gamertag (the bot unties those no longer in the server).
    pub fn linked_discord_ids(&self) -> Result<Vec<String>, RegistryError> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare("SELECT discord_id FROM profiles WHERE discord_id IS NOT NULL ORDER BY discord_id")?;
        let ids = st.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Admin: free a name (and drop the reports it filed, as an owner delete does).
    pub fn release(&self, name: &str) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        let key = names::key(name);
        let created: Option<i64> = db.query_row("SELECT created FROM profiles WHERE key = ?1", [&key], |r| r.get(0)).optional()?;
        match db.execute("DELETE FROM profiles WHERE key = ?1", [&key])? {
            0 => Err(RegistryError::NotFound),
            _ => {
                db.execute("DELETE FROM reports WHERE reporter = ?1 AND reporter_created = ?2", params![key, created])?;
                Ok(())
            }
        }
    }

    /// Put away the profiles unused past the expiry ([`Self::retire`], "inactive": the name free at once). Returns how
    /// many.
    pub fn sweep(&self, now: u64) -> usize {
        if self.expire_secs == 0 {
            return 0;
        }
        let cutoff = now.saturating_sub(self.expire_secs) as i64;
        let db = self.db.lock().unwrap();
        let keys: Vec<String> = db
            .prepare(&format!("SELECT key FROM profiles WHERE last_seen < ?1 AND NOT {STAYS}"))
            .and_then(|mut st| st.query_map([cutoff], |r| r.get(0))?.collect())
            .unwrap_or_default();
        keys.iter().filter(|k| !self.reserved.contains(k)).filter(|k| Self::retire(&db, k, now, "inactive").unwrap_or(false)).count()
    }

    /// The owner renames their gamertag, once per [`RENAME_EVERY`] (`RenameTooSoon` with when the next is allowed).
    /// Everything moves with the account (friends, devices, the reports it filed or that name it); the old name stays in
    /// its history and is held from others for [`NAME_HOLD`]. A change of case only is a rename too. Returns the new
    /// spelling and when the next rename is allowed.
    pub fn rename(&self, name: &str, new: &str, now: u64) -> Result<(String, u64), RegistryError> {
        names::validate(new).map_err(|e| RegistryError::Invalid(e.to_string()))?;
        if self.banned_name(name) || self.banned_name(new) {
            return Err(RegistryError::Banned);
        }
        let (old, newk) = (names::key(name), names::key(new));
        if self.is_reserved(new) && newk != old {
            return Err(RegistryError::Reserved);
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let row: Option<(String, String, i64, Option<i64>)> = tx
            .query_row("SELECT uid, name, created, renamed_at FROM profiles WHERE key = ?1", [&old], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        let (uid, spelling, created, renamed_at) = row.ok_or(RegistryError::NotFound)?;
        if spelling == new {
            return Err(RegistryError::Invalid("that is already your gamertag".into()));
        }
        if let Some(at) = renamed_at {
            let next = at as u64 + RENAME_EVERY;
            if now < next {
                return Err(RegistryError::RenameTooSoon(next));
            }
        }
        if newk != old {
            // An expired profile on the new name is put away first, as a registration would.
            self.retire_expired(&tx, &newk, now)?;
            let taken: bool = tx.query_row("SELECT COUNT(*) FROM profiles WHERE key = ?1", [&newk], |r| r.get::<_, i64>(0))? > 0;
            if taken || Self::holder(&tx, &newk, now).is_some_and(|h| h != uid) {
                return Err(RegistryError::Taken);
            }
        }
        // The children's keys move after the profile's, checked at the commit.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        tx.execute("UPDATE profiles SET key = ?2, name = ?3, renamed_at = ?4 WHERE key = ?1", params![old, newk, new, now as i64])?;
        if newk != old {
            tx.execute("UPDATE friendships SET requester = ?2 WHERE requester = ?1", params![old, newk])?;
            tx.execute("UPDATE friendships SET addressee = ?2 WHERE addressee = ?1", params![old, newk])?;
            tx.execute("UPDATE device_keys SET key = ?2 WHERE key = ?1", params![old, newk])?;
            tx.execute("UPDATE reports SET reporter = ?2 WHERE reporter = ?1 AND reporter_created = ?3", params![old, newk, created])?;
            tx.execute("UPDATE reports SET reported = ?2 WHERE reported = ?1 AND reported_created = ?3", params![old, newk, created])?;
        }
        tx.execute("INSERT INTO name_history (uid, key, name, until, why) VALUES (?1, ?2, ?3, ?4, 'renamed')", params![uid, old, spelling, now as i64])?;
        tx.commit()?;
        Ok((new.to_string(), now + RENAME_EVERY))
    }

    /// When `name` may next be renamed (seconds); `None`: now (or no such profile).
    pub fn next_rename_at(&self, name: &str, now: u64) -> Option<u64> {
        let db = self.db.lock().unwrap();
        let at: Option<i64> =
            db.query_row("SELECT renamed_at FROM profiles WHERE key = ?1", [names::key(name)], |r| r.get(0)).optional().ok().flatten().flatten();
        at.map(|a| a as u64 + RENAME_EVERY).filter(|n| *n > now)
    }

    /// Moderation: the account id behind a name (live or given up), every name it gave up, oldest first, with when and
    /// why; and whether the account is put away now (`Some(why)`).
    pub fn account_history(&self, name: &str) -> Option<AccountHistory> {
        let db = self.db.lock().unwrap();
        let key = names::key(name);
        let uid: String = db
            .query_row("SELECT uid FROM profiles WHERE key = ?1", [&key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .or_else(|| db.query_row("SELECT uid FROM name_history WHERE key = ?1 ORDER BY until DESC LIMIT 1", [&key], |r| r.get(0)).optional().ok().flatten())?;
        let names: Vec<(String, u64, String)> = db
            .prepare("SELECT name, until, why FROM name_history WHERE uid = ?1 ORDER BY until")
            .and_then(|mut st| st.query_map([&uid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)))?.collect())
            .unwrap_or_default();
        let away: Option<String> = db.query_row("SELECT why FROM deleted_accounts WHERE uid = ?1", [&uid], |r| r.get(0)).optional().ok().flatten();
        Some((uid, names, away))
    }

    pub fn count(&self) -> usize {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM profiles", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize
    }

    pub fn list(&self) -> Vec<(String, u64, u64, bool)> {
        let db = self.db.lock().unwrap();
        let rows: Vec<(String, u64, u64)> = db
            .prepare("SELECT name, created, last_seen FROM profiles ORDER BY key")
            .and_then(|mut st| {
                st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64)))?.collect()
            })
            .unwrap_or_default();
        rows.into_iter().map(|(n, c, l)| (n.clone(), c, l, self.is_reserved(&n))).collect()
    }
}

impl Registry {
    /// The display name of a live profile, with the lock held.
    fn live_name(&self, db: &Connection, key: &str, now: u64) -> Result<Option<String>, RegistryError> {
        Ok(Self::row(db, key)?.filter(|r| !self.expired_at(key, r, now)).map(|r| r.name))
    }

    fn count_where(db: &Connection, sql: &str, key: &str) -> Result<usize, RegistryError> {
        Ok(db.query_row(sql, [key], |r| r.get::<_, i64>(0))? as usize)
    }

    fn accepted_count(db: &Connection, key: &str) -> Result<usize, RegistryError> {
        Self::count_where(
            db,
            "SELECT COUNT(*) FROM friendships WHERE status = 'accepted' AND (requester = ?1 OR addressee = ?1)",
            key,
        )
    }

    /// `me` asks `other` to be friends. If `other` already asked `me`, that
    /// request is accepted instead. Returns the other's display name too.
    pub fn request_friend(&self, me: &str, other: &str, now: u64) -> Result<(Requested, String), RegistryError> {
        let (mk, ok) = (names::key(me), names::key(other));
        if mk == ok {
            return Err(friend_err("FRIEND_SELF", "that's your own gamertag"));
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        self.live_name(&tx, &mk, now)?.ok_or(RegistryError::NotFound)?;
        let other_name = self
            .live_name(&tx, &ok, now)?
            .ok_or_else(|| friend_err("FRIEND_UNKNOWN", format!("no player has the gamertag {other}")))?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT requester, status FROM friendships
                 WHERE (requester = ?1 AND addressee = ?2) OR (requester = ?2 AND addressee = ?1)",
                params![mk, ok],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let outcome = match existing {
            Some((_, status)) if status == "accepted" => {
                return Err(friend_err("FRIEND_EXISTS", format!("you and {other_name} are friends already")))
            }
            Some((requester, _)) if requester == mk => {
                return Err(friend_err("FRIEND_PENDING", format!("you asked {other_name} already")))
            }
            Some(_) => {
                // They asked first: accept.
                if Self::accepted_count(&tx, &mk)? >= MAX_FRIENDS || Self::accepted_count(&tx, &ok)? >= MAX_FRIENDS {
                    return Err(friend_err("FRIEND_LIMIT", format!("at most {MAX_FRIENDS} friends")));
                }
                tx.execute(
                    "UPDATE friendships SET status = 'accepted', updated = ?3 WHERE requester = ?2 AND addressee = ?1",
                    params![mk, ok, now as i64],
                )?;
                Requested::Accepted
            }
            None => {
                if Self::accepted_count(&tx, &mk)? >= MAX_FRIENDS {
                    return Err(friend_err("FRIEND_LIMIT", format!("at most {MAX_FRIENDS} friends")));
                }
                let out = Self::count_where(
                    &tx,
                    "SELECT COUNT(*) FROM friendships WHERE status = 'pending' AND requester = ?1",
                    &mk,
                )?;
                if out >= MAX_OUTGOING {
                    return Err(friend_err("FRIEND_LIMIT", format!("at most {MAX_OUTGOING} requests waiting")));
                }
                tx.execute(
                    "INSERT INTO friendships (requester, addressee, status, created, updated) VALUES (?1, ?2, 'pending', ?3, ?3)",
                    params![mk, ok, now as i64],
                )?;
                Requested::Pending
            }
        };
        tx.commit()?;
        Ok((outcome, other_name))
    }

    /// `me` accepts the request `other` sent.
    pub fn accept_friend(&self, me: &str, other: &str, now: u64) -> Result<(), RegistryError> {
        let (mk, ok) = (names::key(me), names::key(other));
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if Self::accepted_count(&tx, &mk)? >= MAX_FRIENDS || Self::accepted_count(&tx, &ok)? >= MAX_FRIENDS {
            return Err(friend_err("FRIEND_LIMIT", format!("at most {MAX_FRIENDS} friends")));
        }
        let n = tx.execute(
            "UPDATE friendships SET status = 'accepted', updated = ?3
             WHERE requester = ?2 AND addressee = ?1 AND status = 'pending'",
            params![mk, ok, now as i64],
        )?;
        if n == 0 {
            return Err(friend_err("REQUEST_NOT_FOUND", format!("no request from {other}")));
        }
        tx.commit()?;
        Ok(())
    }

    /// Reject a request from `other`, cancel one to `other`, or end a
    /// friendship: whatever links the two goes.
    pub fn remove_friend(&self, me: &str, other: &str) -> Result<(), RegistryError> {
        self.unlink_friend(me, other, true)
    }

    /// Reject a request from `other` or cancel one to `other`. `PlayKey`: the two are friends, and stay so.
    pub fn drop_request(&self, me: &str, other: &str) -> Result<(), RegistryError> {
        self.unlink_friend(me, other, false)
    }

    fn unlink_friend(&self, me: &str, other: &str, friends_too: bool) -> Result<(), RegistryError> {
        const THE_TWO: &str = "((requester = ?1 AND addressee = ?2) OR (requester = ?2 AND addressee = ?1))";
        let (mk, ok) = (names::key(me), names::key(other));
        let db = self.db.lock().unwrap();
        let n = db.execute(&format!("DELETE FROM friendships WHERE {THE_TWO} AND (?3 OR status = 'pending')"), params![mk, ok, friends_too])?;
        if n > 0 {
            return Ok(());
        }
        // What is left between them, if anything, is a friendship that this caller doesn't end.
        if db.query_row(&format!("SELECT COUNT(*) FROM friendships WHERE {THE_TWO}"), params![mk, ok], |r| r.get::<_, i64>(0))? > 0 {
            return Err(RegistryError::PlayKey);
        }
        Err(friend_err("REQUEST_NOT_FOUND", format!("{other} isn't on your friends list")))
    }

    /// `me`'s friends, incoming and outgoing requests, alphabetical.
    pub fn friend_lists(&self, me: &str) -> Result<FriendLists, RegistryError> {
        let mk = names::key(me);
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT p.name, f.status, f.requester = ?1, f.created, p.discord_id, p.discord_avatar, p.picture
             FROM friendships f JOIN profiles p
               ON p.key = CASE WHEN f.requester = ?1 THEN f.addressee ELSE f.requester END
             WHERE f.requester = ?1 OR f.addressee = ?1
             ORDER BY p.key",
        )?;
        let rows = st.query_map([&mk], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, i64>(3)? as u64,
                match r.get(4)? {
                    Some(discord) => Some(Face { discord, avatar: r.get(5)?, picture: r.get(6)? }),
                    None => None,
                },
            ))
        })?;
        let mut out = FriendLists::default();
        for row in rows {
            let (name, status, mine, since, face) = row?;
            match (status.as_str(), mine) {
                ("accepted", _) => {
                    if let Some(face) = face {
                        out.discord.insert(name.clone(), face);
                    }
                    out.friends.push(name)
                }
                (_, true) => out.outgoing.push((name, since)),
                (_, false) => out.incoming.push((name, since)),
            }
        }
        Ok(out)
    }

    /// Accepted friendships among `names` (keys), as (key, friend display
    /// name) pairs in both directions: one query for a whole roster call.
    pub fn friends_among(&self, keys: &[String]) -> Result<Vec<(String, String)>, RegistryError> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let marks = vec!["?"; keys.len()].join(",");
        let sql = format!(
            "SELECT f.requester, f.addressee, pr.name, pa.name FROM friendships f
             JOIN profiles pr ON pr.key = f.requester JOIN profiles pa ON pa.key = f.addressee
             WHERE f.status = 'accepted' AND (f.requester IN ({marks}) OR f.addressee IN ({marks}))"
        );
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> = keys.iter().chain(keys.iter()).map(|k| k as &dyn rusqlite::ToSql).collect();
        let rows = st.query_map(params.as_slice(), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })?;
        let mut out = vec![];
        for row in rows {
            let (rk, ak, rn, an) = row?;
            out.push((rk, an));
            out.push((ak, rn));
        }
        out.retain(|(k, _)| keys.contains(k));
        Ok(out)
    }

    /// The privacy policy version this profile accepted and when (seconds), if it did.
    pub fn privacy(&self, name: &str) -> Option<(String, u64)> {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT privacy_version, privacy_at FROM profiles WHERE key = ?1 AND privacy_version IS NOT NULL",
            [names::key(name)],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u64)),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Record consent to `version` at `now`, or (`None`) withdraw it.
    pub fn set_privacy(&self, name: &str, version: Option<&str>, now: u64) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "UPDATE profiles SET privacy_version = ?2, privacy_at = ?3 WHERE key = ?1",
            params![names::key(name), version, version.map(|_| now as i64)],
        )?;
        if n == 0 {
            return Err(RegistryError::NotFound);
        }
        Ok(())
    }

    /// The account id of `name`'s current profile.
    pub fn uid(&self, name: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT uid FROM profiles WHERE key = ?1", [names::key(name)], |r| r.get(0)).optional().ok().flatten()
    }

    /// The name key of the account `uid`'s profile. `None`: no such account (any more: deleted, expired, released).
    pub fn key_of_uid(&self, uid: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT key FROM profiles WHERE uid = ?1", [uid], |r| r.get(0)).optional().ok().flatten()
    }

    /// The account id of `name` while the sign-in bound to `cred` (its PIN hash, or a device key) holds: the profile
    /// that signed in, not a later owner of the name.
    pub fn uid_signed_in(&self, name: &str, cred: &str) -> Option<String> {
        let db = self.db.lock().unwrap();
        Self::cred_row(&db, &names::key(name), cred).map(|(_, uid)| uid)
    }

    /// The accepted friends of the account `uid`, as (name, uid), alphabetical. `None`: no such account (any more).
    pub fn friends_of_uid(&self, uid: &str) -> Result<Option<Vec<(String, String)>>, RegistryError> {
        let db = self.db.lock().unwrap();
        let Some(key) = db.query_row("SELECT key FROM profiles WHERE uid = ?1", [uid], |r| r.get::<_, String>(0)).optional()? else {
            return Ok(None);
        };
        let mut st = db.prepare(
            "SELECT p.name, p.uid FROM friendships f JOIN profiles p
               ON p.key = CASE WHEN f.requester = ?1 THEN f.addressee ELSE f.requester END
             WHERE f.status = 'accepted' AND (f.requester = ?1 OR f.addressee = ?1) ORDER BY p.key",
        )?;
        let rows = st.query_map([&key], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(Some(rows.collect::<Result<_, _>>()?))
    }

    /// Which of the accounts `among` are friends of the account `uid`. `None`: no such account (any more).
    pub fn which_are_friends(&self, uid: &str, among: &[String]) -> Result<Option<Vec<String>>, RegistryError> {
        let Some(friends) = self.friends_of_uid(uid)? else { return Ok(None) };
        let friends: std::collections::HashSet<String> = friends.into_iter().map(|(_, uid)| uid).collect();
        Ok(Some(among.iter().filter(|u| friends.contains(*u)).cloned().collect()))
    }

    /// Which of these account ids no account has (any more: deleted, expired, released).
    pub fn which_are_gone(&self, uids: &[String]) -> Result<Vec<String>, RegistryError> {
        let db = self.db.lock().unwrap();
        let mut there = db.prepare("SELECT 1 FROM profiles WHERE uid = ?1")?;
        let mut gone = Vec::new();
        for uid in uids {
            if !there.exists([uid])? {
                gone.push(uid.clone());
            }
        }
        Ok(gone)
    }

    /// The PIN hash of a profile (tokens are bound to it).
    pub fn pin_hash(&self, name: &str) -> Option<String> {
        Self::row(&self.db.lock().unwrap(), &names::key(name)).ok().flatten().map(|r| r.pin_hash)
    }
}

/// Reports filed by the current owner of the name key `?1`.
const MINE: &str = "reporter = ?1 AND reporter_created = (SELECT created FROM profiles WHERE key = ?1)";

const REPORT_COLS: &str =
    "id, reporter_name, reported_name, reported_created, reason, details, created, status, closed, outcome, kind";

fn report_row(r: &rusqlite::Row) -> rusqlite::Result<Report> {
    Ok(Report {
        id: r.get(0)?,
        reporter: r.get(1)?,
        reported: r.get(2)?,
        reported_created: r.get::<_, i64>(3)? as u64,
        reason: r.get(4)?,
        details: r.get(5)?,
        created: r.get::<_, i64>(6)? as u64,
        status: r.get(7)?,
        closed: r.get::<_, Option<i64>>(8)?.map(|v| v as u64),
        outcome: r.get(9)?,
        kind: r.get(10)?,
    })
}

impl Registry {
    /// `me` reports `other` for voice-chat abuse. One open report per
    /// reporter; `other` must be a live profile.
    pub fn file_report(&self, me: &str, other: &str, reason: &str, details: &str, now: u64) -> Result<Report, RegistryError> {
        self.file_report_kind(me, other, "voice", reason, details, now)
    }

    /// The same, naming what the report is about (`voice` or `camera`).
    pub fn file_report_kind(
        &self,
        me: &str,
        other: &str,
        kind: &str,
        reason: &str,
        details: &str,
        now: u64,
    ) -> Result<Report, RegistryError> {
        if !REPORT_KINDS.contains(&kind) {
            return Err(report_err("REPORT_INVALID", format!("kind: one of {}", REPORT_KINDS.join(", "))));
        }
        let (mk, ok) = (names::key(me), names::key(other));
        if mk == ok {
            return Err(report_err("REPORT_SELF", "you can't report yourself"));
        }
        if !REPORT_REASONS.contains(&reason) {
            return Err(report_err("REPORT_INVALID", format!("reason: one of {}", REPORT_REASONS.join(", "))));
        }
        let details = clean_text(details, REPORT_DETAILS_MAX);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let me_name = self.live_name(&tx, &mk, now)?.ok_or(RegistryError::NotFound)?;
        let me_created: i64 = tx.query_row("SELECT created FROM profiles WHERE key = ?1", [&mk], |r| r.get(0))?;
        let other_name = self.live_name(&tx, &ok, now)?.ok_or_else(|| report_err("REPORT_UNKNOWN", format!("no player has the gamertag {other}")))?;
        let other_created: i64 = tx.query_row("SELECT created FROM profiles WHERE key = ?1", [&ok], |r| r.get(0))?;
        let open: Option<String> = tx
            .query_row(
                "SELECT reported_name FROM reports WHERE reporter = ?1 AND reporter_created = ?2 AND status = 'open'",
                params![mk, me_created],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(about) = open {
            return Err(report_err(
                "REPORT_ACTIVE",
                format!("you already have a report waiting for review (about {about}); withdraw it first"),
            ));
        }
        tx.execute(
            "INSERT INTO reports (reporter, reporter_created, reporter_name, reported, reported_name, reported_created, reason, details, created, status, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10)",
            params![mk, me_created, me_name, ok, other_name, other_created, reason, details, now as i64, kind],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Report {
            id,
            reporter: me_name,
            reported: other_name,
            reported_created: other_created as u64,
            reason: reason.to_string(),
            details,
            created: now,
            status: "open".into(),
            closed: None,
            outcome: None,
            kind: kind.to_string(),
        })
    }

    /// `me`'s open report, if any (this owner of the name: not one a former
    /// owner of the gamertag filed).
    pub fn open_report(&self, me: &str) -> Result<Option<Report>, RegistryError> {
        let db = self.db.lock().unwrap();
        let sql = format!("SELECT {REPORT_COLS} FROM reports WHERE {MINE} AND status = 'open'");
        Ok(db.query_row(&sql, [names::key(me)], report_row).optional()?)
    }

    /// `me` takes back their open report (it is deleted).
    pub fn withdraw_report(&self, me: &str) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        match db.execute(&format!("DELETE FROM reports WHERE {MINE} AND status = 'open'"), [names::key(me)])? {
            0 => Err(report_err("REPORT_NOT_FOUND", "you have no report waiting for review")),
            _ => Ok(()),
        }
    }

    /// Admin: reports, oldest first. `status`: "open", "closed" or "all".
    pub fn reports(&self, status: &str) -> Result<Vec<Report>, RegistryError> {
        let filter = match status {
            "open" | "closed" => "WHERE status = ?1",
            "all" => "WHERE ?1 = ?1",
            _ => return Err(report_err("REPORT_INVALID", "status: open | closed | all")),
        };
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!("SELECT {REPORT_COLS} FROM reports {filter} ORDER BY created, id"))?;
        let rows = st.query_map([status], report_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Admin: mark a report reviewed, with a short note of what was done.
    pub fn close_report(&self, id: i64, outcome: &str, now: u64) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "UPDATE reports SET status = 'closed', closed = ?2, outcome = ?3 WHERE id = ?1",
            params![id, now as i64, clean_text(outcome, REPORT_DETAILS_MAX)],
        )?;
        if n == 0 {
            return Err(report_err("REPORT_NOT_FOUND", format!("no report {id}")));
        }
        Ok(())
    }

    /// Admin: delete a report now.
    pub fn delete_report(&self, id: i64) -> Result<(), RegistryError> {
        let db = self.db.lock().unwrap();
        match db.execute("DELETE FROM reports WHERE id = ?1", [id])? {
            0 => Err(report_err("REPORT_NOT_FOUND", format!("no report {id}"))),
            _ => Ok(()),
        }
    }

    /// Delete reports filed more than REPORT_KEEP_DAYS ago. Returns how many.
    pub fn sweep_reports(&self, now: u64) -> usize {
        let cutoff = now.saturating_sub(REPORT_KEEP_DAYS * DAY) as i64;
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM reports WHERE created < ?1", [cutoff]).unwrap_or(0)
    }
}

// ---- bans ----------------------------------------------------------------------------------

fn ban_row(r: &rusqlite::Row) -> rusqlite::Result<Ban> {
    let (kind, created): (String, i64) = (r.get(1)?, r.get(6)?);
    let created = created as u64;
    let expires = (kind == "ip").then(|| created + IP_BAN_DAYS * DAY);
    Ok(Ban { id: r.get(0)?, kind, value: r.get(2)?, name: r.get(3)?, reason: r.get(4)?, detail: r.get(5)?, created, expires })
}

impl Registry {
    /// Ban a profile name, for good. `false`: it was banned already (nothing changes).
    pub fn ban_name(&self, name: &str, reason: &str, detail: &str, now: u64) -> Result<bool, RegistryError> {
        let db = self.db.lock().unwrap();
        let key = names::key(name.trim());
        let spelling: Option<String> = db.query_row("SELECT name FROM profiles WHERE key = ?1", [&key], |r| r.get(0)).optional()?;
        // With the profile's Discord account, if it has one: that account makes no other gamertag.
        let n = db.execute(
            "INSERT OR IGNORE INTO bans (kind, value, name, reason, detail, created, discord_id)
             VALUES ('name', ?1, ?2, ?3, ?4, ?5, (SELECT discord_id FROM profiles WHERE key = ?1))",
            params![key, spelling.as_deref().unwrap_or(name.trim()), clean_text(reason, 100), clean_text(detail, 300), now as i64],
        )?;
        Ok(n > 0)
    }

    /// Ban a Discord account for good, with no gamertag (it guessed PINs with /link): it ties nothing, as a banned
    /// gamertag's account. Its row is a name ban on `discord:<id>`, which no gamertag can be; `admin unban
    /// discord:<id>` lifts it. `false`: already banned.
    pub fn ban_discord(&self, discord: &str, reason: &str, detail: &str, now: u64) -> Result<bool, RegistryError> {
        let db = self.db.lock().unwrap();
        let value = format!("discord:{discord}");
        let n = db.execute(
            "INSERT OR IGNORE INTO bans (kind, value, name, reason, detail, created, discord_id) VALUES ('name', ?1, ?1, ?2, ?3, ?4, ?5)",
            params![value, clean_text(reason, 100), clean_text(detail, 300), now as i64, discord],
        )?;
        Ok(n > 0)
    }

    /// Ban an address for IP_BAN_DAYS from `now` (banned again: from the new `now`). `name` is the
    /// profile it is banned with. `false`: not an address that can be banned ([`ip_key`]).
    pub fn ban_ip(&self, ip: &str, name: &str, reason: &str, detail: &str, now: u64) -> Result<bool, RegistryError> {
        let Some(ip) = ip_key(ip) else { return Ok(false) };
        let db = self.db.lock().unwrap();
        // REPLACE: a renewed ban is a new row (and id), so the lobby's revision moves.
        db.execute(
            "INSERT OR REPLACE INTO bans (kind, value, name, reason, detail, created) VALUES ('ip', ?1, ?2, ?3, ?4, ?5)",
            params![ip, name.trim(), clean_text(reason, 100), clean_text(detail, 300), now as i64],
        )?;
        Ok(true)
    }

    pub fn banned_name(&self, name: &str) -> bool {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT 1 FROM bans WHERE kind = 'name' AND value = ?1", [names::key(name.trim())], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Is this address banned at `now` (seconds)? A ban older than IP_BAN_DAYS no longer counts.
    pub fn banned_ip(&self, ip: &str, now: u64) -> bool {
        let Some(ip) = ip_key(ip) else { return false };
        let db = self.db.lock().unwrap();
        let created: Option<i64> =
            db.query_row("SELECT created FROM bans WHERE kind = 'ip' AND value = ?1", [ip], |r| r.get(0)).optional().ok().flatten();
        created.is_some_and(|c| now < c as u64 + IP_BAN_DAYS * DAY)
    }

    /// Every ban in force at `now`, oldest first.
    pub fn bans(&self, now: u64) -> Result<Vec<Ban>, RegistryError> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare("SELECT id, kind, value, name, reason, detail, created FROM bans ORDER BY id")?;
        let rows = st.query_map([], ban_row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().filter(|b| !b.expires.is_some_and(|e| now >= e)).collect())
    }

    /// Admin: lift the ban of a name (with every address banned with that profile) or of one
    /// address. Returns how many bans went; none: `NotFound`.
    pub fn unban(&self, target: &str) -> Result<usize, RegistryError> {
        let db = self.db.lock().unwrap();
        let n = match target.trim().parse::<std::net::IpAddr>() {
            Ok(ip) => db.execute("DELETE FROM bans WHERE kind = 'ip' AND value = ?1", [ip.to_canonical().to_string()])?,
            Err(_) => db.execute(
                "DELETE FROM bans WHERE (kind = 'name' AND value = ?1) OR (kind = 'ip' AND lower(name) = ?1)",
                [names::key(target.trim())],
            )?,
        };
        if n == 0 {
            return Err(RegistryError::NotFound);
        }
        Ok(n)
    }

    /// Is this Discord account banned (a gamertag of it was banned)?
    pub fn banned_discord(&self, discord: &str) -> bool {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT 1 FROM bans WHERE kind = 'name' AND discord_id = ?1", [discord], |_| Ok(())).optional().ok().flatten().is_some()
    }

    /// Delete address bans that ended. Returns how many.
    pub fn sweep_bans(&self, now: u64) -> usize {
        let cutoff = now.saturating_sub(IP_BAN_DAYS * DAY) as i64;
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM bans WHERE kind = 'ip' AND created <= ?1", [cutoff]).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bans_names_for_good_and_addresses_for_fourteen_days() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        assert!(r.ban_name("ana", "name spoofing", "claimed \"Bia\"", 100).unwrap());
        assert!(!r.ban_name("ANA", "again", "", 200).unwrap(), "idempotent");
        assert_eq!(r.login("Ana", &pin, 300), Err(RegistryError::Banned));
        assert_eq!(r.register("ana", 300, true), Err(RegistryError::Banned), "not even the admin");
        // the profile goes (released, or expired): the name stays banned
        r.release("Ana").unwrap();
        assert_eq!(r.register("Ana", 400, false), Err(RegistryError::Banned));
        assert_eq!(r.register("Ana", 400 + 4000 * DAY, false), Err(RegistryError::Banned), "permanent");

        assert!(r.ban_ip("::ffff:203.0.113.7", "Ana", "name spoofing", "", 100).unwrap());
        assert!(!r.ban_ip("127.0.0.1", "Ana", "x", "", 100).unwrap(), "loopback is never banned");
        assert!(!r.ban_ip("not an ip", "Ana", "x", "", 100).unwrap());
        let end = 100 + IP_BAN_DAYS * DAY;
        assert!(r.banned_ip("203.0.113.7", end - 1) && !r.banned_ip("203.0.113.7", end) && !r.banned_ip("203.0.113.8", 100));
        let list = r.bans(200).unwrap();
        assert_eq!(
            list.iter().map(|b| (b.kind.as_str(), b.value.as_str(), b.expires)).collect::<Vec<_>>(),
            vec![("name", "ana", None), ("ip", "203.0.113.7", Some(end))]
        );
        assert_eq!((list[0].name.as_str(), list[0].reason.as_str()), ("Ana", "name spoofing"));
        assert_eq!(r.bans(end).unwrap().len(), 1, "an ended address ban is not listed");
        assert_eq!((r.sweep_bans(end - 1), r.sweep_bans(end)), (0, 1));
        // banned again: fourteen days from then
        r.ban_ip("203.0.113.7", "Ana", "x", "", end + 5).unwrap();
        assert!(r.banned_ip("203.0.113.7", end + 5 + IP_BAN_DAYS * DAY - 1));
        // the admin lifts a name with its addresses, or one address
        assert_eq!(r.unban("ANA").unwrap(), 2);
        assert_eq!(r.unban("ana"), Err(RegistryError::NotFound));
        assert!(r.register("Ana", end + 10, false).is_ok());
        r.ban_ip("198.51.100.2", "Bia", "x", "", 0).unwrap();
        assert_eq!(r.unban("198.51.100.2").unwrap(), 1);
    }

    fn reg() -> Registry {
        Registry::open(None, &["peppy".into()], 180).unwrap()
    }

    #[test]
    fn register_then_login_with_pin() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        assert!(valid_pin(&pin));
        assert_eq!(r.login("ana", &pin, 10).unwrap(), "Ana");
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        assert_eq!(r.login("ANA", wrong, 10), Err(RegistryError::WrongPin));
        assert_eq!(r.login("bia", &pin, 10), Err(RegistryError::NotFound));
        assert_eq!(r.register("ANA", 10, false), Err(RegistryError::Taken));
    }

    #[test]
    fn device_keys_sign_in_beside_the_pin() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        let k1 = r.add_device("ana", "Windows PC", 10).unwrap();
        let (name, cred) = r.login_cred("ana", &k1, 20).unwrap();
        assert_eq!(name, "Ana");
        assert!(r.cred_live("ana", &cred) && r.uid_signed_in("ana", &cred).is_some());
        assert_eq!(Registry::device_of_cred(&cred), Some(&k1[2..10]));
        assert!(r.login("ana", &pin, 20).is_ok(), "the PIN still signs in");
        assert_eq!(r.login("bia", &k1, 20), Err(RegistryError::NotFound));
        assert_eq!(r.login("ana", "d.00000000.00000000000000000000000000000000", 20), Err(RegistryError::WrongPin));
        // past the cap, the key unused the longest goes (k1 was used at 20)
        let mut keys = vec![];
        for i in 0..MAX_DEVICES {
            keys.push(r.add_device("ana", &format!("PC {i}"), 30 + i as u64).unwrap());
        }
        assert_eq!(r.devices("ana").len(), MAX_DEVICES);
        assert_eq!(r.login("ana", &k1, 100), Err(RegistryError::WrongPin));
        assert!(!r.cred_live("ana", &cred), "its sign-in ended with it");
        assert!(r.login("ana", &keys[0], 100).is_ok());
        // removed: no longer signs in
        let id = &keys[1][2..10];
        r.remove_device("ana", id).unwrap();
        assert_eq!(r.login("ana", &keys[1], 100), Err(RegistryError::WrongPin));
        assert_eq!(r.remove_device("ana", id), Err(RegistryError::NotFound));
        // the owner deletes with a device key; the keys go with the profile
        r.delete("ana", &keys[2], 100).unwrap();
        assert!(!r.exists("ana", 100));
        r.register("Ana", 101 + NAME_HOLD, false).unwrap();
        assert!(r.devices("ana").is_empty());
        assert_eq!(r.login("ana", &keys[3], 200), Err(RegistryError::WrongPin));
    }

    #[test]
    fn owner_deletes_with_the_pin() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        assert_eq!(r.delete("ana", wrong, 1), Err(RegistryError::WrongPin));
        r.delete("ANA", &pin, 1).unwrap();
        assert!(!r.exists("ana", 1));
        assert_eq!(r.login("ana", &pin, 2), Err(RegistryError::AccountDeleted));
        assert_eq!(r.register("ana", 2, false), Err(RegistryError::Taken), "held for the deleted account");
        assert!(r.register("ana", 2 + NAME_HOLD, false).is_ok());
    }

    #[test]
    fn reserved_names_need_the_admin() {
        let r = reg();
        assert_eq!(r.register("Peppy", 0, false), Err(RegistryError::Reserved));
        let pin = r.register("peppy", 0, true).unwrap();
        assert_eq!(r.login("peppy", &pin, 0).unwrap(), "peppy");
    }

    #[test]
    fn unused_names_expire_but_reserved_do_not() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        r.register("peppy", 0, true).unwrap();
        let later = 181 * DAY;
        assert_eq!(r.login("ana", &pin, later), Err(RegistryError::NotFound));
        assert!(r.register("ana", later, false).is_ok(), "an expired name can be taken over");
        assert_eq!(r.sweep(later), 0); // the new "ana" is fresh; peppy is reserved
        assert!(r.exists("peppy", later * 3));
        assert_eq!(r.sweep(later * 3), 1);
        assert_eq!(r.count(), 1);
    }

    #[test]
    fn using_a_name_keeps_it() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        r.login("ana", &pin, 170 * DAY).unwrap();
        assert!(r.login("ana", &pin, 300 * DAY).is_ok());
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("npln-registry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn persists_hashes_not_pins() {
        let dir = temp("persist");
        let path = dir.join("registry.db");
        let pin = Registry::open(Some(&path), &[], 180).unwrap().register("Ana", 0, false).unwrap();
        let raw = std::fs::read(&path).unwrap_or_default();
        let wal = std::fs::read(path.with_extension("db-wal")).unwrap_or_default();
        let all = String::from_utf8_lossy(&[raw, wal].concat()).into_owned();
        assert!(all.contains("$argon2id$") && !all.contains(&pin));
        let r = Registry::open(Some(&path), &[], 180).unwrap();
        assert_eq!(r.login("ana", &pin, 1).unwrap(), "Ana");
        let new = r.reset_pin("ana").unwrap();
        assert!(r.login("ana", &new, 1).is_ok());
        r.release("ana").unwrap();
        assert!(!Registry::open(Some(&path), &[], 180).unwrap().exists("ana", 1));
        drop(r); // Windows deletes no file that is open
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imports_the_old_json_once() {
        let dir = temp("import");
        let json = dir.join("registry.json");
        let hash = hash_pin("123456");
        std::fs::write(
            &json,
            serde_json::json!({"profiles": [{"name": "Ana", "pin_hash": hash, "created": 5, "last_seen": 7}]}).to_string(),
        )
        .unwrap();
        // The config still names the .json: the database goes next to it.
        let r = Registry::open(Some(&json), &[], 180).unwrap();
        assert_eq!(r.path(), Some(dir.join("registry.db").as_path()));
        assert_eq!(r.login("ana", "123456", 8).unwrap(), "Ana");
        assert!(!json.exists() && dir.join("registry.json.imported").exists());
        drop(r);
        let r = Registry::open(Some(&dir.join("registry.db")), &[], 180).unwrap();
        assert_eq!(r.list(), vec![("Ana".to_string(), 5, 7, false)]);
        drop(r);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_registrations_of_one_name_have_one_winner() {
        let r = std::sync::Arc::new(reg());
        let wins: usize = (0..8)
            .map(|_| {
                let r = r.clone();
                std::thread::spawn(move || r.register("Race", 0, false).is_ok() as usize)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .sum();
        assert_eq!(wins, 1);
    }

    #[test]
    fn restore_registers_with_the_old_pin() {
        let r = reg();
        assert_eq!(r.register_with("Ana", Some("123456"), 0, false).unwrap(), "123456");
        assert_eq!(r.login("ana", "123456", 1).unwrap(), "Ana");
        assert_eq!(r.register_with("Bia", Some("12a456"), 0, false), Err(RegistryError::Invalid("a PIN is 6 digits".into())));
        assert_eq!(r.register_with("ANA", Some("654321"), 1, false), Err(RegistryError::Taken));
    }

    #[test]
    fn one_open_report_per_reporter() {
        let r = reg();
        let pin = r.register("Ana", 0, false).unwrap();
        for n in ["Bia", "Cid"] {
            r.register(n, 0, false).unwrap();
        }
        let code = |e: RegistryError| match e {
            RegistryError::Report(c, _) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(code(r.file_report("ana", "ana", "hate", "", 1).unwrap_err()), "REPORT_SELF");
        assert_eq!(code(r.file_report("ana", "zed", "hate", "", 1).unwrap_err()), "REPORT_UNKNOWN");
        assert_eq!(code(r.file_report("ana", "bia", "spam", "", 1).unwrap_err()), "REPORT_INVALID");
        let long = "x".repeat(REPORT_DETAILS_MAX + 50);
        let rep = r.file_report("ana", "BIA", "harassment", &format!("  {long}\u{7}"), 1).unwrap();
        assert_eq!((rep.reporter.as_str(), rep.reported.as_str(), rep.details.chars().count()), ("Ana", "Bia", REPORT_DETAILS_MAX));
        assert_eq!(code(r.file_report("ana", "cid", "hate", "", 2).unwrap_err()), "REPORT_ACTIVE");
        // Someone else may report too.
        r.file_report("cid", "bia", "threats", "", 2).unwrap();
        assert_eq!(r.open_report("ana").unwrap().unwrap().id, rep.id);
        // Withdraw, then a new one.
        r.withdraw_report("ana").unwrap();
        assert_eq!(code(r.withdraw_report("ana").unwrap_err()), "REPORT_NOT_FOUND");
        let second = r.file_report("ana", "cid", "hate", "", 3).unwrap();
        assert!(second.id > rep.id + 1, "ids are never reused");
        // Closed by the host: Ana may file again.
        r.close_report(second.id, "warned", 4).unwrap();
        assert!(r.open_report("ana").unwrap().is_none());
        r.file_report("ana", "bia", "other", "again", 5).unwrap();
        assert_eq!(r.reports("open").unwrap().len(), 2);
        assert_eq!(r.reports("closed").unwrap()[0].outcome.as_deref(), Some("warned"));
        assert_eq!(r.reports("all").unwrap().len(), 3);
        // Ana deletes her account: her reports stay for review (a deleted account keeps its record).
        r.delete("ana", &pin, 6).unwrap();
        assert_eq!(r.reports("all").unwrap().len(), 3);
        // Reports outlive the reported profile, then expire.
        r.release("bia").unwrap();
        assert_eq!(r.reports("all").unwrap().len(), 3);
        assert_eq!(r.sweep_reports(REPORT_KEEP_DAYS * DAY + 1), 0);
        assert!(r.sweep_reports(REPORT_KEEP_DAYS * DAY + 6) > 0);
    }

    /// A gamertag that expired and was registered again is someone else: the
    /// old owner's open report is not theirs to see, be blocked by or withdraw.
    #[test]
    fn a_new_owner_of_a_gamertag_does_not_inherit_its_report() {
        let r = Registry::open(None, &[], 30).unwrap();
        r.register("Ana", 0, false).unwrap();
        let bia = r.register("Bia", 0, false).unwrap();
        r.file_report("ana", "bia", "hate", "old owner's words", 1).unwrap();
        let later = 31 * DAY;
        r.login("bia", &bia, 20 * DAY).unwrap(); // Bia stays live
        assert_eq!(r.sweep(later), 1, "Ana expired");
        let pin = r.register("ana", later, false).unwrap();
        assert_eq!(r.open_report("ana").unwrap(), None);
        assert!(matches!(r.withdraw_report("ana"), Err(RegistryError::Report("REPORT_NOT_FOUND", _))));
        r.file_report("ana", "bia", "other", "new owner", later + 1).unwrap();
        assert_eq!(r.open_report("ana").unwrap().unwrap().details, "new owner");
        // The new owner deleting their account leaves both reports for review: each stays with its own account.
        r.delete("ana", &pin, later + 2).unwrap();
        let left = r.reports("all").unwrap();
        assert_eq!(left.len(), 2);
        assert!(left.iter().any(|x| x.details == "old owner's words"));
    }

    fn friends(r: &Registry, who: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let l = r.friend_lists(who).unwrap();
        (l.friends, l.incoming.into_iter().map(|x| x.0).collect(), l.outgoing.into_iter().map(|x| x.0).collect())
    }

    #[test]
    fn requests_accepts_and_removes() {
        let r = reg();
        for n in ["Ana", "Bia", "Cid"] {
            r.register(n, 0, false).unwrap();
        }
        assert_eq!(r.request_friend("ana", "BIA", 1).unwrap(), (Requested::Pending, "Bia".into()));
        assert_eq!(friends(&r, "ana"), (vec![], vec![], vec!["Bia".into()]));
        assert_eq!(friends(&r, "bia"), (vec![], vec!["Ana".into()], vec![]));
        assert!(matches!(r.request_friend("ana", "bia", 2), Err(RegistryError::Friend("FRIEND_PENDING", _))));
        assert!(matches!(r.request_friend("ana", "ana", 2), Err(RegistryError::Friend("FRIEND_SELF", _))));
        assert!(matches!(r.request_friend("ana", "zed", 2), Err(RegistryError::Friend("FRIEND_UNKNOWN", _))));
        r.accept_friend("bia", "ana", 3).unwrap();
        assert_eq!(friends(&r, "ana").0, vec!["Bia".to_string()]);
        assert!(matches!(r.request_friend("bia", "ana", 4), Err(RegistryError::Friend("FRIEND_EXISTS", _))));
        // Asking someone who asked you accepts.
        r.request_friend("cid", "ana", 5).unwrap();
        assert_eq!(r.request_friend("ana", "cid", 6).unwrap().0, Requested::Accepted);
        assert_eq!(friends(&r, "ana").0, vec!["Bia".to_string(), "Cid".to_string()]);
        let among = r.friends_among(&["ana".into(), "cid".into()]).unwrap();
        assert!(among.contains(&("ana".into(), "Bia".into())) && among.contains(&("cid".into(), "Ana".into())));
        assert!(!among.iter().any(|(k, _)| k == "bia"));
        // Who may only drop requests leaves friends alone.
        assert!(matches!(r.drop_request("bia", "ana"), Err(RegistryError::PlayKey)));
        assert!(matches!(r.drop_request("bia", "cid"), Err(RegistryError::Friend("REQUEST_NOT_FOUND", _))));
        assert_eq!(friends(&r, "ana").0.len(), 2);
        r.remove_friend("bia", "ana").unwrap();
        assert_eq!(friends(&r, "ana").0, vec!["Cid".to_string()]);
        for (asks, drops) in [("ana", "ana"), ("bia", "ana")] {
            r.request_friend(asks, if asks == "ana" { "bia" } else { "ana" }, 6).unwrap();
            r.drop_request(drops, "bia").unwrap();
            assert_eq!(friends(&r, "ana"), (vec!["Cid".into()], vec![], vec![]));
        }
        assert!(matches!(r.accept_friend("ana", "bia", 7), Err(RegistryError::Friend("REQUEST_NOT_FOUND", _))));
    }

    #[test]
    fn outgoing_requests_are_capped() {
        let r = reg();
        r.register("Ana", 0, false).unwrap();
        for i in 0..=MAX_OUTGOING {
            let n = format!("P{i:03}");
            r.register(&n, 0, false).unwrap();
            let res = r.request_friend("ana", &n, 1);
            assert_eq!(res.is_ok(), i < MAX_OUTGOING, "{i}");
        }
    }

    /// Every way a profile goes away takes its friendships and requests with
    /// it: a new owner of the name starts with none.
    #[test]
    fn friendships_never_outlive_their_profile() {
        let setup = || {
            let r = reg();
            for n in ["Ana", "Bia", "Cid"] {
                r.register(n, 0, false).unwrap();
            }
            r.request_friend("ana", "bia", 0).unwrap();
            r.accept_friend("bia", "ana", 0).unwrap();
            r.request_friend("ana", "cid", 0).unwrap();
            r.request_friend("ana", "cid", 0).unwrap_err();
            r
        };
        let clean = |r: &Registry, now: u64| {
            r.register("Ana", now, false).unwrap();
            assert_eq!(friends(r, "ana"), (vec![], vec![], vec![]));
            assert_eq!(friends(r, "bia"), (vec![], vec![], vec![]));
            assert_eq!(friends(r, "cid"), (vec![], vec![], vec![]));
        };
        // Owner delete.
        let r = setup();
        let pin = { r.release("ana").unwrap(); r.register("Ana", 0, false).unwrap() };
        let _ = pin;
        assert_eq!(friends(&r, "bia").0, Vec::<String>::new());
        let r = setup();
        r.reset_pin("ana").unwrap();
        assert_eq!(friends(&r, "bia").0, vec!["Ana".to_string()], "a new PIN keeps friends");
        let r = setup();
        let p = r.register("Zed", 0, false).unwrap();
        r.request_friend("zed", "ana", 0).unwrap();
        r.delete("zed", &p, 0).unwrap();
        assert_eq!(friends(&r, "ana").1, Vec::<String>::new(), "owner delete");
        // Admin release.
        let r = setup();
        r.release("ana").unwrap();
        clean(&r, 0);
        // Expiry sweep (bia and cid stay fresh).
        let r = setup();
        let later = 181 * DAY;
        r.db.lock().unwrap().execute("UPDATE profiles SET last_seen = ?1 WHERE key != 'ana'", [later as i64]).unwrap();
        assert_eq!(r.sweep(later), 1);
        clean(&r, later);
        // Takeover of an expired name without a sweep.
        let r = setup();
        r.db.lock().unwrap().execute("UPDATE profiles SET last_seen = ?1 WHERE key != 'ana'", [later as i64]).unwrap();
        clean(&r, later);
    }

    #[test]
    fn an_account_id_is_one_profile_s_for_its_life() {
        let r = Registry::open(None, &[], 30).unwrap();
        let pin = r.register("Ana", 0, false).unwrap();
        r.register("Bia", 0, false).unwrap();
        let ana = r.uid("ANA").unwrap();
        assert!(ana.len() == 32 && ana.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(Some(&ana), r.uid("bia").as_ref());
        let hash = r.pin_hash("ana").unwrap();
        assert_eq!(r.uid_signed_in("ana", &hash).as_ref(), Some(&ana));
        r.reset_pin("ana").unwrap();
        assert_eq!(r.uid("ana").as_ref(), Some(&ana), "a new PIN keeps it");
        assert_eq!(r.uid_signed_in("ana", &hash), None, "the old sign-in is over");
        // The name expires and is registered again, with the same PIN: another account.
        r.register_with("Ana", Some(&pin), 31 * DAY, false).unwrap();
        assert_ne!(r.uid("ana").unwrap(), ana);
        assert_eq!(r.friends_of_uid(&ana).unwrap(), None);
    }

    #[test]
    fn an_older_database_gets_account_ids_once() {
        let dir = temp("uid");
        let path = dir.join("registry.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap(); // SCHEMA has no uid: that is the ALTER in open
            c.execute_batch("INSERT INTO profiles VALUES ('ana', 'Ana', 'x', 1, 1), ('bia', 'Bia', 'x', 1, 1);").unwrap();
        }
        let ids = || {
            let r = Registry::open(Some(&path), &[], 0).unwrap();
            (r.uid("ana").unwrap(), r.uid("bia").unwrap())
        };
        let first = ids();
        assert_ne!(first.0, first.1);
        assert_eq!(ids(), first, "opening it again keeps them");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_1_2_0_database_gets_the_report_kind_column() {
        let dir = std::env::temp_dir().join(format!("npln-kind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("registry.db");
        {
            // The 1.2.0 reports table, with one report in it.
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap(); // SCHEMA has no kind: that is the ALTER below
            c.execute(
                "INSERT INTO reports (reporter, reporter_created, reporter_name, reported, reported_name, reported_created, reason, details, created, status)
                 VALUES ('ana', 1, 'ana', 'bia', 'bia', 1, 'hate', '', 1, 'open')",
                [],
            )
            .unwrap();
        }
        let r = Registry::open(Some(&path), &[], 30).unwrap();
        let all = r.reports("all").unwrap();
        assert_eq!((all.len(), all[0].kind.as_str()), (1, "voice"));
        drop(r);
        // Opening again is a no-op.
        Registry::open(Some(&path), &[], 30).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    const DA: &str = "111111111111111111";
    const DB: &str = "222222222222222222";

    /// Register `name` and tie it to `discord`: its PIN.
    fn tied(r: &Registry, name: &str, discord: &str) -> String {
        let pin = r.register(name, 1000, false).unwrap();
        assert_eq!(r.link_discord(name, &pin, discord, 1000).unwrap(), name);
        pin
    }

    #[test]
    fn a_gamertag_is_tied_with_its_pin_one_per_discord_account() {
        let r = Registry::open(None, &[], 30).unwrap();
        let pin = r.register("Bia", 1000, false).unwrap();
        let wrong = if pin == "000000" { "000001" } else { "000000" };
        assert_eq!(r.link_discord("Bia", wrong, DA, 1000), Err(RegistryError::WrongPin));
        assert_eq!(r.link_discord("Nobody", &pin, DA, 1000), Err(RegistryError::NotFound));
        assert_eq!(r.discord_of("Bia"), None);
        assert_eq!(r.link_discord("bia", &pin, DA, 2000).unwrap(), "Bia");
        assert_eq!((r.discord_of("BIA").as_deref(), r.name_of_discord(DA).as_deref()), (Some(DA), Some("Bia")));
        assert_eq!(r.link_discord("Bia", &pin, DA, 2000).unwrap(), "Bia", "again: nothing changes");
        assert!(matches!(r.link_discord("Bia", &pin, DB, 2000), Err(RegistryError::Discord("GAMERTAG_HAS_DISCORD", _))));
        let cyd = r.register("Cyd", 1000, false).unwrap();
        assert!(matches!(r.link_discord("Cyd", &cyd, DA, 2000), Err(RegistryError::Discord("DISCORD_HAS_GAMERTAG", _))));
        assert_eq!(r.discord_of("Cyd"), None);
        assert_eq!(r.linked_discord_ids().unwrap(), vec![DA.to_string()]);
    }

    #[test]
    fn untying_by_account_or_by_name() {
        let r = Registry::open(None, &[], 30).unwrap();
        let pin = tied(&r, "Ana", DA);
        assert_eq!(r.unlink_discord_id(DA, 1000).unwrap(), "Ana");
        assert_eq!(r.unlink_discord_id(DA, 1000), Err(RegistryError::NotFound));
        assert_eq!(r.discord_of("Ana"), None);
        assert_eq!(r.login("Ana", &pin, 1000).unwrap(), "Ana", "the gamertag itself stays");
        // Tied again, then untied by the admin: the account may tie another.
        r.link_discord("Ana", &pin, DA, 1000).unwrap();
        r.unlink_discord("ana", 1).unwrap();
        assert_eq!(r.unlink_discord("Ana", 1), Err(RegistryError::NotFound));
        tied(&r, "Ana2", DA);
        assert!(r.linked_discord_ids().unwrap().len() == 1);
    }

    #[test]
    fn a_ban_follows_the_discord_account() {
        let r = Registry::open(None, &[], 30).unwrap();
        tied(&r, "Ana", DA);
        let pin = r.register("Old", 1000, false).unwrap();
        assert!(r.ban_name("Ana", "cheating", "", 1000).unwrap());
        assert!(r.banned_discord(DA) && !r.banned_discord(DB));
        // The banned account ties no other gamertag, even once the banned profile is gone.
        r.release("Ana").unwrap();
        assert_eq!(r.link_discord("Old", &pin, DA, 1000), Err(RegistryError::Banned));
        r.unban("Ana").unwrap();
        assert!(!r.banned_discord(DA));
        assert_eq!(r.link_discord("Old", &pin, DA, 1000).unwrap(), "Old");
        // A gamertag banned while it has no Discord account bans no Discord account.
        let pin = r.register("Eve", 1000, false).unwrap();
        r.ban_name("Eve", "x", "", 1000).unwrap();
        assert!(!r.banned_discord(DB));
        assert_eq!(r.link_discord("Eve", &pin, DB, 1000), Err(RegistryError::Banned));
    }

    #[test]
    fn older_databases_get_the_discord_columns() {
        let dir = temp("discord");
        let path = dir.join("registry.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap(); // SCHEMA has no discord_id: that is the ALTER in open
            c.execute("INSERT INTO profiles (key, name, pin_hash, created, last_seen) VALUES ('ana', 'Ana', 'x', 1, 1)", []).unwrap();
            c.execute("INSERT INTO bans (kind, value, name, reason, detail, created) VALUES ('name', 'bob', 'Bob', 'r', '', 1)", []).unwrap();
        }
        let r = Registry::open(Some(&path), &[], 0).unwrap();
        assert_eq!(r.discord_of("Ana"), None);
        assert!(r.banned_name("bob") && !r.banned_discord(DA));
        tied(&r, "Cyd", DA);
        drop(r);
        let r = Registry::open(Some(&path), &[], 0).unwrap(); // and opening again changes nothing
        assert_eq!(r.name_of_discord(DA).as_deref(), Some("Cyd"));
        drop(r);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// While Discord links are required, a gamertag nobody tied for the hours set is deleted: made in the game (untied
    /// since then) or untied since. Tied, made-tied and reserved gamertags stay, and a banned name stays refused.
    #[test]
    fn gamertags_left_untied_are_deleted_after_the_hours_set() {
        let r = Registry::open(None, &["Admin".to_string()], 0).unwrap();
        let h = 24 * 3600;
        r.register("Ana", 1000, false).unwrap();
        r.register("Admin", 1000, true).unwrap();
        tied(&r, "Bia", DA);
        let pin = r.register_discord("Cyd", DB, 1000).unwrap();
        assert_eq!(r.login("Cyd", &pin, 1000).unwrap(), "Cyd");
        assert_eq!(r.discord_of("Cyd").as_deref(), Some(DB));
        assert_eq!(r.register_discord("Deed", DB, 1000), Err(discord_has("Cyd")), "one per Discord account");
        assert_eq!(r.untied_count(), 2, "Ana and Admin");
        assert!(r.sweep_untied(1000 + h, h).is_empty(), "not 24 h yet");
        assert_eq!(r.sweep_untied(1001 + h, h), vec!["Ana".to_string()]);
        assert!(r.sweep_untied(1001 + h, 0).is_empty() && r.exists("Admin", 1), "0 means never; reserved names stay");
        // Untied later: counted from then.
        assert_eq!(r.unlink_discord_id(DA, 5000).unwrap(), "Bia");
        assert!(r.sweep_untied(5000 + h, h).is_empty());
        assert_eq!(r.sweep_untied(5001 + h, h), vec!["Bia".to_string()]);
        assert!(r.exists("Cyd", 1));
        // A banned gamertag goes too, but its name stays refused.
        r.register("Evee", 9000, false).unwrap();
        r.ban_name("Evee", "cheating", "", 9000).unwrap();
        assert_eq!(r.sweep_untied(9001 + h, h), vec!["Evee".to_string()]);
        assert_eq!(r.register("Evee", 9001 + h, false), Err(RegistryError::Banned));
        // Deleted by its Discord account: only the gamertag tied to it.
        assert_eq!(r.delete_discord(DB, "Ana", 9100), Err(RegistryError::NotFound));
        assert_eq!(r.delete_discord(DB, "cyd", 9100).unwrap(), "Cyd");
        assert!(!r.exists("Cyd", 1) && r.name_of_discord(DB).is_none());
    }

    /// Deleting an account puts it away, never erases it: its reports and bans stay, its name is held, a sign-in to it
    /// says so, and signing in with its Discord account brings the same account back.
    #[test]
    fn a_deleted_account_is_kept_and_comes_back_with_discord() {
        let r = Registry::open(None, &[], 0).unwrap();
        let pin = r.register_discord("Cyd", DB, 1000).unwrap();
        r.register("Ana", 1000, false).unwrap();
        r.request_friend("Cyd", "Ana", 1000).unwrap();
        let uid = r.account_history("Cyd").unwrap().0;
        r.delete("cyd", &pin, 2000).unwrap();
        assert!(!r.exists("Cyd", 2000));
        assert_eq!(r.login("Cyd", &pin, 2001), Err(RegistryError::AccountDeleted));
        assert_eq!(r.register("Cyd", 2001, false), Err(RegistryError::Taken), "held for its account");
        assert!(r.friend_lists("Ana").unwrap().incoming.is_empty(), "friendships go");
        let (u, names, away) = r.account_history("cyd").unwrap();
        assert_eq!((u.as_str(), away.as_deref()), (uid.as_str(), Some("deleted")));
        assert_eq!(names, vec![("Cyd".to_string(), 2000, "deleted".to_string())]);
        // Its Discord account signs in again: the same account, under its old name or a new one.
        r.register_discord("Cyd", DB, 3000).unwrap();
        assert_eq!(r.account_history("Cyd").unwrap().0, uid);
        assert_eq!(r.account_history("Cyd").unwrap().2, None);
        // After the hold, the name is anyone's and a sign-in finds nothing.
        let pin = r.register_discord("Cyd2", DA, 3000).unwrap();
        r.delete("Cyd2", &pin, 4000).unwrap();
        assert_eq!(r.register("Cyd2", 4000 + NAME_HOLD - 1, false), Err(RegistryError::Taken));
        assert_eq!(r.login("Cyd2", "000000", 4001 + NAME_HOLD), Err(RegistryError::NotFound));
        assert!(r.register("Cyd2", 4001 + NAME_HOLD, false).is_ok());
    }

    /// Leaving the Discord server is no way out: a gamertag that was tied is put away when it has been untied for the
    /// hours set, and the same Discord account gets it back. One never tied is erased.
    #[test]
    fn a_gamertag_that_was_tied_is_put_away_not_erased() {
        let r = Registry::open(None, &[], 0).unwrap();
        let h = 24 * 3600;
        r.register_discord("Cyd", DB, 1000).unwrap();
        let uid = r.account_history("Cyd").unwrap().0;
        r.unlink_discord_id(DB, 2000).unwrap();
        assert_eq!(r.sweep_untied(2001 + h, h), vec!["Cyd".to_string()]);
        assert_eq!(r.account_history("Cyd").unwrap().2.as_deref(), Some("untied"));
        r.register_discord("Cyde", DB, 3000 + h).unwrap();
        assert_eq!(r.account_history("Cyde").unwrap().0, uid, "the same account");
        r.register("Ana", 1000, false).unwrap();
        assert_eq!(r.sweep_untied(1001 + h, h), vec!["Ana".to_string()]);
        assert!(r.account_history("Ana").is_none(), "never tied: erased");
    }

    /// A rename moves everything with the account, once per 60 days; the old name is kept and held for the account.
    #[test]
    fn a_gamertag_is_renamed_once_every_60_days() {
        let r = Registry::open(None, &["Admin".to_string()], 0).unwrap();
        let t = 1_000_000;
        let pin = r.register("Ana", t, false).unwrap();
        r.register("Bia", t, false).unwrap();
        r.request_friend("Ana", "Bia", t).unwrap();
        r.accept_friend("Bia", "Ana", t).unwrap();
        let key = r.add_device("Ana", "PC", t).unwrap();
        let uid = r.account_history("Ana").unwrap().0;
        assert_eq!(r.next_rename_at("Ana", t), None);
        assert_eq!(r.rename("Ana", "Bia", t), Err(RegistryError::Taken));
        assert_eq!(r.rename("Ana", "admin", t), Err(RegistryError::Reserved));
        assert_eq!(r.rename("Ana", "Anna", t).unwrap(), ("Anna".to_string(), t + RENAME_EVERY));
        assert!(!r.exists("Ana", t) && r.exists("Anna", t));
        assert_eq!(r.login("Anna", &pin, t).unwrap(), "Anna");
        assert_eq!(r.login("anna", &key, t).unwrap(), "Anna", "device keys move");
        assert_eq!(r.friend_lists("Bia").unwrap().friends, vec!["Anna".to_string()]);
        assert_eq!(r.rename("Anna", "Anita", t + RENAME_EVERY - 1), Err(RegistryError::RenameTooSoon(t + RENAME_EVERY)));
        assert_eq!(r.next_rename_at("Anna", t + 1), Some(t + RENAME_EVERY));
        assert_eq!(r.register("Ana", t + 1, false), Err(RegistryError::Taken), "held");
        assert_eq!(r.login("Ana", &pin, t + 1), Err(RegistryError::NotFound), "renamed, not deleted");
        // Back to the old name, later: it is still the account's.
        assert_eq!(r.rename("Anna", "Ana", t + RENAME_EVERY).unwrap().0, "Ana");
        let (u, names, _) = r.account_history("Anna").unwrap();
        assert_eq!(u, uid);
        assert_eq!(names.iter().map(|(n, ..)| n.as_str()).collect::<Vec<_>>(), vec!["Ana", "Anna"]);
    }

    /// A database from before the clock: its untied gamertags count from when the column is added (the day the new
    /// version starts), never from when they were made, so nobody's gamertag goes the moment it is installed.
    #[test]
    fn untied_gamertags_of_an_older_database_count_from_the_upgrade() {
        let dir = std::env::temp_dir().join(format!("npln-untied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute_batch("ALTER TABLE profiles ADD COLUMN privacy_version TEXT; ALTER TABLE profiles ADD COLUMN privacy_at INTEGER;
                             ALTER TABLE profiles ADD COLUMN uid TEXT; ALTER TABLE profiles ADD COLUMN discord_id TEXT;
                             ALTER TABLE bans ADD COLUMN discord_id TEXT;
                             ALTER TABLE reports ADD COLUMN kind TEXT NOT NULL DEFAULT 'voice';").unwrap();
            c.execute("INSERT INTO profiles (key, name, pin_hash, created, last_seen, uid, discord_id) VALUES ('old', 'Old', 'x', 1, 1, 'u1', NULL)", []).unwrap();
            c.execute("INSERT INTO profiles (key, name, pin_hash, created, last_seen, uid, discord_id) VALUES ('kept', 'Kept', 'x', 1, 1, 'u2', ?1)", [DA]).unwrap();
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let r = Registry::open(Some(&path), &[], 0).unwrap();
        let h = 24 * 3600;
        assert!(r.sweep_untied(now + h - 120, h).is_empty(), "made long ago, but untied only since the upgrade");
        assert_eq!(r.sweep_untied(now + h + 120, h), vec!["Old".to_string()]);
        assert!(r.exists("Kept", 1));
        drop(r);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Play keys go where their account goes, also when a version of this program from before them renames it, and go
    /// with it when it is deleted.
    /// A registry from before pictures had names of their own, and an older program at work on a new one.
    #[test]
    fn every_tied_gamertag_has_a_picture_s_name() {
        let r = reg();
        r.register_discord("Ana", DA, 1000).unwrap();
        let first = r.face_of("Ana").unwrap().picture.unwrap();
        assert_eq!((first.len(), r.face_of_picture(&first).unwrap().discord.as_str()), (32, DA));
        let db = |sql: &str| r.db.lock().unwrap().execute_batch(sql).unwrap();
        // What an older program does to it: it knows nothing of the column.
        db("UPDATE profiles SET last_seen = 2, discord_avatar = NULL WHERE key = 'ana'");
        assert_eq!(r.face_of("Ana").unwrap().picture.unwrap(), first, "nothing changed");
        db("UPDATE profiles SET discord_avatar = '8342729096ea3675442027381ff50dfe' WHERE key = 'ana'");
        let second = r.face_of("Ana").unwrap().picture.unwrap();
        assert!(second != first && r.face_of_picture(&first).is_none());
        db("UPDATE profiles SET discord_id = NULL WHERE key = 'ana'");
        assert!(r.face_of("Ana").is_none() && r.face_of_picture(&second).is_none());
        db("INSERT INTO profiles (key, name, pin_hash, created, last_seen, uid, discord_id) VALUES ('bia', 'Bia', 'x', 1, 1, 'u9', '175928847299117099')");
        assert_eq!(r.face_of("Bia").unwrap().picture.unwrap().len(), 32);
    }

    #[test]
    fn play_keys_follow_a_rename_and_end_with_the_account() {
        let r = Registry::open(None, &[], 0).unwrap();
        let pin = r.register("Ana", 1, false).unwrap();
        let device = r.add_device("Ana", "Windows PC", 1).unwrap();
        let cred = |name: &str, secret: &str| r.login_cred(name, secret, 1).map(|(_, cred)| cred);
        let made = [&pin, &device].map(|s| r.add_play_key("Ana", &cred("Ana", s).unwrap(), Some("starfoxmp"), 1).unwrap().1);
        assert_eq!(r.login("Ana", &made[0], 1), Err(RegistryError::PlayKey), "it is not the player");
        r.rename("Ana", "Anna", 2).unwrap();
        assert!(made.iter().all(|k| cred("Anna", k).is_ok()));
        // What a version that knows nothing of play keys does to rename one.
        {
            let mut db = r.db.lock().unwrap();
            let tx = db.transaction().unwrap();
            tx.execute_batch(
                "PRAGMA defer_foreign_keys = ON;
                 UPDATE profiles SET key = 'annika', name = 'Annika' WHERE key = 'anna';
                 UPDATE device_keys SET key = 'annika' WHERE key = 'anna';",
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert!(made.iter().all(|k| cred("Annika", k).is_ok()));
        r.delete("Annika", &pin, 3).unwrap();
        assert_eq!(r.play_keys("Annika"), []);
        // Someone else takes the name one day: none of them opens it.
        let r2 = Registry::open(None, &[], 0).unwrap();
        r2.register("Annika", 4, false).unwrap();
        assert_eq!(r2.login_cred("Annika", &made[0], 4), Err(RegistryError::WrongPin));
    }

    /// A launcher's key makes keys for one game each, and whatever ends it ends them.
    #[test]
    fn the_keys_a_launcher_made_end_with_its_own() {
        let r = Registry::open(None, &[], 0).unwrap();
        let pin = r.register("Ana", 1, false).unwrap();
        let cred = |secret: &str| r.login_cred("Ana", secret, 1).map(|(_, cred)| cred);
        let launcher = |now: u64| r.add_app_key("Ana", "dock", None, "Handheld", now).unwrap();
        let give = |key: &str, game: Option<&str>, now: u64| cred(key).and_then(|c| r.add_play_key("Ana", &c, game, now));

        let (_, own) = r.add_play_key("Ana", &cred(&pin).unwrap(), None, 1).unwrap();
        let (_, game) = r.add_app_key("Ana", "starblazer", Some("starblazer"), "PC", 1).unwrap();
        for (what, key) in [("the player's own launcher's", &own), ("a game's", &game)] {
            assert_eq!(give(key, Some("starblazer"), 2), Err(RegistryError::PlayKey), "{what}");
        }
        let (id, dock) = launcher(2);
        assert_eq!(give(&dock, None, 3), Err(RegistryError::PlayKey), "for every game");
        let (child, made) = give(&dock, Some("starblazer"), 3).unwrap();
        assert_eq!(give(&made, Some("starblazer"), 4), Err(RegistryError::PlayKey), "one that was made makes none");
        let k = r.play_keys("Ana").into_iter().find(|k| k.id == child).unwrap();
        assert_eq!((k.game.as_deref(), k.app.as_deref(), k.label.as_str(), k.parent.as_deref(), k.device), (Some("starblazer"), Some("dock"), "Handheld", Some(id.as_str()), None));
        let by = cred(&dock).unwrap();
        for (what, key, of) in [("a game's", &game, &child), ("one that it made", &made, &id)] {
            assert_eq!(r.end_play_key("Ana", &cred(key).unwrap(), of), Err(RegistryError::PlayKey), "{what}");
        }
        assert_eq!(r.end_play_key("Ana", &by, "00000000"), Err(RegistryError::NotFound));

        // It ends by itself, and they with it: also when another key pushes it out, and with a new PIN.
        r.remove_play_key("Ana", &id).unwrap();
        assert_eq!(cred(&made), Err(RegistryError::WrongPin));
        assert_eq!(r.add_play_key("Ana", &by, Some("starblazer"), 5), Err(RegistryError::NotFound), "its sign-in is over");
        let (_, old) = launcher(10);
        let (_, made) = give(&old, Some("starblazer"), 10).unwrap();
        for n in 0..MAX_PLAY_KEYS_PER_GAME as u64 {
            launcher(100_000 + n);
        }
        assert!(cred(&old).is_err() && cred(&made).is_err());
        let (_, dock) = launcher(200_000);
        let (_, made) = give(&dock, Some("starblazer"), 200_000).unwrap();
        r.reset_pin("Ana").unwrap();
        assert!(cred(&dock).is_err() && cred(&made).is_err());
        assert!(r.play_keys("Ana").iter().all(|k| k.parent.is_none()));

        // It makes one for a game again and again: the last one counts. And however many it makes, only its own make room.
        r.remove_all_devices("Ana").unwrap();
        let (_, mine) = r.add_app_key("Ana", "starblazer", Some("starblazer"), "PC", 1).unwrap();
        let ((_, dock), (_, other)) = (launcher(300_000), launcher(300_000));
        let (_, theirs) = give(&other, Some("starblazer"), 300_000).unwrap();
        let (_, before) = give(&dock, Some("starblazer"), 300_000).unwrap();
        for _ in 0..MAX_PLAY_KEYS_PER_GAME + 1 {
            give(&dock, Some("starblazer"), 300_000).unwrap();
        }
        assert!(cred(&before).is_err() && r.play_keys("Ana").len() == 5);
        for n in 0..MAX_PLAY_KEYS + 5 {
            give(&dock, Some(&format!("game-{n}")), 300_000).unwrap();
        }
        assert_eq!(r.play_keys("Ana").len(), 4 + MAX_PLAY_KEYS);
        assert!([&mine, &dock, &other, &theirs].into_iter().all(|k| cred(k).is_ok()));
    }

    /// One game can't push another's keys out, and the one unused the longest goes first.
    #[test]
    fn so_many_play_keys_and_the_one_unused_the_longest_goes() {
        let r = Registry::open(None, &[], 0).unwrap();
        let pin = r.register("Ana", 1, false).unwrap();
        let (_, me) = r.login_cred("Ana", &pin, 1).unwrap();
        let (_, other) = r.add_play_key("Ana", &me, Some("mkwmp"), 1).unwrap();
        let keys: Vec<String> = (0..MAX_PLAY_KEYS_PER_GAME as u64).map(|n| r.add_play_key("Ana", &me, Some("starfoxmp"), 10 + n).unwrap().1).collect();
        assert!(r.login_cred("Ana", &keys[0], 100_000).is_ok(), "the first is used again");
        let (_, new) = r.add_play_key("Ana", &me, Some("starfoxmp"), 100_001).unwrap();
        assert_eq!(r.play_keys("Ana").len(), MAX_PLAY_KEYS_PER_GAME + 1);
        for (key, stays) in [(&other, true), (&keys[0], true), (&keys[1], false), (&keys[2], true), (&new, true)] {
            assert_eq!(r.login_cred("Ana", key, 100_002).is_ok(), stays);
        }
        for n in 0..MAX_PLAY_KEYS as u64 + 5 {
            r.add_play_key("Ana", &me, Some(&format!("game-{n}")), 200_000 + n).unwrap();
        }
        assert_eq!(r.play_keys("Ana").len(), MAX_PLAY_KEYS);
    }
}
