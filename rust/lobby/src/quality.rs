// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Each player's connection quality, measured by the server alone (no client change): round trips on its gateway
//! connections (an HTTP/2 PING every 5 s), the gaps between its messages, and whether it relays through TURN. Logged
//! per member at assignments, late joins and verdicts ("host quality"), and, behind
//! [`crate::lobbies::Policy::host_by_connection`], used to choose a new matchmade lobby's mesh host: the game makes
//! the member with the lowest `upcsid` (the join order) the host, so the best connection is given the first place.

use std::collections::VecDeque;

/// The window the numbers are taken over.
pub const WINDOW_SECS: f64 = 60.0;
/// Over this jitter (mean absolute deviation of the round trips) a player never hosts.
pub const HOST_JITTER_MAX_MS: f64 = 30.0;
/// Over this gap between two of its messages a player never hosts. The game writes a keep-alive every 15 s even when
/// idle, so a longer silence means a stall.
pub const HOST_GAP_MAX_SECS: f64 = 20.0;

/// One player's recent connection.
#[derive(Debug, Default, Clone)]
pub struct Quality {
    /// (when, round trip in ms)
    rtts: VecDeque<(f64, f64)>,
    last_message: Option<f64>,
    /// (when, seconds since the previous message)
    gaps: VecDeque<(f64, f64)>,
}

/// The numbers over the last [`WINDOW_SECS`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub rtt_med: f64,
    /// Mean absolute deviation of the round trips from their mean.
    pub jitter: f64,
    pub rtt_max: f64,
    /// The longest silence between two messages (including the one up to now).
    pub gap_max: f64,
    pub samples: usize,
}

impl Quality {
    fn trim(&mut self, now: f64) {
        while self.rtts.front().is_some_and(|(t, _)| now - t > WINDOW_SECS) {
            self.rtts.pop_front();
        }
        while self.gaps.front().is_some_and(|(t, _)| now - t > WINDOW_SECS) {
            self.gaps.pop_front();
        }
    }

    pub fn rtt(&mut self, ms: f64, now: f64) {
        self.trim(now);
        self.rtts.push_back((now, ms));
    }

    pub fn message(&mut self, now: f64) {
        self.trim(now);
        if let Some(last) = self.last_message {
            if now > last {
                self.gaps.push_back((now, now - last));
            }
        }
        self.last_message = Some(now);
    }

    /// None until a round trip was measured in the window.
    pub fn summary(&self, now: f64) -> Option<Summary> {
        let rtts: Vec<f64> = self.rtts.iter().filter(|(t, _)| now - t <= WINDOW_SECS).map(|(_, r)| *r).collect();
        if rtts.is_empty() {
            return None;
        }
        let mut sorted = rtts.clone();
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        let rtt_med = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0 };
        let mean = rtts.iter().sum::<f64>() / n as f64;
        let jitter = rtts.iter().map(|r| (r - mean).abs()).sum::<f64>() / n as f64;
        let since_last = self.last_message.map_or(0.0, |l| (now - l).max(0.0));
        let gap_max = self.gaps.iter().filter(|(t, _)| now - t <= WINDOW_SECS).map(|(_, g)| *g).fold(since_last, f64::max);
        Some(Summary { rtt_med, jitter, rtt_max: sorted[n - 1], gap_max, samples: n })
    }
}

/// May this player host, by its numbers? Unknown numbers say nothing (`None`).
pub fn fit_to_host(s: Option<&Summary>, relayed: bool) -> Option<bool> {
    let s = s?;
    Some(!relayed && s.jitter <= HOST_JITTER_MAX_MS && s.gap_max <= HOST_GAP_MAX_SECS)
}

/// The order in which `members` (in their current join order) should take the join places, the best host first:
/// players fit to host by lowest jitter, then lowest median round trip; then everyone else in their current order.
/// Ties keep the current order. Without a single fit player measured, the current order.
pub fn host_order<T: Clone>(members: &[(T, Option<Summary>, bool)]) -> Vec<T> {
    let mut fit: Vec<(usize, Summary)> = members
        .iter()
        .enumerate()
        .filter_map(|(i, (_, s, relayed))| (fit_to_host(s.as_ref(), *relayed) == Some(true)).then(|| (i, s.expect("fit means measured"))))
        .collect();
    if fit.is_empty() {
        return members.iter().map(|(t, _, _)| t.clone()).collect();
    }
    fit.sort_by(|(i, a), (j, b)| a.jitter.total_cmp(&b.jitter).then(a.rtt_med.total_cmp(&b.rtt_med)).then(i.cmp(j)));
    let first: Vec<usize> = fit.iter().map(|(i, _)| *i).collect();
    let rest = (0..members.len()).filter(|i| !first.contains(i));
    first.iter().copied().chain(rest).map(|i| members[i].0.clone()).collect()
}

/// "rtt_med=… jitter=… rtt_max=… gap_max=…" for the log, "-" for unmeasured.
pub fn shown(s: Option<&Summary>) -> String {
    match s {
        Some(s) => format!("rtt_med={:.0} jitter={:.1} rtt_max={:.0} gap_max={:.1} samples={}", s.rtt_med, s.jitter, s.rtt_max, s.gap_max, s.samples),
        None => "rtt_med=- jitter=- rtt_max=- gap_max=- samples=0".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(rtts: &[f64], messages: &[f64], now: f64) -> Option<Summary> {
        let mut q = Quality::default();
        for (i, r) in rtts.iter().enumerate() {
            q.rtt(*r, i as f64);
        }
        for m in messages {
            q.message(*m);
        }
        q.summary(now)
    }

    #[test]
    fn summary_over_the_window() {
        let s = measured(&[40.0, 50.0, 60.0], &[0.0, 1.0, 7.0, 8.0], 8.0).unwrap();
        assert_eq!((s.rtt_med, s.rtt_max, s.samples), (50.0, 60.0, 3));
        assert!((s.jitter - 20.0 / 3.0).abs() < 1e-9);
        assert_eq!(s.gap_max, 6.0);
        // silence up to now counts
        assert_eq!(measured(&[40.0], &[0.0], 30.0).unwrap().gap_max, 30.0);
        // nothing measured: no numbers; old round trips leave the window
        assert!(measured(&[], &[0.0], 1.0).is_none());
        assert!(measured(&[40.0], &[], 100.0).is_none());
    }

    fn s(rtt_med: f64, jitter: f64, gap_max: f64) -> Option<Summary> {
        Some(Summary { rtt_med, jitter, rtt_max: rtt_med, gap_max, samples: 5 })
    }

    #[test]
    fn the_steadiest_fit_player_hosts() {
        let m = vec![("a", s(30.0, 12.0, 3.0), false), ("b", s(90.0, 2.0, 3.0), false), ("c", s(20.0, 2.0, 3.0), false)];
        assert_eq!(host_order(&m), vec!["c", "b", "a"], "lowest jitter, then lowest round trip");
    }

    #[test]
    fn relayed_unsteady_and_stalled_players_never_host() {
        let m = vec![
            ("relayed", s(10.0, 1.0, 1.0), true),
            ("jittery", s(10.0, HOST_JITTER_MAX_MS + 1.0, 1.0), false),
            ("stalled", s(10.0, 1.0, HOST_GAP_MAX_SECS + 1.0), false),
            ("ok", s(80.0, 9.0, 4.0), false),
        ];
        assert_eq!(host_order(&m), vec!["ok", "relayed", "jittery", "stalled"]);
    }

    #[test]
    fn without_measurements_the_order_stays() {
        let m = vec![("a", None, false), ("b", None, false), ("c", s(10.0, 1.0, 1.0), true)];
        assert_eq!(host_order(&m), vec!["a", "b", "c"], "no fit player measured");
        let m = vec![("a", None, false), ("b", s(50.0, 5.0, 2.0), false)];
        assert_eq!(host_order(&m), vec!["b", "a"], "an unmeasured player is not preferred over a fit one");
    }

    #[test]
    fn ties_keep_the_join_order() {
        let m = vec![("a", s(40.0, 5.0, 2.0), false), ("b", s(40.0, 5.0, 2.0), false)];
        assert_eq!(host_order(&m), vec!["a", "b"]);
    }
}
