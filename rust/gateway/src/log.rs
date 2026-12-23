// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! Gateway events through `tracing` (target "gateway"), next to the Core's.

pub fn line(msg: impl AsRef<str>) {
    tracing::info!(target: "gateway", "{}", msg.as_ref());
}
