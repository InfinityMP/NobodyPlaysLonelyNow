// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Which mods get a seat: `[seats] min_mod_version`, and `[seats] latest_mod_url`, the project's newest release.
//!
//! A mod says its version when it asks for a seat (`modVersion` in `POST /seat/v1/sessions`). With a minimum set, a
//! mod older than it, or one that says no version (every mod from before this check), is refused with 403
//! `UPDATE_REQUIRED`; `GET /seat/v1/status` names the minimum as `minModVersion`, which mods check before they ask.
//! Only seats are refused: offline play is never touched, and a seated player keeps the seat until it ends.
//!
//! Versions are `X.Y.Z` with an optional pre-release (`X.Y.Z-rc.N`), ordered as semver orders them: `2.1.0-rc.1` is
//! newer than `2.0.9` and older than `2.1.0`. The release's tag may carry a leading `v`. A version that cannot be read
//! is older than every minimum.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// A release version: its three numbers and its pre-release identifiers (none for a release).
#[derive(Clone, Debug)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
    text: String,
}

impl Version {
    /// `X.Y.Z[-pre][+build]`, with an optional leading `v`; `None` for anything else.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let text = s.strip_prefix('v').unwrap_or(s);
        let no_build = text.split('+').next()?;
        let (core, pre) = match no_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (no_build, None),
        };
        let mut n = [0u64; 3];
        let mut parts = core.split('.');
        for slot in &mut n {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            *slot = p.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        let pre: Vec<String> = match pre {
            None => vec![],
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(String::from).collect();
                if ids.iter().any(|i| i.is_empty() || !i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
                    return None;
                }
                ids
            }
        };
        Some(Version { core: n, pre, text: text.to_string() })
    }

    /// As it was written, without a leading `v`.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        self.core.cmp(&o.core).then_with(|| match (self.pre.is_empty(), o.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater, // a release is newer than its pre-releases
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&o.pre) {
                    let c = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        (Err(_), Err(_)) => a.cmp(b),
                    };
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                self.pre.len().cmp(&o.pre.len())
            }
        })
    }
}

impl PartialEq for Version {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// The game's server program asks for it ([`deny_mods_older_than_server`]): a mod older than this server's own release
/// gets no seat. Only for a product whose mod and server share one version, and whose mod says it.
static SERVER_FLOOR: AtomicBool = AtomicBool::new(false);

/// Call before serving: from now on a mod older than [`product::Product::version`] gets no seat (the server and the
/// mod of the product are released together, with one version).
pub fn deny_mods_older_than_server() {
    SERVER_FLOOR.store(true, AtomicOrdering::SeqCst);
}

/// This server's own release when [`deny_mods_older_than_server`] was asked for.
pub fn server_floor() -> Option<&'static str> {
    SERVER_FLOOR.load(AtomicOrdering::SeqCst).then(|| product::get().version)
}

/// The minimum a seat needs: the configured one, this server's own release and the newest release, whichever is
/// highest.
#[derive(Debug, Default)]
pub struct ModGate {
    floor: Option<Version>,
    latest: RwLock<Option<Version>>,
    allow_dev: bool,
}

impl ModGate {
    /// `min_mod_version` as configured; Err names a value that is no version.
    pub fn new(min_mod_version: Option<&str>) -> Result<ModGate, String> {
        let floor = match min_mod_version.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(s) => Some(Version::parse(s).ok_or_else(|| format!("[seats] min_mod_version {s:?} is no version (X.Y.Z)"))?),
        };
        Ok(ModGate { floor, latest: RwLock::new(None), allow_dev: false })
    }

    /// Also at least `server` (this server's own release); one that is no version adds nothing.
    pub fn with_server(mut self, server: Option<&str>) -> ModGate {
        if let Some(v) = server.and_then(Version::parse) {
            self.floor = Some(match self.floor.take() {
                Some(f) => f.max(v),
                None => v,
            });
        }
        self
    }

    /// `[seats] allow_dev_mods`: development builds (version "dev") are seated whatever the minimum (test hosts).
    pub fn allow_dev(mut self, on: bool) -> ModGate {
        self.allow_dev = on;
        self
    }

    /// The newest release, as last read.
    pub fn set_latest(&self, v: Option<Version>) {
        *self.latest.write().unwrap() = v;
    }

    /// The oldest mod that gets a seat; `None`: every mod does.
    pub fn min(&self) -> Option<Version> {
        let latest = self.latest.read().unwrap().clone();
        match (self.floor.clone(), latest) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Ok when a mod saying `sent` gets a seat; Err(the minimum) when it must update first.
    pub fn check(&self, sent: Option<&str>) -> Result<(), Version> {
        let Some(min) = self.min() else { return Ok(()) };
        if self.allow_dev && sent == Some("dev") {
            return Ok(());
        }
        match sent.and_then(Version::parse) {
            Some(v) if v >= min => Ok(()),
            _ => Err(min),
        }
    }
}

/// The version a GitHub release names: its `tag_name` (`v2.0.9`, `alpha-v2.1.0-rc.1`). Drafts and pre-releases name
/// none (the "latest" endpoint serves neither, a mirror might).
pub fn release_version(body: &serde_json::Value) -> Option<Version> {
    if body["draft"].as_bool() == Some(true) || body["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = body["tag_name"].as_str()?;
    Version::parse(tag.strip_prefix("alpha-").unwrap_or(tag))
}

/// Read `url` now, then every 10 minutes (every minute while it fails). A failed read keeps the last version read:
/// the minimum never falls back because GitHub could not be reached.
pub fn spawn_latest(gate: Arc<ModGate>, url: String) {
    let http = reqwest::Client::builder()
        .user_agent(format!("{}-seat/{}", product::get().id, product::get().version))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_default();
    tokio::spawn(async move {
        let mut said: Option<Version> = None;
        let mut failing = false;
        loop {
            let read = async {
                let r = http.get(&url).header("accept", "application/vnd.github+json").send().await.map_err(|e| e.to_string())?;
                if !r.status().is_success() {
                    return Err(format!("HTTP {}", r.status()));
                }
                let body: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
                release_version(&body).ok_or_else(|| "no release version in the answer".to_string())
            };
            let wait = match read.await {
                Ok(v) => {
                    if said.as_ref() != Some(&v) {
                        println!("mods: the newest release is {}: older mods get no seat", v.as_str());
                        gate.set_latest(Some(v.clone()));
                        said = Some(v);
                    }
                    failing = false;
                    600
                }
                Err(e) => {
                    if !failing {
                        eprintln!("mods: reading the newest release from {url}: {e}; trying again every minute");
                        failing = true;
                    }
                    60
                }
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions_order_as_semver() {
        assert!(v("2.0.9") > v("2.0.8"));
        assert!(v("2.0.10") > v("2.0.9"));
        assert!(v("2.1.0-rc.1") > v("2.0.9"));
        assert!(v("2.1.0-rc.1") < v("2.1.0"));
        assert!(v("2.1.0-rc.2") < v("2.1.0-rc.10"));
        assert_eq!(v("v2.0.9"), v("2.0.9"));
        assert_eq!(v("v2.0.9").as_str(), "2.0.9");
        for bad in ["", "dev", "2.0", "2.0.9.1", "02.0.9", "2.0.x", "2.0.9-", "2.0.9-rc..1"] {
            assert!(Version::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn the_gate_takes_the_higher_minimum() {
        let g = ModGate::new(None).unwrap();
        assert_eq!(g.check(None), Ok(()), "no minimum: every mod");
        g.set_latest(Some(v("2.0.9")));
        assert_eq!(g.check(Some("2.0.9")), Ok(()));
        assert_eq!(g.check(Some("2.1.0-rc.1")), Ok(()), "a newer test version");
        assert_eq!(g.check(Some("2.0.8")), Err(v("2.0.9")));
        assert_eq!(g.check(Some("2.0.9-rc.3")), Err(v("2.0.9")));
        assert_eq!(g.check(None), Err(v("2.0.9")), "a mod from before the check says nothing");
        assert_eq!(g.check(Some("dev")), Err(v("2.0.9")));

        let g = ModGate::new(Some("2.1.0")).unwrap();
        g.set_latest(Some(v("2.0.9")));
        assert_eq!(g.min(), Some(v("2.1.0")));

        // the server's own release: a mod older than the server gets no seat, even with nothing else set
        let g = ModGate::new(None).unwrap().with_server(Some("2.0.9"));
        assert_eq!(g.check(Some("2.0.9")), Ok(()));
        assert_eq!(g.check(Some("2.0.8")), Err(v("2.0.9")));
        assert_eq!(g.check(Some("dev")), Err(v("2.0.9")));
        let g = ModGate::new(Some("2.0.5")).unwrap().with_server(Some("2.0.9")).allow_dev(true);
        assert_eq!(g.min(), Some(v("2.0.9")));
        assert_eq!(g.check(Some("dev")), Ok(()), "a test host lets development builds in");
        assert_eq!(g.check(None), Err(v("2.0.9")));
        assert_eq!(ModGate::new(Some("3.0.0")).unwrap().with_server(Some("2.0.9")).min(), Some(v("3.0.0")));
        assert!(ModGate::new(None).unwrap().with_server(Some("not-a-version")).min().is_none());
        assert!(ModGate::new(Some("latest")).is_err());
        assert!(ModGate::new(Some(" ")).unwrap().min().is_none());
    }

    #[test]
    fn a_release_names_its_tag() {
        let r = |tag: &str, pre: bool| serde_json::json!({"tag_name": tag, "draft": false, "prerelease": pre});
        assert_eq!(release_version(&r("v2.0.9", false)), Some(v("2.0.9")));
        assert_eq!(release_version(&r("alpha-v2.1.0-rc.1", true)), None);
        assert_eq!(release_version(&serde_json::json!({"message": "Not Found"})), None);
    }
}
