// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! By which of its names an Identity Provider that moved is still reached, and by which clients: so that the old name can
//! go once nobody asks for it. Counted by day, in memory; a client is what its software calls itself (`User-Agent`, its
//! first word: `mkwmp`, `infinity-launcher/2.1.0`). Nothing about a player is kept: no address, name or account.
//!
//! `GET /identity/v1/admin/usage` (loopback, the stats token): `{"today": {name: {client: requests}}, "yesterday": {...}}`.
//! The log has each day's sum once the next one starts, while there is more than one name.

use std::collections::BTreeMap;
use std::sync::Mutex;

use axum::extract::Request;
use axum::http::header;
use axum::middleware::Next;
use axum::Router;
use serde_json::{json, Value};

use crate::provider::{host, Provider};

const DAY_MS: u64 = 86_400_000;
/// Clients told apart for one name, and names; the rest are "other".
const MAX_CLIENTS: usize = 64;
const MAX_NAMES: usize = 256;

pub(crate) type Day = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Default)]
struct Days {
    day: u64,
    today: Day,
    yesterday: Day,
}

#[derive(Default)]
pub struct Usage(Mutex<Days>);

/// The first word of a `User-Agent`, at most 40 plain characters.
fn client(agent: Option<&str>) -> String {
    let plain = |c: &char| c.is_ascii_alphanumeric() || "._/+-".contains(*c);
    let word: String = agent.unwrap_or_default().trim().chars().take_while(plain).take(40).collect();
    if word.is_empty() { "unnamed".into() } else { word }
}

impl Usage {
    /// A request reached the name `name`. The day that ended with it, when one did.
    pub(crate) fn count(&self, name: &str, agent: Option<&str>, now: u64) -> Option<Day> {
        let mut d = self.0.lock().unwrap();
        let ended = d.turn(now / DAY_MS);
        let name = if d.today.len() < MAX_NAMES || d.today.contains_key(name) { name } else { "other" };
        let clients = d.today.entry(name.to_string()).or_default();
        let who = client(agent);
        let who = if clients.len() < MAX_CLIENTS || clients.contains_key(&who) { who } else { "other".into() };
        *clients.entry(who).or_default() += 1;
        ended
    }

    pub fn told(&self, now: u64) -> Value {
        let mut d = self.0.lock().unwrap();
        d.turn(now / DAY_MS);
        json!({"today": d.today, "yesterday": d.yesterday})
    }
}

impl Days {
    /// A new day starts: the one that ended, unless nothing happened in it.
    fn turn(&mut self, day: u64) -> Option<Day> {
        if day == self.day {
            return None;
        }
        let ended = std::mem::take(&mut self.today);
        self.yesterday = if day == self.day + 1 { ended.clone() } else { Day::default() };
        self.day = day;
        (!ended.is_empty()).then_some(ended)
    }
}

/// One line for each name of a day: the name, how many requests, and by whom, the most first.
fn lines(day: &Day) -> Vec<String> {
    day.iter()
        .map(|(name, clients)| {
            let mut by: Vec<_> = clients.iter().collect();
            by.sort_by_key(|(who, n)| (std::cmp::Reverse(**n), who.as_str()));
            let by: Vec<_> = by.iter().take(12).map(|(who, n)| format!("{who} {n}")).collect();
            format!("identity: reached as {name}: {} requests in a day ({})", clients.values().sum::<u64>(), by.join(", "))
        })
        .collect()
}

/// `router`, each request counted.
pub(crate) fn counted(router: Router, provider: Provider) -> Router {
    router.layer(axum::middleware::from_fn(move |req: Request, next: Next| {
        let name = provider.issuer().name_for_host(host(req.headers()));
        let agent = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok());
        // A monitor's pings say nothing about who still knows a name.
        if req.uri().path() != "/ping" {
            let ended = provider.usage().count(name, agent, provider.accounts().now());
            ended.filter(|_| provider.issuer().has_other_names()).iter().flat_map(lines).for_each(|l| println!("{l}"));
        }
        next.run(req)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_is_the_first_word_it_calls_itself() {
        for (agent, want) in [
            (Some("mkwmp"), "mkwmp"),
            (Some("infinity-launcher/2.1.0 (Windows)"), "infinity-launcher/2.1.0"),
            (Some("Mozilla/5.0 (X11; Linux) Firefox"), "Mozilla/5.0"),
            (Some("<script>"), "unnamed"),
            (Some(""), "unnamed"),
            (None, "unnamed"),
        ] {
            assert_eq!(client(agent), want, "{agent:?}");
        }
        assert_eq!(client(Some(&"a".repeat(500))).len(), 40);
    }

    #[test]
    fn days_are_counted_apart() {
        let (u, old, new) = (Usage::default(), "https://id.example.net", "https://id.example.org");
        let day = |n: u64| n * DAY_MS + 5;
        assert_eq!(u.count(old, Some("mkwmp"), day(100)), None);
        u.count(old, Some("mkwmp"), day(100));
        u.count(new, None, day(100));
        assert_eq!(u.told(day(100)), json!({"today": {old: {"mkwmp": 2}, new: {"unnamed": 1}}, "yesterday": {}}));
        let ended = u.count(new, Some("starfoxmp"), day(101)).expect("the day before");
        assert_eq!(
            lines(&ended),
            [format!("identity: reached as {old}: 2 requests in a day (mkwmp 2)"), format!("identity: reached as {new}: 1 requests in a day (unnamed 1)")]
        );
        assert_eq!(u.told(day(101)), json!({"today": {new: {"starfoxmp": 1}}, "yesterday": {old: {"mkwmp": 2}, new: {"unnamed": 1}}}));
        assert_eq!(u.told(day(105)), json!({"today": {}, "yesterday": {}}), "nothing yesterday");
    }

    #[test]
    fn made_up_clients_cannot_fill_the_memory() {
        let u = Usage::default();
        (0..1000).for_each(|n| {
            u.count("https://id.example.net", Some(&format!("made-up-{n}")), 5);
        });
        let told = u.told(5);
        let clients = told["today"]["https://id.example.net"].as_object().unwrap();
        assert_eq!((clients.len(), clients["other"].as_u64()), (MAX_CLIENTS + 1, Some(1000 - MAX_CLIENTS as u64)));
        (0..1000).for_each(|n| {
            u.count(&format!("https://made-up-{n}.example"), None, 5);
        });
        assert_eq!(u.told(5)["today"].as_object().unwrap().len(), MAX_NAMES + 1);
    }
}