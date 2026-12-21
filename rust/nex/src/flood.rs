// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Flooding (Alex 2026-12-21), as the NPLN lobby tracks it (`lobby::limits::FLOOD`), for a NEX game: every call a player
//! makes in one bucket of 300, refilled at 10 calls/s. A player whose bucket stays empty for 30 s is flooding. A game's
//! own NEX calls are a few a second at most.
//!
//! `NEX_FLOOD` (the host program's environment, read when the service is made) says what is done about it: unset or "watch", only logged
//! ("flooding (watch only): would kick", then "flooding ended"); "enforce", calls over the budget refused and a flooding
//! player kicked (out of its rooms, every later call refused) and timed out: 10 minutes, then 1 hour, then 24 hours for
//! staff to review (strikes within a day); "off".

use std::collections::HashMap;

const BURST: f64 = 300.0;
const PER_SEC: f64 = 10.0;
pub const SUSTAIN_SECS: f64 = 30.0;
/// An episode ends when the bucket is back above this.
const RECOVERED: f64 = 150.0;
pub const TIMEOUTS: [f64; 3] = [600.0, 3_600.0, 86_400.0];
const STRIKES_SECS: f64 = 86_400.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Off,
    #[default]
    Watch,
    Enforce,
}

impl Mode {
    /// `NEX_FLOOD`'s value; unknown values watch.
    pub fn from_env(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("off") => Mode::Off,
            Some("enforce") => Mode::Enforce,
            _ => Mode::Watch,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Flooding {
    No,
    Over,
    /// Over the budget for [`SUSTAIN_SECS`]: once per episode.
    Sustained(Episode),
    /// A sustained episode is over.
    Ended(Episode),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    pub secs: f64,
    pub calls: u64,
    /// The busiest `protocol.method`s, most calls first (at most 3).
    pub top: Vec<((u16, u32), u64)>,
}

impl Episode {
    pub fn per_sec(&self) -> f64 {
        if self.secs > 0.0 { self.calls as f64 / self.secs } else { self.calls as f64 }
    }
    pub fn shown_top(&self) -> String {
        self.top.iter().map(|((p, m), n)| format!("{p}.{m}: {n}")).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Default)]
struct Tracker {
    tokens: f64,
    at: f64,
    dry_since: Option<f64>,
    calls: u64,
    methods: HashMap<(u16, u32), u64>,
    sustained: bool,
}

impl Tracker {
    fn episode(&self, now: f64) -> Episode {
        let mut top: Vec<((u16, u32), u64)> = self.methods.iter().map(|(k, n)| (*k, *n)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(3);
        Episode { secs: self.dry_since.map_or(0.0, |s| now - s), calls: self.calls, top }
    }
}

/// Buckets, strikes and timeouts by player (pid). In memory only.
#[derive(Default)]
pub struct Watch {
    players: HashMap<u64, Tracker>,
    strikes: HashMap<u64, Vec<f64>>,
    timeouts: HashMap<u64, f64>,
}

impl Watch {
    pub fn call(&mut self, pid: u64, method: (u16, u32), now: f64) -> Flooding {
        let t = self.players.entry(pid).or_insert(Tracker { tokens: BURST, at: now, ..Tracker::default() });
        t.tokens = (t.tokens + (now - t.at).max(0.0) * PER_SEC).min(BURST);
        t.at = now;
        let mut ended = None;
        if t.dry_since.is_some() && t.tokens >= RECOVERED {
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
            if t.methods.len() < 16 || t.methods.contains_key(&method) {
                *t.methods.entry(method).or_default() += 1;
            }
        }
        if let Some(e) = ended {
            return Flooding::Ended(e);
        }
        match t.dry_since {
            Some(since) if !took && !t.sustained && now - since >= SUSTAIN_SECS => {
                t.sustained = true;
                Flooding::Sustained(t.episode(now))
            }
            _ if !took => Flooding::Over,
            _ => Flooding::No,
        }
    }

    /// `pid` is kicked: its strike within a day and the timeout it earns, in seconds.
    pub fn kick(&mut self, pid: u64, now: f64) -> (usize, f64) {
        let strikes = self.strikes.entry(pid).or_default();
        strikes.retain(|at| now - at < STRIKES_SECS);
        strikes.push(now);
        let strike = strikes.len();
        let secs = TIMEOUTS[(strike - 1).min(TIMEOUTS.len() - 1)];
        self.timeouts.insert(pid, now + secs);
        self.players.remove(&pid);
        (strike, secs)
    }

    pub fn timed_out(&self, pid: u64, now: f64) -> Option<f64> {
        self.timeouts.get(&pid).map(|until| until - now).filter(|left| *left > 0.0)
    }

    /// Forgets refilled buckets, old strikes and finished timeouts. An episode whose bucket refilled with no call since
    /// (the player stopped, or quit) ends here: the sustained ones are returned, for their "flooding ended".
    pub fn sweep(&mut self, now: f64) -> Vec<(u64, Episode)> {
        let mut ended = Vec::new();
        self.players.retain(|pid, t| {
            let tokens = t.tokens + (now - t.at).max(0.0) * PER_SEC;
            if t.dry_since.is_some() && tokens >= RECOVERED {
                if t.sustained {
                    ended.push((*pid, t.episode(t.at)));
                }
                return false;
            }
            t.dry_since.is_some() || tokens < BURST
        });
        self.strikes.retain(|_, s| s.iter().any(|at| now - at < STRIKES_SECS));
        self.timeouts.retain(|_, until| *until > now);
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(w: &mut Watch, pid: u64, per_sec: f64, from: f64, secs: f64) -> Option<(f64, Flooding)> {
        (0..(per_sec * secs) as usize).map(|i| from + i as f64 / per_sec).find_map(|t| match w.call(pid, (109, 57), t) {
            Flooding::No | Flooding::Over => None,
            v => Some((t, v)),
        })
    }

    #[test]
    fn a_games_own_calls_never_flood_and_a_flood_is_caught() {
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 1, 60.0, 0.0, 2.0), None, "a burst");
        assert_eq!(run(&mut w, 1, 5.0, 2.0, 3600.0), None, "5/s for an hour");
        let (t, v) = run(&mut w, 2, 40.0, 0.0, 120.0).expect("40/s floods");
        assert!((35.0..50.0).contains(&t), "caught at {t}");
        assert!(matches!(v, Flooding::Sustained(e) if e.top[0].0 == (109, 57) && e.per_sec() > 30.0));
        assert!(matches!(w.call(2, (1, 1), t + 30.0), Flooding::Ended(_)), "quiet for 30 s: over");
    }

    #[test]
    fn a_flooder_who_quits_is_ended_by_the_sweep() {
        let mut w = Watch::default();
        let (t, _) = run(&mut w, 3, 40.0, 0.0, 120.0).expect("40/s floods");
        assert!(w.sweep(t + 5.0).is_empty(), "too soon: not refilled");
        let ended = w.sweep(t + 60.0);
        assert!(matches!(&ended[..], [(3, e)] if e.calls > 1000 && e.secs >= 30.0), "{ended:?}");
        assert!(w.players.is_empty());
    }

    #[test]
    fn kicks_escalate_and_end() {
        let mut w = Watch::default();
        assert_eq!(w.kick(7, 0.0), (1, 600.0));
        assert_eq!(w.timed_out(7, 599.0), Some(1.0));
        assert_eq!(w.timed_out(7, 600.0), None);
        assert_eq!(w.kick(7, 700.0), (2, 3_600.0));
        assert_eq!(w.kick(7, 5_000.0), (3, 86_400.0));
        w.sweep(1e9);
        assert!(w.timed_out(7, 1e9).is_none() && w.strikes.is_empty());
    }

    #[test]
    fn the_mode_comes_from_the_environment() {
        assert_eq!(Mode::from_env(None), Mode::Watch);
        assert_eq!(Mode::from_env(Some("enforce")), Mode::Enforce);
        assert_eq!(Mode::from_env(Some("off")), Mode::Off);
        assert_eq!(Mode::from_env(Some("yes")), Mode::Watch);
    }
}
