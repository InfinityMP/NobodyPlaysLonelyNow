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
//!
//! What an app has for the PC, such as a mod, goes the same way: the files of one release on GitHub ([`Build`]), approved
//! by their hashes and listed for the launcher (`GET /identity/v1/builds/pc`). One of them is its `infinity.json`, which tells the
//! launcher what game it is for and how it is set up and started: it is approved and sealed like the rest, and kept here whole.
//!
//! On a network with a seal ([`crate::seal`]) what was approved waits for that too: an operator reads `GET /identity/v1/seals`
//! with a program of their own and sends what it signed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::apps::{app_where, find, link, no, note, owned, plain_name, public_key, reason, sounds_like_ours, Actor, App, Done, Role};
use crate::db::{self, params, Connection, OptionalExtension, Row, Transaction};
use crate::http::{client_ip, error, too_many, Accounts};
use crate::limits;
use crate::registry::Registry;
use crate::seal;

/// The one console there is an app for.
pub const SWITCH: &str = "switch";
/// The PC, where the launcher sets a game up.
pub const PC: &str = "pc";
/// What the third list is called: what was approved and has no seal yet.
const SEALS: &str = "seals";
/// The form of a patch's `patch.json` that the console's app knows.
const FORMAT: u32 = 1;
/// What the console's app takes: a link, a zip (as it is and unpacked), files in it, and the length of their names.
const MAX_LINK: usize = 390;
const MAX_SIZE: u64 = 64 << 20;
const MAX_FILES: usize = 48;
/// Folders its files are in. The app remembers those it makes on the card, 64 at most over all versions of a patch, and three are
/// around the patch.
const MAX_FOLDERS: usize = 16;
const MAX_NAME: usize = 122;
/// Games an app has patches for.
const MAX_GAMES: usize = 8;
/// Files that say something about a patch and aren't installed.
const PAPERS: [&str; 4] = ["patch.json", "patch.sig", "README.txt", "LICENSE.txt"];
/// Where the console's app leaves the player's sign-in for the patch.
const LOGIN: &str = "romfs/infinity/login.txt";
/// And the server the player chose.
const SERVER: &str = "romfs/infinity/server.txt";
/// The systems a file for the PC is for, as the launcher calls them. A Steam Deck is the second.
const SYSTEMS: [&str; 2] = ["windows-x64", "linux-x64"];
/// What the launcher unpacks. A whole program for Linux can be an AppImage too.
const PACKED: [&str; 3] = [".zip", ".7z", ".rar"];
/// What `infinity.json` is for, where a file has its system, and the most it can have: the longest there is has half of that.
const MANIFEST: &str = "manifest";
const MANIFEST_NAME: &str = "infinity.json";
pub(crate) const MAX_MANIFEST: usize = 128 << 10;
/// The largest file for the PC.
const MAX_BUILD: u64 = 4 << 30;
/// The side of the pictures the console gets.
const ICON: u32 = 256;
/// A reader takes 4 MB. The log says it when the list is past a quarter of that; it is never cut.
const LONG_LIST: usize = 1 << 20;
/// What players read when a developer withdraws a version. The developer's own words are for the history: nobody has looked at them.
const TAKEN_BACK: &str = "Its developer has withdrawn this version.";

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
    /// The app's id, for a patch that plays on the server the player chose among this app's. Empty: it has its own built in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub servers: String,
    pub files: Vec<File>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildFile {
    /// One of [`SYSTEMS`], or [`MANIFEST`].
    pub system: String,
    /// As the release has it.
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// What an app has for the PC in one version: files of a release on GitHub, which tells the size and the hash of each. The same
/// file can be for both systems. One more is its `infinity.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// `owner/name`.
    pub repo: String,
    pub tag: String,
    /// The tag's, without a `v` before it.
    pub version: String,
    pub files: Vec<BuildFile>,
    /// The very text of its `infinity.json`. Empty in what [`Registry::patches`] tells of a version that is over.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub manifest: String,
}

/// What the site read: a patch for the console, or files for the PC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    Console(Facts),
    Pc(Build),
}

impl From<Facts> for Content {
    fn from(f: Facts) -> Self {
        Content::Console(f)
    }
}

impl From<Build> for Content {
    fn from(b: Build) -> Self {
        Content::Pc(b)
    }
}

impl Content {
    fn checked(self, platform: &str, by: Role) -> Done<Content> {
        match self {
            Content::Console(f) if platform == SWITCH => f.checked(by).map(Content::Console),
            Content::Pc(b) if platform == PC => b.checked().map(Content::Pc),
            _ => invalid("there is no such platform here, or that isn't for it"),
        }
    }

    pub fn version(&self) -> &str {
        match self {
            Content::Console(f) => &f.version,
            Content::Pc(b) => &b.version,
        }
    }

    /// The game of the console it is for: each has versions of its own. What is for the PC is one thing.
    fn game(&self) -> &str {
        match self {
            Content::Console(f) => &f.game_id,
            Content::Pc(_) => "",
        }
    }

    /// Of every file that a player gets. The manifest isn't one: it can be the same in every version.
    fn hashes(&self) -> BTreeSet<String> {
        match self {
            Content::Console(f) => BTreeSet::from([f.sha256.clone()]),
            Content::Pc(b) if self.is_named() => named(&b.manifest).unwrap_or_default(),
            Content::Pc(b) => b.files.iter().filter(|f| f.system != MANIFEST).map(|f| f.sha256.clone()).collect(),
        }
    }

    /// Those, and what its `infinity.json` names besides: a mod's recomp.
    fn brings(&self) -> BTreeSet<String> {
        let more = if let Content::Pc(b) = self { named(&b.manifest).unwrap_or_default() } else { BTreeSet::new() };
        self.hashes().into_iter().chain(more).collect()
    }

    /// It has no file of its own: its `infinity.json` names those of another release.
    fn is_named(&self) -> bool {
        matches!(self, Content::Pc(b) if b.files.iter().all(|f| f.system == MANIFEST))
    }

    fn manifest(&self) -> Option<&BuildFile> {
        match self {
            Content::Console(_) => None,
            Content::Pc(b) => b.files.iter().find(|f| f.system == MANIFEST),
        }
    }

    /// The link that belongs to one version. A release has its tag, which says the version.
    fn link(&self) -> Option<&str> {
        match self {
            Content::Console(f) => Some(&f.url),
            Content::Pc(_) => None,
        }
    }

    /// What a seal of it is about.
    fn sealed(&self) -> (&'static str, Vec<seal::File>) {
        let file = |target: &str, size: u64, sha256: &str| seal::File { target: target.into(), size, sha256: sha256.into() };
        match self {
            Content::Console(f) => (SWITCH, vec![file(&f.game_id, f.size, &f.sha256)]),
            Content::Pc(b) => (PC, b.files.iter().map(|f| file(&f.system, f.size, &f.sha256)).collect()),
        }
    }

    fn has_seal(&self, id: &str, key: &str, seal: &str) -> bool {
        let (platform, files) = self.sealed();
        seal::text(platform, id, self.version(), &files).is_some_and(|text| seal::good(key, &text, seal))
    }

    /// How the history calls it.
    fn called(&self) -> String {
        match self {
            Content::Console(f) => format!("{} for {}", f.version, f.game_id),
            Content::Pc(b) => format!("{} for the PC", b.version),
        }
    }

    /// Which files those were, for the history.
    fn proof(&self) -> String {
        match self {
            Content::Console(f) => format!("SHA-256 {}, signed by {}", f.sha256, f.signer),
            Content::Pc(b) => {
                let files: Vec<String> = b.files.iter().map(|f| format!("{} for {}, SHA-256 {}", f.name, f.system, f.sha256)).collect();
                let named: Vec<String> = if self.is_named() { self.hashes().into_iter().collect() } else { vec![] };
                let names = if named.is_empty() { String::new() } else { format!(". It names the files with the SHA-256 {}", named.join(", ")) };
                format!("release {} of {}: {}{names}", b.tag, b.repo, files.join("; "))
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    pub id: i64,
    pub platform: String,
    #[serde(flatten)]
    pub facts: Content,
    /// `waiting`, `refused`, `unsealed` (approved, and not on the list before it has the seal), `approved`, `replaced` (by a
    /// newer one) or `withdrawn`.
    pub state: String,
    pub reason: String,
    pub made: u64,
    pub decided: Option<u64>,
    #[serde(skip)]
    seal: String,
    /// When it was approved, whatever happened to it since.
    #[serde(skip)]
    approved: Option<u64>,
}

impl Patch {

    /// It was approved, so players may have it.
    fn was_out(&self) -> bool {
        ["unsealed", "approved", "replaced", "withdrawn"].contains(&self.state.as_str())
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

/// Whoever was here first comes first, whatever changed since: the launcher offers the apps in this order.
fn first_approved(patches: &[Patch]) -> Option<(u64, i64)> {
    patches.iter().filter_map(|p| Some((p.approved?, p.id))).min()
}

/// The other apps whose players may have one of these files, as the app's own or as the recomp that its `infinity.json` names.
fn same_files(db: &Connection, id: &str, platform: &str, hashes: &BTreeSet<String>) -> Done<Vec<String>> {
    let mut out = Vec::new();
    for app in app_where(db, "WHERE a.public IS NOT NULL AND a.id <> ?1 AND a.id IN (SELECT p.app FROM app_patches p) ORDER BY a.id", [id])? {
        let theirs = patches_of(db, &app.id)?;
        if app.state() != "banned" && theirs.iter().any(|o| o.platform == platform && o.was_out() && !o.is("withdrawn") && !o.facts.brings().is_disjoint(hashes)) {
            out.push(app.id.clone());
        }
    }
    Ok(out)
}

/// The files of the versions that players have now, or will as soon as they are sealed.
fn good_hashes(patches: &[Patch]) -> BTreeSet<String> {
    patches.iter().filter(|p| p.is("approved") || p.is("unsealed")).flat_map(|p| p.facts.hashes()).collect()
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
        _ if low == SERVER => Some("is where the player's choice of a server goes, so no zip has it"),
        _ if [".nro", ".nrr", ".nso"].iter().any(|end| low.ends_with(end)) => Some("is code, which goes to exefs/"),
        _ => None,
    }
}

pub(crate) fn version_of(text: &str) -> Option<semver::Version> {
    let v = semver::Version::parse(text).ok().filter(|_| text.len() <= 47)?;
    // What follows a plus sign makes no newer version for the console.
    (v.build.is_empty() && [v.major, v.minor, v.patch].iter().all(|n| *n < 1_000_000_000)).then_some(v)
}

pub(crate) fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A name of GitHub's, which goes into an address as it is.
fn github_name(text: &str, most: usize) -> bool {
    (1..=most).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) && !text.bytes().all(|b| b == b'.')
}

/// The SHA-256 of each file that this `infinity.json` names in `packages`, by system: those of a recomp that somebody else
/// publishes. None if one of them has no such hash, or there is none.
fn named(manifest: &str) -> Option<BTreeSet<String>> {
    let said: Value = serde_json::from_str(manifest).ok()?;
    let files = said.get("packages")?.as_object()?.values().map(Value::as_array).collect::<Option<Vec<_>>>()?;
    let hashes = files.into_iter().flatten().map(|f| f.get("sha256")?.as_str().filter(|h| is_hash(h)).map(String::from)).collect::<Option<BTreeSet<_>>>()?;
    (!hashes.is_empty()).then_some(hashes)
}

impl Build {
    /// It as it is kept, if the launcher would take such files.
    fn checked(self) -> Done<Build> {
        if !self.repo.split_once('/').is_some_and(|(owner, name)| github_name(owner, 39) && github_name(name, 100)) {
            return invalid("the files are those of a release on GitHub");
        }
        if version_of(&self.version).is_none() || (self.tag != self.version && self.tag.strip_prefix('v') != Some(&self.version)) {
            return invalid("the release's tag is its version, like v1.2.0, 1.2.0 or 1.2.0-rc.1");
        }
        let (manifest, files): (Vec<&BuildFile>, Vec<&BuildFile>) = self.files.iter().partition(|f| f.system == MANIFEST);
        let systems: BTreeSet<&str> = files.iter().map(|f| f.system.as_str()).collect();
        if systems.len() != files.len() || !systems.iter().all(|s| SYSTEMS.contains(s)) {
            return invalid("a version has one file for Windows, one for Linux, or both");
        }
        let [manifest] = manifest[..] else { return invalid("a version has one infinity.json, which tells the launcher what to do with it") };
        let is_mod = self.read_manifest(manifest)?;
        if systems.is_empty() && (is_mod || named(&self.manifest).is_none()) {
            return invalid("a version has one file for Windows, one for Linux, or both. Only a whole game has none, when \"packages\" in infinity.json names its files, each with a SHA-256");
        }
        for f in files {
            let name: String = f.name.chars().take(80).collect();
            let low = f.name.to_ascii_lowercase();
            if !github_name(&f.name, 150) {
                return invalid(format!("{name} isn't a plain name: letters, digits, dots, hyphens and underscores"));
            }
            let program = low.ends_with(".appimage") && f.system == SYSTEMS[1] && !is_mod;
            if !program && !PACKED.iter().any(|end| low.ends_with(end)) {
                return invalid(format!("{name}: the launcher takes a .zip, .7z or .rar, and for a whole game on Linux an .AppImage"));
            }
            if !(1..=MAX_BUILD).contains(&f.size) || !is_hash(&f.sha256) {
                return invalid(format!("{name} has at most 4 GB, and a SHA-256"));
            }
        }
        // One name in a release is one file.
        if self.files.iter().any(|f| self.files.iter().any(|o| o.name == f.name && (o.size, &o.sha256) != (f.size, &f.sha256))) {
            return invalid("one file can't have two hashes");
        }
        Ok(self)
    }

    /// Whether its `infinity.json` is one that a launcher could read, and the very file the release has. What it says is the
    /// launcher's to understand, and an operator's to look at. Whether it is about a mod.
    fn read_manifest(&self, file: &BuildFile) -> Done<bool> {
        if file.name != MANIFEST_NAME || self.manifest.len() > MAX_MANIFEST {
            return invalid(format!("the file for the launcher is called {MANIFEST_NAME} and has at most {} KB", MAX_MANIFEST >> 10));
        }
        if file.size != self.manifest.len() as u64 || file.sha256 != hex(&Sha256::digest(&self.manifest)) {
            return invalid(format!("the text of {MANIFEST_NAME} isn't the file in the release"));
        }
        let Ok(Value::Object(said)) = serde_json::from_str(&self.manifest) else {
            return invalid(format!("{MANIFEST_NAME} isn't JSON that begins with a brace"));
        };
        Ok(said.contains_key("mod"))
    }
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
        if !is_hash(&self.sha256) {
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
        if self.login || !self.servers.is_empty() {
            folders.extend(["romfs", "romfs/infinity"]);
        }
        if folders.len() > MAX_FOLDERS {
            return invalid(format!("a patch has at most {MAX_FOLDERS} folders, each inside another counted too"));
        }
        // A card can't have both. The app's own two count whether this version has them or not: the next one may.
        let both = folders.into_iter().chain(["romfs/infinity"]).find(|f| there.contains(*f) || [LOGIN, SERVER].contains(f));
        if let Some(name) = both {
            let name: String = name.chars().take(80).collect();
            return invalid(format!("{name} can't be a file and a folder: capitals make no other name"));
        }
        Ok(self)
    }
}

fn patch_row(r: &Row) -> db::Result<Patch> {
    let facts: String = r.get(2)?;
    Ok(Patch {
        id: r.get(0)?,
        platform: r.get(1)?,
        facts: serde_json::from_str(&facts).map_err(|e| db::Error::Other(format!("a patch: {e}")))?,
        state: r.get(3)?,
        reason: r.get(4)?,
        made: r.get::<i64>(5)? as u64,
        decided: r.get::<Option<i64>>(6)?.map(|v| v as u64),
        seal: r.get(7)?,
        approved: r.get::<Option<i64>>(8)?.map(|v| v as u64),
    })
}

/// An app's patches, the latest first.
fn patches_of(db: &Connection, app: &str) -> Done<Vec<Patch>> {
    let rows = db.query("SELECT id, platform, facts, state, reason, made, decided, seal, approved FROM app_patches WHERE app = ?1 ORDER BY id DESC", [app], patch_row)?;
    Ok(rows)
}

fn decide(tx: &Transaction, patch: i64, state: &str, why: &str, now: u64) -> Done<()> {
    tx.execute("UPDATE app_patches SET state = ?2, reason = ?3, decided = ?4 WHERE id = ?1", params![patch, state, why, now as i64])?;
    Ok(())
}


impl Registry {
    /// An app's versions. Those that are over come without the text of their manifest.
    pub fn patches(&self, app: &str) -> Done<Vec<Patch>> {
        let mut all = patches_of(&self.db.lock().unwrap(), app)?;
        for p in all.iter_mut().filter(|p| p.is("replaced") || p.is("withdrawn")) {
            if let Content::Pc(b) = &mut p.facts {
                b.manifest.clear();
            }
        }
        Ok(all)
    }

    /// The apps that have, or had, a version for the PC, in the list's order, as the site reads them: `{"app", "repo", "files"}` of
    /// each version that is approved, or without one of the last that was. A new mod has to fit beside those too that players
    /// don't get at the moment: they come back in their old place.
    pub(crate) fn been_there(&self) -> Done<Vec<Value>> {
        let db = self.db.lock().unwrap();
        let mut apps = Vec::new();
        for app in app_where(&db, "WHERE a.public IS NOT NULL AND a.id IN (SELECT p.app FROM app_patches p) ORDER BY a.id", ())? {
            let out: Vec<Patch> = patches_of(&db, &app.id)?.into_iter().filter(|p| p.platform == PC && p.was_out()).collect();
            if app.state() != "banned" && !out.is_empty() {
                apps.push((app.id, out));
            }
        }
        apps.sort_by_cached_key(|(_, out)| first_approved(out));
        let mut all = Vec::new();
        for (app, out) in &apps {
            let good: Vec<&Patch> = out.iter().filter(|p| p.is("approved") || p.is("unsealed")).collect();
            for p in if good.is_empty() { vec![&out[0]] } else { good } {
                if let Content::Pc(b) = &p.facts {
                    all.push(json!({"app": app, "repo": b.repo, "files": b.files}));
                }
            }
        }
        Ok(all)
    }

    /// The `infinity.json` that a version on the list has, by its hash; for the site, that of any version that was approved.
    pub(crate) fn manifest(&self, app: &str, hash: &str, site: bool) -> Done<Option<String>> {
        if self.app(app)?.is_none_or(|a| a.public.is_none() || a.state() == "banned") {
            return Ok(None);
        }
        let may = |p: &Patch| p.is("approved") || (site && p.was_out());
        let mut found = patches_of(&self.db.lock().unwrap(), app)?.into_iter().filter(|p| may(p) && p.facts.manifest().is_some_and(|m| m.sha256 == hash));
        Ok(found.find_map(|p| match p.facts {
            Content::Pc(b) => Some(b.manifest),
            Content::Console(_) => None,
        }))
    }

    /// The platforms this app's developer offers it on.
    pub fn platforms_of(&self, app: &str) -> Done<Vec<String>> {
        let db = self.db.lock().unwrap();
        let rows = db.query("SELECT platform FROM app_crossplay WHERE app = ?1 ORDER BY platform", [app], |r| r.get(0))?;
        Ok(rows)
    }

    /// Apps of other developers with a patch by the same signer: who asks may not be who made it.
    pub fn signed_elsewhere(&self, app: &App) -> Done<Vec<String>> {
        self.shared(app, "signer")
    }

    /// And those with files of the same repository.
    pub fn released_elsewhere(&self, app: &App) -> Done<Vec<String>> {
        self.shared(app, "repo")
    }

    /// The other apps for the same game, by its number on SteamGridDB. That is no fault: players choose between them.
    pub fn game_elsewhere(&self, app: &App) -> Done<Vec<String>> {
        let db = self.db.lock().unwrap();
        let others = app_where(&db, "WHERE a.public IS NOT NULL AND a.id <> ?1 ORDER BY a.id", [&app.id])?;
        // By the number that players find each under.
        Ok(others.into_iter().filter(|o| app.steamgriddb != 0 && o.shown().steamgriddb == app.steamgriddb && o.state() != "banned").map(|o| o.id).collect())
    }

    fn shared(&self, app: &App, what: &str) -> Done<Vec<String>> {
        let db = self.db.lock().unwrap();
        let sql = "SELECT DISTINCT p.app FROM app_patches p JOIN apps a ON a.id = p.app WHERE a.owner <> ?2
             AND p.facts ->> ?3 IN (SELECT m.facts ->> ?3 FROM app_patches m WHERE m.app = ?1 AND m.facts ->> ?3 IS NOT NULL) ORDER BY p.app";
        Ok(db.query(sql, [&app.id, &app.owner, what], |r| r.get(0))?)
    }

    /// A new version of an app's patch, or of its files for the PC, waits for an operator, in the place of one that waited. The
    /// first one turns that platform on.
    pub fn add_patch(&self, id: &str, platform: &str, facts: impl Into<Content>, by: &Actor, now: u64) -> Done<Patch> {
        let facts = facts.into().checked(platform, by.role)?;
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            if app.is_launcher() {
                return Err(no(409, "APP_IS_LAUNCHER", "that belongs to a game's app, not to a launcher"));
            }
            if matches!(&facts, Content::Console(f) if !f.servers.is_empty() && f.servers != id) {
                return invalid(format!("servers in patch.json names whose servers it plays on: this app's, \"{id}\""));
            }
            let all: Vec<Patch> = patches_of(tx, id)?.into_iter().filter(|p| p.platform == platform).collect();
            // Of what players had, no file comes again: the list could name one as good and as withdrawn. Somebody else's files
            // can be named by several versions, as long as they weren't withdrawn.
            let hashes = facts.hashes();
            let good = good_hashes(&all);
            let again = |p: &Patch| {
                let has = p.facts.hashes();
                let mut both = has.intersection(&hashes);
                if p.facts.is_named() && facts.is_named() { p.is("withdrawn") && both.any(|h| !good.contains(h)) } else { both.next().is_some() }
            };
            let there = |p: &&Patch| if p.was_out() { again(p) } else { p.is("waiting") && p.facts.hashes() == hashes && p.facts.manifest() == facts.manifest() };
            if let Some(p) = all.iter().find(there) {
                if facts.is_named() && p.is("withdrawn") {
                    return Err(no(409, "PATCH_THERE", format!("it names a file of version {}, which was withdrawn: name a newer one", p.facts.version())));
                }
                let state = match p.state.as_str() {
                    "waiting" => "waits for us already",
                    "unsealed" => "is approved already",
                    "approved" => "is on the list already",
                    _ => "was on the list before: make a new version",
                };
                return Err(no(409, "PATCH_THERE", format!("this very file {state}")));
            }
            if let Some(p) = all.iter().find(|p| p.was_out() && p.facts.link().is_some() && p.facts.link() == facts.link()) {
                return Err(no(409, "PATCH_LINK_USED", format!("that is the link of version {}. Each version needs a link of its own, whose file never changes", p.facts.version())));
            }
            let (same, others): (Vec<&Patch>, Vec<&Patch>) = all.iter().partition(|p| p.facts.game() == facts.game());
            let last = same.iter().filter(|p| p.was_out()).filter_map(|p| version_of(p.facts.version())).max();
            if let Some(last) = last.filter(|last| version_of(facts.version()).is_none_or(|v| v <= *last)) {
                let place = if platform == PC { "its release's tag" } else { "patch.json" };
                return Err(no(409, "PATCH_VERSION", format!("players had version {last} already: the next one is higher, in {place} too")));
            }
            let games: BTreeSet<&str> = others.iter().filter(|p| !p.is("refused")).map(|p| p.facts.game()).collect();
            if games.len() >= MAX_GAMES {
                return Err(no(409, "TOO_MANY_PATCHES", format!("an app has patches for at most {MAX_GAMES} games")));
            }
            for old in same.iter().filter(|p| p.is("waiting") || p.is("refused")) {
                tx.execute("DELETE FROM app_patches WHERE id = ?1", [old.id])?;
            }
            let made = tx.query_row(
                "INSERT INTO app_patches (app, platform, facts, state, made) VALUES (?1, ?2, ?3, 'waiting', ?4) RETURNING id",
                params![id, platform, json!(facts).to_string(), now as i64],
                |r| r.get(0),
            )?;
            if all.is_empty() {
                tx.execute("INSERT INTO app_crossplay (app, platform, since) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![id, platform, now as i64])?;
            }
            note(tx, &app, by, "version added", &format!("{}, {}", facts.called(), facts.proof()), now)?;
            Ok(Patch { id: made, platform: platform.into(), facts, state: "waiting".into(), reason: String::new(), made: now, decided: None, seal: String::new(), approved: None })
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
            let p = all.iter().find(|p| p.id == patch).ok_or_else(|| no(404, "PATCH_NOT_FOUND", "that version isn't there any more: look at the app again"))?;
            let may = match act {
                Act::Approve | Act::Refuse => by.role == Role::Operator,
                Act::TakeBack => by.role != Role::Moderator,
                Act::Withdraw => true,
            };
            if !may {
                return Err(no(403, "NOT_YOURS_TO_DO", "that is not yours to do"));
            }
            let fits = match act {
                Act::Withdraw => ["unsealed", "approved", "replaced"].contains(&p.state.as_str()),
                Act::TakeBack => p.is("waiting") || p.is("refused"),
                _ => p.is("waiting"),
            };
            if !fits {
                return Err(no(409, "PATCH_STATE", format!("version {} is {}", p.facts.version(), p.state)));
            }
            let why: String = reason(why, matches!(act, Act::Refuse | Act::Withdraw))?.replace('\n', " ").chars().take(300).collect();
            let same = |state: &'static str| all.iter().filter(move |o| o.id != patch && o.platform == p.platform && o.facts.game() == p.facts.game() && o.is(state));
            let word = match act {
                Act::Approve => {
                    if app.state() == "banned" {
                        return Err(no(409, "APP_STATE", format!("{} is banned", app.id)));
                    }
                    // Under a seal, players keep the one before until this one has it.
                    let state = if self.seal_key().is_some() { "unsealed" } else { "approved" };
                    for old in same("unsealed").chain(same("approved").filter(|_| state == "approved")) {
                        decide(tx, old.id, "replaced", "", old.decided.unwrap_or(now))?;
                    }
                    decide(tx, patch, state, "", now)?;
                    tx.execute("UPDATE app_patches SET approved = ?2 WHERE id = ?1", params![patch, now as i64])?;
                    "version approved"
                }
                Act::Refuse => {
                    decide(tx, patch, "refused", &why, now)?;
                    "version not approved"
                }
                Act::TakeBack => {
                    tx.execute("DELETE FROM app_patches WHERE id = ?1", [patch])?;
                    "version taken back"
                }
                Act::Withdraw => {
                    let told = if by.role == Role::Developer { TAKEN_BACK } else { &why };
                    decide(tx, patch, "withdrawn", told, now)?;
                    for old in same("replaced").filter(|o| earlier && o.id < patch) {
                        decide(tx, old.id, "withdrawn", told, now)?;
                    }
                    if earlier { "version withdrawn, with those before it" } else { "version withdrawn" }
                }
            };
            let mut detail = if why.is_empty() { p.facts.called() } else { format!("{}: {why}", p.facts.called()) };
            if matches!(act, Act::Withdraw) && by.role != Role::Developer {
                let gone = same("replaced").filter(|o| earlier && o.id < patch).chain([p]).flat_map(|o| o.facts.hashes()).collect();
                let too = same_files(tx, &app.id, &p.platform, &gone)?;
                if !too.is_empty() {
                    detail += &format!(" LOOK: {} has the same file, so its players keep it until it is withdrawn there too.", too.join(", "));
                }
            }
            note(tx, &app, by, word, &detail, now)
        })
    }

    pub(crate) fn seal_key(&self) -> Option<&str> {
        self.seal_key.get().map(String::as_str)
    }

    /// The seal of a version that was approved: with it, that version is on the list. Whoever sends it needs no other right, for
    /// nobody else can make one.
    pub fn seal_patch(&self, id: &str, platform: &str, version: &str, seal: &str, now: u64) -> Done<()> {
        let bad = || no(400, "SEAL_INVALID", "that is no seal of a version that was approved here");
        let key = self.seal_key().ok_or_else(bad)?;
        self.apps_tx(|tx| {
            let app = find(tx, id)?;
            let all = patches_of(tx, id)?;
            let fits = |p: &&Patch| p.platform == platform && p.facts.version() == version && (p.is("unsealed") || p.is("approved")) && p.facts.has_seal(id, key, seal);
            let p = all.iter().find(fits).ok_or_else(bad)?;
            if p.is("approved") && p.seal == seal {
                return Ok(());
            }
            for old in all.iter().filter(|o| o.id != p.id && o.platform == platform && o.facts.game() == p.facts.game() && o.is("approved")) {
                decide(tx, old.id, "replaced", "", old.decided.unwrap_or(now))?;
            }
            tx.execute("UPDATE app_patches SET state = 'approved', seal = ?2 WHERE id = ?1", params![p.id, seal])?;
            let by = Actor { discord: String::new(), uid: String::new(), role: Role::Operator };
            note(tx, &app, &by, "version sealed", &p.facts.called(), now)
        })
    }

    /// What was approved of public apps and has no good seal yet, for whoever has the key.
    fn unsealed(&self) -> Done<Vec<Value>> {
        let Some(key) = self.seal_key() else { return Ok(vec![]) };
        let db = self.db.lock().unwrap();
        let mut out = Vec::new();
        for app in app_where(&db, "WHERE a.public IS NOT NULL AND a.id IN (SELECT p.app FROM app_patches p WHERE p.state IN ('unsealed', 'approved')) ORDER BY a.id", ())? {
            if app.state() == "banned" {
                continue;
            }
            for p in patches_of(&db, &app.id)?.iter().filter(|p| p.is("unsealed") || (p.is("approved") && !p.facts.has_seal(&app.id, key, &p.seal))) {
                let from = match &p.facts {
                    Content::Console(f) => f.url.clone(),
                    Content::Pc(b) => format!("https://github.com/{}/releases/tag/{}", b.repo, b.tag),
                };
                out.push(json!({
                    "platform": p.platform, "app": app.id, "name": app.title(), "developer": app.developer, "verified": app.verified(),
                    "version": p.facts.version(), "approved": p.decided, "from": from, "files": p.facts.sealed().1,
                }));
            }
        }
        Ok(out)
    }

    /// Its developer turns a platform on or off: without it none of its patches there is on the list, however many are approved.
    pub fn set_crossplay(&self, id: &str, platform: &str, on: bool, by: &Actor, now: u64) -> Done<()> {
        self.apps_tx(|tx| {
            let app = owned(tx, id, by)?;
            if on && !patches_of(tx, id)?.iter().any(|p| p.platform == platform) {
                return Err(no(409, "PATCH_NEEDED", "add a version first"));
            }
            let done = if on {
                tx.execute("INSERT INTO app_crossplay (app, platform, since) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![id, platform, now as i64])?
            } else {
                tx.execute("DELETE FROM app_crossplay WHERE app = ?1 AND platform = ?2", [id, platform])?
            };
            if done > 0 {
                note(tx, &app, by, if on { "offered to players" } else { "not offered to players" }, if platform == PC { "for the PC" } else { platform }, now)?;
            }
            Ok(())
        })
    }

    /// The list for a platform ([`list`]).
    fn crossplay_list(&self, platform: &str) -> Done<Vec<Value>> {
        let (apps, on) = {
            let db = self.db.lock().unwrap();
            let mut apps = Vec::new();
            for app in app_where(&db, "WHERE a.public IS NOT NULL AND a.id IN (SELECT p.app FROM app_patches p) ORDER BY a.id", ())? {
                let patches: Vec<Patch> = patches_of(&db, &app.id)?.into_iter().filter(|p| p.platform == platform && p.was_out() && !p.is("unsealed")).collect();
                if !patches.is_empty() {
                    apps.push((app, patches));
                }
            }
            apps.sort_by_cached_key(|(_, patches)| first_approved(patches));
            let on = db.query("SELECT app FROM app_crossplay WHERE platform = ?1", [platform], |r| r.get::<String>(0))?;
            (apps, on.into_iter().collect::<BTreeSet<_>>())
        };
        let mut out = Vec::new();
        for (app, patches) in apps {
            let state = app.state();
            let whole = |state: &str, why: String| json!({"state": state, "scope": "app", "app": app.id, "name": app.title(), "reason": why});
            if state == "banned" || !on.contains(&app.id) {
                let why = app.closed().err().filter(|_| state == "banned").map_or_else(|| {
                    let what = if platform == PC { "doesn't offer it for the PC at the moment" } else { "has turned crossplay off" };
                    format!("The developer of {} {what}.", app.title())
                }, |no| no.message);
                out.push(whole("withdrawn", why));
                continue;
            }
            if let Err(no) = app.closed() {
                out.push(whole("paused", no.message));
            } else {
                let picture = self.icon(&app);
                let sealed = |p: &&Patch| self.seal_key().is_none_or(|key| p.facts.has_seal(&app.id, key, &p.seal));
                out.extend(patches.iter().filter(|p| p.is("approved")).filter(sealed).map(|p| {
                    let mut entry = json!({
                        "state": "ok", "app": app.id, "name": app.title(), "about": app.face()[1], "developer": app.developer, "verified": app.verified(),
                        "authors": app.authors_told(), "picture": picture, "version": p.facts.version(), "approved": p.decided, "seal": p.seal,
                    });
                    let own = match &p.facts {
                        Content::Console(f) => json!({
                            "gameId": f.game_id, "gameVersions": f.game_versions, "patchFormat": f.format,
                            "url": f.url, "size": f.size, "sha256": f.sha256, "signer": f.signer, "login": f.login, "servers": f.servers,
                        }),
                        Content::Pc(b) => {
                            let shown = app.shown();
                            json!({"repo": b.repo, "tag": b.tag, "files": b.files, "form": shown.form, "steamgriddb": shown.steamgriddb})
                        }
                    };
                    if let (Value::Object(entry), Value::Object(own)) = (&mut entry, own) {
                        entry.extend(own);
                    }
                    entry
                }));
            }
            // A file that a good version names too isn't what was wrong with the one that was withdrawn.
            let good = good_hashes(&patches);
            let mut bad: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
            for p in patches.iter().filter(|p| p.is("withdrawn")) {
                bad.entry((p.facts.game(), &p.reason)).or_default().extend(p.facts.hashes().into_iter().filter(|h| !p.facts.is_named() || !good.contains(h)));
            }
            out.extend(bad.into_iter().filter(|(_, hashes)| !hashes.is_empty()).map(|((game, why), hashes)| {
                let mut entry = json!({"state": "withdrawn", "scope": "version", "app": app.id, "name": app.title(), "sha256": hashes, "reason": why});
                if !game.is_empty() {
                    entry["gameId"] = json!(game);
                }
                entry
            }));
        }
        Ok(out)
    }

    /// The hash of an app's picture as the console gets it, made when there is none of its picture yet; empty when none can be.
    fn icon(&self, app: &App) -> String {
        let source = app.face()[2];
        let kept = |hash: &str| {
            let db = self.db.lock().unwrap();
            db.query_row("SELECT hash FROM app_icons WHERE app = ?1 AND source = ?2", [&app.id, hash], |r| r.get::<String>(0)).optional().ok().flatten()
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
        let sql = "INSERT INTO app_icons (app, source, hash, bytes) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (app) DO UPDATE SET source = ?2, hash = ?3, bytes = ?4";
        if let Err(e) = db.execute(sql, params![app.id, source, hash, bytes]) {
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

// ---- what the console and the launcher read

/// The routes, under `prefix`; none without `[apps]`.
pub fn router(accounts: Accounts, prefix: &str) -> Router {
    if accounts.apps().is_none() {
        return Router::new();
    }
    Router::new()
        .route(&format!("{prefix}/crossplay/{SWITCH}"), get(|s: State<Accounts>, c: ConnectInfo<SocketAddr>, h: HeaderMap| list(SWITCH, s, c, h)))
        .route(&format!("{prefix}/builds/{PC}"), get(|s: State<Accounts>, c: ConnectInfo<SocketAddr>, h: HeaderMap| list(PC, s, c, h)))
        .route(&format!("{prefix}/builds/{PC}/:app/:file"), get(manifest))
        .route(&format!("{prefix}/{SEALS}"), get(|s: State<Accounts>, c: ConnectInfo<SocketAddr>, h: HeaderMap| list(SEALS, s, c, h)).post(seal_put))
        .route(&format!("{prefix}/crossplay/pictures/:file"), get(picture))
        .with_state(accounts)
}

/// How long the list is kept: a change to an app makes it anew at once, a change of an account's does by then.
const LIST_MS: u64 = 30_000;

/// A list as it was last made: when, its text, its hash.
pub(crate) type Kept = (u64, Bytes, String);

/// `{"format": 1, "platform": "switch", "patches": [...]}`, with an `ETag`; for the PC it is `builds`, and of what has no seal
/// yet, on any platform, `waiting`.
async fn list(platform: &'static str, State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Result<Response, Response> {
    let now = a.now();
    a.limiter().lock().unwrap().take(&format!("read:{}", client_ip(peer, &h)), limits::READS_PER_IP, now).map_err(too_many)?;
    let apps = a.apps().expect("routed only with apps").clone();
    let kept = apps.crossplay.lock().unwrap().get(platform).cloned().filter(|(at, _, _)| now.saturating_sub(*at) < LIST_MS);
    let (_, text, tag) = match kept {
        Some(kept) => kept,
        None => {
            let (changes, r) = (apps.changes(), a.registry().clone());
            // Off the threads that answer: a new picture is made on the way.
            let made = tokio::task::spawn_blocking(move || if platform == SEALS { r.unsealed() } else { r.crossplay_list(platform) }).await;
            let patches = made.unwrap_or_else(|_| Err(no(500, "REGISTRY_ERROR", "that didn't work; try again")))?;
            let text = match platform {
                SEALS => json!({"format": 1, "waiting": patches}),
                PC => json!({"format": 1, "platform": platform, "builds": patches}),
                _ => json!({"format": 1, "platform": platform, "patches": patches}),
            };
            let text = text.to_string();
            if text.len() > LONG_LIST {
                eprintln!("identity: LOOK: the list for {platform} has {} bytes, and its readers take 4 MB", text.len());
            }
            let kept = (now, Bytes::from(text.clone()), format!("\"{}\"", hex(&Sha256::digest(&text))));
            apps.keep_crossplay(platform, kept.clone(), changes);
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SealBody {
    platform: String,
    app: String,
    version: String,
    seal: String,
}

/// `POST seals`: the seal of a version that waits for it.
async fn seal_put(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(b): Json<SealBody>) -> Result<Response, Response> {
    a.limiter().lock().unwrap().take(&format!("seal:{}", client_ip(peer, &h)), limits::SEALS_PER_IP, a.now()).map_err(too_many)?;
    a.registry().seal_patch(&b.app, &b.platform, &b.version, &b.seal, a.now() / 1000)?;
    a.apps().expect("routed only with apps").changed();
    eprintln!("identity: app {}: version {} for {} has its seal", b.app, b.version, b.platform);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `builds/pc/<app>/<SHA-256>.json`: the `infinity.json` that a version on the list has.
async fn manifest(State(a): State<Accounts>, ConnectInfo(peer): ConnectInfo<SocketAddr>, Path((app, file)): Path<(String, String)>, h: HeaderMap) -> Result<Response, Response> {
    a.limiter().lock().unwrap().take(&format!("picture:{}", client_ip(peer, &h)), limits::PICTURES_PER_IP, a.now()).map_err(too_many)?;
    let text = match file.strip_suffix(".json").filter(|hash| is_hash(hash)) {
        Some(hash) => a.registry().manifest(&app, hash, false)?,
        None => None,
    };
    let text = text.ok_or_else(|| error(StatusCode::NOT_FOUND, "MANIFEST_NOT_FOUND", "no version on the list has such a file"))?;
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "public, max-age=86400, immutable"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    ];
    Ok((headers, text).into_response())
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
            servers: String::new(),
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
            self.told_on(SWITCH)
        }
        fn told_on(&self, platform: &str) -> (Vec<String>, Value) {
            let v = json!(self.r.crossplay_list(platform).unwrap());
            let word = |p: &Value, k: &str| p[k].as_str().unwrap_or("-").to_string();
            (v.as_array().unwrap().iter().map(|p| format!("{} {} {}", word(p, "state"), word(p, "scope"), word(p, "version"))).collect(), v)
        }
    }

    #[test]
    fn a_patch_is_on_the_list_once_an_operator_approved_that_very_file() {
        let t = public();
        let first = t.add(facts("0.3.0")).unwrap();
        assert_eq!((t.told().0.len(), t.r.platforms_of("starblazer").unwrap()), (0, vec![SWITCH.to_string()]));
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().patches_waiting, 1);
        let act = |p: &Patch, a: Act, by: &Actor| t.r.act_on_patch("starblazer", p.id, a, "It plays well.", false, by, 21);
        for nobody in [&t.dev, &t.moderator] {
            assert_eq!(code(act(&first, Act::Approve, nobody)), "NOT_YOURS_TO_DO");
        }
        assert_eq!(code(act(&first, Act::Approve, &t.other)), "APP_NOT_FOUND");
        act(&first, Act::Approve, &t.boss).unwrap();
        let (_, v) = t.told();
        let want = json!({
            "state": "ok", "app": "starblazer", "name": "Star Blazer", "about": "A game.", "developer": "Dev", "verified": false, "authors": [{"name": "Dev", "link": ""}], "picture": "",
            "gameId": GAME, "gameVersions": ["4.0.1"], "version": "0.3.0", "patchFormat": 1, "url": "https://files.example.net/starblazer-0.3.0.zip",
            "size": 4000, "sha256": facts("0.3.0").sha256, "signer": signer(7), "login": true, "servers": "", "approved": 21, "seal": "",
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
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().platforms, [SWITCH]);
        let history: Vec<String> = t.r.app_history("starblazer", "").unwrap().into_iter().map(|l| l.what).take(2).collect();
        assert_eq!(history, ["version approved", "version added"]);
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
            assert_eq!(p.facts.game(), id.to_uppercase());
        }
        let one_more = || Facts { game_id: format!("{:016x}", 99), ..facts("0.1.0") };
        assert_eq!(again(one_more()), "TOO_MANY_PATCHES");
        t.add(facts("0.10.0")).unwrap();
        // One that was sent back doesn't count, and its developer can take it away: the game's number may have been wrong.
        let wrong = t.r.patches("starblazer").unwrap().into_iter().find(|p| p.facts.game() == format!("{:016X}", 1)).unwrap();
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
        assert_eq!((&v[0]["sha256"], &v[0]["reason"], &v[0]["gameId"]), (&json!(three.facts.hashes()), &json!("It loses saves."), &json!(GAME)));
        // Its file doesn't come back, nor a version before it.
        assert_eq!(code(t.add(facts("0.3.0"))), "PATCH_THERE");
        let four = t.out("0.4.0");
        withdraw(&four, "It gives sign-ins away.", true, &t.dev).unwrap();
        let (_, v) = t.told();
        assert!(!v.to_string().contains("sign-ins"), "nobody looked at a developer's words: they are in the history alone");
        assert!(t.r.app_history("starblazer", "").unwrap()[0].detail.contains("It gives sign-ins away."));
        let hashes: BTreeSet<&str> = v.as_array().unwrap().iter().find(|p| p["reason"] == TAKEN_BACK).unwrap()["sha256"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(hashes, [&one, &two, &four].iter().flat_map(|p| p.facts.hashes()).collect::<BTreeSet<String>>().iter().map(String::as_str).collect::<BTreeSet<_>>(), "0.3.0 has its own reason");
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
        assert!(t.r.app("starblazer").unwrap().unwrap().platforms.is_empty());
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
    fn a_patch_plays_on_the_servers_of_its_own_app() {
        let t = public();
        assert_eq!(code(t.add(Facts { servers: "eves".into(), ..facts("0.1.0") })), "PATCH_INVALID");
        let p = t.add(Facts { servers: "starblazer".into(), ..facts("0.1.0") }).unwrap();
        t.r.act_on_patch("starblazer", p.id, Act::Approve, "", false, &t.boss, 21).unwrap();
        assert_eq!(t.told().1[0]["servers"], "starblazer");
    }

    #[test]
    fn a_patch_changes_nothing_of_the_game_s_own() {
        for good in ["patch.json", "patch.sig", "README.txt", "LICENSE.txt", "exefs/subsdk0", "exefs/subsdk9", "romfs/infinity/words.txt", "romfs/ui/a b.szs"] {
            assert_eq!(no_place(good), None, "{good}");
        }
        for bad in [
            "exefs/main", "exefs/main.npdm", "exefs/rtld", "exefs/sdk", "exefs/subsdk", "exefs/subsdk10", "exefs/Subsdk4", "exefs/a/subsdk4", "exefs/",
            "romfs/infinity/login.txt", "romfs/Infinity/LOGIN.txt", "romfs/infinity/login.txt.", "romfs/infinity/login.txt ", "romfs/infinity /login.txt",
            "romfs/infinity/server.txt", "romfs/Infinity/Server.TXT",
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
        let having = |names: &[&str]| Facts { files: names.iter().map(|n| file(n, 1)).collect(), ..good() };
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
            ("a file that is a folder", having(&["romfs/a", "romfs/a/b"])),
            ("one with capitals", having(&["romfs/A/b/c", "romfs/a/B"])),
            ("the folder of the sign-in as a file", having(&["romfs/Infinity"])),
            ("it without a sign-in", Facts { login: false, ..having(&["romfs/infinity"]) }),
            ("the sign-in as a folder", having(&["romfs/infinity/login.txt/x"])),
            ("the server as a folder", Facts { login: false, ..having(&["romfs/infinity/Server.txt/x"]) }),
            ("a long one that is a folder", having(&[&format!("romfs/{}", "a".repeat(110)), &format!("romfs/{}/b", "a".repeat(110))])),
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
        having(&["romfs/a", "romfs/a.txt", "romfs/ab/c", "romfs/infinity/list.txt", "romfs/infinity/login.txt.bak"]).checked(Role::Developer).unwrap();
        deep(13).checked(Role::Developer).unwrap();
        Facts { login: false, ..deep(14) }.checked(Role::Developer).unwrap();
        assert_eq!(code(Facts { login: false, servers: "starblazer".into(), ..deep(14) }.checked(Role::Developer)), "PATCH_INVALID", "the choice of a server has that folder too");
        Facts { name: "Infinity Kart".into(), ..good() }.checked(Role::Operator).unwrap();
    }

    fn build(version: &str) -> Build {
        let file = |system: &str, name: String| BuildFile { system: system.into(), size: 9000, sha256: hex(&Sha256::digest(&name)), name };
        let files = vec![file("windows-x64", format!("starblazer-{version}-windows.zip")), file("linux-x64", format!("starblazer-{version}-linux.7z"))];
        let b = Build { repo: "dev/starblazer".into(), tag: format!("v{version}"), version: version.into(), files, manifest: String::new() };
        saying(b, r#"{"game": "blazer", "mod": {"id": "starblazer"}}"#)
    }

    /// It with this `infinity.json`.
    fn saying(b: Build, manifest: &str) -> Build {
        let said = BuildFile { system: MANIFEST.into(), name: MANIFEST_NAME.into(), size: manifest.len() as u64, sha256: hex(&Sha256::digest(manifest)) };
        let files = b.files.into_iter().filter(|f| f.system != MANIFEST).chain([said]).collect();
        Build { files, manifest: manifest.into(), ..b }
    }

    #[test]
    fn files_for_the_pc_go_the_same_way() {
        let t = public();
        let add = |b: Build| t.r.add_patch("starblazer", PC, b, &t.dev, 20);
        let act = |p: &Patch, a: Act, by: &Actor| t.r.act_on_patch("starblazer", p.id, a, "It crashes on start.", false, by, 21);
        let first = add(build("0.3.0")).unwrap();
        assert!(t.told_on(PC).0.is_empty());
        for nobody in [&t.dev, &t.moderator] {
            assert_eq!(code(act(&first, Act::Approve, nobody)), "NOT_YOURS_TO_DO");
        }
        act(&first, Act::Approve, &t.boss).unwrap();
        let file = |system: &str, name: &str| json!({"system": system, "name": name, "size": 9000, "sha256": hex(&Sha256::digest(name))});
        let want = json!({
            "state": "ok", "app": "starblazer", "name": "Star Blazer", "about": "A game.", "developer": "Dev", "verified": false, "picture": "",
            "version": "0.3.0", "repo": "dev/starblazer", "tag": "v0.3.0", "approved": 21, "seal": "",
            "files": [file("windows-x64", "starblazer-0.3.0-windows.zip"), file("linux-x64", "starblazer-0.3.0-linux.7z"), first.facts.manifest().unwrap()],
            "form": "mod", "steamgriddb": 1234, "authors": [{"name": "Dev", "link": ""}],
        });
        assert_eq!(t.told_on(PC).1, json!([want]));

        // A patch for the console is another matter: its versions, its list and its switch are its own.
        t.out("0.1.0");
        assert_eq!((t.told().0, t.told_on(PC).0), (vec!["ok - 0.1.0".to_string()], vec!["ok - 0.3.0".to_string()]));
        assert_eq!(t.r.app("starblazer").unwrap().unwrap().platforms, [PC, SWITCH]);
        assert_eq!(code(t.r.add_patch("starblazer", SWITCH, build("0.9.0"), &t.dev, 20)), "PATCH_INVALID");
        assert_eq!(code(t.r.add_patch("starblazer", PC, facts("0.9.0"), &t.dev, 20)), "PATCH_INVALID");

        // The release got another file: that is no version of its own, and nothing players had comes again.
        let mut swapped = build("0.3.0");
        swapped.files[0].sha256 = hex(&Sha256::digest("other"));
        assert_eq!(code(add(Build { files: vec![swapped.files[0].clone(), swapped.files[2].clone()], ..swapped })), "PATCH_VERSION");
        assert_eq!(code(add(build("0.2.0"))), "PATCH_VERSION");
        let (new, old) = (build("0.4.0"), build("0.3.0"));
        assert_eq!(code(add(Build { files: vec![new.files[0].clone(), old.files[1].clone(), new.files[2].clone()], ..new })), "PATCH_THERE");
        // The same infinity.json may come with every version, and be put right while it waits.
        assert!(add(build("0.4.0")).is_ok());
        assert_eq!(code(add(build("0.4.0"))), "PATCH_THERE");
        let second = add(saying(build("0.4.0"), r#"{"game": "blazer2"}"#)).unwrap();
        assert_eq!(t.told_on(PC).0, ["ok - 0.3.0"]);
        let text = |p: &Patch| t.r.manifest("starblazer", &p.facts.manifest().unwrap().sha256, false).unwrap();
        assert_eq!((text(&first), text(&second)), (Some(build("0.3.0").manifest), None), "what nobody approved isn't handed out");
        assert_eq!(t.r.manifest("eves", &first.facts.manifest().unwrap().sha256, false).unwrap(), None);
        act(&second, Act::Approve, &t.boss).unwrap();
        assert_eq!((text(&first), text(&second).as_deref()), (None, Some(r#"{"game": "blazer2"}"#)));
        act(&second, Act::Withdraw, &t.moderator).unwrap();
        let has_text = |p: &Patch| matches!(&p.facts, Content::Pc(b) if !b.manifest.is_empty());
        assert!(!t.r.patches("starblazer").unwrap().iter().any(has_text) && text(&second).is_none());
        let (states, v) = t.told_on(PC);
        assert_eq!((states, &v[0]["reason"], &v[0]["gameId"]), (vec!["withdrawn version -".to_string()], &json!("It crashes on start."), &Value::Null));
        assert_eq!(v[0]["sha256"].as_array().unwrap().len(), 2);
        t.r.set_crossplay("starblazer", PC, false, &t.dev, 31).unwrap();
        assert_eq!((t.told().0, t.told_on(PC).0), (vec!["ok - 0.1.0".to_string()], vec!["withdrawn app -".to_string()]));
        assert_eq!(t.told_on(PC).1[0]["reason"], "The developer of Star Blazer doesn't offer it for the PC at the moment.");

        // Another developer with files of the same repository.
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.add_patch("eves", PC, build("0.1.0"), &t.other, 20).unwrap();
        let eves = t.r.app("eves").unwrap().unwrap();
        assert_eq!((t.r.released_elsewhere(&eves).unwrap(), t.r.signed_elsewhere(&eves).unwrap()), (vec!["starblazer".to_string()], vec![]));
    }

    /// A whole game of somebody else's: the release has its `infinity.json` alone, which names those files.
    fn naming(version: &str, files: &[&str]) -> Build {
        let packages: Vec<Value> = files.iter().map(|f| json!({"repo": "ann/court", "tag": "v1", "name": f, "size": 5, "sha256": hex(&Sha256::digest(f))})).collect();
        let b = Build { files: vec![], ..build(version) };
        saying(b, &json!({"game": "court", "recomp": {"about": version}, "packages": {"windows-x64": packages}}).to_string())
    }

    #[test]
    fn a_version_can_name_the_files_of_somebody_elses_release() {
        let t = public();
        let add = |b: Build| t.r.add_patch("starblazer", PC, b, &t.dev, 20);
        let act = |p: &Patch, a: Act| t.r.act_on_patch("starblazer", p.id, a, "It crashes on start.", false, &t.boss, 21).unwrap();
        let out = |b: Build| {
            let p = add(b).unwrap();
            act(&p, Act::Approve);
            p
        };
        let hash = |f: &str| hex(&Sha256::digest(f));
        let one = out(naming("0.1.0", &["a.zip"]));
        assert!(t.r.app_history("starblazer", "").unwrap().iter().any(|h| h.detail.contains(&hash("a.zip"))), "the history says which files those were");
        let (states, v) = t.told_on(PC);
        assert_eq!((states, v[0]["files"].as_array().unwrap().len()), (vec!["ok - 0.1.0".to_string()], 1));

        // The next version may name the same file: only what is said of it changed.
        let two = out(naming("0.2.0", &["a.zip", "b.zip"]));
        assert_eq!(t.told_on(PC).0, ["ok - 0.2.0"]);
        act(&one, Act::Withdraw);
        assert_eq!(t.told_on(PC).0, ["ok - 0.2.0"], "its file is good: the version that players have names it");
        let three = out(naming("0.3.0", &["a.zip", "c.zip"]));
        act(&two, Act::Withdraw);
        let (states, v) = t.told_on(PC);
        assert_eq!((states, &v[1]["sha256"]), (vec!["ok - 0.3.0".to_string(), "withdrawn version -".to_string()], &json!([hash("b.zip")])));
        assert_eq!(code(add(naming("0.4.0", &["b.zip"]))), "PATCH_THERE", "that one was withdrawn");
        act(&three, Act::Withdraw);
        assert_eq!(t.told_on(PC).1[0]["sha256"].as_array().unwrap().len(), 3);
        assert_eq!(code(add(naming("0.4.0", &["a.zip"]))), "PATCH_THERE");
        out(naming("0.4.0", &["d.zip"]));

        // A file of the app's own that players had is still no other version's.
        let mut own = build("0.5.0");
        own.files[0].sha256 = hash("d.zip");
        assert_eq!(code(add(own)), "PATCH_THERE");
    }

    #[test]
    fn whoever_withdraws_a_file_reads_which_other_app_has_it() {
        let t = public();
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.change_app("eves", &sources(), &t.other, 12).unwrap();
        t.r.set_app_image("eves", &png(256), &t.other, 12).unwrap();
        t.r.act_on_app("eves", AppAct::Approve, "", &t.boss, None, 13).unwrap();
        let out = |id: &str, b: Build| {
            let p = t.r.add_patch(id, PC, b, if id == "eves" { &t.other } else { &t.dev }, 20).unwrap();
            t.r.act_on_patch(id, p.id, Act::Approve, "", false, &t.boss, 21).unwrap();
            p
        };
        let withdraw = |id: &str, p: &Patch, earlier: bool, by: &Actor| {
            t.r.act_on_patch(id, p.id, Act::Withdraw, "It crashes on start.", earlier, by, 22).unwrap();
            t.r.app_history(id, "").unwrap()[0].detail.clone()
        };
        let theirs = out("starblazer", naming("0.1.0", &["a.zip"]));
        out("starblazer", naming("0.2.0", &["b.zip"]));
        out("eves", naming("0.1.0", &["a.zip"]));
        let hers = out("eves", naming("0.2.0", &["c.zip"]));
        let hers_too = out("eves", naming("0.3.0", &["d.zip"]));
        assert!(!withdraw("eves", &hers_too, false, &t.other).contains("LOOK"));
        // One before it has the file, and players of the other app may have it from an older version.
        let read = withdraw("eves", &hers, true, &t.moderator);
        assert!(read.ends_with("LOOK: starblazer has the same file, so its players keep it until it is withdrawn there too."), "{read}");
        // The list says whose version it was: those who have the other app's keep it.
        let gone = |id: &str| t.told_on(PC).1.as_array().unwrap().iter().any(|v| v["app"] == id && v["sha256"].to_string().contains(&hex(&Sha256::digest("a.zip"))));
        assert!(gone("eves") && !gone("starblazer"));
        assert!(!withdraw("starblazer", &theirs, false, &t.boss).contains("LOOK") && gone("starblazer"));
        // A mod names its recomp's file and has one of its own: it is told of the first, and takes nobody's recomp away by the second.
        let recomp = json!({"mod": {"id": "eves"}, "packages": {"windows-x64": [{"repo": "ann/court", "tag": "v1", "name": "e.zip", "size": 5, "sha256": hex(&Sha256::digest("e.zip"))}]}});
        let whole = out("starblazer", naming("0.4.0", &["e.zip"]));
        let a_mod = out("eves", saying(build("0.4.0"), &recomp.to_string()));
        assert!(!withdraw("eves", &a_mod, false, &t.boss).contains("LOOK"));
        out("eves", saying(build("0.5.0"), &recomp.to_string()));
        assert!(withdraw("starblazer", &whole, false, &t.boss).contains("LOOK: eves has the same file"));
    }

    #[test]
    fn who_was_first_on_the_list_stays_first() {
        let t = public();
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.change_app("eves", &sources(), &t.other, 12).unwrap();
        t.r.set_app_image("eves", &png(256), &t.other, 12).unwrap();
        t.r.act_on_app("eves", AppAct::Approve, "", &t.boss, None, 13).unwrap();
        let out = |id: &str, version: &str, now: u64| {
            let mut b = build(version);
            for f in b.files.iter_mut().filter(|f| f.system != MANIFEST) {
                f.sha256 = hex(&Sha256::digest(format!("{id}{}", f.name)));
            }
            let p = t.r.add_patch(id, PC, b, if id == "eves" { &t.other } else { &t.dev }, now).unwrap();
            t.r.act_on_patch(id, p.id, Act::Approve, "", false, &t.boss, now).unwrap();
            p
        };
        let order = || -> Vec<String> { t.told_on(PC).1.as_array().unwrap().iter().filter(|v| v["state"] == "ok").map(|v| v["app"].as_str().unwrap().to_string()).collect() };
        let first = out("starblazer", "0.1.0", 20);
        // In the same second: as they were entered, not by the alphabet.
        out("eves", "0.1.0", 20);
        assert_eq!(order(), ["starblazer", "eves"]);
        // A newer version doesn't change it, nor does one that was taken back.
        out("starblazer", "0.2.0", 40);
        t.r.act_on_patch("starblazer", first.id, Act::Withdraw, "It crashes on start.", false, &t.boss, 60).unwrap();
        assert_eq!(order(), ["starblazer", "eves"]);
        // Both are for the game with the same number: whoever looks after them reads it, and players choose.
        let app = |id: &str| t.r.app(id).unwrap().unwrap();
        assert_eq!((t.r.game_elsewhere(&app("eves")).unwrap(), t.r.game_elsewhere(&app("starblazer")).unwrap()), (vec!["starblazer".to_string()], vec!["eves".to_string()]));
        t.r.change_app("eves", &crate::apps::Fields { steamgriddb: Some(77), ..Default::default() }, &t.other, 70).unwrap();
        assert!(t.r.game_elsewhere(&app("eves")).unwrap().is_empty());
        assert_eq!(t.r.game_elsewhere(&app("starblazer")).unwrap(), ["eves"], "players find it where it was until somebody looked at the change");
        t.r.act_on_app("eves", AppAct::Ban, "It steals passwords.", &t.boss, None, 80).unwrap();
        assert!(t.r.game_elsewhere(&app("starblazer")).unwrap().is_empty());
    }

    #[test]
    fn a_place_on_the_list_is_the_first_approval_s_whatever_became_of_that_version() {
        let t = public();
        t.r.make_app("eves", "game", &fields("Eve's"), &t.other, 5, 12).unwrap();
        t.r.change_app("eves", &sources(), &t.other, 12).unwrap();
        t.r.set_app_image("eves", &png(256), &t.other, 12).unwrap();
        t.r.act_on_app("eves", AppAct::Approve, "", &t.boss, None, 13).unwrap();
        let add = |id: &str, version: &str, now: u64| {
            let b = saying(build(version), &json!({"mod": {"id": format!("{id}-{version}")}}).to_string());
            t.r.add_patch(id, PC, b, if id == "eves" { &t.other } else { &t.dev }, now).unwrap()
        };
        let act = |id: &str, p: &Patch, a: Act, now: u64| t.r.act_on_patch(id, p.id, a, "It crashes on start.", false, &t.boss, now).unwrap();
        let there = || -> Vec<String> {
            let folder = |v: &Value| {
                let hash = v["files"].as_array().unwrap().iter().find(|f| f["system"] == MANIFEST).unwrap()["sha256"].as_str().unwrap();
                let said: Value = serde_json::from_str(&t.r.manifest(v["app"].as_str().unwrap(), hash, true).unwrap().unwrap()).unwrap();
                said["mod"]["id"].as_str().unwrap().to_string()
            };
            t.r.been_there().unwrap().iter().map(folder).collect()
        };
        // Added first, approved second.
        let first = add("starblazer", "0.1.0", 20);
        let hers = add("eves", "0.1.0", 30);
        assert!(there().is_empty());
        act("eves", &hers, Act::Approve, 40);
        act("starblazer", &first, Act::Approve, 50);
        assert_eq!(there(), ["eves-0.1.0", "starblazer-0.1.0"]);
        let second = add("starblazer", "0.2.0", 60);
        act("starblazer", &second, Act::Approve, 70);
        act("starblazer", &first, Act::Withdraw, 80);
        assert_eq!(there(), ["eves-0.1.0", "starblazer-0.2.0"]);
        assert_eq!(t.told_on(PC).1[0]["app"], "eves");
        // Whoever has nothing for players at the moment still has its place, and its folder.
        act("eves", &hers, Act::Withdraw, 90);
        t.r.act_on_app("starblazer", AppAct::Pause, "Back on Monday.", &t.dev, None, 90).unwrap();
        assert_eq!(there(), ["eves-0.1.0", "starblazer-0.2.0"]);
        let hash = &hers.facts.manifest().unwrap().sha256;
        assert!(t.r.manifest("eves", hash, false).unwrap().is_none(), "the launcher doesn't get what was withdrawn");
        t.r.act_on_app("eves", AppAct::Ban, "It steals passwords.", &t.boss, None, 95).unwrap();
        assert!(there() == ["starblazer-0.2.0"] && t.r.manifest("eves", hash, true).unwrap().is_none());
    }

    #[test]
    fn under_a_seal_a_version_waits_for_it_and_players_keep_the_one_before() {
        let t = public();
        let old = t.out("0.1.0"); // from before there was a seal
        let key = seal::tests::key(5);
        t.r.seal_key.set(key.public()).unwrap();
        let waits = || -> Vec<String> { t.r.unsealed().unwrap().iter().map(|v| format!("{} {}", v["platform"].as_str().unwrap(), v["version"].as_str().unwrap())).collect() };
        let sealed = |c: &Content| {
            let (platform, files) = c.sealed();
            key.seal(&seal::text(platform, "starblazer", c.version(), &files).unwrap())
        };
        let send = |c: &Content, s: &str| t.r.seal_patch("starblazer", c.sealed().0, c.version(), s, 30);
        assert_eq!((t.told().0.len(), waits()), (0, vec!["switch 0.1.0".to_string()]), "nothing without a seal, and it is asked for");
        assert_eq!(code(send(&old.facts, &sealed(&facts("0.2.0").into()))), "SEAL_INVALID");
        send(&old.facts, &sealed(&old.facts)).unwrap();
        send(&old.facts, &sealed(&old.facts)).unwrap();
        assert_eq!((t.told().0, waits().len()), (vec!["ok - 0.1.0".to_string()], 0));
        assert_eq!(t.told().1[0]["seal"], sealed(&old.facts));

        // The next one: approved, and players keep the first until it has its seal too.
        let two = t.out("0.2.0");
        assert_eq!((t.told().0, waits()), (vec!["ok - 0.1.0".to_string()], vec!["switch 0.2.0".to_string()]));
        assert_eq!(t.r.patches("starblazer").unwrap()[0].state, "unsealed");
        assert_eq!(code(t.add(facts("0.2.0"))), "PATCH_THERE");
        let waiting = &t.r.unsealed().unwrap()[0];
        assert_eq!((&waiting["name"], &waiting["from"], &waiting["files"]), (&json!("Star Blazer"), &json!(facts("0.2.0").url), &json!([{"target": GAME, "size": 4000, "sha256": facts("0.2.0").sha256}])));
        send(&two.facts, &sealed(&two.facts)).unwrap();
        assert_eq!((t.told().0, waits().len()), (vec!["ok - 0.2.0".to_string()], 0));
        assert_eq!(code(send(&old.facts, &sealed(&old.facts))), "SEAL_INVALID", "an older one doesn't come back with its seal");

        // One that never got its seal is replaced by the next; a withdrawn one gets none.
        t.out("0.3.0");
        let four = t.out("0.4.0");
        assert_eq!(waits(), ["switch 0.4.0"]);
        t.r.act_on_patch("starblazer", four.id, Act::Withdraw, "It loses saves.", false, &t.moderator, 31).unwrap();
        assert_eq!(code(send(&four.facts, &sealed(&four.facts))), "SEAL_INVALID");
        assert_eq!(t.told().0, ["ok - 0.2.0", "withdrawn version -"]);

        // Files for the PC have seals of their own, whatever version the console's patch has.
        let pc: Content = build("0.2.0").into();
        let p = t.r.add_patch("starblazer", PC, build("0.2.0"), &t.dev, 32).unwrap();
        assert_eq!(code(send(&pc, &sealed(&pc))), "SEAL_INVALID", "nobody approved it");
        t.r.act_on_patch("starblazer", p.id, Act::Approve, "", false, &t.boss, 33).unwrap();
        assert_eq!(waits(), ["pc 0.2.0"]);
        assert_eq!(code(send(&pc, &sealed(&two.facts))), "SEAL_INVALID");
        send(&pc, &sealed(&pc)).unwrap();
        assert_eq!((t.told_on(PC).0, t.told().0.len()), (vec!["ok - 0.2.0".to_string()], 2));
        let last = &t.r.app_history("starblazer", "").unwrap()[0];
        assert_eq!((last.what.as_str(), last.detail.as_str()), ("version sealed", "0.2.0 for the PC"));

        // Another game's patch with the very same version: each takes its own seal alone, and leaves the other's where it is.
        let other = Facts { game_id: format!("{:016X}", 7), sha256: facts("other").sha256, url: facts("other").url, ..facts("0.2.0") };
        let p = t.add(other).unwrap();
        t.r.act_on_patch("starblazer", p.id, Act::Approve, "", false, &t.boss, 33).unwrap();
        assert_eq!(waits(), ["switch 0.2.0"]);
        send(&two.facts, &sealed(&two.facts)).unwrap();
        assert_eq!(waits(), ["switch 0.2.0"], "the first game's seal is not this one's");
        send(&p.facts, &sealed(&p.facts)).unwrap();
        let mut games: Vec<Value> = t.told().1.as_array().unwrap().iter().filter(|v| v["state"] == "ok").map(|v| json!([v["gameId"], v["version"], v["seal"]])).collect();
        games.sort_by_key(|g| g[0].to_string());
        assert_eq!(games, [json!([p.facts.game(), "0.2.0", sealed(&p.facts)]), json!([GAME, "0.2.0", sealed(&two.facts)])]);

        // An app that is banned waits for nothing.
        let five = t.out("0.5.0");
        assert_eq!(waits(), ["switch 0.5.0"]);
        t.r.act_on_app("starblazer", AppAct::Ban, "It asks for PINs.", &t.boss, None, 34).unwrap();
        assert!(waits().is_empty());
        assert_eq!(five.state, "waiting", "as it was sent");
    }

    #[test]
    fn a_network_that_gives_its_seal_up_goes_on_with_the_next_version() {
        let mut t = public();
        t.r.seal_key.set(seal::tests::key(5).public()).unwrap();
        t.out("0.1.0");
        assert!(t.told().0.is_empty());
        t.r.seal_key = std::sync::OnceLock::new();
        assert!(t.told().0.is_empty(), "nobody signed it, and nothing says that it may go without");
        t.out("0.2.0");
        assert_eq!(t.told().0, ["ok - 0.2.0"]);
        assert_eq!(t.r.patches("starblazer").unwrap()[1].state, "replaced");
    }

    #[test]
    fn only_what_the_launcher_would_take_is_kept() {
        let good = || build("0.3.0");
        assert_eq!(good().checked().unwrap(), Build { ..good() });
        let one = |change: &dyn Fn(&mut BuildFile)| {
            let mut b = good();
            change(&mut b.files[0]);
            b
        };
        for (what, b) in [
            ("no repository", Build { repo: "starblazer".into(), ..good() }),
            ("a place above it", Build { repo: "dev/..".into(), ..good() }),
            ("a longer path", Build { repo: "dev/starblazer/x".into(), ..good() }),
            ("a tag that says something else", Build { tag: "v0.4.0".into(), ..good() }),
            ("a tag with a path", Build { tag: "v0.3.0/..".into(), version: "0.3.0/..".into(), ..good() }),
            ("no version", Build { tag: "latest".into(), version: "latest".into(), ..good() }),
            ("no file", Build { files: vec![], ..good() }),
            ("two for one system", one(&|f| f.system = "linux-x64".into())),
            ("a system of no launcher", one(&|f| f.system = "toaster".into())),
            ("an installer", one(&|f| f.name = "setup.exe".into())),
            ("a mod as an AppImage, which the launcher can't install", Build { files: vec![BuildFile { name: "a.AppImage".into(), ..good().files[1].clone() }, good().files[2].clone()], ..good() }),
            ("an AppImage for Windows", saying(one(&|f| f.name = "a.AppImage".into()), r#"{"game": "blazer"}"#)),
            ("no infinity.json", Build { files: good().files[..2].to_vec(), ..good() }),
            ("nothing but it", Build { files: good().files[2..].to_vec(), ..good() }),
            ("a whole game without any file", naming("0.3.0", &[])),
            ("a mod without a file, whatever it names", { let b = naming("0.3.0", &["a.zip"]); let with = b.manifest.replacen('{', r#"{"mod": {"id": "x"}, "#, 1); saying(b, &with) }),
            ("a file named without its hash", { let b = naming("0.3.0", &["a.zip"]); let without = b.manifest.replace("sha256", "sha"); saying(b, &without) }),
            ("two of them", Build { files: [good().files, good().files[2..].to_vec()].concat(), ..good() }),
            ("another name for it", { let mut b = good(); b.files[2].name = "Infinity.json".into(); b }),
            ("another text than the file", Build { manifest: r#"{"game": "blazer", "mod": {"id": "starblazeR"}}"#.into(), ..good() }),
            ("no JSON", saying(good(), "game = blazer")),
            ("a list", saying(good(), "[]")),
            ("a very long one", saying(good(), &format!(r#"{{"game": "blazer", "x": "{}"}}"#, "y".repeat(MAX_MANIFEST)))),
            ("a name with a path", one(&|f| f.name = "../a.zip".into())),
            ("an empty file", one(&|f| f.size = 0)),
            ("a very large one", one(&|f| f.size = MAX_BUILD + 1)),
            ("no hash", one(&|f| f.sha256 = String::new())),
            ("one name, two hashes", one(&|f| f.name = "starblazer-0.3.0-linux.7z".into())),
        ] {
            let no = b.checked().unwrap_err();
            assert!(no.code == "PATCH_INVALID" && no.message.chars().count() <= 200, "{what}: {no:?}");
        }
        // One archive for both, and a tag without a v.
        let both = |system: &str| BuildFile { system: system.into(), name: "mod-0.3.0.zip".into(), size: 5, sha256: "a".repeat(64) };
        saying(Build { tag: "0.3.0".into(), files: SYSTEMS.map(both).into(), ..good() }, &good().manifest).checked().unwrap();
        // Which game it is for is said by the app's number, so a "game" in it means nothing.
        for text in [r#"{"mod": {}}"#, r#"{"mod": {}, "game": "../blazer"}"#] {
            saying(good(), text).checked().unwrap();
        }
        // A whole program for Linux as it often comes.
        let mut whole = saying(good(), r#"{"game": "blazer"}"#);
        whole.files[1].name = "blazer-0.3.0.AppImage".into();
        whole.checked().unwrap();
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
