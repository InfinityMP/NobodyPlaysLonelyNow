// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Crossplay with a console (docs/identity-provider.md "Crossplay with a console"): an app ([`crate::apps`]) can have
//! **patches**, which bring its online play to the console's own copy of the game. A patch is one zip, wherever its
//! developer keeps it. The network's site reads it and tells what is in it ([`Facts`]); here its link, its hash and its
//! signer are kept, never the file.
//!
//! An operator approves each version: that very file, by its hash. Until then the one before it stays. The console's app
//! reads the list of them (`GET /identity/v1/crossplay/switch`), installs what a player picks, and takes no other file than
//! the one that was looked at. What was on the list and is good no more is said there too, by its hash.
//!
//! A patch is for one game of the console, by its id and its exact versions. An app can have one for each of several games,
//! such as the same game in another region.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::apps::{app_where, find, link, no, note, owned, plain_name, public_key, reason, sounds_like_ours, Actor, App, Done, Role};
use crate::http::{client_ip, error, too_many, Accounts};
use crate::limits;
use crate::registry::Registry;

/// The one console there is an app for.
pub const SWITCH: &str = "switch";
/// The form of a patch's `patch.json` that the console's app knows.
const FORMAT: u32 = 1;
/// What the console's app takes: a link, a zip (as it is and unpacked), files in it, and the length of their names.
const MAX_LINK: usize = 390;
const MAX_SIZE: u64 = 64 << 20;
const MAX_FILES: usize = 48;
/// Folders its files are in. The app remembers those it makes on the card, 24 at most over all versions of a patch, and three are
/// around the patch.
const MAX_FOLDERS: usize = 16;const MAX_NAME: usize = 122;
/// Games an app has patches for.
const MAX_GAMES: usize = 8;
/// Files that say something about a patch and aren't installed.
const PAPERS: [&str; 4] = ["patch.json", "patch.sig", "README.txt", "LICENSE.txt"];
/// Where the console's app leaves the player's sign-in for the patch.
const LOGIN: &str = "romfs/infinity/login.txt";
/// The side of the pictures the console gets.
const ICON: u32 = 256;
/// A reader takes 4 MB. The log says it when the list is past a quarter of that; it is never cut.
const LONG_LIST: usize = 1 << 20;
/// What players read when a developer withdraws a version. The developer's own words are for the history: nobody has looked at them.
const TAKEN_BACK: &str = "Its developer has withdrawn this version.";

pub(crate) const SCHEMA: &str = "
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
        state    TEXT NOT NULL,                   -- waiting | refused | approved | replaced | withdrawn
        reason   TEXT NOT NULL DEFAULT '',
        made     INTEGER NOT NULL,
        decided  INTEGER
    );
    CREATE INDEX IF NOT EXISTS app_patches_app ON app_patches(app);
    CREATE TABLE IF NOT EXISTS app_icons (        -- its picture as the console gets it
        app    TEXT PRIMARY KEY REFERENCES apps(id) ON DELETE CASCADE,
        source TEXT NOT NULL,                     -- the hash of the picture it was made of
        hash   TEXT NOT NULL,                     -- '': none could be made
        bytes  BLOB NOT NULL
    ) WITHOUT ROWID;
";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub name: String,
    pub size: u64,
}

/// What the site read in a patch: the link it got the zip from, its `patch.json`, its files, and whose signature it has,
/// which it checked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Facts {
    pub url: String,
    /// Of the zip as it is downloaded.
    pub size: u64,
    pub sha256: String,
    /// Base64url, 43 characters.
    pub signer: String,
    pub format: u32,
    pub name: String,
    pub version: String,
    pub game_id: String,
    pub game_versions: Vec<String>,
    /// It plays as the player: the console's app gets a key for this app from its own sign-in and leaves it to the patch.
    pub login: bool,
    pub files: Vec<File>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    pub id: i64,
    pub platform: String,
    #[serde(flatten)]
    pub facts: Facts,
    /// `waiting`, `refused`, `approved`, `replaced` (by a newer one) or `withdrawn`.
    pub state: String,
    pub reason: String,
    pub made: u64,
    pub decided: Option<u64>,
}

impl Patch {
    /// Players may have it.
    fn was_out(&self) -> bool {
        ["approved", "replaced", "withdrawn"].contains(&self.state.as_str())
    }

    fn is(&self, state: &str) -> bool {
        self.state == state
    }
}

/// What is done to a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Approve,
    /// Not approved; the reason says why.
    Refuse,
    /// Its developer doesn't ask any more.
    TakeBack,
    /// Nobody should have it any more; players read why.
    Withdraw,
}

impl Act {
    pub fn read(word: &str) -> Option<Act> {
        Some(match word {
            "approve" => Act::Approve,
            "refuse" => Act::Refuse,
            "take-back" => Act::TakeBack,
            "withdraw" => Act::Withdraw,
            _ => return None,
        })
    }
}

fn invalid<T>(why: impl Into<String>) -> Done<T> {
    Err(no(400, "PATCH_INVALID", why))
}

/// Why a patch can't have this file.
fn no_place(name: &str) -> Option<&'static str> {
    // The card's file system drops dots and spaces at the end of a name, and knows no capitals.
    let plain = |part: &str| !part.is_empty() && !part.ends_with(['.', ' ']) && !part.starts_with(' ');
    let signs = name.bytes().all(|b| (b' '..=b'~').contains(&b) && !b"\\:*?\"<>|".contains(&b));
    let low = name.to_ascii_lowercase();
    if name.len() > MAX_NAME || !signs || !name.split('/').all(plain) {
        return Some("isn't a plain name");
    }
    if PAPERS.contains(&name) {
        return None;
    }
    if let Some(code) = name.strip_prefix("exefs/") {
        let free = code.strip_prefix("subsdk").is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
        return (!free).then_some("is the game's own: in exefs/ a patch has subsdk0 to subsdk9 only");
    }
    match () {
        _ if !name.starts_with("romfs/") => Some("has no place in a patch"),
        _ if low == LOGIN => Some("is where the player's sign-in goes, so no zip has it"),
        _ if [".nro", ".nrr", ".nso"].iter().any(|end| low.ends_with(end)) => Some("is code, which goes to exefs/"),
        _ => None,
    }
}

fn version_of(text: &str) -> Option<semver::Version> {
    let v = semver::Version::parse(text).ok().filter(|_| text.len() <= 47)?;
    // What follows a plus sign makes no newer version for the console.
    (v.build.is_empty() && [v.major, v.minor, v.patch].iter().all(|n| *n < 1_000_000_000)).then_some(v)
}

impl Facts {
    /// Them as they are kept, if the console's app would take such a patch.
    fn checked(mut self, by: Role) -> Done<Facts> {
        if self.format != FORMAT {
            return invalid(format!("this patch.json has the format {}, and the console's app knows {FORMAT}", self.format));
        }
        self.url = link(&self.url, "the patch", MAX_LINK)?;
        if self.url.is_empty() {
            return invalid("a patch needs a link");
        }
        if self.name.len() > 63 || self.name.trim() != self.name || self.name.is_empty() || !plain_name(&self.name) {
            return invalid("the name in patch.json has at most 63 letters, digits and plain signs");
        }
        if by != Role::Operator && sounds_like_ours(&self.name) {
            return invalid("the name in patch.json can't sound like the network's own: leave out \"Infinity\" and \"official\"");
        }
        if version_of(&self.version).is_none() {
            return invalid("the version in patch.json is like 1.2.0 or 1.2.0-rc.1");
        }
        self.game_id = self.game_id.to_ascii_uppercase();
        if self.game_id.len() != 16 || !self.game_id.bytes().all(|b| b.is_ascii_hexdigit()) || self.game_id.bytes().all(|b| b == b'0') {
            return invalid("the game_id in patch.json is the game's 16 digits (0 to 9, A to F)");
        }
        let versions: BTreeSet<&String> = self.game_versions.iter().collect();
        let shown = |v: &&String| (1..=16).contains(&v.len()) && v.trim() == v.as_str() && v.bytes().all(|b| (b' '..=b'~').contains(&b));
        if !(1..=8).contains(&versions.len()) || versions.len() != self.game_versions.len() || !versions.iter().all(shown) {
            return invalid("game_versions in patch.json names 1 to 8 versions, each as the console shows it, of at most 16 characters");
        }
        if !(1..=MAX_SIZE).contains(&self.size) || self.files.iter().try_fold(0u64, |n, f| n.checked_add(f.size)).is_none_or(|n| n > MAX_SIZE) {
            return invalid("a patch has at most 64 MB, also unpacked");
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return invalid("the zip's hash is a SHA-256");
        }
        self.signer = public_key(&self.signer).or_else(|_| invalid("the zip isn't signed: a patch on the list needs its developer's signature"))?;
        let mut there = BTreeSet::new();
        for f in &self.files {
            let name: String = f.name.chars().take(80).collect();
            if let Some(why) = no_place(&f.name) {
                return invalid(format!("{name} {why}"));
            }
            if !there.insert(f.name.to_ascii_lowercase()) {
                return invalid(format!("{name} is in the zip twice: capitals make no other name"));
            }
        }
        let installed = self.files.iter().filter(|f| !PAPERS.contains(&f.name.as_str())).count();
        if !(1..=MAX_FILES).contains(&installed) {
            return invalid(format!("a patch installs 1 to {MAX_FILES} files"));
        }
        let mut folders: BTreeSet<&str> = there.iter().flat_map(|f| f.match_indices('/').map(|(i, _)| &f[..i])).collect();
        if self.login {
            folders.extend(["romfs", "romfs/infinity"]);
        }
        if folders.len() > MAX_FOLDERS {
            return invalid(format!("a patch has at most {MAX_FOLDERS} folders, each inside another counted too"));
        }
        Ok(self)
    }
}

fn patch_row(r: &Row) -> rusqlite::Result<Patch> {
    let facts: String = r.get(2)?;
    Ok(Patch {
        id: r.get(0)?,
        platform: r.get(1)?,
        facts: serde_json::from_str(&facts).map_err(|e| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.into()))?,
        state: r.get(3)?,
        reason: r.get(4)?,
        made: r.get::<_, i64>(5)? as u64,
        decided: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
    })
}

/// An app's patches, the latest first.
fn patches_of(db: &rusqlite::Connection, app: &str) -> Done<Vec<Patch>> {
    let mut q = db.prepare("SELECT id, platform, facts, state, reason, made, decided FROM app_patches WHERE app = ?1 ORDER BY id DESC")?;
    let rows = q.query_map([app], patch_row)?.collect::<Result<_, _>>()?;
    Ok(rows)
}

fn decide(tx: &Transaction, patch: i64, state: &str, why: &str, now: u64) -> Done<()> {
    tx.execute("UPDATE app_patches SET state = ?2, reason = ?3, decided = ?4 WHERE id = ?1", params![patch, state, why, now as i64])?;
    Ok(())
}

/// How the history calls a patch.
fn called(p: &Facts) -> String {
    format!("{} for {}", p.version, p.game_id)
}

impl Registry {
    pub fn patches(&self, app: &str) -> Done<Vec<Patch>> {
        patches_of(&self.db.lock().unwrap(), app)
    }

    /// The consoles this app's developer has crossplay on for.
    pub fn crossplay_of(&self, app: &str) -> Done<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT platform FROM app_crossplay WHERE app = ?1 ORDER BY platform")?;
        let rows = q.query_map([app], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Apps of other developers with a patch by the same signer: who asks may not be who made it.
    pub fn signed_elsewhere(&self, app: &App) -> Done<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT DISTINCT p.app FROM app_patches p JOIN apps a ON a.id = p.app WHERE a.owner <> ?2
             AND p.facts ->> 'signer' IN (SELECT m.facts ->> 'signer' FROM app_patches m WHERE m.app = ?1) ORDER BY p.app",
        )?;
        let rows = q.query_map([&app.id, &app.owner], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A new version of an app's patch waits for an operator, in the place of one that waited. The first one turns crossplay on.
    pub fn add_patch(&self, id: &str, platform: &str, facts: Facts, by: &Actor, now: u64) -> Done<Patch> {
        let facts = facts.checked(by.role)?;
        if platform != SWITCH {
            return invalid("there is no such console here");
        }
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            if app.is_launcher() {
                return Err(no(409, "APP_IS_LAUNCHER", "a patch belongs to a game's app, not to a launcher"));
            }
            let all: Vec<Patch> = patches_of(tx, id)?.into_iter().filter(|p| p.platform == platform).collect();
            if let Some(p) = all.iter().find(|p| p.facts.sha256 == facts.sha256 && !p.is("refused")) {
                let state = match p.state.as_str() {
                    "waiting" => "waits for us already",
                    "approved" => "is on the list already",
                    _ => "was on the list before: make a new version",
                };
                return Err(no(409, "PATCH_THERE", format!("this very file {state}")));
            }
            if let Some(p) = all.iter().find(|p| p.was_out() && p.facts.url == facts.url) {
                return Err(no(409, "PATCH_LINK_USED", format!("that is the link of version {}. Each version needs a link of its own, whose file never changes", p.facts.version)));
            }
            let (same, others): (Vec<&Patch>, Vec<&Patch>) = all.iter().partition(|p| p.facts.game_id == facts.game_id);
            let last = same.iter().filter(|p| p.was_out()).filter_map(|p| version_of(&p.facts.version)).max();
            if let Some(last) = last.filter(|last| version_of(&facts.version).is_none_or(|v| v <= *last)) {
                return Err(no(409, "PATCH_VERSION", format!("players had version {last} already: the next one is higher, in patch.json too")));
            }
            let games: BTreeSet<&str> = others.iter().filter(|p| !p.is("refused")).map(|p| p.facts.game_id.as_str()).collect();
            if games.len() >= MAX_GAMES {
                return Err(no(409, "TOO_MANY_PATCHES", format!("an app has patches for at most {MAX_GAMES} games")));
            }
            for old in same.iter().filter(|p| p.is("waiting") || p.is("refused")) {
                tx.execute("DELETE FROM app_patches WHERE id = ?1", [old.id])?;
            }
            tx.execute(
                "INSERT INTO app_patches (app, platform, facts, state, made) VALUES (?1, ?2, ?3, 'waiting', ?4)",
                params![id, platform, json!(facts).to_string(), now as i64],
            )?;
            let made = tx.last_insert_rowid();
            if all.is_empty() {
                tx.execute("INSERT OR IGNORE INTO app_crossplay (app, platform, since) VALUES (?1, ?2, ?3)", params![id, platform, now as i64])?;
            }
            note(tx, &app, by, "patch added", &format!("{}, SHA-256 {}, signed by {}", called(&facts), facts.sha256, facts.signer), now)?;
            Ok(Patch { id: made, platform: platform.into(), facts, state: "waiting".into(), reason: String::new(), made: now, decided: None })
        })
    }

    /// `earlier`: with the one that is withdrawn also every version before it.
    #[allow(clippy::too_many_arguments)]
    pub fn act_on_patch(&self, id: &str, patch: i64, act: Act, why: &str, earlier: bool, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            let app = match by.role {
                Role::Developer => owned(tx, id, by)?,
                _ => find(tx, id)?,
            };
            let all = patches_of(tx, id)?;
            let p = all.iter().find(|p| p.id == patch).ok_or_else(|| no(404, "PATCH_NOT_FOUND", "that patch isn't there any more: look at the app again"))?;
            let may = match act {
                Act::Approve | Act::Refuse => by.role == Role::Operator,
                Act::TakeBack => by.role != Role::Moderator,
                Act::Withdraw => true,
            };
            if !may {
                return Err(no(403, "NOT_YOURS_TO_DO", "that is not yours to do"));
            }
            let fits = match act {
                Act::Withdraw => p.is("approved") || p.is("replaced"),
                Act::TakeBack => p.is("waiting") || p.is("refused"),
                _ => p.is("waiting"),
            };
            if !fits {
                return Err(no(409, "PATCH_STATE", format!("version {} is {}", p.facts.version, p.state)));
            }
            let why: String = reason(why, matches!(act, Act::Refuse | Act::Withdraw))?.replace('\n', " ").chars().take(300).collect();
            let same = |state: &'static str| all.iter().filter(move |o| o.id != patch && o.platform == p.platform && o.facts.game_id == p.facts.game_id && o.is(state));
            let word = match act {
                Act::Approve => {
                    if app.state() == "banned" {
                        return Err(no(409, "APP_STATE", format!("{} is banned", app.id)));
                    }
                    for old in same("approved") {
                        decide(tx, old.id, "replaced", "", old.decided.unwrap_or(now))?;
                    }
                    decide(tx, patch, "approved", "", now)?;
                    "patch approved"
                }
                Act::Refuse => {
                    decide(tx, patch, "refused", &why, now)?;
                    "patch not approved"
                }
                Act::TakeBack => {
                    tx.execute("DELETE FROM app_patches WHERE id = ?1", [patch])?;
                    "patch taken back"
                }
                Act::Withdraw => {
                    let told = if by.role == Role::Developer { TAKEN_BACK } else { &why };
                    decide(tx, patch, "withdrawn", told, now)?;
                    for old in same("replaced").filter(|o| earlier && o.id < patch) {
                        decide(tx, old.id, "withdrawn", told, now)?;
                    }
                    if earlier { "patch withdrawn, with those before it" } else { "patch withdrawn" }
                }
            };
            let detail = if why.is_empty() { called(&p.facts) } else { format!("{}: {why}", called(&p.facts)) };
            note(tx, &app, by, word, &detail, now)
        })
    }

    /// Its developer turns crossplay on or off: without it none of its patches is on the list, however many are approved.
    pub fn set_crossplay(&self, id: &str, platform: &str, on: bool, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            if on && !patches_of(tx, id)?.iter().any(|p| p.platform == platform) {
                return Err(no(409, "PATCH_NEEDED", "add a patch first"));
            }
            let done = if on {
                tx.execute("INSERT OR IGNORE INTO app_crossplay (app, platform, since) VALUES (?1, ?2, ?3)", params![id, platform, now as i64])?
            } else {
                tx.execute("DELETE FROM app_crossplay WHERE app = ?1 AND platform = ?2", [id, platform])?
            };
            if done > 0 {
                note(tx, &app, by, if on { "crossplay on" } else { "crossplay off" }, platform, now)?;
            }
            Ok(())
        })
    }

    /// The list for a console ([`list`]).
    fn crossplay_list(&self, platform: &str) -> Done<Vec<Value>> {
        let (apps, on) = {
            let db = self.db.lock().unwrap();
            let mut apps = Vec::new();
            for app in app_where(&db, "WHERE a.public IS NOT NULL AND a.id IN (SELECT p.app FROM app_patches p) ORDER BY a.id", [])? {
                let patches: Vec<Patch> = patches_of(&db, &app.id)?.into_iter().filter(|p| p.platform == platform && p.was_out()).collect();
                if !patches.is_empty() {
                    apps.push((app, patches));
                }
            }
            let mut q = db.prepare("SELECT app FROM app_crossplay WHERE platform = ?1")?;
            let on = q.query_map([platform], |r| r.get(0))?.collect::<Result<BTreeSet<String>, _>>()?;
            (apps, on)
        };
        let mut out = Vec::new();
        for (app, patches) in apps {
            let state = app.state();
            let whole = |state: &str, why: String| json!({"state": state, "scope": "app", "app": app.id, "name": app.title(), "reason": why});
            if state == "banned" || !on.contains(&app.id) {
                let why = app.closed().err().filter(|_| state == "banned").map_or_else(|| format!("The developer of {} has turned crossplay off.", app.title()), |no| no.message);
                out.push(whole("withdrawn", why));
                continue;
            }
            if let Err(no) = app.closed() {
                out.push(whole("paused", no.message));
            } else {
                let picture = self.icon(&app);
                out.extend(patches.iter().filter(|p| p.is("approved")).map(|p| {
                    let f = &p.facts;
                    json!({
                        "state": "ok", "app": app.id, "name": app.title(), "about": app.face()[1], "developer": app.developer, "verified": app.verified(),
                        "picture": picture, "gameId": f.game_id, "gameVersions": f.game_versions, "version": f.version, "patchFormat": f.format,
                        "url": f.url, "size": f.size, "sha256": f.sha256, "signer": f.signer, "login": f.login, "approved": p.decided,
                    })
                }));
            }
            let mut bad: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
            for p in patches.iter().filter(|p| p.is("withdrawn")) {
                bad.entry((&p.facts.game_id, &p.reason)).or_default().push(&p.facts.sha256);
            }
            out.extend(bad.into_iter().map(|((game, why), hashes)| {
                json!({"state": "withdrawn", "scope": "version", "app": app.id, "name": app.title(), "gameId": game, "sha256": hashes, "reason": why})
            }));
        }
        Ok(out)
    }

    /// The hash of an app's picture as the console gets it, made when there is none of its picture yet; empty when none can be.
    fn icon(&self, app: &App) -> String {
        let source = app.face()[2];
        let kept = |hash: &str| {
            let db = self.db.lock().unwrap();
            db.query_row("SELECT hash FROM app_icons WHERE app = ?1 AND source = ?2", [&app.id, hash], |r| r.get::<_, String>(0)).optional().ok().flatten()
        };
        if source.is_empty() {
            return String::new();
        }
        if let Some(hash) = kept(source) {
            return hash;
        }
        let bytes = self.app_image(&app.id, source).and_then(|(kind, bytes)| small(&kind, &bytes)).unwrap_or_default();
        let hash = if bytes.is_empty() { String::new() } else { hex(&Sha256::digest(&bytes)) };
        let db = self.db.lock().unwrap();
        if let Err(e) = db.execute("INSERT OR REPLACE INTO app_icons (app, source, hash, bytes) VALUES (?1, ?2, ?3, ?4)", params![app.id, source, hash, bytes]) {
            eprintln!("identity: a picture for the console: {e}");
        }
        hash
    }

    fn icon_bytes(&self, hash: &str) -> Option<Vec<u8>> {
        let db = self.db.lock().unwrap();
        db.query_row("SELECT bytes FROM app_icons WHERE hash = ?1 AND hash <> ''", [hash], |r| r.get(0)).optional().ok().flatten()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A picture as a PNG of [`ICON`] pixels a side, 8 bits a channel, with nothing else in it. So the console never reads a file
/// that somebody sent: its libraries for pictures are old.
fn small(kind: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let format = match kind {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/webp" => image::ImageFormat::WebP,
        _ => return None,
    };
    let made = std::panic::catch_unwind(|| {
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        let side = *crate::apps::IMAGE_SIDE.end();
        (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(side), Some(side), Some(32 << 20));
        reader.limits(limits);
        let picture = reader.decode().ok()?;
        let clear = picture.color().has_alpha();
        let picture = picture.resize_exact(ICON, ICON, image::imageops::FilterType::Triangle);
        let mut out = Vec::new();
        let to = image::codecs::png::PngEncoder::new_with_quality(&mut out, image::codecs::png::CompressionType::Best, image::codecs::png::FilterType::Adaptive);
        if clear { picture.to_rgba8().write_with_encoder(to) } else { picture.to_rgb8().write_with_encoder(to) }.ok()?;
        Some(out)
    });
    made.ok().flatten()
}

// ---- what the console reads

/// The routes, under `prefix`; none without `[apps]`.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.apps().is_none() {
        return Router::new();
    }
    Router::new()
        .route(&format!("{prefix}/crossplay/{SWITCH}"), get(list))
        .route(&format!("{prefix}/crossplay/pictures/:file"), get(picture))
        .with_state(accounts)
}

/// How long the list is kept: a change to an app makes it anew at once, a change of an account's does by then.
const LIST_MS: u64 = 30_000;

/// The list as it was last made: when, its text, its hash.
pub(crate) type Kept = (u64, Bytes, String);

/// `{"format": 1, "platform": "switch", "patches": [...]}`, with an `ETag`.
async fn list(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Result<Response, Response> {
    let now = a.now();
    a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, now).map_err(too_many)?;
    let apps = a.apps().expect("routed only with apps").clone();
    let kept = apps.crossplay.lock().unwrap().clone().filter(|(at, _, _)| now.saturating_sub(*at) < LIST_MS);
    let (_, text, tag) = match kept {
        Some(kept) => kept,
        None => {
            let (changes, r) = (apps.changes(), a.registry().clone());
            // Off the threads that answer: a new picture is made on the way.
            let made = tokio::task::spawn_blocking(move || r.crossplay_list(SWITCH)).await;
            let patches = made.unwrap_or_else(|_| Err(no(500, "REGISTRY_ERROR", "that didn't work; try again")))?;
            let text = json!({"format": 1, "platform": SWITCH, "patches": patches}).to_string();
            if text.len() > LONG_LIST {
                eprintln!("identity: LOOK: the crossplay list has {} bytes, and its readers take 4 MB", text.len());
            }
            let kept = (now, Bytes::from(text.clone()), format!("\"{}\"", hex(&Sha256::digest(&text))));
            apps.keep_crossplay(kept.clone(), changes);
            kept
        }
    };
    let same = h.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == tag));
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "public, max-age=60"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ETAG, tag.as_str()),
    ];
    Ok(if same { (StatusCode::NOT_MODIFIED, headers).into_response() } else { (headers, text).into_response() })
}

/// `crossplay/pictures/<SHA-256>.png`: a picture the list names.
async fn picture(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, Path(file): Path<String>, h: HeaderMap) -> Result<Response, Response> {
    a.limiter().lock().unwrap().take(&format!("picture:{}", client_ip(peer, &h)), limits::PICTURES_PER_IP, a.now()).map_err(too_many)?;
    let bytes = file.strip_suffix(".png").and_then(|hash| a.registry().icon_bytes(hash));
    let bytes = bytes.ok_or_else(|| error(StatusCode::NOT_FOUND, "IMAGE_NOT_FOUND", "no such picture"))?;
    let headers = [
        (header::CONTENT_TYPE, "image/png"),
        (header::CACHE_CONTROL, "public, max-age=86400, immutable"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
    ];
    Ok((headers, bytes).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::tests::{code, fields, png, sources, start, T};
    use crate::apps::Act as AppAct;

    const GAME: &str = "0123456789ABCDEF";

    fn facts(version: &str) -> Facts {
        let file = |name: &str| File { name: name.into(), size: 1000 };
        Facts {
            url: format!("https://files.example.net/starblazer-{version}.zip"),
            size: 4000,
            sha256: hex(&Sha256::digest(version)),
            signer: signer(7),
            format: 1,
            name: "Star Blazer for the console".into(),
            version: version.into(),
            game_id: GAME.into(),
            game_versions: vec!["4.0.1".into()],
            login: true,
            files: ["patch.json", "patch.sig", "exefs/subsdk4", "romfs/infinity/words.txt"].map(file).into(),
        }
    }

    fn signer(seed: u8) -> String {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key().as_bytes())
    }

    /// An app that is public.
    fn public() -> T {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        t.r.change_app("starblazer", &sources(), &t.dev, 10).unwrap();
        t.r.set_app_image("starblazer", &png(256), &t.dev, 10).unwrap();
        t.r.act_on_app("starblazer", AppAct::Approve, "", &t.boss, None, 11).unwrap();
        t
    }

    impl T {
        fn add(&self, f: Facts) -> Done<Patch> {
            self.r.add_patch("starblazer", SWITCH, f, &self.dev, 20)
        }
        fn out(&self, version: &str) -> Patch {
            let p = self.add(facts(version)).unwrap();
            self.r.act_on_patch("starblazer", p.id, Act::Approve, "", false, &self.boss, 21).unwrap();
            p
        }
        /// What the console reads: (state, scope, version), and the whole.
        fn told(&self) -> (Vec<String>, Value) {
            let v = json!(self.r.crossplay_list(SWITCH).unwrap());
            let word = |p: &Value, k: &str| p[k].as_str().unwrap_or("-").to_string();
            (v.as_array().unwrap().iter().map(|p| format!("{} {} {}", word(p, "state"), word(p, "scope"), word(p, "version"))).collect(), v)
        }
    }

    #[test]
    fn a_patch_is_on_the_list_once_an_operator_approved_that_very_file() {
        let t = public();
        let first = t.add(facts("0.3.0")).unwrap();
        assert_eq!((t.told().0.len(), t.r.crossplay_of("starblazer").unwrap()), (0, vec![SWITCH.to_string()]));
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().patches_waiting, 1);
        let act = |p: &Patch, a: Act, by: &Actor| t.r.act_on_patch("starblazer", p.id, a, "It plays well.", false, by, 21);
        for nobody in [&t.dev, &t.moderator] {
            assert_eq!(code(act(&first, Act::Approve, nobody)), "NOT_YOURS_TO_DO");
        }
        assert_eq!(code(act(&first, Act::Approve, &t.other)), "APP_NOT_FOUND");
        act(&first, Act::Approve, &t.boss).unwrap();
        let (_, v) = t.told();
        let want = json!({
            "state": "ok", "app": "starblazer", "name": "Star Blazer", "about": "A game.", "developer": "Dev", "verified": false, "picture": "",
            "gameId": GAME, "gameVersions": ["4.0.1"], "version": "0.3.0", "patchFormat": 1, "url": "https://files.example.net/starblazer-0.3.0.zip",
            "size": 4000, "sha256": facts("0.3.0").sha256, "signer": signer(7), "login": true, "approved": 21,
        });
        assert_eq!(v, json!([want]));

        // The next one waits, and the one before it stays until it is approved.
        let second = t.add(facts("0.4.0")).unwrap();
        assert_eq!(t.told().0, ["ok - 0.3.0"]);
        // Another in its place: an operator who still has the old page open approves nothing.
        let third = t.add(facts("0.4.1")).unwrap();
        assert_eq!(code(act(&second, Act::Approve, &t.boss)), "PATCH_NOT_FOUND");
        act(&third, Act::Approve, &t.boss).unwrap();
        assert_eq!(t.told().0, ["ok - 0.4.1"]);
        assert_eq!(code(act(&third, Act::Approve, &t.boss)), "PATCH_STATE");
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().crossplay, [SWITCH]);
        let history: Vec<String> = t.r.app_history("starblazer", "").unwrap().into_iter().map(|l| l.what).take(2).collect();
        assert_eq!(history, ["patch approved", "patch added"]);
    }

    #[test]
    fn what_players_have_is_never_changed_behind_them() {
        let t = public();
        t.out("0.3.0");
        let again = |f: Facts| code(t.add(f));
        assert_eq!(again(facts("0.3.0")), "PATCH_THERE");
        assert_eq!(again(Facts { url: facts("0.3.0").url, ..facts("0.4.0") }), "PATCH_LINK_USED");
        for old in ["0.3.0-rc.1", "0.2.9"] {
            assert_eq!(again(facts(old)), "PATCH_VERSION", "{old}");
        }
        assert_eq!(again(Facts { sha256: facts("x").sha256, url: facts("x").url, ..facts("0.3.0") }), "PATCH_VERSION");
        // Another game's patch has versions of its own; there are only so many.
        for n in 1..MAX_GAMES {
            let id = format!("{n:016x}");
            let p = t.add(Facts { game_id: id.clone(), sha256: facts(&id).sha256, url: facts(&id).url, ..facts("0.1.0") }).unwrap();
            assert_eq!(p.facts.game_id, id.to_uppercase());
        }
        let one_more = || Facts { game_id: format!("{:016x}", 99), ..facts("0.1.0") };
        assert_eq!(again(one_more()), "TOO_MANY_PATCHES");
        t.add(facts("0.10.0")).unwrap();
        // One that was sent back doesn't count, and its developer can take it away: the game's number may have been wrong.
        let wrong = t.r.patches("starblazer").unwrap().into_iter().find(|p| p.facts.game_id == format!("{:016X}", 1)).unwrap();
        let act = |a: Act, by: &Actor| t.r.act_on_patch("starblazer", wrong.id, a, "There is no such game.", false, by, 22);
        act(Act::Refuse, &t.boss).unwrap();
        t.add(one_more()).unwrap();
        assert_eq!(code(act(Act::TakeBack, &t.moderator)), "NOT_YOURS_TO_DO");
        act(Act::TakeBack, &t.dev).unwrap();
        assert!(t.r.patches("starblazer").unwrap().iter().all(|p| p.id != wrong.id));
    }

    #[test]
    fn what_is_good_no_more_is_said_by_its_hash() {
        let t = public();
        let one = t.out("0.1.0");
        let two = t.out("0.2.0");
        let three = t.out("0.3.0");
        let withdraw = |p: &Patch, why: &str, earlier: bool, by: &Actor| t.r.act_on_patch("starblazer", p.id, Act::Withdraw, why, earlier, by, 30);
        assert_eq!(code(withdraw(&three, "", false, &t.boss)), "REASON_NEEDED");
        withdraw(&three, "It loses\nsaves.", false, &t.moderator).unwrap();
        let (states, v) = t.told();
        assert_eq!(states, ["withdrawn version -"]);
        assert_eq!((&v[0]["sha256"], &v[0]["reason"], &v[0]["gameId"]), (&json!([three.facts.sha256]), &json!("It loses saves."), &json!(GAME)));
        // Its file doesn't come back, nor a version before it.
        assert_eq!(code(t.add(facts("0.3.0"))), "PATCH_THERE");
        let four = t.out("0.4.0");
        withdraw(&four, "It gives sign-ins away.", true, &t.dev).unwrap();
        let (_, v) = t.told();
        assert!(!v.to_string().contains("sign-ins"), "nobody looked at a developer's words: they are in the history alone");
        assert!(t.r.app_history("starblazer", "").unwrap()[0].detail.contains("It gives sign-ins away."));
        let hashes: BTreeSet<&str> = v.as_array().unwrap().iter().find(|p| p["reason"] == TAKEN_BACK).unwrap()["sha256"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(hashes, BTreeSet::from([one.facts.sha256.as_str(), &two.facts.sha256, &four.facts.sha256]), "0.3.0 has its own reason");
        assert_eq!(code(withdraw(&four, "Again, please.", false, &t.boss)), "PATCH_STATE");
    }

    #[test]
    fn an_app_that_stops_says_so_on_the_list() {
        let t = public();
        t.out("0.3.0");
        let act = |a: AppAct| t.r.act_on_app("starblazer", a, "It asks for PINs.", &t.boss, None, 30).unwrap();
        act(AppAct::Pause);
        let (states, v) = t.told();
        assert_eq!((states, v[0]["reason"].as_str()), (vec!["paused app -".to_string()], Some("Online play for Star Blazer is paused for now.")));
        act(AppAct::Resume);
        t.r.set_crossplay("starblazer", SWITCH, false, &t.dev, 31).unwrap();
        let (states, v) = t.told();
        assert_eq!((states, v[0]["reason"].as_str()), (vec!["withdrawn app -".to_string()], Some("The developer of Star Blazer has turned crossplay off.")));
        assert!(t.r.app("starblazer").unwrap().unwrap().crossplay.is_empty());
        // A new version of its patch doesn't turn it on again behind its developer.
        t.out("0.4.0");
        assert_eq!(t.told().0, ["withdrawn app -"]);
        t.r.set_crossplay("starblazer", SWITCH, true, &t.dev, 32).unwrap();
        assert_eq!(t.told().0, ["ok - 0.4.0"]);
        act(AppAct::Ban);
        let (states, v) = t.told();
        assert_eq!((states, v[0]["reason"].as_str()), (vec!["withdrawn app -".to_string()], Some("Star Blazer can't be played online any more.")), "why it was banned is its developer's to read");
        let waits = t.add(facts("0.5.0"));
        assert_eq!(code(waits), "APP_BANNED");
    }

    #[test]
    fn an_app_that_isn_t_public_has_nothing_on_the_list() {
        let t = start();
        t.r.make_app("starblazer", "game", &fields("Star Blazer"), &t.dev, 5, 10).unwrap();
        assert_eq!(code(t.r.set_crossplay("starblazer", SWITCH, true, &t.dev, 10)), "PATCH_NEEDED");
        t.out("0.3.0");
        assert!(t.told().0.is_empty());
        t.r.make_app("dock", "launcher", &fields("Dock"), &t.dev, 5, 10).unwrap();
        assert_eq!(code(t.r.add_patch("dock", SWITCH, facts("0.3.0"), &t.dev, 20)), "APP_IS_LAUNCHER");
        assert_eq!(code(t.r.add_patch("starblazer", "toaster", facts("0.4.0"), &t.dev, 20)), "PATCH_INVALID");
        // Deleted, it takes its patches with it.
        t.r.act_on_app("starblazer", AppAct::Delete, "", &t.dev, None, 22).unwrap();
        assert!(t.r.patches("starblazer").unwrap().is_empty());
    }

    #[test]
    fn a_patch_changes_nothing_of_the_game_s_own() {
        for good in ["patch.json", "patch.sig", "README.txt", "LICENSE.txt", "exefs/subsdk0", "exefs/subsdk9", "romfs/infinity/words.txt", "romfs/ui/a b.szs"] {
            assert_eq!(no_place(good), None, "{good}");
        }
        for bad in [
            "exefs/main", "exefs/main.npdm", "exefs/rtld", "exefs/sdk", "exefs/subsdk", "exefs/subsdk10", "exefs/Subsdk4", "exefs/a/subsdk4", "exefs/",
            "romfs/infinity/login.txt", "romfs/Infinity/LOGIN.txt", "romfs/infinity/login.txt.", "romfs/infinity/login.txt ", "romfs/infinity /login.txt",
            "romfs/a.nro", "romfs/a.NSO", "romfs/x/a.nrr", "romfs/a.nro.", "romfs/", "romfs//a", "romfs/../exefs/main", "romfs/./a", "/romfs/a", "romfs/a\\b", "romfs/a:b",
            "romfs/a\u{e9}", "romfs/a\nb", "ROMFS/a", "readme.txt", "atmosphere/config/a.ini", "",
        ] {
            assert!(no_place(bad).is_some(), "{bad:?}");
        }
        assert!(no_place(&format!("romfs/{}", "a".repeat(117))).is_some() && no_place(&format!("romfs/{}", "a".repeat(116))).is_none());
    }

    #[test]
    fn only_what_the_console_would_take_is_kept() {
        let good = || facts("0.3.0");
        assert_eq!(good().checked(Role::Developer).unwrap(), good());
        let file = |name: &str, size: u64| File { name: name.into(), size };
        let versions = |v: &[&str]| Facts { game_versions: v.iter().map(|v| v.to_string()).collect(), ..good() };
        let many = |n: usize| Facts { files: (0..n).map(|i| file(&format!("romfs/{i}"), 1)).collect(), ..good() };
        // In exefs/, romfs/, romfs/a/ and this many below it; the sign-in has a folder of its own.
        let deep = |n: usize| Facts { files: (0..n - 1).map(|i| file(&format!("romfs/a/{i}/x"), 1)).chain([file("exefs/subsdk4", 1)]).collect(), ..good() };
        for (what, f) in [
            ("a format of tomorrow", Facts { format: 2, ..good() }),
            ("no link", Facts { url: String::new(), ..good() }),
            ("a name that is ours", Facts { name: "Infinity Kart".into(), ..good() }),
            ("a name of two lines", Facts { name: "Star\nBlazer".into(), ..good() }),
            ("no version", Facts { version: "3".into(), ..good() }),
            ("a version of the build alone", Facts { version: "0.3.0+2".into(), ..good() }),
            ("a long version", Facts { version: format!("1.0.0-{}", "a".repeat(42)), ..good() }),
            ("no game", Facts { game_id: "0".repeat(16), ..good() }),
            ("half a game", Facts { game_id: "0123".into(), ..good() }),
            ("no version of the game", versions(&[])),
            ("one twice", versions(&["4.0.1", "4.0.1"])),
            ("a long one", versions(&["2.7.7.92380.12345"])),
            ("too many", versions(&["1", "2", "3", "4", "5", "6", "7", "8", "9"])),
            ("a large zip", Facts { size: MAX_SIZE + 1, ..good() }),
            ("a zip that grows", Facts { files: vec![file("romfs/a", MAX_SIZE), file("romfs/b", 1)], ..good() }),
            ("a zip past counting", Facts { files: vec![file("romfs/a", u64::MAX), file("romfs/b", 2)], ..good() }),
            ("no hash", Facts { sha256: "ABC".into(), ..good() }),
            ("no signer", Facts { signer: String::new(), ..good() }),
            ("one file twice", Facts { files: vec![file("romfs/a", 1), file("romfs/A", 1)], ..good() }),
            ("papers alone", Facts { files: vec![file("patch.json", 1), file("patch.sig", 1)], ..good() }),
            ("many files", many(MAX_FILES + 1)),
            ("many folders", deep(14)),
        ] {
            let no = f.checked(Role::Developer).unwrap_err();
            assert!(no.code == "PATCH_INVALID" && no.message.chars().count() <= 200, "{what}: {no:?}");
        }
        assert_eq!(code(Facts { url: "http://files.example.net/a.zip".into(), ..good() }.checked(Role::Developer)), "APP_INVALID");
        assert_eq!(code(Facts { url: format!("https://files.example.net/{}", "a".repeat(400)), ..good() }.checked(Role::Developer)), "APP_INVALID");
        for link in ["https://files.example.net/a^b.zip", "https://files.example.net/a|b.zip", "https://infinity@files.example.net/a.zip"] {
            assert_eq!(code(Facts { url: link.into(), ..good() }.checked(Role::Developer)), "APP_INVALID", "the console takes no such link: {link}");
        }
        many(MAX_FILES).checked(Role::Developer).unwrap();
        deep(13).checked(Role::Developer).unwrap();
        Facts { login: false, ..deep(14) }.checked(Role::Developer).unwrap();
        Facts { name: "Infinity Kart".into(), ..good() }.checked(Role::Operator).unwrap();
    }

    #[test]
    fn a_patch_of_somebody_else_s_is_noticed() {
        let t = public();
        t.out("0.3.0");
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.add_patch("eves", SWITCH, facts("0.3.0"), &t.other, 20).unwrap();
        let app = |id: &str| t.r.app(id).unwrap().unwrap();
        assert_eq!(t.r.signed_elsewhere(&app("eves")).unwrap(), ["starblazer"]);
        t.r.add_patch("eves", SWITCH, Facts { signer: signer(8), ..facts("0.4.0") }, &t.other, 21).unwrap();
        assert!(t.r.signed_elsewhere(&app("eves")).unwrap().is_empty());
    }

    #[test]
    fn the_console_gets_a_small_plain_picture() {
        let side = 300u32;
        let mut made = image::RgbImage::new(side, side);
        made.enumerate_pixels_mut().for_each(|(x, y, p)| *p = image::Rgb([(x * 7) as u8, (y * 5) as u8, (x ^ y) as u8]));
        for (kind, format) in [("image/png", image::ImageFormat::Png), ("image/jpeg", image::ImageFormat::Jpeg), ("image/webp", image::ImageFormat::WebP)] {
            let mut sent = Vec::new();
            made.write_to(&mut Cursor::new(&mut sent), format).unwrap();
            let got = small(kind, &sent).unwrap();
            let read = image::load_from_memory_with_format(&got, image::ImageFormat::Png).unwrap();
            assert_eq!((read.width(), read.height(), read.color()), (ICON, ICON, image::ColorType::Rgb8), "{kind}");
            assert!(got.len() < 270 * 1024, "{kind}: {}", got.len());
        }
        // Only its head is one, or it is another kind than it says, or larger than it said.
        let mut large = Vec::new();
        image::RgbImage::new(1025, 1025).write_to(&mut Cursor::new(&mut large), image::ImageFormat::Png).unwrap();
        for (kind, bad) in [("image/png", png(256)), ("image/webp", large.clone()), ("image/png", large), ("image/gif", vec![])] {
            assert_eq!(small(kind, &bad), None, "{kind}");
        }
        let t = public();
        t.out("0.3.0");
        let mut sent = Vec::new();
        made.write_to(&mut Cursor::new(&mut sent), image::ImageFormat::WebP).unwrap();
        t.r.set_app_image("starblazer", &sent, &t.dev, 30).unwrap();
        assert_eq!(t.told().1[0]["picture"], "", "nobody looked at the new one yet");
        t.r.act_on_app("starblazer", AppAct::Looked, "", &t.boss, None, 31).unwrap();
        let hash = t.told().1[0]["picture"].as_str().unwrap().to_string();
        assert_eq!(hex(&Sha256::digest(t.r.icon_bytes(&hash).unwrap())), hash);
        assert!(t.r.icon_bytes("").is_none());
    }
}
