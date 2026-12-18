// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Seated players who no longer play: a server that trusts an Identity Provider asks it every [`EVERY`] about each
//! session's identity token (the one the seat was taken with, or a heartbeat's fresher one), and ends the sessions of
//! the players it says are gone: account deleted, banned there, or no longer let play otherwise (see
//! `identity::provider`). Checking a token at the seat only once let them play on until they quit.
//!
//! - The lobby sees such a seat dead at its next roster call, and it learns the player's name with the ban list
//!   ([`crate::roster::Roster::ended_names`], never stored as a ban): it expels them and refuses the seat ticket they
//!   still hold, good for hours.
//! - They sit down again only with a new token, which the Identity Provider gives once they may play: that seat lifts
//!   the refusal, and so does the next check that finds them playing again, or the end of their last ticket.
//! - Nobody's seat ends when the Identity Provider can't be reached or has no seat check, and none when it says more
//!   than half the sessions at once are gone ([`believable`]): a fault there, not a wave of bans.

use std::sync::Arc;
use std::time::Duration;

use crate::http::AppState;
use crate::remote::{Remote, SeatsCheckError};

/// How often the Identity Provider is asked.
pub const EVERY: Duration = Duration::from_secs(30);
/// How often an Identity Provider without the seat check is asked again (it may be updated).
pub const UNSUPPORTED_EVERY: Duration = Duration::from_secs(600);
/// Tokens per call: the Identity Provider takes at most `identity::provider::MAX_SEAT_CHECK`, in a 16 KiB body.
const BATCH_TOKENS: usize = identity::provider::MAX_SEAT_CHECK;
const BATCH_BYTES: usize = 12 * 1024;

/// What one check did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Sessions asked about.
    pub asked: usize,
    /// Players whose session ended, and the Identity Provider's reason.
    pub ended: Vec<(String, String)>,
    /// Ended players the Identity Provider says play again.
    pub forgiven: Vec<String>,
    /// Gone players left seated: too many at once to believe.
    pub not_believed: usize,
}

/// Whether `gone` of `total` sessions ending at once is believable: up to 5, or up to half.
pub fn believable(gone: usize, total: usize) -> bool {
    gone <= 5 || gone * 2 <= total
}

/// Consecutive runs of at most [`BATCH_TOKENS`] tokens and [`BATCH_BYTES`] bytes.
fn batches(tokens: &[String]) -> Vec<std::ops::Range<usize>> {
    let (mut out, mut start, mut bytes) = (Vec::new(), 0, 0);
    for (i, t) in tokens.iter().enumerate() {
        if i > start && (i - start == BATCH_TOKENS || bytes + t.len() + 3 > BATCH_BYTES) {
            out.push(start..i);
            (start, bytes) = (i, 0);
        }
        bytes += t.len() + 3;
    }
    if start < tokens.len() {
        out.push(start..tokens.len());
    }
    out
}

enum Asked {
    Session(String),
    Ended(String),
}

/// Ask the Identity Provider once, and end (or lift) what it says.
pub async fn once(state: &AppState, remote: &Remote) -> Result<Outcome, SeatsCheckError> {
    let (sessions, ended) = {
        let r = state.roster().lock().unwrap();
        (r.identities(), r.ended_identities())
    };
    let mut asked: Vec<(Asked, String)> = sessions
        .into_iter()
        .map(|(sid, t)| (Asked::Session(sid), t))
        .chain(ended.into_iter().map(|(key, t)| (Asked::Ended(key), t)))
        .collect();
    // One address of this server a call.
    asked.sort_by_key(|(_, t)| remote.addressed_to(t));
    let tokens: Vec<String> = asked.iter().map(|(_, t)| t.clone()).collect();
    let (mut gone, mut known) = (vec![None; tokens.len()], vec![true; tokens.len()]);
    let mut first = 0;
    for same in tokens.chunk_by(|a, b| remote.addressed_to(a) == remote.addressed_to(b)) {
        let aud = remote.addressed_to(&same[0]);
        for range in batches(same) {
            let answer = remote.seats_check(aud, &same[range.clone()]).await?;
            for (i, reason) in answer.gone {
                gone[first + range.start + i] = Some(reason);
            }
            for i in answer.unread {
                known[first + range.start + i] = false;
            }
        }
        first += same.len();
    }
    let seated = asked.iter().filter(|(a, _)| matches!(a, Asked::Session(_))).count();
    let gone_seated = asked.iter().zip(&gone).filter(|((a, _), g)| matches!(a, Asked::Session(_)) && g.is_some()).count();
    let trust = believable(gone_seated, seated);
    let now = state.now();
    let mut out = Outcome { asked: seated, not_believed: if trust { 0 } else { gone_seated }, ..Outcome::default() };
    let mut r = state.roster().lock().unwrap();
    for (((what, token), gone), known) in asked.iter().zip(gone).zip(known) {
        match (what, gone) {
            (Asked::Session(sid), Some(reason)) if trust => {
                if let Some(name) = r.drop_if_identity(sid, token, now) {
                    out.ended.push((name, reason));
                }
            }
            (Asked::Ended(key), None) if known => {
                if let Some(name) = r.forgive(key, token) {
                    out.forgiven.push(name);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Check every [`EVERY`] while the server runs.
pub fn spawn(state: AppState, remote: Arc<Remote>) {
    tokio::spawn(async move {
        let (mut failing, mut unsupported) = (false, false);
        loop {
            tokio::time::sleep(if unsupported { UNSUPPORTED_EVERY } else { EVERY }).await;
            match once(&state, &remote).await {
                Ok(o) => {
                    if failing || unsupported {
                        println!("seat check: {} answers again", remote.url());
                    }
                    (failing, unsupported) = (false, false);
                    for (name, reason) in &o.ended {
                        println!("seat check: {name} no longer plays ({reason} at the Identity Provider): seat ended, refused at the lobby");
                    }
                    for name in &o.forgiven {
                        println!("seat check: {name} plays again (no longer refused at the lobby)");
                    }
                    if o.not_believed > 0 {
                        eprintln!("seat check: the Identity Provider says {} of {} seated players no longer play; not believed, nobody's seat ended", o.not_believed, o.asked);
                    }
                }
                Err(SeatsCheckError::Unsupported) => {
                    if !unsupported {
                        eprintln!("seat check: {} has no seat check (older); seated players are not checked again", remote.url());
                    }
                    unsupported = true;
                }
                Err(SeatsCheckError::Failed(e)) => {
                    if !failing {
                        eprintln!("seat check: {e}; nobody's seat ends until it answers");
                    }
                    failing = true;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_or_up_to_half_is_believed() {
        assert!(believable(0, 0) && believable(5, 5) && believable(10, 20));
        assert!(!believable(6, 10) && !believable(11, 20));
    }

    #[test]
    fn batches_keep_to_the_count_and_the_size() {
        let small: Vec<String> = (0..70).map(|_| "t".repeat(300)).collect();
        assert_eq!(batches(&small), vec![0..32, 32..64, 64..70]);
        let big: Vec<String> = (0..5).map(|_| "t".repeat(5000)).collect();
        assert_eq!(batches(&big), vec![0..2, 2..4, 4..5]);
        assert!(batches(&[]).is_empty());
    }
}
