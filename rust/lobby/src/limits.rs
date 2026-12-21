// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Rate limits and size caps for everything a client can ask of the lobby.
//!
//! Token buckets keyed by (rule, subject): the subject is the caller's IP for sign-in (before
//! a user exists), else the user id. Budgets sit far above what the game does: in a live
//! two-player run (scratch/run-lan11.log) the peaks were 17 KeepUserSession frames/s and
//! 13 WriteDocuments/s for both players together. Guessing a Room ID or a room password is
//! limited hardest.

use std::collections::HashMap;

/// A bucket's shape: `burst` tokens, refilled at `per_sec`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub burst: f64,
    pub per_sec: f64,
}

const fn rate(burst: f64, per_sec: f64) -> Rate {
    Rate { burst, per_sec }
}

/// What is being limited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rule {
    /// IssuePrearrangedUserToken, per IP.
    SignIn,
    /// Gamesync IssueToken / RefreshToken, per user.
    GamesyncToken,
    /// CreateMatchmakingTicket, per user.
    Ticket,
    /// CreateGameSessionCreationTicket, per user.
    RoomCreate,
    /// GetGameSessionShortAlias / GetGameSession (Room ID lookups), per user.
    RoomLookup,
    /// JoinGameSession, per user.
    Join,
    /// A wrong room password, per user.
    WrongPassword,
    /// WriteDocuments, per user.
    Write,
    /// GetDocument / BulkGetDocuments, per user.
    Read,
    /// KeepUserSession client frames, per user.
    SessionFrame,
    /// PresenceService KeepAlive frames, per user.
    Presence,
    /// Opening a subscription stream (friends, presence, maintenance), per user.
    Subscribe,
    /// Ugcstore IssueUploadUri (one per upload, a time-trial ghost for one), per user.
    Upload,
    /// Ugcstore IssueAttachmentUri / BulkIssueAttachmentUri (one per download), per user.
    Download,
    /// Any other RPC, per user.
    Other,
}

impl Rule {
    pub fn rate(self) -> Rate {
        match self {
            Rule::SignIn => rate(40.0, 1.0),          // 40 at once, then 60/min (a LAN party behind one address)
            Rule::GamesyncToken => rate(10.0, 0.2),
            Rule::Ticket => rate(10.0, 0.2),
            Rule::RoomCreate => rate(5.0, 1.0 / 30.0), // 5, then 2/min
            Rule::RoomLookup => rate(10.0, 0.1),       // 10, then 6/min: no Room ID scanning
            Rule::Join => rate(10.0, 0.1),
            Rule::WrongPassword => rate(5.0, 1.0 / 60.0), // 5, then 1/min
            Rule::Write => rate(300.0, 60.0),
            Rule::Read => rate(200.0, 40.0),
            Rule::SessionFrame => rate(300.0, 60.0),
            Rule::Presence => rate(200.0, 20.0), // the game sends a burst of ~30+ on match assignment
            Rule::Subscribe => rate(60.0, 1.0),
            Rule::Upload => rate(10.0, 0.1),    // 10, then 6/min
            Rule::Download => rate(30.0, 0.5),  // 30, then 30/min
            Rule::Other => rate(100.0, 20.0),
        }
    }
}

/// Size caps on what a client can make the lobby store.
pub mod caps {
    /// Documents in one lobby.
    pub const DOCS_PER_LOBBY: usize = 4096;
    /// Encoded size of one stored document.
    pub const DOC_BYTES: usize = 16 * 1024;
    /// Writes in one WriteDocuments request.
    pub const WRITES_PER_REQUEST: usize = 64;
    /// Encoded size of one WriteDocuments request, checked before it is read: what its writes and a seat's deferments
    /// can hold at most (the games' are 30-44 bytes). 2026-12-11: an attack sent 2.4 MB, a value nested ~2 300 deep.
    pub const WRITE_REQUEST_BYTES: usize = (WRITES_PER_REQUEST + DEFERMENTS_PER_SEAT) * DOC_BYTES;
    /// Deferments kept per seat.
    pub const DEFERMENTS_PER_SEAT: usize = 64;
    /// Listens per KeepUserSession stream.
    pub const LISTENS_PER_STREAM: usize = 64;
    /// Presence attributes per player, and the encoded size of each.
    pub const PRESENCE_ATTRIBUTES: usize = 16;
    pub const PRESENCE_VALUE_BYTES: usize = 256;
    /// Names in one BulkGetDocuments / BatchGetGameSessions request.
    pub const BATCH_NAMES: usize = 64;
    /// Open streams per connection (subscriptions pile up if a client never closes them).
    pub const STREAMS_PER_CONNECTION: usize = 256;
}

/// Flooding (Alex 2026-12-21): every call a player makes (all its connections, every method) in one bucket. The game's
/// own traffic averages 1-2 calls/s with bursts of 10-17/s, and ~70 in the second after it connects; on 2026-12-20 two
/// lone players' games sent 15/s for 9 minutes and 39/s (63 at peak) for 7, under every per-method limit above. A player
/// floods once this bucket has stayed empty for [`FLOOD_SUSTAIN_SECS`]: at 15/s that is ~90 s in, at 40/s ~40 s.
pub const FLOOD: Rate = rate(300.0, 10.0);
/// How long the bucket stays empty before it is flooding (not a burst).
pub const FLOOD_SUSTAIN_SECS: f64 = 30.0;
/// A flooding episode ends when the bucket is back above this (the player slowed down for ~15 s or more).
const FLOOD_RECOVERED: f64 = 150.0;
/// Timeouts after a kick, by strike within [`FLOOD_STRIKES_SECS`]: 10 minutes, 1 hour, then 24 hours (staff review).
pub const FLOOD_TIMEOUTS: [f64; 3] = [600.0, 3_600.0, 86_400.0];
pub const FLOOD_STRIKES_SECS: f64 = 86_400.0;
/// Paths remembered per episode (the log names the busiest).
const FLOOD_PATHS: usize = 16;

/// What one call means for its caller's flood bucket.
#[derive(Clone, Debug, PartialEq)]
pub enum Flooding {
    /// Within the budget.
    No,
    /// Over it, not yet for [`FLOOD_SUSTAIN_SECS`] (a burst, or the start of a flood).
    Over,
    /// Over it for [`FLOOD_SUSTAIN_SECS`]: flooding. Once per episode.
    Sustained(Episode),
    /// A flooding episode (one that reached `Sustained`) is over: the caller slowed down.
    Ended(Episode),
}

/// A flooding episode so far: from the moment the bucket ran dry.
#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    pub secs: f64,
    pub calls: u64,
    /// The busiest paths, most calls first (at most 3).
    pub top: Vec<(String, u64)>,
}

impl Episode {
    pub fn per_sec(&self) -> f64 {
        if self.secs > 0.0 { self.calls as f64 / self.secs } else { self.calls as f64 }
    }
    /// `/pkg.Service/Method: n, …` for the log.
    pub fn shown_top(&self) -> String {
        self.top.iter().map(|(p, n)| format!("{}: {n}", p.rsplit('/').next().unwrap_or(p))).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Default)]
struct Tracker {
    tokens: f64,
    at: f64,
    dry_since: Option<f64>,
    calls: u64,
    paths: HashMap<String, u64>,
    sustained: bool,
}

impl Tracker {
    fn episode(&self, now: f64) -> Episode {
        let mut top: Vec<(String, u64)> = self.paths.iter().map(|(p, n)| (p.clone(), *n)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(3);
        Episode { secs: self.dry_since.map_or(0.0, |s| now - s), calls: self.calls, top }
    }
}

/// Flood buckets, strikes and timeouts, keyed by subject (a user id, or `ip:…` before sign-in). In memory: a restart
/// forgets timeouts and strikes.
#[derive(Default)]
pub struct FloodWatch {
    subjects: HashMap<String, Tracker>,
    strikes: HashMap<String, Vec<f64>>,
    timeouts: HashMap<String, f64>,
}

impl FloodWatch {
    /// One call by `subject` on `path`.
    pub fn call(&mut self, subject: &str, path: &str, now: f64) -> Flooding {
        let t = self.subjects.entry(subject.to_owned()).or_insert(Tracker { tokens: FLOOD.burst, at: now, ..Tracker::default() });
        t.tokens = (t.tokens + (now - t.at).max(0.0) * FLOOD.per_sec).min(FLOOD.burst);
        t.at = now;
        let mut ended = None;
        if t.dry_since.is_some() && t.tokens >= FLOOD_RECOVERED {
            if t.sustained {
                ended = Some(t.episode(now));
            }
            *t = Tracker { tokens: t.tokens, at: now, ..Tracker::default() };
        }
        let took = t.tokens >= 1.0;
        if took {
            t.tokens -= 1.0;
        } else if t.dry_since.is_none() {
            t.dry_since = Some(now);
        }
        if t.dry_since.is_some() {
            t.calls += 1;
            if t.paths.len() < FLOOD_PATHS || t.paths.contains_key(path) {
                *t.paths.entry(path.to_owned()).or_default() += 1;
            }
        }
        if let Some(e) = ended {
            return Flooding::Ended(e);
        }
        match t.dry_since {
            Some(since) if !took && !t.sustained && now - since >= FLOOD_SUSTAIN_SECS => {
                t.sustained = true;
                Flooding::Sustained(t.episode(now))
            }
            _ if !took => Flooding::Over,
            _ => Flooding::No,
        }
    }

    /// `subject` is kicked: its strike (1-based, within [`FLOOD_STRIKES_SECS`]) and the timeout it earns, in seconds.
    pub fn kick(&mut self, subject: &str, now: f64) -> (usize, f64) {
        let strikes = self.strikes.entry(subject.to_owned()).or_default();
        strikes.retain(|at| now - at < FLOOD_STRIKES_SECS);
        strikes.push(now);
        let strike = strikes.len();
        let secs = FLOOD_TIMEOUTS[(strike - 1).min(FLOOD_TIMEOUTS.len() - 1)];
        self.timeouts.insert(subject.to_owned(), now + secs);
        self.subjects.remove(subject);
        (strike, secs)
    }

    /// Seconds left of `subject`'s timeout, if it has one.
    pub fn timed_out(&self, subject: &str, now: f64) -> Option<f64> {
        self.timeouts.get(subject).map(|until| until - now).filter(|left| *left > 0.0)
    }

    /// Forget refilled buckets, old strikes and finished timeouts. An episode whose bucket refilled with no call since (the
    /// player stopped, or quit) ends here: the sustained ones are returned, for their "flooding ended".
    pub fn sweep(&mut self, now: f64) -> Vec<(String, Episode)> {
        let mut ended = Vec::new();
        self.subjects.retain(|subject, t| {
            let tokens = t.tokens + (now - t.at).max(0.0) * FLOOD.per_sec;
            if t.dry_since.is_some() && tokens >= FLOOD_RECOVERED {
                if t.sustained {
                    ended.push((subject.clone(), t.episode(t.at)));
                }
                return false;
            }
            t.dry_since.is_some() || tokens < FLOOD.burst
        });
        self.strikes.retain(|_, s| s.iter().any(|at| now - at < FLOOD_STRIKES_SECS));
        self.timeouts.retain(|_, until| *until > now);
        ended
    }
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    at: f64,
}

/// All buckets. Idle full buckets are dropped by [`Limiter::sweep`].
#[derive(Default)]
pub struct Limiter {
    buckets: HashMap<(Rule, String), Bucket>,
}

impl Limiter {
    /// Take one token; false = over the limit.
    pub fn allow(&mut self, rule: Rule, subject: &str, now: f64) -> bool {
        let r = rule.rate();
        let b = self.buckets.entry((rule, subject.to_owned())).or_insert(Bucket { tokens: r.burst, at: now });
        b.tokens = (b.tokens + (now - b.at).max(0.0) * r.per_sec).min(r.burst);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Forget buckets that have refilled completely.
    pub fn sweep(&mut self, now: f64) {
        self.buckets.retain(|(rule, _), b| {
            let r = rule.rate();
            b.tokens + (now - b.at) * r.per_sec < r.burst
        });
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_refill() {
        let mut l = Limiter::default();
        for _ in 0..5 {
            assert!(l.allow(Rule::WrongPassword, "u", 0.0));
        }
        assert!(!l.allow(Rule::WrongPassword, "u", 0.0));
        assert!(!l.allow(Rule::WrongPassword, "u", 30.0));
        assert!(l.allow(Rule::WrongPassword, "u", 61.0));
        assert!(l.allow(Rule::WrongPassword, "other", 0.0), "per subject");
    }

    #[test]
    fn game_traffic_never_hits_the_limits() {
        // 20 writes/s for 10 minutes per player (above the measured peak).
        let mut l = Limiter::default();
        for i in 0..12_000 {
            assert!(l.allow(Rule::Write, "u", i as f64 / 20.0));
        }
    }

    /// Calls at `per_sec` from `from` for `secs`: the first verdict that is not `No`/`Over`, with its time.
    fn flood(w: &mut FloodWatch, who: &str, per_sec: f64, from: f64, secs: f64) -> Option<(f64, Flooding)> {
        let n = (per_sec * secs) as usize;
        (0..n).map(|i| from + i as f64 / per_sec).find_map(|t| match w.call(who, "/nn.npln.gamesync.v1.Gamesync/WriteDocuments", t) {
            Flooding::No | Flooding::Over => None,
            v => Some((t, v)),
        })
    }

    #[test]
    fn the_games_own_traffic_never_floods() {
        let mut w = FloodWatch::default();
        // ~70 calls in the second after connecting, then 17/s for 20 s (a race start), then 2/s for an hour.
        assert_eq!(flood(&mut w, "u", 70.0, 0.0, 1.0), None);
        assert_eq!(flood(&mut w, "u", 17.0, 1.0, 20.0), None);
        assert_eq!(flood(&mut w, "u", 2.0, 21.0, 3600.0), None);
        // Even 10/s for 10 minutes (five times the busiest players' average) is within the budget.
        assert_eq!(flood(&mut w, "v", 10.0, 0.0, 600.0), None);
    }

    #[test]
    fn the_floods_of_2026_12_20_are_caught() {
        let mut w = FloodWatch::default();
        // 15/s: the bucket empties after 300/(15-10) = 60 s, then 30 s more.
        let (t, v) = flood(&mut w, "a", 15.0, 0.0, 540.0).expect("15/s for 9 minutes is flooding");
        assert!((85.0..100.0).contains(&t), "caught at {t} s");
        let Flooding::Sustained(e) = v else { panic!("{v:?}") };
        assert!(e.secs >= FLOOD_SUSTAIN_SECS && e.per_sec() > 9.0 && e.top[0].0.ends_with("WriteDocuments"), "{e:?}");
        // 39/s: empty after ~10 s, caught ~30 s later.
        let (t, _) = flood(&mut w, "b", 39.0, 0.0, 420.0).expect("39/s is flooding");
        assert!((35.0..50.0).contains(&t), "caught at {t} s");
    }

    #[test]
    fn a_flood_is_reported_once_and_its_end_too() {
        let mut w = FloodWatch::default();
        let Some((t, Flooding::Sustained(_))) = flood(&mut w, "a", 40.0, 0.0, 60.0) else { panic!("40/s floods") };
        assert_eq!(flood(&mut w, "a", 40.0, t + 0.025, 120.0), None, "one Sustained per episode");
        // Quiet for 20 s: the bucket is back above half, and the next call closes the episode.
        assert!(matches!(w.call("a", "/x", t + 140.0), Flooding::Ended(e) if e.calls > 1000));
        assert_eq!(w.call("a", "/x", t + 141.0), Flooding::No);
    }

    #[test]
    fn a_flooder_who_quits_is_ended_by_the_sweep() {
        let mut w = FloodWatch::default();
        let Some((t, Flooding::Sustained(_))) = flood(&mut w, "a", 40.0, 0.0, 60.0) else { panic!("40/s floods") };
        assert!(flood(&mut w, "b", 40.0, 0.0, 20.0).is_none(), "b went dry, for less than 30 s");
        assert!(w.sweep(t + 5.0).is_empty(), "too soon: not refilled");
        let ended = w.sweep(t + 60.0);
        assert!(matches!(&ended[..], [(s, e)] if s == "a" && e.calls > 1000 && e.secs >= 30.0), "{ended:?}");
        assert!(w.subjects.is_empty(), "both forgotten, b without a line");
    }

    #[test]
    fn strikes_escalate_and_timeouts_end() {
        let mut w = FloodWatch::default();
        assert_eq!(w.kick("a", 0.0), (1, 600.0));
        assert_eq!(w.timed_out("a", 1.0), Some(599.0));
        assert_eq!(w.timed_out("a", 600.0), None);
        assert_eq!(w.kick("a", 1_000.0), (2, 3_600.0));
        assert_eq!(w.kick("a", 5_000.0), (3, 86_400.0));
        assert_eq!(w.kick("a", 6_000.0), (4, 86_400.0), "24 h from the third strike on");
        assert_eq!(w.kick("a", 6_000.0 + FLOOD_STRIKES_SECS), (1, 600.0), "strikes older than a day are forgotten");
        w.sweep(1e9);
        assert!(w.timed_out("a", 1e9).is_none() && w.subjects.is_empty() && w.strikes.is_empty());
    }

    #[test]
    fn sweep_drops_refilled_buckets() {
        let mut l = Limiter::default();
        l.allow(Rule::Write, "u", 0.0);
        l.sweep(0.0);
        assert_eq!(l.len(), 1);
        l.sweep(10.0);
        assert!(l.is_empty());
    }
}
