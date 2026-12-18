// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Consent to the privacy policy across text changes: enforced, only the current text counts; not enforced, a player who
//! accepted any text is not asked again.

use std::sync::Arc;

use identity::http::{Accounts, NoSeats};
use identity::privacy::Policy;
use identity::registry::Registry;

fn accounts(policy: Policy, registry: Registry) -> Accounts {
    Accounts::new(registry, None, Arc::new(|| 1_800_000_000_000), Arc::new(NoSeats)).with_privacy(policy)
}

#[test]
fn not_enforced_a_new_text_asks_only_who_never_accepted() {
    let old = Policy::new("the policy, first text", false);
    let r = Registry::open(None, &[], 365).unwrap();
    for name in ["ana", "bia", "cris"] {
        r.register(name, 100, false).unwrap();
    }
    r.set_privacy("ana", Some(&old.version), 200).unwrap();
    r.set_privacy("cris", Some(&old.version), 200).unwrap();
    r.set_privacy("cris", None, 300).unwrap(); // withdrew

    let a = accounts(Policy::new("the policy, second text", false), r);
    assert!(a.privacy_accepted("ana"), "accepted an older text: not asked again");
    assert!(!a.privacy_accepted("bia"), "never accepted: asked");
    assert!(!a.privacy_accepted("cris"), "withdrew: asked");
    assert!(a.privacy_gate("bia").is_ok(), "not enforced: nobody is refused");
}

#[test]
fn enforced_only_the_current_text_counts() {
    let old = Policy::new("the policy, first text", true);
    let r = Registry::open(None, &[], 365).unwrap();
    r.register("ana", 100, false).unwrap();
    r.set_privacy("ana", Some(&old.version), 200).unwrap();
    let new = Policy::new("the policy, second text", true);
    let version = new.version.clone();
    let a = accounts(new, r);
    assert!(!a.privacy_accepted("ana"), "enforcing again asks everyone for the latest text");
    assert!(a.privacy_gate("ana").is_err());
    a.registry().set_privacy("ana", Some(&version), 400).unwrap();
    assert!(a.privacy_accepted("ana") && a.privacy_gate("ana").is_ok());
}
