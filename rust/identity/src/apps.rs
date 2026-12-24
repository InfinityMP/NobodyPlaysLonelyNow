// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Apps (`[apps]`, docs/identity-provider.md "Apps"): whoever brings a game to this network registers it, and passes that
//! name a game are signed for registered ones alone.
//!
//! An app is a game, a mod or a launcher, and belongs to one account. Its id is the id its passes name. It has two kinds
//! of keys:
//!
//! - an **app key**, `app_<id>_<24 hex digits>`, in every copy of the game. It is public. A sign-in begun with it shows the
//!   player, on the network's site, whom they give what ([`crate::site`]).
//! - a **secret key** for each of its servers, `secret_<id>_<43 characters>`: the seed of the Ed25519 key the server signs
//!   with. It is shown once, and only its public half is kept, so nobody can read one out of the database. A server that
//!   has a key of its own registers its public half instead.
//!
//! A new app is in `test`: its developer plays it, and those who opened its test link. An operator approves it once and it
//! is `public`. It can be `paused` (by its developer, a moderator or an operator) and `banned` (by an operator, alone or
//! with its developer and all they have). Whatever is done to an app is in its history, which can only grow. A developer's
//! ban is on the account and on its Discord account: neither a new gamertag nor a new account is a way around it.
//!
//! What players see of an app, its name, its description, its picture, its authors and its links, is what an operator last
//! looked at: a public app that takes another's name shows it to nobody before.
//!
//! This file has the rules and the tables; [`crate::site`] the calls the network's site makes.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::response::Response;
use base64::Engine;
use rand::Rng;
use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::http::{error, Accounts};
use crate::registry::{clean_text, Registry, RegistryError};
use crate::token::valid_audience;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub const KINDS: [&str; 2] = ["game", "launcher"];
/// What a game's app is: a multiplayer mod for a game that is there without it, or a whole recomp that has multiplayer built in.
pub const FORMS: [&str; 2] = ["mod", "recomp"];
pub const MAX_AUTHORS: usize = 8;
/// More than any game's number on SteamGridDB.
const MAX_ART: u64 = 1_000_000_000;
/// Which servers an app's passes are good for: it has none, those with a registered key, or whoever runs one.
pub const SERVERS: [&str; 3] = ["none", "listed", "anyone"];
/// App keys in use at once: one, and the next while players update.
pub const MAX_KEYS: usize = 3;
pub const MAX_SERVERS: usize = 64;
pub const MAX_IMAGE: usize = 256 * 1024;
const MAX_LINK: usize = 200;
/// The sides of an app's image, in pixels: it is square.
pub const IMAGE_SIDE: std::ops::RangeInclusive<u32> = 128..=1024;
/// What a developer may change in a day: the history keeps all of it.
const MAX_CHANGES: i64 = 300;
/// How long after a pause or a ban its developer may appeal, once.
pub const APPEAL_SECS: u64 = 30 * 86_400;
/// A pass for a room, which has no address: `https://<code>.room.infinity.invalid`.
const ROOM: &str = ".room.infinity.invalid";
/// A pass for the network's own service, to ask it something as the player.
const SELF: &str = "https://me.infinity.invalid";
/// Words in an app's id or name that only an operator may use.
const OURS: [&str; 3] = ["infinity", "official", "npln"];
const OUR_IDS: [&str; 8] = ["admin", "api", "app", "apps", "beholder", "identity", "launcher", "test"];

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS apps (
        id            TEXT PRIMARY KEY,
        name          TEXT NOT NULL,
        kind          TEXT NOT NULL,
        description   TEXT NOT NULL,
        image         TEXT NOT NULL DEFAULT '',   -- the SHA-256 of app_images.bytes
        owner         TEXT NOT NULL,              -- the account id of its developer
        contact       TEXT NOT NULL,
        rooms         INTEGER NOT NULL,
        servers       TEXT NOT NULL,
        game_source   TEXT NOT NULL,
        server_source TEXT NOT NULL,
        records       TEXT NOT NULL,
        public        INTEGER,                    -- approved, when
        asked         INTEGER,                    -- waits for approval, since when
        looked        INTEGER NOT NULL DEFAULT 0, -- an operator last looked at it
        hold          TEXT NOT NULL DEFAULT '',   -- paused | banned
        hold_role     TEXT NOT NULL DEFAULT '',
        hold_who      TEXT NOT NULL DEFAULT '',   -- a Discord id
        hold_reason   TEXT NOT NULL DEFAULT '',
        hold_at       INTEGER NOT NULL DEFAULT 0,
        test_code     TEXT NOT NULL DEFAULT '',
        created       INTEGER NOT NULL,
        changed       INTEGER NOT NULL,
        seen_name        TEXT NOT NULL DEFAULT '', -- as an operator last looked at it: what players see once it is public
        seen_description TEXT NOT NULL DEFAULT '',
        seen_image       TEXT NOT NULL DEFAULT '',
        form          TEXT NOT NULL DEFAULT 'mod',
        steamgriddb   INTEGER NOT NULL DEFAULT 0, -- the game's number there, for its art
        authors       TEXT NOT NULL DEFAULT '[]', -- Author, as JSON
        seen_more     TEXT NOT NULL DEFAULT ''    -- Shown, as an operator last looked at it
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS apps_owner ON apps(owner);
    CREATE TABLE IF NOT EXISTS app_images (       -- the one it has, and the one players see
        app   TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        hash  TEXT NOT NULL,
        type  TEXT NOT NULL,
        bytes BLOB NOT NULL,
        PRIMARY KEY (app, hash)
    );
    CREATE TABLE IF NOT EXISTS app_keys (
        key     TEXT PRIMARY KEY,
        app     TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        created INTEGER NOT NULL,
        ended   INTEGER
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS app_servers (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        app        TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        public_key TEXT NOT NULL,                 -- another app may name the same one: it says nothing about this app
        name       TEXT NOT NULL,
        address    TEXT NOT NULL,
        created    INTEGER NOT NULL,
        ended      INTEGER,
        UNIQUE (app, public_key)
    );
    CREATE INDEX IF NOT EXISTS app_servers_app ON app_servers(app);
    CREATE TABLE IF NOT EXISTS app_testers (
        app   TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        uid   TEXT NOT NULL,
        added INTEGER NOT NULL,
        PRIMARY KEY (app, uid)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS developers (       -- the banned ones
        uid     TEXT PRIMARY KEY,
        discord TEXT NOT NULL,                    -- the Discord account of that account, whatever gamertag it gets next
        banned  INTEGER NOT NULL,
        who     TEXT NOT NULL,
        reason  TEXT NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS verified_developers ( -- an operator knows who they are
        uid TEXT PRIMARY KEY,
        at  INTEGER NOT NULL,
        who TEXT NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS app_appeals (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        app       TEXT NOT NULL,                  -- '': of the developer's ban
        developer TEXT NOT NULL,
        text      TEXT NOT NULL,
        at        INTEGER NOT NULL,
        about     INTEGER NOT NULL,               -- when that pause or ban was
        decided   INTEGER,
        lifted    INTEGER NOT NULL DEFAULT 0,
        answer    TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS app_history (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        at        INTEGER NOT NULL,
        app       TEXT NOT NULL,                  -- '': about the developer
        developer TEXT NOT NULL,
        role      TEXT NOT NULL,                  -- developer | moderator | operator
        who       TEXT NOT NULL,                  -- a Discord id; never shown
        what      TEXT NOT NULL,
        detail    TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS app_history_app ON app_history(app);
    CREATE INDEX IF NOT EXISTS app_history_developer ON app_history(developer, at);
    CREATE TRIGGER IF NOT EXISTS app_history_is_kept BEFORE DELETE ON app_history BEGIN SELECT RAISE(ABORT, 'the history only grows'); END;
    CREATE TRIGGER IF NOT EXISTS app_history_is_final BEFORE UPDATE ON app_history BEGIN SELECT RAISE(ABORT, 'the history only grows'); END;
";

/// A refusal: how it is answered, and a sentence for whoever asked (at most 200 characters: mods show it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl From<rusqlite::Error> for Refused {
    fn from(e: rusqlite::Error) -> Self {
        eprintln!("identity: apps: {e}");
        no(500, "REGISTRY_ERROR", "that could not be saved; try again")
    }
}

impl From<Refused> for Response {
    fn from(r: Refused) -> Self {
        error(r.status, r.code, r.message)
    }
}

pub(crate) fn no(status: u16, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status: StatusCode::from_u16(status).expect("a status"), code, message: message.into() }
}

pub(crate) type Done<T> = Result<T, Refused>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Developer,
    Moderator,
    Operator,
}

impl Role {
    pub fn word(self) -> &'static str {
        match self {
            Role::Developer => "developer",
            Role::Moderator => "moderator",
            Role::Operator => "operator",
        }
    }
}

/// Who does something to an app, and as what.
#[derive(Debug, Clone)]
pub struct Actor {
    pub discord: String,
    pub uid: String,
    pub role: Role,
}

/// What is known of who moderates.
#[derive(Clone, Copy)]
struct Known {
    yes: bool,
    /// When Discord said so, and when it was last asked.
    told: u64,
    asked: u64,
}

/// `[apps]`, its token read.
#[derive(Default)]
pub struct Apps {
    /// What the site sends.
    pub token: String,
    /// The site's address.
    pub site: String,
    pub operators: Vec<String>,
    pub moderator_role: Option<String>,
    pub unnamed_for: Option<Vec<String>>,
    /// Every sign-in names its app ([`config::AppsCfg::unnamed_sign_in`]).
    pub sign_in_needs_key: bool,
    pub testers: usize,
    pub per_developer: usize,
    /// What operators approve needs a seal by this key ([`crate::seal`]).
    pub seal_key: Option<String>,
    /// The games the network has already ([`crate::first_apps`]) aren't in: until they are, nobody else makes an app, or one of
    /// their ids would be gone.
    pub incomplete: std::sync::atomic::AtomicBool,
    /// The sign-ins that named no app, by client.
    pub(crate) keyless: crate::usage::Usage,
    /// Who has the moderators' role.
    roles: Mutex<HashMap<String, Known>>,
    /// The public apps' names, until one changes.
    names: Mutex<Option<Arc<BTreeMap<String, String>>>>,
    /// What everybody may read ([`crate::site`]), and when it was made.
    pub(crate) list: Mutex<Option<(u64, axum::body::Bytes)>>,
    /// What a console and the launcher read ([`crate::crossplay`]), by platform, and how often anything changed: what is made
    /// meanwhile is old already.
    pub(crate) crossplay: Mutex<HashMap<&'static str, crate::crossplay::Kept>>,
    changes: std::sync::atomic::AtomicU64,
}

/// How old Discord's word on a role may be for something to be done with it, and for a page to go by it.
pub(crate) const ROLE_MS: u64 = 5 * 60_000;
pub(crate) const ROLE_SHOWN_MS: u64 = 60 * 60_000;
/// While Discord doesn't answer: how long its last word counts, and how soon it is asked again.
const ROLE_KEPT_MS: u64 = 60 * 60_000;
const ROLE_RETRY_MS: u64 = 60_000;

impl Apps {
    pub fn from_config(cfg: &config::AppsCfg) -> Result<Self, String> {
        let p = &cfg.site_token_file;
        let token = std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?.trim().to_string();
        if token.len() < 32 {
            return Err(format!("{}: the site's token must be at least 32 characters", p.display()));
        }
        Ok(Self {
            token,
            site: cfg.site_url.clone(),
            operators: cfg.operators.clone(),
            moderator_role: cfg.moderator_role.clone(),
            unnamed_for: cfg.unnamed_for.clone(),
            sign_in_needs_key: !cfg.unnamed_sign_in,
            seal_key: cfg.seal_key.as_deref().map(public_key).transpose().map_err(|_| "apps.seal_key is the public key that `server seal new-key` showed")?,
            testers: cfg.testers,
            per_developer: cfg.per_developer,
            ..Self::default()
        })
    }

    pub fn operates(&self, discord: &str) -> bool {
        self.operators.iter().any(|o| o == discord)
    }

    /// Whether this Discord account has the moderators' role, going by an answer of Discord's that is `max_age` old at most.
    /// When Discord doesn't answer: what it said within the hour, else no.
    pub async fn moderates(&self, a: &Accounts, discord: &str, max_age: u64) -> bool {
        let (Some(role), Some(o)) = (&self.moderator_role, a.oauth()) else { return false };
        let Some(guild) = &o.guild_id else { return false };
        let now = a.now();
        let known = self.roles.lock().unwrap().get(discord).copied();
        let last = known.is_some_and(|k| k.yes && now.saturating_sub(k.told) < ROLE_KEPT_MS);
        match known {
            Some(k) if now.saturating_sub(k.told) < max_age => return k.yes,
            Some(k) if now.saturating_sub(k.asked) < ROLE_RETRY_MS => return last,
            _ => {}
        }
        let new = match o.api.roles(guild, discord).await {
            Ok(roles) => Known { yes: roles.contains(role), told: now, asked: now },
            Err(e) => {
                eprintln!("identity: who moderates: {e}");
                Known { yes: last, told: known.map_or(0, |k| k.told), asked: now }
            }
        };
        let mut kept = self.roles.lock().unwrap();
        kept.retain(|_, k| now.saturating_sub(k.asked) < ROLE_KEPT_MS);
        kept.insert(discord.into(), new);
        new.yes
    }
    /// The public apps' names by id.
    pub(crate) fn names(&self, r: &Registry) -> Arc<BTreeMap<String, String>> {
        self.names.lock().unwrap().get_or_insert_with(|| Arc::new(r.public_app_names())).clone()
    }

    pub(crate) fn name_of(&self, r: &Registry, id: &str) -> Option<String> {
        self.names(r).get(id).cloned()
    }

    pub(crate) fn changed(&self) {
        *self.names.lock().unwrap() = None;
        *self.list.lock().unwrap() = None;
        let mut kept = self.crossplay.lock().unwrap();
        self.changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        kept.clear();
    }

    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Keeps a platform's list, unless something changed since it was begun: `changes` then.
    pub(crate) fn keep_crossplay(&self, platform: &'static str, list: crate::crossplay::Kept, changes: u64) {
        let mut kept = self.crossplay.lock().unwrap();
        if self.changes() == changes {
            kept.insert(platform, list);
        }
    }
}

/// A name as an eye in a hurry reads it: no case, no accents, no spaces, a 0 for an o.
pub(crate) fn alike(name: &str) -> String {
    let c = |c: char| match crate::oauth::fold(c).to_ascii_lowercase() {
        '0' => 'o',
        '1' | 'l' | '!' | '|' => 'i',
        '3' => 'e',
        '4' | '@' => 'a',
        '5' | '$' => 's',
        '7' => 't',
        c => c,
    };
    name.chars().map(c).filter(|c| c.is_alphanumeric()).collect()
}

/// Whether it sounds like the network's own.
pub(crate) fn sounds_like_ours(name: &str) -> bool {
    let name = alike(name);
    OURS.iter().any(|w| name.contains(&alike(w)))
}

/// What a name is written with: Latin letters, digits and plain signs. A letter of another script can pass for one of these.
pub(crate) fn plain_name(name: &str) -> bool {
    name.chars().all(|c| matches!(c, ' '..='~' | '\u{c0}'..='\u{17f}' | '\u{2013}' | '\u{2014}' | '\u{2019}' | '\u{2122}' | '\u{ae}') && !matches!(c, '"' | '\\' | '{' | '}' | '\u{d7}' | '\u{f7}'))
}

/// An app's id: 3 to 24 of a-z 0-9.
pub fn valid_id(id: &str) -> bool {
    (3..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill(&mut b[..]);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A server's public key as it is kept: base64url without padding, from that or from plain base64.
pub(crate) fn public_key(sent: &str) -> Done<String> {
    let plain: String = sent.trim().trim_end_matches('=').chars().map(|c| if c == '+' { '-' } else if c == '/' { '_' } else { c }).collect();
    let bytes: Option<[u8; 32]> = B64.decode(&plain).ok().and_then(|b| b.try_into().ok());
    let good = bytes.is_some_and(|b| ed25519_dalek::VerifyingKey::from_bytes(&b).is_ok_and(|k| !k.is_weak()));
    good.then_some(plain).ok_or_else(|| no(400, "KEY_INVALID", "a server's public key is 43 characters: its log shows it when it starts"))
}

/// A new secret key for a server of `app`, and its public half.
fn secret_key(app: &str) -> (String, String) {
    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill(&mut seed);
    let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
    (format!("secret_{app}_{}", B64.encode(seed)), B64.encode(public.as_bytes()))
}

/// The columns that a database from before them lacks.
pub(crate) const SINCE_FORMS: &str = "
    ALTER TABLE apps ADD COLUMN form TEXT NOT NULL DEFAULT 'mod';
    ALTER TABLE apps ADD COLUMN steamgriddb INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE apps ADD COLUMN authors TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE apps ADD COLUMN seen_more TEXT NOT NULL DEFAULT '';
    UPDATE apps SET form = '' WHERE kind = 'launcher';
    UPDATE apps SET seen_more = json_object('form', form, 'gameSource', game_source, 'serverSource', server_source) WHERE public IS NOT NULL;
";

/// Who made an app: a name, and a page of theirs if they want one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    #[serde(default)]
    pub link: String,
}

/// What players see of an app besides its name, its description and its picture.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Shown {
    pub form: String,
    pub steamgriddb: u64,
    pub authors: Vec<Author>,
    pub game_source: String,
    pub server_source: String,
}

/// One app, as it is kept.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub description: String,
    pub image: String,
    #[serde(skip)]
    pub owner: String,
    /// The gamertag of its developer; `None`: that account is gone.
    pub developer: Option<String>,
    pub contact: String,
    pub rooms: bool,
    pub servers: String,
    pub game_source: String,
    pub server_source: String,
    /// The server that answers for its leaderboards and careers, when that isn't the one played on.
    pub records: String,
    /// Approved, when.
    pub public: Option<u64>,
    /// Waits for approval, since when.
    pub asked: Option<u64>,
    #[serde(skip)]
    pub looked: u64,
    #[serde(skip)]
    pub hold: String,
    pub hold_role: String,
    #[serde(skip)]
    pub hold_who: String,
    pub hold_reason: String,
    pub hold_at: u64,
    #[serde(skip)]
    pub test_code: String,
    pub created: u64,
    pub changed: u64,
    /// Its developer is banned, with all their apps.
    pub developer_banned: bool,
    /// An operator knows who its developer is.
    pub developer_verified: bool,
    /// Where players can get something of it ([`crate::crossplay`]): `pc`, `switch`; and how much waits for approval.
    pub platforms: Vec<String>,
    pub patches_waiting: u64,
    /// What players see of it once it is public: what an operator last looked at.
    pub seen_name: String,
    pub seen_description: String,
    pub seen_image: String,
    /// One of [`FORMS`]; empty for a launcher.
    pub form: String,
    /// The game's number on SteamGridDB, for its cover on the network's site; 0: none given.
    pub steamgriddb: u64,
    /// Who made it; none: its developer.
    pub authors: Vec<Author>,
    /// Like `seen_name`: the rest of what players see.
    pub seen: Shown,
}

/// The ban of the account $uid, or of its Discord account: `d` in a query of `developers d`.
macro_rules! ban_of {
    ($uid:literal) => {
        concat!(
            "(d.uid = ", $uid, " OR (d.discord <> '' AND d.discord = COALESCE(
                (SELECT COALESCE(p.discord_id, p.discord_ever) FROM profiles p WHERE p.uid = ", $uid, "),
                (SELECT g.discord_id FROM deleted_accounts g WHERE g.uid = ", $uid, "))))"
        )
    };
}

const APP: &str = concat!(
    "SELECT a.id, a.name, a.kind, a.description, a.image, a.owner, (SELECT p.name FROM profiles p WHERE p.uid = a.owner), a.contact,
    a.rooms, a.servers, a.game_source, a.server_source, a.records, a.public, a.asked, a.looked, a.hold, a.hold_role, a.hold_who, a.hold_reason,
    a.hold_at, a.test_code, a.created, a.changed, EXISTS (SELECT 1 FROM developers d WHERE ",
    ban_of!("a.owner"),
    "), a.seen_name, a.seen_description, a.seen_image, EXISTS (SELECT 1 FROM verified_developers v WHERE v.uid = a.owner),
    (SELECT group_concat(c.platform ORDER BY c.platform) FROM app_crossplay c WHERE c.app = a.id
         AND EXISTS (SELECT 1 FROM app_patches p WHERE p.app = c.app AND p.platform = c.platform AND p.state = 'approved')),
    (SELECT COUNT(*) FROM app_patches p WHERE p.app = a.id AND p.state = 'waiting'), a.form, a.steamgriddb, a.authors, a.seen_more FROM apps a"
);

fn app_row(r: &Row) -> rusqlite::Result<App> {
    let n = |i: usize| r.get::<_, i64>(i).map(|v| v as u64);
    let maybe = |i: usize| r.get::<_, Option<i64>>(i).map(|v| v.map(|v| v as u64));
    Ok(App {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        description: r.get(3)?,
        image: r.get(4)?,
        owner: r.get(5)?,
        developer: r.get(6)?,
        contact: r.get(7)?,
        rooms: r.get(8)?,
        servers: r.get(9)?,
        game_source: r.get(10)?,
        server_source: r.get(11)?,
        records: r.get(12)?,
        public: maybe(13)?,
        asked: maybe(14)?,
        looked: n(15)?,
        hold: r.get(16)?,
        hold_role: r.get(17)?,
        hold_who: r.get(18)?,
        hold_reason: r.get(19)?,
        hold_at: n(20)?,
        test_code: r.get(21)?,
        created: n(22)?,
        changed: n(23)?,
        developer_banned: r.get(24)?,
        seen_name: r.get(25)?,
        seen_description: r.get(26)?,
        seen_image: r.get(27)?,
        developer_verified: r.get(28)?,
        platforms: r.get::<_, Option<String>>(29)?.map(|c| c.split(',').map(String::from).collect()).unwrap_or_default(),
        patches_waiting: n(30)?,
        form: r.get(31)?,
        steamgriddb: n(32)?,
        authors: serde_json::from_str(&r.get::<_, String>(33)?).unwrap_or_default(),
        seen: serde_json::from_str(&r.get::<_, String>(34)?).unwrap_or_default(),
    })
}

impl App {
    /// `test`, `public`, `paused` or `banned`. An app whose developer has deleted their account is paused: nobody answers
    /// for it.
    pub fn state(&self) -> &'static str {
        match () {
            _ if self.hold == "banned" || self.developer_banned => "banned",
            _ if self.hold == "paused" || self.developer.is_none() => "paused",
            _ if self.public.is_some() => "public",
            _ => "test",
        }
    }

    pub fn is_launcher(&self) -> bool {
        self.kind == "launcher"
    }

    /// What players see of it: its name, its description, its picture. Of one that isn't public, what it has.
    pub fn face(&self) -> [&str; 3] {
        if self.public.is_some() {
            [&self.seen_name, &self.seen_description, &self.seen_image]
        } else {
            [&self.name, &self.description, &self.image]
        }
    }

    /// The rest of what players see of it, like [`App::face`].
    pub fn shown(&self) -> Shown {
        if self.public.is_some() { self.seen.clone() } else { self.as_it_is() }
    }

    fn as_it_is(&self) -> Shown {
        let (form, authors) = (self.form.clone(), self.authors.clone());
        Shown { form, steamgriddb: self.steamgriddb, authors, game_source: self.game_source.clone(), server_source: self.server_source.clone() }
    }

    /// Players may read that we know who its developer is.
    pub fn verified(&self) -> bool {
        self.developer_verified && self.developer.is_some() && !self.developer_banned
    }

    pub fn title(&self) -> &str {
        self.face()[0]
    }

    /// It changed `now`: later than its last change and the last look at it, also within the same second, so that whoever
    /// approves it approves what they saw.
    fn changes(&mut self, now: u64) {
        self.changed = now.max(self.changed + 1).max(self.looked + 1);
    }

    /// An operator looked at it as it is.
    fn seen(&mut self, tx: &Transaction, now: u64) -> Done<()> {
        self.looked = now.max(self.changed);
        (self.seen_name, self.seen_description, self.seen_image) = (self.name.clone(), self.description.clone(), self.image.clone());
        self.seen = self.as_it_is();
        self.drop_images(tx)
    }

    fn drop_images(&self, tx: &Transaction) -> Done<()> {
        tx.execute("DELETE FROM app_images WHERE app = ?1 AND hash NOT IN (?2, ?3)", params![self.id, self.image, self.seen_image])?;
        Ok(())
    }

    /// Why nobody signs in to it or plays it now, for the player; a test app's players are looked at elsewhere.
    pub(crate) fn closed(&self) -> Done<()> {
        match self.state() {
            "banned" => Err(no(403, "APP_BANNED", format!("{} can't be played online any more.", self.title()))),
            "paused" => Err(no(403, "APP_PAUSED", format!("Online play for {} is paused for now.", self.title()))),
            _ => Ok(()),
        }
    }

    /// What it lacks before an operator can approve it.
    fn ready(&self) -> Done<()> {
        let lacks = match () {
            _ if self.game_source.is_empty() => "the link to its source code",
            _ if self.server_source.is_empty() && (self.servers != "none" || !self.records.is_empty()) => "the link to its server's source code",
            _ if self.description.is_empty() => "a description",
            _ if self.image.is_empty() => "an image",
            _ if self.steamgriddb == 0 && !self.is_launcher() => "the number of its game on SteamGridDB, for the cover",
            _ => return Ok(()),
        };
        Err(no(409, "APP_NOT_READY", format!("Before {} can be approved, it needs {lacks}.", self.name)))
    }

    /// What everybody may read of it: Beholder, launchers, the site. Of one in test only what a directory needs.
    pub fn told(&self, servers: &[Server]) -> Value {
        let state = self.state();
        let mut v = json!({"id": self.id, "kind": self.kind, "state": state, "rooms": self.rooms, "servers": self.servers});
        let open = self.public.is_some();
        v["serverKeys"] = servers
            .iter()
            .filter(|s| s.ended.is_none())
            .map(|s| if open { json!({"publicKey": s.public_key, "name": s.name, "address": s.address}) } else { json!({"publicKey": s.public_key}) })
            .collect();
        if open {
            let [name, description, image] = self.face();
            v["name"] = json!(name);
            v["description"] = json!(description);
            v["image"] = json!(image);
            v["developer"] = json!(self.developer);
            v["verified"] = json!(self.verified());
            v["platforms"] = json!(self.platforms);
            v["records"] = json!(self.records);
            let shown = self.shown();
            v["source"] = json!({"game": shown.game_source, "server": shown.server_source});
            let developer = || self.developer.iter().map(|d| Author { name: d.clone(), link: String::new() }).collect();
            v["authors"] = json!(if shown.authors.is_empty() { developer() } else { shown.authors });
            if !self.is_launcher() {
                v["form"] = json!(shown.form);
                v["steamgriddb"] = json!(shown.steamgriddb);
            }
        }
        v
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: i64,
    pub public_key: String,
    pub name: String,
    pub address: String,
    pub created: u64,
    pub ended: Option<u64>,
}

/// What a developer writes about an app; what is left out stays as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fields {
    pub name: Option<String>,
    pub description: Option<String>,
    pub contact: Option<String>,
    pub rooms: Option<bool>,
    pub servers: Option<String>,
    pub game_source: Option<String>,
    pub server_source: Option<String>,
    pub records: Option<String>,
    pub form: Option<String>,
    pub steamgriddb: Option<u64>,
    pub authors: Option<Vec<Author>>,
}

/// Who made an app, as its developer writes it.
fn authors(sent: &[Author]) -> Done<Vec<Author>> {
    if sent.len() > MAX_AUTHORS {
        return Err(no(400, "APP_INVALID", format!("an app names at most {MAX_AUTHORS} authors")));
    }
    let one = |a: &Author| {
        let name = clean_text(&a.name, 200).replace('\n', " ");
        if !(2..=40).contains(&name.chars().count()) || !plain_name(&name) {
            return Err(no(400, "APP_INVALID", "an author's name has 2 to 40 letters, digits and plain signs: no quotes, backslashes or braces"));
        }
        Ok(Author { name, link: link(&a.link, "an author's page", MAX_LINK)? })
    };
    sent.iter().map(one).collect()
}

/// A link that somebody typed, or nothing.
pub(crate) fn link(sent: &str, what: &str, most: usize) -> Done<String> {
    let l = sent.trim();
    let plain = l.bytes().all(|b| b.is_ascii_graphic() && !b"\"'<>\\{}`^|".contains(&b));
    let host = l.strip_prefix("https://").is_some_and(|r| r.split('/').next().is_some_and(|h| h.contains('.') && !h.contains('@')));
    if l.is_empty() || (host && plain && l.len() <= most) {
        return Ok(l.to_string());
    }
    Err(no(400, "APP_INVALID", format!("{what} is a link that starts with https://, of at most {most} characters")))
}

impl Fields {
    /// Writes them into `app`: which ones changed, for the history (the contact only by its name).
    fn write(&self, app: &mut App, role: Role) -> Done<Vec<String>> {
        let was = app.clone();
        if let Some(n) = &self.name {
            let n = clean_text(n, 200).replace('\n', " ");
            // Released mods read names without a full JSON parser.
            if !(2..=40).contains(&n.chars().count()) || n.len() > config::GAME_NAME_MAX || !plain_name(&n) {
                return Err(no(400, "APP_INVALID", "a name has 2 to 40 letters, digits and plain signs: no quotes, backslashes or braces"));
            }
            if role != Role::Operator && n != was.name && sounds_like_ours(&n) {
                return Err(no(400, "APP_NAME_OURS", "a name can't sound like the network's own: leave out \"Infinity\" and \"official\""));
            }
            app.name = n;
        }
        if let Some(d) = &self.description {
            let d = clean_text(d, 1000).replace('\n', " ");
            if d.chars().count() > 300 {
                return Err(no(400, "APP_INVALID", "a description has at most 300 characters"));
            }
            app.description = d;
        }
        if let Some(c) = &self.contact {
            let c = clean_text(c, 200).replace('\n', " ");
            let mail = c.split_once('@').is_some_and(|(who, host)| !who.is_empty() && host.contains('.') && !c.contains(' '));
            if c.len() > 120 || !(mail || (c.starts_with("https://") && link(&c, "", MAX_LINK).is_ok())) {
                return Err(no(400, "APP_INVALID", "a contact is an e-mail address, or a link that starts with https://"));
            }
            app.contact = c;
        }
        if let Some(l) = &self.game_source {
            app.game_source = link(l, "the source of the game", MAX_LINK)?;
        }
        if let Some(l) = &self.server_source {
            app.server_source = link(l, "the source of the server", MAX_LINK)?;
        }
        if let Some(r) = &self.records {
            let r = r.trim().trim_end_matches('/').to_ascii_lowercase();
            if !(r.is_empty() || (r.starts_with("https://") && valid_audience(&r))) {
                return Err(no(400, "APP_INVALID", "a records server is an address like https://records.example.net, with nothing after it"));
            }
            app.records = r;
        }
        if let Some(s) = &self.servers {
            if !SERVERS.contains(&s.as_str()) {
                return Err(no(400, "APP_INVALID", format!("servers is one of {}", SERVERS.join(", "))));
            }
            app.servers = s.clone();
        }
        app.rooms = self.rooms.unwrap_or(app.rooms);
        if let Some(f) = &self.form {
            if !FORMS.contains(&f.as_str()) {
                return Err(no(400, "APP_INVALID", format!("form is one of {}", FORMS.join(", "))));
            }
            app.form = f.clone();
        }
        if let Some(n) = self.steamgriddb {
            if n > MAX_ART {
                return Err(no(400, "APP_INVALID", "that is no game's number on SteamGridDB"));
            }
            app.steamgriddb = n;
        }
        if let Some(a) = &self.authors {
            app.authors = authors(a)?;
        }
        if app.is_launcher() {
            (app.rooms, app.servers, app.records) = (false, "none".into(), String::new());
            (app.form, app.steamgriddb) = (String::new(), 0);
        }
        if app.public.is_some() {
            app.ready()?; // it stays what was approved
        }
        let yes_no = |b: bool| if b { "yes" } else { "no" }.to_string();
        let told = [
            ("name", was.name, app.name.clone()),
            ("rooms", yes_no(was.rooms), yes_no(app.rooms)),
            ("servers", was.servers, app.servers.clone()),
            ("source of the game", was.game_source, app.game_source.clone()),
            ("source of the server", was.server_source, app.server_source.clone()),
            ("records server", was.records, app.records.clone()),
            ("what it is", was.form, app.form.clone()),
            ("game on SteamGridDB", number(was.steamgriddb), number(app.steamgriddb)),
            ("authors", named(&was.authors), named(&app.authors)),
        ];
        let mut changed: Vec<String> = told.into_iter().filter(|(_, a, b)| a != b).map(|(k, a, b)| format!("{k}: {} -> {}", or_none(&a), or_none(&b))).collect();
        changed.extend([("description", was.description != app.description), ("contact", was.contact != app.contact)].iter().filter(|(_, c)| *c).map(|(k, _)| k.to_string()));
        Ok(changed)
    }
}

fn number(n: u64) -> String {
    if n == 0 { String::new() } else { n.to_string() }
}

fn named(authors: &[Author]) -> String {
    let one = |a: &Author| if a.link.is_empty() { a.name.clone() } else { format!("{} ({})", a.name, a.link) };
    authors.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn or_none(s: &str) -> &str {
    if s.is_empty() { "none" } else { s }
}

/// A PNG, JPEG or WebP picture: its type and its sides.
fn picture(b: &[u8]) -> Option<(&'static str, u32, u32)> {
    let be16 = |i: usize| b.get(i..i + 2).map(|x| u32::from(u16::from_be_bytes([x[0], x[1]])));
    let be32 = |i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    let le24 = |i: usize| b.get(i..i + 3).map(|x| u32::from_le_bytes([x[0], x[1], x[2], 0]));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16) == Some(b"IHDR") {
        return Some(("image/png", be32(16)?, be32(20)?));
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return match b.get(12..16)? {
            b"VP8X" => Some(("image/webp", le24(24)? + 1, le24(27)? + 1)),
            b"VP8 " => Some(("image/webp", le24(26)? & 0x3fff, (le24(27)? >> 8) & 0x3fff)),
            b"VP8L" => {
                let n = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
                Some(("image/webp", (n & 0x3fff) + 1, ((n >> 14) & 0x3fff) + 1))
            }
            _ => None,
        };
    }
    if b.starts_with(&[0xff, 0xd8]) {
        // From one part to the next, up to the one with the size.
        let mut i = 2;
        while *b.get(i)? == 0xff {
            let part = *b.get(i + 1)?;
            if (0xc0..=0xcf).contains(&part) && ![0xc4, 0xc8, 0xcc].contains(&part) {
                return Some(("image/jpeg", be16(i + 7)?, be16(i + 5)?));
            }
            i += 2 + be16(i + 2)? as usize;
        }
    }
    None
}

/// One line of an app's history, or of a developer's.
#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub at: u64,
    pub app: String,
    pub role: String,
    pub what: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Appeal {
    pub id: i64,
    /// `None`: of the ban of the developer.
    pub app: Option<String>,
    pub developer: Option<String>,
    pub text: String,
    pub at: u64,
    pub decided: Option<u64>,
    pub lifted: bool,
    pub answer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Banned {
    /// `None`: they have no gamertag now.
    pub developer: Option<String>,
    /// One of their apps.
    pub app: Option<String>,
    pub at: u64,
    pub reason: String,
}

/// What somebody does to an app that needs no more than a reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The developer asks for approval, or takes that back.
    Ask,
    TakeBack,
    Pause,
    Resume,
    Approve,
    /// Not approved now; the reason says why.
    Refuse,
    Ban,
    Unban,
    /// An operator has seen what changed since the approval.
    Looked,
    /// The developer gives up an app that never was public.
    Delete,
}

impl Act {
    pub fn read(word: &str) -> Option<Act> {
        Some(match word {
            "ask" => Act::Ask,
            "take-back" => Act::TakeBack,
            "pause" => Act::Pause,
            "resume" => Act::Resume,
            "approve" => Act::Approve,
            "refuse" => Act::Refuse,
            "ban" => Act::Ban,
            "unban" => Act::Unban,
            "looked" => Act::Looked,
            "delete" => Act::Delete,
            _ => return None,
        })
    }
}

pub(crate) fn note(tx: &Transaction, app: &App, by: &Actor, what: &str, detail: &str, now: u64) -> Done<()> {
    line(tx, &app.id, &app.owner, by, what, detail, now)
}

fn line(tx: &Transaction, app: &str, developer: &str, by: &Actor, what: &str, detail: &str, now: u64) -> Done<()> {
    if by.role == Role::Developer {
        let day = now.saturating_sub(86_400) as i64;
        let sql = "SELECT COUNT(*) FROM app_history WHERE developer = ?1 AND at > ?2 AND role = 'developer'";
        if tx.query_row(sql, params![developer, day], |r| r.get::<_, i64>(0))? >= MAX_CHANGES {
            return Err(no(429, "TOO_MANY_CHANGES", "that is a lot of changes for one day; go on tomorrow"));
        }
    }
    tx.execute(
        "INSERT INTO app_history (at, app, developer, role, who, what, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![now as i64, app, developer, by.role.word(), by.discord, what, detail],
    )?;
    Ok(())
}

fn save(tx: &Transaction, a: &App) -> Done<()> {
    let n = |v: Option<u64>| v.map(|v| v as i64);
    tx.execute(
        "UPDATE apps SET name = ?2, description = ?3, image = ?4, contact = ?5, rooms = ?6, servers = ?7, game_source = ?8, server_source = ?9,
             records = ?10, public = ?11, asked = ?12, looked = ?13, hold = ?14, hold_role = ?15, hold_who = ?16, hold_reason = ?17, hold_at = ?18,
             test_code = ?19, changed = ?20, seen_name = ?21, seen_description = ?22, seen_image = ?23, form = ?24, steamgriddb = ?25, authors = ?26,
             seen_more = ?27 WHERE id = ?1",
        params![
            a.id, a.name, a.description, a.image, a.contact, a.rooms, a.servers, a.game_source, a.server_source, a.records, n(a.public), n(a.asked),
            a.looked as i64, a.hold, a.hold_role, a.hold_who, a.hold_reason, a.hold_at as i64, a.test_code, a.changed as i64, a.seen_name,
            a.seen_description, a.seen_image, a.form, a.steamgriddb as i64, json!(a.authors).to_string(), json!(a.seen).to_string()
        ],
    )?;
    Ok(())
}

pub(crate) fn find(tx: &Transaction, id: &str) -> Done<App> {
    tx.query_row(&format!("{APP} WHERE a.id = ?1"), [id], app_row).optional()?.ok_or_else(|| no(404, "APP_NOT_FOUND", "there is no such app"))
}

pub(crate) fn app_where(db: &rusqlite::Connection, clause: &str, p: impl rusqlite::Params) -> Done<Vec<App>> {
    let mut q = db.prepare(&format!("{APP} {clause}"))?;
    let rows = q.query_map(p, app_row)?.collect::<Result<_, _>>()?;
    Ok(rows)
}

/// No public app has a name that reads like this one's.
fn name_free(tx: &Transaction, app: &App) -> Done<()> {
    let mut q = tx.prepare("SELECT name, seen_name FROM apps WHERE public IS NOT NULL AND id <> ?1")?;
    let names = q.query_map([&app.id], |r| Ok([r.get::<_, String>(0)?, r.get(1)?]))?.collect::<Result<Vec<_>, _>>()?;
    let mine = alike(&app.name);
    match names.iter().flatten().find(|n| alike(n) == mine) {
        Some(n) => Err(no(409, "APP_NAME_TAKEN", format!("there is an app called {n} already"))),
        None => Ok(()),
    }
}

/// The app that is public, another than `id`, and has its server or its records server there. One that is banned holds nothing.
fn whose(db: &rusqlite::Connection, id: &str, address: &str) -> Done<Option<App>> {
    let mut q = db.prepare(&format!(
        "{APP} WHERE a.id <> ?1 AND a.public IS NOT NULL AND (lower(a.records) = lower(?2)
             OR EXISTS (SELECT 1 FROM app_servers s WHERE s.app = a.id AND s.ended IS NULL AND lower(s.address) = lower(?2)))"
    ))?;
    let apps = q.query_map([id, address], app_row)?.collect::<Result<Vec<_>, _>>()?;
    Ok(apps.into_iter().find(|a| a.state() != "banned"))
}

/// Nobody enters the address of another public app's server as their own: its players' passes would be good there. An
/// operator may, who knows whose it is.
fn address_free(tx: &Transaction, id: &str, address: &str, by: &Actor) -> Done<()> {
    if by.role == Role::Operator || address.is_empty() { Ok(()) } else { nobodys(tx, id, address) }
}

fn nobodys(tx: &Transaction, id: &str, address: &str) -> Done<()> {
    match whose(tx, id, address)? {
        Some(other) => Err(no(409, "ADDRESS_TAKEN", format!("{} has {address} already. If that is wrong, an operator can end it there", other.title()))),
        None => Ok(()),
    }
}

/// Before an app is public, or public again: what it has may have become another's since it entered it.
fn addresses_free(tx: &Transaction, app: &App) -> Done<()> {
    let mut q = tx.prepare("SELECT address FROM app_servers WHERE app = ?1 AND ended IS NULL")?;
    let mut at = q.query_map([&app.id], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
    at.push(app.records.clone());
    at.iter().filter(|a| !a.is_empty()).try_for_each(|address| nobodys(tx, &app.id, address))
}

/// Its developer alone, and not while they are banned.
pub(crate) fn owned(tx: &Transaction, id: &str, by: &Actor) -> Done<App> {
    let app = find(tx, id)?;
    match () {
        // As if there were none: whose app it is, is not for others.
        _ if app.owner != by.uid && by.role != Role::Operator => Err(no(404, "APP_NOT_FOUND", "there is no such app")),
        _ if app.state() == "banned" && by.role != Role::Operator => Err(no(403, "APP_BANNED", format!("{} is banned. You can appeal once, within 30 days.", app.name))),
        _ => Ok(app),
    }
}

pub(crate) fn reason(sent: &str, needed: bool) -> Done<String> {
    let r = clean_text(sent, 500);
    if needed && r.chars().count() < 5 {
        return Err(no(400, "REASON_NEEDED", "say why, in a sentence"));
    }
    Ok(r)
}

impl Registry {
    /// `f`, all of it or nothing.
    pub(crate) fn apps_tx<T>(&self, f: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    fn apps_where(&self, clause: &str, p: impl rusqlite::Params) -> Done<Vec<App>> {
        app_where(&self.db.lock().unwrap(), clause, p)
    }

    pub fn app(&self, id: &str) -> Done<Option<App>> {
        Ok(self.apps_where("WHERE a.id = ?1", [id])?.pop())
    }

    pub fn apps(&self) -> Done<Vec<App>> {
        self.apps_where("ORDER BY a.id", [])
    }

    pub fn apps_of(&self, uid: &str) -> Done<Vec<App>> {
        self.apps_where("WHERE a.owner = ?1 ORDER BY a.created, a.id", [uid])
    }

    fn public_app_names(&self) -> BTreeMap<String, String> {
        self.apps_where("WHERE a.public IS NOT NULL", []).unwrap_or_default().into_iter().map(|a| (a.title().to_string(), a.id)).map(|(name, id)| (id, name)).collect()
    }

    /// A new app in test, and its first app key.
    #[allow(clippy::too_many_arguments)]
    pub fn make_app(&self, id: &str, kind: &str, fields: &Fields, by: &Actor, most: usize, now: u64) -> Done<(App, String)> {
        self.apps_tx(|tx| Self::make_app_in(tx, id, kind, fields, by, most, now))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_app_in(tx: &Transaction, id: &str, kind: &str, fields: &Fields, by: &Actor, most: usize, now: u64) -> Done<(App, String)> {
        if !valid_id(id) {
            return Err(no(400, "APP_ID_INVALID", "an app's id has 3 to 24 small letters and digits"));
        }
        if by.role != Role::Operator && (OUR_IDS.contains(&id) || OURS.iter().any(|w| id.contains(w))) {
            return Err(no(409, "APP_ID_TAKEN", format!("the id {id} is taken")));
        }
        if !KINDS.contains(&kind) {
            return Err(no(400, "APP_INVALID", format!("kind is one of {}", KINDS.join(", "))));
        }
        if fields.name.is_none() || fields.contact.is_none() {
            return Err(no(400, "APP_INVALID", "an app needs a name and a contact"));
        }
        let mut app = App {
            id: id.into(), kind: kind.into(), servers: "none".into(), form: FORMS[0].into(), owner: by.uid.clone(), created: now, changed: now, ..App::default()
        };
        fields.write(&mut app, by.role)?;
        if banned(tx, &by.uid)?.is_some() {
            return Err(no(403, "DEVELOPER_BANNED", "this account may not make apps"));
        }
        name_free(tx, &app)?;
        address_free(tx, id, &app.records, by)?;
        let mine: i64 = tx.query_row("SELECT COUNT(*) FROM apps WHERE owner = ?1", [&by.uid], |r| r.get(0))?;
        if mine as usize >= most && by.role != Role::Operator {
            return Err(no(409, "TOO_MANY_APPS", format!("one developer has at most {most} apps")));
        }
        let made = tx.execute(
            "INSERT OR IGNORE INTO apps (id, name, kind, description, owner, contact, rooms, servers, game_source, server_source, records, created, changed,
                 form, steamgriddb, authors)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13, ?14, ?15)",
            params![
                app.id, app.name, app.kind, app.description, app.owner, app.contact, app.rooms, app.servers, app.game_source, app.server_source,
                app.records, now as i64, app.form, app.steamgriddb as i64, json!(app.authors).to_string()
            ],
        )?;
        if made == 0 {
            return Err(no(409, "APP_ID_TAKEN", format!("the id {id} is taken")));
        }
        note(tx, &app, by, "made", &app.name, now)?;
        let key = new_app_key(tx, &app, now)?;
        Ok((find(tx, id)?, key))
    }

    /// What its developer writes about it, changed.
    pub fn change_app(&self, id: &str, fields: &Fields, by: &Actor, now: u64) -> Done<App> {
        self.apps_tx(|tx| {
            let mut app = owned(tx, id, by)?;
            let (was, records) = (app.name.clone(), app.records.clone());
            let changed = fields.write(&mut app, by.role)?;
            if app.name != was {
                name_free(tx, &app)?;
            }
            if app.records != records {
                address_free(tx, id, &app.records, by)?;
            }
            if !changed.is_empty() {
                app.changes(now);
                save(tx, &app)?;
                note(tx, &app, by, "changed", &changed.join("; "), now)?;
            }
            Ok(app)
        })
    }

    pub fn set_app_image(&self, id: &str, bytes: &[u8], by: &Actor, now: u64) -> Done<App> {
        self.apps_tx(|tx| Self::set_app_image_in(tx, id, bytes, by, now))
    }

    pub(crate) fn set_app_image_in(tx: &Transaction, id: &str, bytes: &[u8], by: &Actor, now: u64) -> Done<App> {
        let wrong = || no(400, "IMAGE_INVALID", format!("an image is a square PNG, JPEG or WebP of {} to {} pixels", IMAGE_SIDE.start(), IMAGE_SIDE.end()));
        let (kind, w, h) = picture(bytes).ok_or_else(wrong)?;
        if w != h || !IMAGE_SIDE.contains(&w) || bytes.len() > MAX_IMAGE {
            return Err(wrong());
        }
        let hash: String = { use sha2::Digest; sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect() };
        let mut app = owned(tx, id, by)?;
        if app.image != hash {
            tx.execute("INSERT OR IGNORE INTO app_images (app, hash, type, bytes) VALUES (?1, ?2, ?3, ?4)", params![id, hash, kind, bytes])?;
            app.image = hash;
            app.changes(now);
            app.drop_images(tx)?;
            save(tx, &app)?;
            note(tx, &app, by, "changed", "image", now)?;
        }
        Ok(app)
    }

    /// An app's image by its hash: its type, its bytes.
    pub fn app_image(&self, id: &str, hash: &str) -> Option<(String, Vec<u8>)> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT type, bytes FROM app_images WHERE app = ?1 AND hash = ?2", [id, hash], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten()
    }

    // ---- its keys

    /// The app keys in use: (key, made when).
    pub fn app_keys(&self, id: &str) -> Done<Vec<(String, u64)>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT key, created FROM app_keys WHERE app = ?1 AND ended IS NULL ORDER BY created, key")?;
        let rows = q.query_map([id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// One more app key; the others go on until they are ended.
    pub fn add_app_id_key(&self, id: &str, by: &Actor, now: u64) -> Done<String> {
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            let n: i64 = tx.query_row("SELECT COUNT(*) FROM app_keys WHERE app = ?1 AND ended IS NULL", [id], |r| r.get(0))?;
            if n as usize >= MAX_KEYS {
                return Err(no(409, "TOO_MANY_KEYS", format!("an app has at most {MAX_KEYS} keys: end one first")));
            }
            note(tx, &app, by, "app key made", "", now)?;
            new_app_key(tx, &app, now)
        })
    }

    /// Nobody signs in with this app key any more, nor does a copy of the game that has it get another pass: the versions with
    /// it are over. Its players stay signed in, for the next one.
    pub fn end_app_id_key(&self, id: &str, key: &str, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            match tx.execute("UPDATE app_keys SET ended = ?3 WHERE app = ?1 AND key = ?2 AND ended IS NULL", params![id, key, now as i64])? {
                0 => Err(no(404, "KEY_NOT_FOUND", "there is no such key")),
                _ => note(tx, &app, by, "app key ended", key.get(..key.len().min(16)).unwrap_or_default(), now),
            }
        })
    }

    /// The app a sign-in begun with this key is for, when players may sign in to it.
    pub fn app_of_key(&self, key: &str) -> Done<App> {
        let found: Option<(String, bool)> = {
            let db = self.db.lock().unwrap();
            db.query_row("SELECT app, ended IS NOT NULL FROM app_keys WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
        };
        let Some((id, ended)) = found else { return Err(unknown()) };
        let app = self.app_of_id_open(&id)?;
        if ended {
            return Err(no(403, "APP_KEY_ENDED", format!("This version of {} is too old to play online. Update it.", app.title())));
        }
        Ok(app)
    }

    /// An app that is neither paused nor banned.
    pub(crate) fn app_of_id_open(&self, id: &str) -> Done<App> {
        let app = self.app(id)?.ok_or_else(unknown)?;
        app.closed()?;
        Ok(app)
    }

    pub fn app_servers(&self, id: &str) -> Done<Vec<Server>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, public_key, name, address, created, ended FROM app_servers WHERE app = ?1 ORDER BY id")?;
        let row = |r: &Row| {
            let at = |v: i64| v as u64;
            Ok(Server { id: r.get(0)?, public_key: r.get(1)?, name: r.get(2)?, address: r.get(3)?, created: at(r.get(4)?), ended: r.get::<_, Option<i64>>(5)?.map(at) })
        };
        let rows = q.query_map([id], row)?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A server of this app: with a public key it has, or with a new secret key, which is told once.
    pub fn add_app_server(&self, id: &str, name: &str, address: &str, key: Option<&str>, by: &Actor, now: u64) -> Done<(Server, Option<String>)> {
        self.apps_tx(|tx| Self::add_app_server_in(tx, id, name, address, key, by, now))
    }

    pub(crate) fn add_app_server_in(tx: &Transaction, id: &str, name: &str, address: &str, key: Option<&str>, by: &Actor, now: u64) -> Done<(Server, Option<String>)> {
        let name = clean_text(name, 100).replace('\n', " ");
        let address = address.trim().trim_end_matches('/').to_ascii_lowercase();
        if !(1..=40).contains(&name.chars().count()) {
            return Err(no(400, "SERVER_INVALID", "a server's name has 1 to 40 characters"));
        }
        if !valid_audience(&address) || address.ends_with(".infinity.invalid") {
            return Err(no(400, "SERVER_INVALID", "a server's address is what players connect to, like https://play.example.net:8000, with nothing after it"));
        }
        let (secret, public) = match key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => (None, public_key(k)?),
            None => {
                let (secret, public) = secret_key(id);
                (Some(secret), public)
            }
        };
        let app = owned(tx, id, by)?;
        if app.servers == "none" && app.records.is_empty() {
            return Err(no(409, "APP_HAS_NO_SERVERS", "say first that this app has servers"));
        }
        let n: i64 = tx.query_row("SELECT COUNT(*) FROM app_servers WHERE app = ?1 AND ended IS NULL", [id], |r| r.get(0))?;
        if n as usize >= MAX_SERVERS {
            return Err(no(409, "TOO_MANY_SERVERS", format!("an app has at most {MAX_SERVERS} servers: end one first")));
        }
        address_free(tx, id, &address, by)?;
        let row = tx.execute(
            "INSERT OR IGNORE INTO app_servers (app, public_key, name, address, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, public, name, address, now as i64],
        )?;
        if row == 0 {
            return Err(no(409, "KEY_TAKEN", "this app has a server with that key already, or once had"));
        }
        let server = Server { id: tx.last_insert_rowid(), public_key: public.clone(), name: name.clone(), address: address.clone(), created: now, ended: None };
        note(tx, &app, by, "server added", &format!("{name}, {address}"), now)?;
        Ok((server, secret))
    }

    /// A server is this app's no longer, and its key never again: for a replaced one, or one that leaked.
    pub fn end_app_server(&self, id: &str, server: i64, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            let what: Option<String> = tx
                .query_row("SELECT name || ', ' || address FROM app_servers WHERE app = ?1 AND id = ?2 AND ended IS NULL", params![id, server], |r| r.get(0))
                .optional()?;
            let what = what.ok_or_else(|| no(404, "SERVER_NOT_FOUND", "there is no such server"))?;
            tx.execute("UPDATE app_servers SET ended = ?2 WHERE id = ?1", params![server, now as i64])?;
            note(tx, &app, by, "server ended", &what, now)
        })
    }

    // ---- its testers

    /// A new test link's code; the one before it opens nothing any more. Who came by it stays.
    pub fn new_test_code(&self, id: &str, by: &Actor, now: u64) -> Done<String> {
        self.apps_tx(|tx| {
            let mut app = owned(tx, id, by)?;
            app.test_code = random_hex(12);
            save(tx, &app)?;
            note(tx, &app, by, "test link made", "", now)?;
            Ok(app.test_code)
        })
    }

    pub fn app_of_test_code(&self, code: &str) -> Done<App> {
        let app = if code.len() < 16 { None } else { self.apps_where("WHERE a.test_code = ?1", [code])?.pop() };
        app.ok_or_else(|| no(404, "TEST_LINK_NOT_FOUND", "this test link is not good any more: ask its developer for another"))
    }

    /// The player opened a test link and wants to take part.
    pub fn join_test(&self, code: &str, uid: &str, most: usize, now: u64) -> Done<App> {
        let app = self.app_of_test_code(code)?;
        app.closed()?;
        self.apps_tx(|tx| {
            let others: i64 = tx.query_row("SELECT COUNT(*) FROM app_testers WHERE app = ?1 AND uid <> ?2", params![app.id, uid], |r| r.get(0))?;
            if others as usize >= most && app.owner != uid {
                return Err(no(409, "TEST_FULL", format!("{} has all the testers it can have", app.title())));
            }
            tx.execute("INSERT OR IGNORE INTO app_testers (app, uid, added) VALUES (?1, ?2, ?3)", params![app.id, uid, now as i64])?;
            Ok(())
        })?;
        Ok(app)
    }

    pub fn is_tester(&self, app: &App, uid: &str) -> bool {
        let db = self.db.lock().unwrap();
        app.owner == uid || db.query_row("SELECT 1 FROM app_testers WHERE app = ?1 AND uid = ?2", params![app.id, uid], |_| Ok(())).is_ok()
    }

    /// The testers' gamertags, and since when.
    pub fn testers(&self, id: &str) -> Done<Vec<(String, u64)>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT p.name, t.added FROM app_testers t JOIN profiles p ON p.uid = t.uid WHERE t.app = ?1 ORDER BY t.added, p.name")?;
        let rows = q.query_map([id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// The apps this player tests.
    pub fn apps_tested_by(&self, uid: &str) -> Done<Vec<App>> {
        self.apps_where("WHERE a.id IN (SELECT t.app FROM app_testers t WHERE t.uid = ?1) ORDER BY a.id", [uid])
    }

    /// A tester leaves, or their developer takes them out.
    pub fn end_tester(&self, id: &str, uid: &str) -> Done<()> {
        let db = self.db.lock().unwrap();
        match db.execute("DELETE FROM app_testers WHERE app = ?1 AND uid = ?2", params![id, uid])? {
            0 => Err(no(404, "TESTER_NOT_FOUND", "there is no such tester")),
            _ => Ok(()),
        }
    }

    // ---- what is done to it

    /// `as_of`: when it had last changed for whoever approves it or looks at it. It is not what they saw if it changed since.
    pub fn act_on_app(&self, id: &str, act: Act, why: &str, by: &Actor, as_of: Option<u64>, now: u64) -> Done<App> {
        self.apps_tx(|tx| Self::act_on_app_in(tx, id, act, why, by, as_of, now))
    }

    pub(crate) fn act_on_app_in(tx: &Transaction, id: &str, act: Act, why: &str, by: &Actor, as_of: Option<u64>, now: u64) -> Done<App> {
        let may = |roles: &[Role]| if roles.contains(&by.role) { Ok(()) } else { Err(no(403, "NOT_YOURS_TO_DO", "that is not yours to do")) };
        let mut app = match by.role {
            Role::Developer => owned(tx, id, by)?,
            _ => find(tx, id)?,
        };
        let hold = |app: &mut App, what: &str, why: String| {
            (app.hold, app.hold_reason, app.hold_at) = (what.into(), why, now);
            (app.hold_role, app.hold_who) = (by.role.word().into(), by.discord.clone());
            app.asked = None;
        };
        let wrong = |what: &str| Err(no(409, "APP_STATE", format!("{} is {}: {what}", app.id, app.state())));
        if matches!(act, Act::Approve | Act::Looked) && as_of.is_some_and(|at| at != app.changed) {
            return Err(no(409, "APP_CHANGED", format!("{} changed since you opened it: look at it again", app.id)));
        }
        let word = match act {
            Act::Ask => {
                may(&[Role::Developer])?;
                if app.state() != "test" {
                    return wrong("only one in test asks for approval");
                }
                app.ready()?;
                app.asked = Some(app.asked.unwrap_or(now));
                "asked for approval"
            }
            Act::TakeBack => {
                may(&[Role::Developer])?;
                app.asked = None;
                "took the question back"
            }
            Act::Pause => {
                let taken_over = by.role != Role::Developer && app.hold_role == "developer";
                if !(app.hold.is_empty() || (app.hold == "paused" && taken_over)) {
                    return wrong("there is nothing to pause");
                }
                let why = reason(why, by.role != Role::Developer)?;
                hold(&mut app, "paused", why);
                "paused"
            }
            Act::Resume => {
                let own = app.hold_role == by.role.word() && (by.role == Role::Developer || app.hold_who == by.discord);
                if app.hold != "paused" {
                    return wrong("it isn't paused");
                }
                if !own && by.role != Role::Operator {
                    return Err(no(403, "NOT_YOURS_TO_DO", "whoever paused it, or an appeal, lets it go on"));
                }
                app.hold.clear();
                settled(tx, id, &app.owner, why, now)?;
                "goes on"
            }
            Act::Approve => {
                may(&[Role::Operator])?;
                if app.state() != "test" {
                    return wrong("only one in test is approved");
                }
                app.ready()?;
                name_free(tx, &app)?;
                addresses_free(tx, &app)?;
                (app.public, app.asked) = (Some(now), None);
                app.seen(tx, now)?;
                "approved"
            }
            Act::Refuse => {
                may(&[Role::Operator])?;
                if app.asked.is_none() {
                    return wrong("it didn't ask for approval");
                }
                app.asked = None;
                "not approved"
            }
            Act::Ban => {
                may(&[Role::Operator])?;
                if app.hold == "banned" {
                    return wrong("it is banned already");
                }
                let why = reason(why, true)?;
                hold(&mut app, "banned", why);
                "banned"
            }
            Act::Unban => {
                may(&[Role::Operator])?;
                if app.hold != "banned" {
                    return wrong("it isn't banned itself");
                }
                app.hold.clear();
                back(tx, &app)?;
                settled(tx, id, &app.owner, why, now)?;
                "ban lifted"
            }
            Act::Looked => {
                may(&[Role::Operator])?;
                if app.public.is_none() {
                    return wrong("only a public one's changes wait for you");
                }
                app.seen(tx, now)?;
                "changes seen"
            }
            Act::Delete => {
                may(&[Role::Developer, Role::Operator])?;
                if app.public.is_some() || !app.hold.is_empty() && app.hold_role != "developer" {
                    return Err(no(409, "APP_STATE", "an app that was public, or that we paused, stays: pause it instead"));
                }
                note(tx, &app, by, "deleted", &app.name, now)?;
                tx.execute("DELETE FROM apps WHERE id = ?1", [id])?;
                return Ok(app);
            }
        };
        let why = reason(why, act == Act::Refuse)?;
        save(tx, &app)?;
        note(tx, &app, by, word, &why, now)?;
        Ok(app)
    }

    /// Bans a developer: all their apps, and any new one, whatever account their Discord account has next.
    pub fn ban_developer(&self, uid: &str, why: &str, by: &Actor, now: u64) -> Done<()> {
        let why = reason(why, true)?;
        self.apps_tx(|tx| {
            if banned(tx, uid)?.is_some() {
                return Err(no(409, "DEVELOPER_BANNED", "this developer is banned already"));
            }
            tx.execute(
                "INSERT INTO developers (uid, discord, banned, who, reason) VALUES (?1, COALESCE(
                     (SELECT COALESCE(discord_id, discord_ever) FROM profiles WHERE uid = ?1),
                     (SELECT discord_id FROM deleted_accounts WHERE uid = ?1), ''), ?2, ?3, ?4)",
                params![uid, now as i64, by.discord, why],
            )?;
            tx.execute("UPDATE apps SET asked = NULL WHERE owner = ?1", [uid])?;
            tx.execute("DELETE FROM verified_developers WHERE uid = ?1", [uid])?;
            line(tx, "", uid, by, "developer banned", &why, now)
        })
    }

    pub fn unban_developer(&self, uid: &str, why: &str, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            if !lift_ban(tx, uid)? {
                return Err(no(404, "DEVELOPER_NOT_BANNED", "this developer isn't banned"));
            }
            let why = reason(why, false)?;
            // Whichever account of theirs appealed: nobody has to decide about a ban that is gone.
            tx.execute(
                concat!(
                    "UPDATE app_appeals SET decided = ?1, lifted = 1, answer = ?2 WHERE app = '' AND decided IS NULL
                     AND NOT EXISTS (SELECT 1 FROM developers d WHERE ", ban_of!("app_appeals.developer"), ")"
                ),
                params![now as i64, why],
            )?;
            line(tx, "", uid, by, "developer's ban lifted", &why, now)
        })
    }

    /// An operator knows who this developer is, or no longer says so. It is a mark for players and gives no right to anything.
    pub fn verify_developer(&self, uid: &str, yes: bool, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            if by.role != Role::Operator {
                return Err(no(403, "NOT_YOURS_TO_DO", "that is not yours to do"));
            }
            if yes && banned(tx, uid)?.is_some() {
                return Err(no(409, "DEVELOPER_BANNED", "this developer is banned"));
            }
            let done = if yes {
                tx.execute("INSERT OR IGNORE INTO verified_developers (uid, at, who) VALUES (?1, ?2, ?3)", params![uid, now as i64, by.discord])?
            } else {
                tx.execute("DELETE FROM verified_developers WHERE uid = ?1", [uid])?
            };
            if done > 0 {
                line(tx, "", uid, by, if yes { "developer verified" } else { "developer no longer verified" }, "", now)?;
            }
            Ok(())
        })
    }

    /// The account id of an app's developer, who may have deleted their account.
    pub fn developer_of(&self, app: &str) -> Done<Option<String>> {
        Ok(self.app(app)?.map(|a| a.owner))
    }

    /// The banned developers.
    pub fn banned_developers(&self) -> Done<Vec<Banned>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT COALESCE((SELECT p.name FROM profiles p WHERE d.discord <> '' AND p.discord_id = d.discord),
                             (SELECT p.name FROM profiles p WHERE p.uid = d.uid)),
                    (SELECT a.id FROM apps a WHERE a.owner = d.uid ORDER BY a.id LIMIT 1), d.banned, d.reason
             FROM developers d ORDER BY d.banned DESC",
        )?;
        let rows = q
            .query_map([], |r| Ok(Banned { developer: r.get(0)?, app: r.get(1)?, at: r.get::<_, i64>(2)? as u64, reason: r.get(3)? }))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }
    /// Since when a developer is banned, and why.
    pub fn developer_ban(&self, uid: &str) -> Done<Option<(u64, String)>> {
        self.apps_tx(|tx| Ok(banned(tx, uid)?.map(|(at, _, why)| (at, why))))
    }

    // ---- appeals

    /// The developer asks for a pause or a ban to be looked at again: once for each, within [`APPEAL_SECS`]. `app` empty:
    /// their own ban.
    pub fn appeal(&self, app: &str, text: &str, by: &Actor, now: u64) -> Done<()> {
        let text = clean_text(text, 2000);
        if text.chars().count() < 20 {
            return Err(no(400, "REASON_NEEDED", "say in a few sentences why this should be looked at again"));
        }
        self.apps_tx(|tx| {
            let about = if app.is_empty() {
                banned(tx, &by.uid)?.map(|(at, _, _)| at)
            } else {
                let app = find(tx, app)?;
                (app.owner == by.uid && !app.hold.is_empty() && app.hold_role != "developer").then_some(app.hold_at)
            };
            let about = about.ok_or_else(|| no(409, "NOTHING_TO_APPEAL", "there is no pause or ban of ours to appeal"))?;
            if now > about + APPEAL_SECS {
                return Err(no(409, "APPEAL_LATE", "an appeal comes within 30 days"));
            }
            let before: i64 = tx.query_row("SELECT COUNT(*) FROM app_appeals WHERE app = ?1 AND developer = ?2 AND about = ?3", params![app, by.uid, about as i64], |r| r.get(0))?;
            if before > 0 {
                return Err(no(409, "APPEALED", "you appealed this already"));
            }
            tx.execute(
                "INSERT INTO app_appeals (app, developer, text, at, about) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![app, by.uid, text, now as i64, about as i64],
            )?;
            line(tx, app, &by.uid, by, "appealed", "", now)
        })
    }

    /// The appeals of a developer (`Some`), or those that wait for a decision (`None`).
    pub fn appeals(&self, developer: Option<&str>) -> Done<Vec<Appeal>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT id, app, (SELECT p.name FROM profiles p WHERE p.uid = developer), text, at, decided, lifted, answer FROM app_appeals
             WHERE CASE WHEN ?1 IS NULL THEN decided IS NULL ELSE developer = ?1 END ORDER BY id",
        )?;
        let row = |r: &Row| {
            Ok(Appeal {
                id: r.get(0)?,
                app: Some(r.get::<_, String>(1)?).filter(|a| !a.is_empty()),
                developer: r.get(2)?,
                text: r.get(3)?,
                at: r.get::<_, i64>(4)? as u64,
                decided: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                lifted: r.get(6)?,
                answer: r.get(7)?,
            })
        };
        let rows = q.query_map([developer], row)?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A moderator or an operator decides an appeal, never the one it is about. `lift`: the pause or ban ends.
    pub fn decide(&self, appeal: i64, lift: bool, answer: &str, by: &Actor, now: u64) -> Done<()> {
        let answer = reason(answer, true)?;
        self.apps_tx(|tx| {
            let found: Option<(String, String, i64)> = tx
                .query_row("SELECT app, developer, about FROM app_appeals WHERE id = ?1 AND decided IS NULL", [appeal], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let (id, developer, about) = found.ok_or_else(|| no(404, "APPEAL_NOT_FOUND", "there is no such appeal, or it is decided"))?;
            let mut app = if id.is_empty() { None } else { tx.query_row(&format!("{APP} WHERE a.id = ?1"), [&id], app_row).optional()? };
            // The very one it is about: another may have come since.
            let who = match &app {
                Some(a) => (!a.hold.is_empty() && a.hold_at as i64 == about).then(|| a.hold_who.clone()),
                None if id.is_empty() => banned(tx, &developer)?.filter(|(at, _, _)| *at as i64 == about).map(|(_, who, _)| who),
                None => None,
            };
            if who.as_deref() == Some(by.discord.as_str()) {
                return Err(no(403, "NOT_YOURS_TO_DECIDE", "somebody else decides this: it is about what you did"));
            }
            if developer == by.uid {
                return Err(no(403, "NOT_YOURS_TO_DECIDE", "somebody else decides this: it is yours"));
            }
            tx.execute("UPDATE app_appeals SET decided = ?2, lifted = ?3, answer = ?4 WHERE id = ?1", params![appeal, now as i64, lift, answer])?;
            if lift && who.is_some() {
                match app.as_mut() {
                    Some(a) => {
                        let banned = a.hold == "banned";
                        a.hold.clear();
                        if banned {
                            back(tx, a)?;
                        }
                        save(tx, a)?;
                    }
                    None => _ = lift_ban(tx, &developer)?,
                }
            }
            line(tx, &id, &developer, by, if lift { "appeal granted" } else { "appeal turned down" }, &answer, now)
        })
    }

    /// What was done to an app (`developer` empty), or to a developer and their apps, the latest first.
    pub fn app_history(&self, app: &str, developer: &str) -> Done<Vec<Line>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT at, app, role, what, detail FROM app_history WHERE (?2 = '' AND app = ?1) OR (?2 <> '' AND developer = ?2) ORDER BY id DESC LIMIT 500")?;
        let rows = q
            .query_map([app, developer], |r| Ok(Line { at: r.get::<_, i64>(0)? as u64, app: r.get(1)?, role: r.get(2)?, what: r.get(3)?, detail: r.get(4)? }))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }
}

/// A developer's ban, or their Discord account's: since when, by whom, why.
fn banned(tx: &Transaction, uid: &str) -> Done<Option<(u64, String, String)>> {
    let row = |r: &Row| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?));
    Ok(tx.query_row(concat!("SELECT d.banned, d.who, d.reason FROM developers d WHERE ", ban_of!("?1")), [uid], row).optional()?)
}

/// The app goes on already: nobody has to decide its developer's appeal any more.
fn settled(tx: &Transaction, app: &str, developer: &str, why: &str, now: u64) -> Done<()> {
    let why = clean_text(why, 1000);
    tx.execute(
        "UPDATE app_appeals SET decided = ?3, lifted = 1, answer = ?4 WHERE app = ?1 AND developer = ?2 AND decided IS NULL",
        params![app, developer, now as i64, why],
    )?;
    Ok(())
}

/// An app whose ban ends has its addresses again, if it was public and nobody else has them by now.
fn back(tx: &Transaction, app: &App) -> Done<()> {
    if app.public.is_some() && app.state() != "banned" { addresses_free(tx, app) } else { Ok(()) }
}

fn lift_ban(tx: &Transaction, uid: &str) -> Done<bool> {
    let banned = |tx: &Transaction| -> Done<Vec<App>> {
        let all = tx.prepare(APP)?.query_map([], app_row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(all.into_iter().filter(|a| a.developer_banned).collect())
    };
    let before = banned(tx)?;
    let lifted = tx.execute(concat!("DELETE FROM developers AS d WHERE ", ban_of!("?1")), [uid])? > 0;
    let still = banned(tx)?;
    for app in before.iter().filter(|a| !still.iter().any(|s| s.id == a.id)) {
        back(tx, &find(tx, &app.id)?)?;
    }
    Ok(lifted)
}
fn new_app_key(tx: &Transaction, app: &App, now: u64) -> Done<String> {
    let key = format!("app_{}_{}", app.id, random_hex(12));
    tx.execute("INSERT INTO app_keys (key, app, created) VALUES (?1, ?2, ?3)", params![key, app.id, now as i64])?;
    Ok(key)
}

fn unknown() -> Refused {
    no(403, "APP_UNKNOWN", "This game isn't registered with this network. An update of it may help.")
}

/// A pass somebody asks for.
pub(crate) struct Pass<'a> {
    /// Who, by gamertag and by account id, and what they signed in with.
    pub name: &'a str,
    pub uid: &'a str,
    pub cred: &'a str,
    pub game: Option<&'a str>,
    /// The app key of the copy of the game that asks.
    pub app_key: Option<&'a str>,
    pub aud: &'a str,
    /// `aud` is this Identity Provider itself, by one of its names.
    pub ours: bool,
}

/// Whether the player gets it; every network without `[apps]` says yes. A pass that names no game is for released mods from
/// before apps ([`config::AppsCfg::unnamed_for`]).
pub(crate) fn pass_gate(a: &Accounts, p: &Pass) -> Done<()> {
    let Some(apps) = a.apps() else { return Ok(()) };
    let r = a.registry();
    // What this network serves its launchers is for no game.
    let network = p.ours || p.aud.eq_ignore_ascii_case(&apps.site);
    // What they signed in with is an app's too: a launcher's, say, which may be paused.
    let mut launcher = false;
    if let Some(id) = r.app_of_cred(p.name, p.cred) {
        let of = r.app(&id)?.ok_or_else(unknown)?;
        of.open_to(r, p.uid)?;
        launcher = of.is_launcher() && Registry::game_of_cred(p.cred).is_none();
    }
    if let Some(key) = p.app_key {
        let of = r.app_of_key(key)?;
        if !of.is_launcher() && p.game.is_some_and(|g| g != of.id) {
            return Err(unknown());
        }
    }
    let Some(game) = p.game else {
        // No real server's name ends in .invalid: released mods call a player's room so.
        let good = |o: &String| o == p.aud || (o == "rooms" && p.aud.ends_with(".invalid"));
        return match &apps.unnamed_for {
            Some(only) if !(launcher && network) && !only.iter().any(good) => Err(no(403, "APP_REQUIRED", "This version of the game is too old to play online. Update it.")),
            _ => Ok(()),
        };
    };
    let app = r.app(game)?.filter(|app| !app.is_launcher()).ok_or_else(unknown)?;
    app.open_to(r, p.uid)?;
    let good = match p.aud.strip_prefix("https://") {
        Some(room) if room.ends_with(ROOM) => app.rooms,
        _ if p.aud == SELF => true,
        _ if network => false,
        _ => {
            let own = app.records.eq_ignore_ascii_case(p.aud) || r.app_servers(&app.id)?.iter().any(|s| s.ended.is_none() && s.address.eq_ignore_ascii_case(p.aud));
            // Its own once an operator approved it, or whoever's, but never what is another public app's: that one's server may
            // not look at which game a pass is for.
            (own && app.public.is_some()) || ((own || app.servers == "anyone") && whose(&r.db.lock().unwrap(), &app.id, p.aud)?.is_none())
        }
    };
    if good { Ok(()) } else { Err(no(403, "SERVER_NOT_REGISTERED", format!("This server isn't one that {} plays on.", app.title()))) }
}

impl App {
    /// It is neither paused nor banned, and this player may play it.
    fn open_to(&self, r: &Registry, uid: &str) -> Done<()> {
        self.closed()?;
        if self.state() == "test" && !r.is_tester(self, uid) { Err(tests_only(self)) } else { Ok(()) }
    }
}
pub(crate) fn tests_only(app: &App) -> Refused {
    no(403, "APP_TEST_ONLY", format!("{} is still being tested. Its developer can give you a test link.", app.title()))
}

/// A play key that may ask for one that plays `game`: the one its player gave a launcher, while that app is open to them. So a
/// game that a launcher starts never holds the key that plays them all.
#[allow(clippy::result_large_err)]
pub(crate) fn launcher_gate(a: &Accounts, name: &str, cred: &str, game: Option<&str>) -> Result<(), Response> {
    let r = a.registry();
    if !launcher_open(a, name, cred)? {
        return Err(crate::http::registry_error(RegistryError::PlayKey));
    }
    let Some(game) = game else { return Err(error(StatusCode::BAD_REQUEST, "GAME_INVALID", "game: the one this key is for")) };
    match r.app(game)? {
        Some(g) if !g.is_launcher() => Ok(()),
        _ => Err(unknown().into()),
    }
}

/// Whether `cred` is the key that its player gave a launcher on the site. Refused while that app isn't open to them.
fn launcher_open(a: &Accounts, name: &str, cred: &str) -> Done<bool> {
    let r = a.registry();
    let id = a.apps().and_then(|_| r.app_of_cred(name, cred)).filter(|_| Registry::game_of_cred(cred).is_none());
    let app = match id {
        Some(id) => r.app(&id)?.filter(App::is_launcher),
        None => None,
    };
    let (Some(app), Some(uid)) = (app, r.uid(name)) else { return Ok(false) };
    app.open_to(r, &uid).map(|_| true)
}

/// Whether a sign-in bound to `cred` may end a friendship: the player's own, and that of a launcher they signed in to on the site,
/// while it may do anything. A game's may not, or any mod could empty somebody's list for good.
pub(crate) fn ends_friendships(a: &Accounts, name: &str, cred: &str) -> bool {
    !Registry::plays_only(cred) || launcher_open(a, name, cred).unwrap_or(false)
}

/// A key its player gave an app works while that app is not banned.
#[allow(clippy::result_large_err)]
pub(crate) fn key_gate(a: &Accounts, name: &str, cred: &str) -> Result<(), Response> {
    if a.apps().is_none() || !Registry::plays_only(cred) {
        return Ok(());
    }
    let Some(id) = a.registry().app_of_cred(name, cred) else { return Ok(()) };
    match a.registry().app(&id)? {
        Some(app) if app.state() == "banned" => app.closed().map_err(Into::into),
        Some(_) => Ok(()),
        None => Err(unknown().into()),
    }
}

impl From<RegistryError> for Refused {
    fn from(e: RegistryError) -> Self {
        match e {
            RegistryError::NotFound => no(404, "PROFILE_NOT_FOUND", "there is no such gamertag"),
            RegistryError::Banned => no(403, "BANNED", crate::registry::ban_message()),
            e => no(500, "REGISTRY_ERROR", e.to_string()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A picture of this size, as far as anybody looks.
    pub(crate) fn png(side: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(side.to_be_bytes());
        b.extend(side.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    pub(crate) struct T {
        pub r: Registry,
        pub dev: Actor,
        pub other: Actor,
        pub boss: Actor,
        pub moderator: Actor,
    }

    pub(crate) fn start() -> T {
        let r = Registry::open(None, &[], 365).unwrap();
        let who = |n: &str, discord: &str, role: Role| {
            r.register_discord(n, discord, 1).unwrap();
            Actor { discord: discord.into(), uid: r.uid(n).unwrap(), role }
        };
        let (dev, other) = (who("Dev", "100000000000000001", Role::Developer), who("Eve", "100000000000000002", Role::Developer));
        let (boss, moderator) = (who("Boss", "100000000000000003", Role::Operator), who("Mod", "100000000000000004", Role::Moderator));
        T { r, dev, other, boss, moderator }
    }

    pub(crate) fn fields(name: &str) -> Fields {
        Fields { name: Some(name.into()), contact: Some("dev@example.net".into()), servers: Some("listed".into()), rooms: Some(true), ..Fields::default() }
    }

    pub(crate) fn sources() -> Fields {
        let at = |s: &str| Some(format!("https://git.example.net/{s}"));
        Fields { description: Some("A game.".into()), game_source: at("game"), server_source: at("server"), steamgriddb: Some(1234), ..Fields::default() }
    }

    pub(crate) fn code<T: std::fmt::Debug>(r: Done<T>) -> &'static str {
        r.unwrap_err().code
    }

    #[test]
    fn an_app_is_made_with_an_id_that_stays() {
        let t = start();
        let make = |id: &str, by: &Actor| t.r.make_app(id, "game", &fields("Star Blazer"), by, 2, 10);
        let (app, key) = make("starblazer", &t.dev).unwrap();
        assert_eq!((app.state(), app.developer.as_deref()), ("test", Some("Dev")));
        assert!(key.starts_with("app_starblazer_") && key.len() == 15 + 24, "{key}");
        assert_eq!(t.r.app_of_key(&key).unwrap().id, "starblazer");
        assert_eq!(code(make("starblazer", &t.other)), "APP_ID_TAKEN");
        for bad in ["ab", "Star", "star-blazer", "a_b_c", &"a".repeat(25)] {
            assert_eq!(code(make(bad, &t.dev)), "APP_ID_INVALID", "{bad}");
        }
        for ours in ["infinity", "infinityplus", "launcher"] {
            assert_eq!(code(make(ours, &t.dev)), "APP_ID_TAKEN", "{ours}");
        }
        make("second", &t.dev).unwrap();
        assert_eq!(code(make("third", &t.dev)), "TOO_MANY_APPS");
        let named = |n: &str| t.r.change_app("second", &Fields { name: Some(n.into()), ..Fields::default() }, &t.dev, 11);
        for ours in ["Infinity Racer", "0fficial Racer", "lnf1n1ty", "Ìnfinity"] {
            assert_eq!(code(named(ours)), "APP_NAME_OURS", "{ours}");
        }
        for bad in ["a\"b", "Inf\u{456}nity", "\u{202e}abc"] {
            assert_eq!(code(named(bad)), "APP_INVALID", "{bad:?}");
        }
        named("Pokéball \u{2013} Löwe & Co.").unwrap();
        assert_eq!(code(t.r.change_app("second", &Fields::default(), &t.other, 11)), "APP_NOT_FOUND", "whose it is, is not told");
        for bad in ["http://git.example.net/x", "https://user@evil.example/", "javascript:alert(1)", "https://x.y/\"onload"] {
            assert_eq!(code(t.r.change_app("second", &Fields { game_source: Some(bad.into()), ..Fields::default() }, &t.dev, 11)), "APP_INVALID", "{bad}");
        }
    }

    #[test]
    fn it_is_approved_once_it_is_whole_and_then_stays_whole() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        let act = |a: Act, why: &str, by: &Actor, at: u64| t.r.act_on_app("starblazer", a, why, by, None, at);
        assert_eq!(code(act(Act::Ask, "", &t.dev, 11)), "APP_NOT_READY");
        t.r.change_app("starblazer", &sources(), &t.dev, 11).unwrap();
        assert!(act(Act::Ask, "", &t.dev, 11).unwrap_err().message.contains("an image"));
        assert_eq!(code(t.r.set_app_image("starblazer", &png(32), &t.dev, 11)), "IMAGE_INVALID");
        assert_eq!(code(t.r.set_app_image("starblazer", b"<svg/>", &t.dev, 11)), "IMAGE_INVALID");
        t.r.set_app_image("starblazer", &png(256), &t.dev, 11).unwrap();
        let image = t.r.app("starblazer").unwrap().unwrap().image;
        assert_eq!(t.r.app_image("starblazer", &image).unwrap().0, "image/png");
        assert_eq!(act(Act::Ask, "", &t.dev, 12).unwrap().asked, Some(12));
        for nobody in [&t.dev, &t.moderator] {
            assert_eq!(code(act(Act::Approve, "", nobody, 13)), "NOT_YOURS_TO_DO");
        }
        assert_eq!(code(act(Act::Refuse, "", &t.boss, 13)), "REASON_NEEDED");
        act(Act::Refuse, "The server's source is empty.", &t.boss, 13).unwrap();
        act(Act::Ask, "", &t.dev, 14).unwrap();
        assert_eq!(act(Act::Approve, "", &t.boss, 15).unwrap().state(), "public");
        let none = Fields { game_source: Some(String::new()), ..Fields::default() };
        assert_eq!(code(t.r.change_app("starblazer", &none, &t.dev, 16)), "APP_NOT_READY");
        assert_eq!(code(act(Act::Delete, "", &t.dev, 16)), "APP_STATE");
        let history: Vec<String> = t.r.app_history("starblazer", "").unwrap().iter().rev().map(|l| format!("{} {}", l.role, l.what)).collect();
        assert_eq!(history[0], "developer made");
        assert_eq!(history[history.len() - 3..], ["operator not approved", "developer asked for approval", "operator approved"]);
        let db = t.r.db.lock().unwrap();
        for sql in ["DELETE FROM app_history", "UPDATE app_history SET what = 'nothing'"] {
            assert!(db.execute(sql, []).unwrap_err().to_string().contains("only grows"), "{sql}");
        }
    }

    /// Its cover, who made it and where its source is: players see what an operator saw.
    #[test]
    fn an_app_names_its_game_and_its_authors() {
        let t = start();
        let by = |name: &str, link: &str| Author { name: name.into(), link: link.into() };
        let change = |f: Fields, at: u64| t.r.change_app("starblazer", &f, &t.dev, at);
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        change(Fields { steamgriddb: None, ..sources() }, 11).unwrap();
        t.r.set_app_image("starblazer", &png(256), &t.dev, 11).unwrap();
        let ask = |at: u64| t.r.act_on_app("starblazer", Act::Ask, "", &t.dev, None, at);
        assert!(ask(12).unwrap_err().message.contains("SteamGridDB"));
        for bad in [
            Fields { form: Some("game".into()), ..Fields::default() },
            Fields { steamgriddb: Some(u64::MAX), ..Fields::default() },
            Fields { authors: Some(vec![by("x", "")]), ..Fields::default() },
            Fields { authors: Some(vec![by("Ann", "http://ann.example")]), ..Fields::default() },
            Fields { authors: Some(vec![by("Ann", ""); MAX_AUTHORS + 1]), ..Fields::default() },
        ] {
            assert_eq!(code(change(bad.clone(), 12)), "APP_INVALID", "{bad:?}");
        }
        change(sources(), 13).unwrap();
        let app = t.r.act_on_app("starblazer", Act::Approve, "", &t.boss, None, 14).unwrap();
        let v = app.told(&[]);
        assert_eq!((v["form"].as_str(), v["steamgriddb"].as_u64(), &v["authors"]), (Some("mod"), Some(1234), &json!([{"name": "Dev", "link": ""}])));

        let new = Fields {
            form: Some("recomp".into()),
            steamgriddb: Some(77),
            authors: Some(vec![by(" Ann ", "https://ann.example"), by("Bob", "")]),
            game_source: Some("https://evil.example/game".into()),
            ..Fields::default()
        };
        change(new, 20).unwrap();
        let app = t.r.app("starblazer").unwrap().unwrap();
        assert_eq!(app.told(&[]), v, "nobody has looked at it");
        assert_eq!((app.steamgriddb, app.seen.steamgriddb, app.authors[0].name.as_str()), (77, 1234, "Ann"));
        let line = &t.r.app_history("starblazer", "").unwrap()[0].detail;
        assert!(line.contains("game on SteamGridDB: 1234 -> 77") && line.contains("authors: none -> Ann (https://ann.example), Bob"), "{line}");
        let v = t.r.act_on_app("starblazer", Act::Looked, "", &t.boss, None, 21).unwrap().told(&[]);
        assert_eq!((v["form"].as_str(), v["steamgriddb"].as_u64(), v["authors"][1]["name"].as_str()), (Some("recomp"), Some(77), Some("Bob")));
        assert_eq!(v["source"]["game"], "https://evil.example/game");
        assert_eq!(code(change(Fields { steamgriddb: Some(0), ..Fields::default() }, 22)), "APP_NOT_READY");

        // A launcher is for no game.
        let (dock, _) = t.r.make_app("dock", "launcher", &Fields { form: Some("recomp".into()), steamgriddb: Some(5), ..fields("Dock") }, &t.dev, 5, 10).unwrap();
        assert_eq!((dock.form.as_str(), dock.steamgriddb), ("", 0));
    }

    /// A database from before an app had these: what was public stays as an operator saw it.
    #[test]
    fn older_apps_keep_what_players_see() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        let old = SCHEMA.split("        form          TEXT").next().unwrap().trim_end().trim_end_matches(',').to_string() + ") WITHOUT ROWID;";
        c.execute_batch(&old).unwrap();
        for (id, kind, public) in [("old", "game", "5"), ("test", "game", "NULL"), ("dock", "launcher", "5")] {
            c.execute_batch(&format!(
                "INSERT INTO apps (id, name, kind, description, owner, contact, rooms, servers, game_source, server_source, records, public, created, changed)
                 VALUES ('{id}', '{id}', '{kind}', '', 'u', 'c', 0, 'none', 'https://git.example.net/{id}', '', '', {public}, 1, 1)"
            ))
            .unwrap();
        }
        c.execute_batch(SINCE_FORMS).unwrap();
        let seen = |id: &str| c.query_row("SELECT form, seen_more FROM apps WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
        let shown: Shown = serde_json::from_str(&seen("old").1).unwrap();
        assert_eq!((shown.form.as_str(), shown.game_source.as_str(), shown.steamgriddb), ("mod", "https://git.example.net/old", 0));
        assert_eq!((seen("test").1.as_str(), seen("dock").0.as_str()), ("", ""));
    }

    #[test]
    fn a_secret_key_is_shown_once_and_never_kept() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        let add = |name: &str, at: &str, key: Option<&str>| t.r.add_app_server("starblazer", name, at, key, &t.dev, 11);
        let (server, secret) = add("Frankfurt", "https://Play.example.net:8000/", None).unwrap();
        let secret = secret.unwrap();
        let seed = secret.strip_prefix("secret_starblazer_").unwrap();
        let seed: [u8; 32] = B64.decode(seed).unwrap().try_into().unwrap();
        let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
        assert_eq!(server.public_key, B64.encode(public.as_bytes()));
        assert_eq!(server.address, "https://play.example.net:8000");
        let all: Vec<String> = {
            let db = t.r.db.lock().unwrap();
            let mut q = db.prepare("SELECT public_key || name || address FROM app_servers UNION ALL SELECT what || detail FROM app_history").unwrap();
            let rows = q.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            rows
        };
        assert!(!all.iter().any(|x| x.contains(&secret[18..])), "{all:?}");
        // One that has a key already gives its public half, in either way of writing it; a key is one server's, for good.
        let plain = base64::engine::general_purpose::STANDARD.encode(ed25519_dalek::SigningKey::from_bytes(&[9; 32]).verifying_key().as_bytes());
        let (own, none) = add("Oslo", "https://oslo.example.net", Some(&plain)).unwrap();
        assert!(none.is_none());
        t.r.end_app_server("starblazer", own.id, &t.dev, 12).unwrap();
        assert_eq!(code(add("Oslo", "https://oslo.example.net", Some(&plain))), "KEY_TAKEN");
        assert_eq!(code(add("Oslo", "https://oslo.example.net", Some("not a key"))), "KEY_INVALID");
        for bad in ["play.example.net", "https://play.example.net/x", "https://x.room.infinity.invalid"] {
            assert_eq!(code(add("Oslo", bad, None)), "SERVER_INVALID", "{bad}");
        }
        assert_eq!(code(t.r.add_app_server("starblazer", "x", "https://a.example", None, &t.other, 12)), "APP_NOT_FOUND");
        // Somebody else who names that key in an app of theirs, before or after, is in nobody's way.
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.add_app_server("eves", "Mine", "https://oslo.example.net", Some(&plain), &t.other, 12).unwrap();
    }

    /// The address of a public app's server is nobody else's to enter, whether before it was public or after.
    #[test]
    fn a_public_app_s_addresses_are_its_own() {
        let t = start();
        let at = |s: &str| format!("https://{s}.example.net");
        let records = |s: &str| Fields { records: Some(at(s)), ..Fields::default() };
        for (id, name, by) in [("starblazer", "Star Blazer", &t.dev), ("eves", "Eve's", &t.other)] {
            t.r.make_app(id, "game", &fields(name), by, 5, 10).unwrap();
            t.r.change_app(id, &sources(), by, 10).unwrap();
            t.r.set_app_image(id, &png(256), by, 10).unwrap();
        }
        t.r.change_app("starblazer", &records("Records"), &t.dev, 10).unwrap();
        t.r.add_app_server("starblazer", "One", &at("one"), None, &t.dev, 10).unwrap();
        // Neither is public: nobody can say yet whose it is.
        let (early, _) = t.r.add_app_server("eves", "Early", &at("ONE"), None, &t.other, 11).unwrap();
        let approve = |id: &str, now: u64| t.r.act_on_app(id, Act::Approve, "", &t.boss, None, now);
        approve("starblazer", 12).unwrap();
        assert_eq!(code(approve("eves", 13)), "ADDRESS_TAKEN");
        t.r.end_app_server("eves", early.id, &t.other, 14).unwrap();
        for s in ["one", "records"] {
            assert_eq!(code(t.r.add_app_server("eves", "Late", &at(s), None, &t.other, 15)), "ADDRESS_TAKEN", "{s}");
            assert_eq!(code(t.r.change_app("eves", &records(s), &t.other, 15)), "ADDRESS_TAKEN", "{s}");
            let new = Fields { name: Some(format!("Third {s}")), ..records(s) };
            assert_eq!(code(t.r.make_app("third", "game", &Fields { contact: Some("eve@example.net".into()), ..new }, &t.other, 5, 15)), "ADDRESS_TAKEN", "{s}");
        }
        approve("eves", 16).unwrap();
        // One that is banned holds nothing, and an operator can enter what they like.
        t.r.add_app_server("eves", "Theirs", &at("one"), None, &t.boss, 17).unwrap();
        t.r.act_on_app("starblazer", Act::Ban, "It took money.", &t.boss, None, 18).unwrap();
        t.r.add_app_server("eves", "Now free", &at("records"), None, &t.other, 19).unwrap();
    }

    /// What players see of a public app is what an operator last looked at.
    #[test]
    fn an_approved_app_can_t_become_another_unseen() {
        let t = start();
        let public = |id: &str, name: &str, by: &Actor, at: u64| {
            t.r.make_app(id, "game", &fields(name), by, 5, at).unwrap();
            t.r.change_app(id, &sources(), by, at).unwrap();
            t.r.set_app_image(id, &png(256), by, at).unwrap();
            t.r.act_on_app(id, Act::Approve, "", &t.boss, None, at).unwrap()
        };
        let first = public("starblazer", "Star Blazer", &t.dev, 10);
        public("eves", "Eve's Game", &t.other, 10);
        let named = |n: &str| t.r.change_app("eves", &Fields { name: Some(n.into()), ..Fields::default() }, &t.other, 20);
        for taken in ["Star Blazer", "STAR-BLAZER", "5tar B1azer"] {
            assert_eq!(code(named(taken)), "APP_NAME_TAKEN", "{taken}");
        }
        assert_eq!(code(t.r.make_app("third", "game", &fields("star blazer"), &t.other, 5, 20)), "APP_NAME_TAKEN");
        named("Eve's Other Game").unwrap();
        let changed = t.r.set_app_image("eves", &png(512), &t.other, 21).unwrap();
        assert_eq!((changed.name.as_str(), changed.title()), ("Eve's Other Game", "Eve's Game"));
        let told = changed.told(&[]);
        assert_eq!((told["name"].as_str(), told["image"].as_str()), (Some("Eve's Game"), Some(first.image.as_str())));
        assert!(t.r.app_image("eves", &first.image).is_some() && t.r.app_image("eves", &changed.image).is_some());
        // It changed again after the operator opened it, within the same second.
        let opened = changed.changed;
        let again = t.r.set_app_image("eves", &png(300), &t.other, opened).unwrap();
        assert_eq!(code(t.r.act_on_app("eves", Act::Looked, "", &t.boss, Some(opened), opened)), "APP_CHANGED");
        let seen = t.r.act_on_app("eves", Act::Looked, "", &t.boss, Some(again.changed), opened).unwrap();
        assert!(seen.looked >= seen.changed, "nothing waits any more");
        let later = t.r.set_app_image("eves", &png(280), &t.other, opened).unwrap();
        assert!(later.changed > later.looked, "a change in the second of the look waits too");
        let seen = t.r.act_on_app("eves", Act::Looked, "", &t.boss, Some(later.changed), 23).unwrap();
        assert_eq!((seen.title(), seen.face()[2]), ("Eve's Other Game", seen.image.as_str()));
        assert!(t.r.app_image("eves", &first.image).is_none() && t.r.app_image("eves", &changed.image).is_none(), "nobody sees those any more");
        assert_eq!(t.r.app_history("eves", "").unwrap()[0].what, "changes seen");
    }

    #[test]
    fn a_developer_changes_so_much_in_a_day() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        for _ in 1..MAX_CHANGES {
            t.r.new_test_code("starblazer", &t.dev, 11).unwrap();
        }
        assert_eq!(code(t.r.new_test_code("starblazer", &t.dev, 12)), "TOO_MANY_CHANGES");
        assert_eq!(code(t.r.make_app("another", "game", &fields("Another"), &t.dev, 5, 12)), "TOO_MANY_CHANGES");
        t.r.act_on_app("starblazer", Act::Pause, "It asks for PINs.", &t.moderator, None, 12).unwrap();
        t.r.new_test_code("starblazer", &t.dev, 11 + 86_400).unwrap();
    }

    #[test]
    fn a_pause_is_lifted_by_whoever_made_it_or_by_an_appeal() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        let act = |a: Act, why: &str, by: &Actor, at: u64| t.r.act_on_app("starblazer", a, why, by, None, at);
        // The developer's own pause; a moderator's takes its place, and then the developer can't end it.
        act(Act::Pause, "", &t.dev, 20).unwrap();
        act(Act::Resume, "", &t.dev, 21).unwrap();
        act(Act::Pause, "", &t.dev, 22).unwrap();
        assert_eq!(code(act(Act::Pause, "", &t.moderator, 23)), "REASON_NEEDED");
        assert_eq!(act(Act::Pause, "It asks for PINs.", &t.moderator, 23).unwrap().state(), "paused");
        assert_eq!(code(act(Act::Resume, "", &t.dev, 24)), "NOT_YOURS_TO_DO");
        let sorry = "That screen was a mistake, and the new version has none.";
        t.r.appeal("starblazer", sorry, &t.dev, 25).unwrap();
        assert_eq!(code(t.r.appeal("starblazer", sorry, &t.dev, 25)), "APPEALED");
        assert_eq!(code(t.r.appeal("starblazer", sorry, &t.other, 25)), "NOTHING_TO_APPEAL");
        let waits = t.r.appeals(None).unwrap();
        assert_eq!((waits.len(), waits[0].developer.as_deref()), (1, Some("Dev")));
        assert_eq!(code(t.r.decide(waits[0].id, false, "It still does.", &t.moderator, 26)), "NOT_YOURS_TO_DECIDE");
        t.r.decide(waits[0].id, true, "The new version is fine.", &t.boss, 26).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "test");
        assert!(t.r.appeals(None).unwrap().is_empty() && t.r.appeals(Some(&t.dev.uid)).unwrap()[0].lifted);
        // Too late is too late, and one that comes after the next ban says nothing about that.
        act(Act::Ban, "A server that isn't the published one.", &t.boss, 30).unwrap();
        assert_eq!(code(act(Act::Pause, "", &t.dev, 31)), "APP_BANNED");
        assert_eq!(code(t.r.appeal("starblazer", sorry, &t.dev, 31 + APPEAL_SECS)), "APPEAL_LATE");
        t.r.appeal("starblazer", sorry, &t.dev, 31).unwrap();
        // Lifted by hand: nobody has to decide that appeal any more.
        act(Act::Unban, "The server is the published one again.", &t.boss, 32).unwrap();
        assert!(t.r.appeals(None).unwrap().is_empty());
        let mine = t.r.appeals(Some(&t.dev.uid)).unwrap().pop().unwrap();
        assert_eq!((mine.lifted, mine.answer.as_str()), (true, "The server is the published one again."));
        act(Act::Pause, "It asks for PINs again.", &t.moderator, 33).unwrap();
        t.r.appeal("starblazer", sorry, &t.dev, 34).unwrap();
        act(Act::Ban, "And again.", &t.boss, 35).unwrap();
        t.r.decide(t.r.appeals(None).unwrap()[0].id, true, "That one was wrong.", &t.boss, 36).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "banned");
    }

    #[test]
    fn a_banned_developer_has_no_apps_and_makes_none() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        t.r.ban_developer(&t.dev.uid, "Sells seats.", &t.boss, 20).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "banned");
        assert_eq!(code(t.r.make_app("another", "game", &fields("Another"), &t.dev, 5, 21)), "DEVELOPER_BANNED");
        t.r.appeal("", "Nobody ever paid for a seat, and here is why.", &t.dev, 22).unwrap();
        t.r.decide(t.r.appeals(None).unwrap()[0].id, true, "So it is.", &t.moderator, 23).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "test");
        assert_eq!(t.r.app_history("", &t.dev.uid).unwrap()[0].what, "appeal granted");
        // Nobody answers for the app of an account that is gone, until it comes back.
        t.r.delete_discord(&t.dev.discord, "Dev", 30).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "paused");
        t.r.register_discord("Dev", &t.dev.discord, 40).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "test");
    }

    #[test]
    fn a_ban_goes_where_the_developer_goes() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        // They delete their account before the ban, which then comes by the app.
        t.r.delete_discord(&t.dev.discord, "Dev", 20).unwrap();
        let owner = t.r.developer_of("starblazer").unwrap().unwrap();
        t.r.ban_developer(&owner, "Sells seats.", &t.boss, 21).unwrap();
        let list = t.r.banned_developers().unwrap();
        assert_eq!((list[0].developer.as_deref(), list[0].app.as_deref()), (None, Some("starblazer")));
        t.r.register_discord("Dev", &t.dev.discord, 40).unwrap();
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().state(), "banned");
        // They leave the Discord server, which unties them, and come back under a new gamertag: another account.
        t.r.unlink_discord_id(&t.dev.discord, 50).unwrap();
        t.r.register_discord("Newcomer", &t.dev.discord, 60).unwrap();
        let new = Actor { uid: t.r.uid("Newcomer").unwrap(), ..t.dev.clone() };
        assert_ne!(new.uid, t.dev.uid);
        assert_eq!(code(t.r.make_app("another", "game", &fields("Another"), &new, 5, 61)), "DEVELOPER_BANNED");
        assert_eq!(t.r.developer_ban(&new.uid).unwrap().unwrap().1, "Sells seats.");
        assert_eq!(code(t.r.ban_developer(&new.uid, "Again.", &t.boss, 62)), "DEVELOPER_BANNED");
        assert_eq!(t.r.banned_developers().unwrap()[0].developer.as_deref(), Some("Newcomer"));
        t.r.appeal("", "Nobody ever paid for a seat, and here is why.", &new, 63).unwrap();
        // Another developer's ban stays, and so does their appeal.
        t.r.ban_developer(&t.other.uid, "Sells seats too.", &t.boss, 63).unwrap();
        t.r.appeal("", "Nobody ever paid for a seat here either.", &t.other, 63).unwrap();
        t.r.unban_developer(&new.uid, "", &t.boss, 64).unwrap();
        assert_eq!(t.r.banned_developers().unwrap().len(), 1);
        assert_eq!(t.r.appeals(None).unwrap().len(), 1);
        assert!(t.r.appeals(Some(&new.uid)).unwrap()[0].lifted);
        t.r.make_app("another", "game", &fields("Another"), &new, 5, 65).unwrap();
    }

    #[test]
    fn pictures_say_how_big_they_are() {
        assert_eq!(picture(&png(512)), Some(("image/png", 512, 512)));
        let jpeg = [&[0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2, 0xff, 0xc0, 0, 17, 8][..], &[1, 0, 2, 0], &[0; 8]].concat();
        assert_eq!(picture(&jpeg), Some(("image/jpeg", 512, 256)));
        let webp = |kind: &[u8; 4], rest: &[u8]| [&b"RIFF\0\0\0\0WEBP"[..], kind, &[0; 4], rest].concat();
        assert_eq!(picture(&webp(b"VP8X", &[0, 0, 0, 0, 0xff, 1, 0, 0xff, 0, 0])), Some(("image/webp", 512, 256)));
        let n: u32 = 511 | (255 << 14);
        assert_eq!(picture(&webp(b"VP8L", &[&[0x2f][..], &n.to_le_bytes()].concat())), Some(("image/webp", 512, 256)));
        assert_eq!(picture(&webp(b"VP8 ", &[0, 0, 0, 0x9d, 1, 0x2a, 0, 2, 0, 1])), Some(("image/webp", 512, 256)));
        for cut in 0..jpeg.len() {
            let _ = picture(&jpeg[..cut]);
        }
        assert_eq!(picture(b"GIF89a"), None);
    }
}
