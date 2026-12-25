// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! SQLite: one file, or memory for the tests. Every table is made here, and brought up to date in a database that an older
//! version made.

use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, ErrorCode, Statement};

use super::{Driver, Error, Result, Row, Value};

pub struct Sqlite(rusqlite::Connection);

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::ConstraintViolation) => Error::Constraint(e.to_string()),
            _ => Error::Other(e.to_string()),
        }
    }
}

impl rusqlite::ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        let v = match self {
            Value::Null => ValueRef::Null,
            Value::Int(n) => ValueRef::Integer(*n),
            Value::Text(s) => ValueRef::Text(s.as_bytes()),
            Value::Bytes(b) => ValueRef::Blob(b),
        };
        Ok(rusqlite::types::ToSqlOutput::Borrowed(v))
    }
}

fn value(v: ValueRef) -> Result<Value> {
    Ok(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::Int(n),
        ValueRef::Text(t) => Value::Text(String::from_utf8(t.into()).map_err(|e| Error::Other(e.to_string()))?),
        ValueRef::Blob(b) => Value::Bytes(b.into()),
        ValueRef::Real(n) => return Err(Error::Other(format!("{n}: no table has fractions"))),
    })
}

impl Driver for Sqlite {
    fn execute(&self, sql: &str, with: &[Value]) -> Result<usize> {
        Ok(self.0.prepare_cached(sql)?.execute(params_from_iter(with))?)
    }

    fn rows(&self, sql: &str, with: &[Value]) -> Result<Vec<Row>> {
        let mut q = self.0.prepare_cached(sql)?;
        let columns = Statement::column_count(&q);
        let (mut rows, mut out) = (q.query(params_from_iter(with))?, Vec::new());
        while let Some(r) = rows.next()? {
            out.push(Row::new((0..columns).map(|i| value(r.get_ref(i)?)).collect::<Result<_>>()?));
        }
        Ok(out)
    }

    fn turn(&self, word: &str) -> Result<()> {
        Ok(self.0.execute_batch(word)?)
    }

    fn links_at_the_end(&self) -> Result<()> {
        Ok(self.0.execute_batch("PRAGMA defer_foreign_keys = ON")?)
    }
}

pub(crate) const SCHEMA: &str = "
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

pub(crate) const APPS: &str = "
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

/// The columns that a database from before them lacks.
pub(crate) const SINCE_FORMS: &str = "
    ALTER TABLE apps ADD COLUMN form TEXT NOT NULL DEFAULT 'mod';
    ALTER TABLE apps ADD COLUMN steamgriddb INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE apps ADD COLUMN authors TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE apps ADD COLUMN seen_more TEXT NOT NULL DEFAULT '';
    UPDATE apps SET form = '' WHERE kind = 'launcher';
    UPDATE apps SET seen_more = json_object('form', form, 'gameSource', game_source, 'serverSource', server_source) WHERE public IS NOT NULL;
";

pub(crate) const CROSSPLAY: &str = "
    CREATE TABLE IF NOT EXISTS app_crossplay (    -- its developer has it on
        app      TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        platform TEXT NOT NULL,
        since    INTEGER NOT NULL,
        PRIMARY KEY (app, platform)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS app_patches (
        id       INTEGER PRIMARY KEY AUTOINCREMENT,
        app      TEXT NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
        platform TEXT NOT NULL,
        facts    TEXT NOT NULL,                   -- JSON: what the site read in the zip
        state    TEXT NOT NULL,                   -- waiting | refused | unsealed | approved | replaced | withdrawn
        reason   TEXT NOT NULL DEFAULT '',
        seal     TEXT NOT NULL DEFAULT '',        -- of what was approved, by the network's key
        made     INTEGER NOT NULL,
        decided  INTEGER,
        approved INTEGER                          -- when it was, whatever happened to it since
    );
    CREATE INDEX IF NOT EXISTS app_patches_app ON app_patches(app);
    CREATE TABLE IF NOT EXISTS app_icons (        -- its picture as the console gets it
        app    TEXT PRIMARY KEY REFERENCES apps(id) ON DELETE CASCADE,
        source TEXT NOT NULL,                     -- the hash of the picture it was made of
        hash   TEXT NOT NULL,                     -- '': none could be made
        bytes  BLOB NOT NULL
    ) WITHOUT ROWID;
";

impl Sqlite {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let conn = match path {
            Some(p) => rusqlite::Connection::open(p).map_err(|e| Error::Other(format!("{}: {e}", p.display())))?,
            None => rusqlite::Connection::open_in_memory()?,
        };
        conn.set_prepared_statement_cache_capacity(128);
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
        let has_col = |table: &str, col: &str| -> rusqlite::Result<bool> {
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
        // Who sees a profile's friends list (`FRIENDS_VISIBILITY`): the player's own choice, "members" until they make one.
        if !has_col("profiles", "friends_visible")? {
            conn.execute_batch("ALTER TABLE profiles ADD COLUMN friends_visible TEXT NOT NULL DEFAULT 'members';")?;
        }
        // Renames ([`crate::registry::Registry::rename`]: once per `RENAME_EVERY`) and the Discord account a gamertag was last tied to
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
        // account gave up is kept, and held from others for `NAME_HOLD` after a rename or a delete.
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
        // Play keys: what a launcher hands a game instead of the player's own key ([`crate::registry::Registry::add_play_key`]). In a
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
        conn.execute_batch(APPS)?;
        if !has_col("apps", "form")? {
            conn.execute_batch(SINCE_FORMS)?;
        }
        conn.execute_batch(CROSSPLAY)?;
        Ok(Self(conn))
    }
}
