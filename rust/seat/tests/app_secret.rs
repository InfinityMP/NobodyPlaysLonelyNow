// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! A game that is listed under another id than its short one: its app's secret may name either, and no other.

use base64::Engine;
use product::Product;

#[test]
fn a_secret_of_either_id_of_the_game_is_taken() {
    product::install(Product { id: "examplemp", game: "examplerecompmp", ..Product::DEFAULT });
    let dir = std::env::temp_dir().join(format!("npln-app-secret-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7; 32]);
    let open = |n: usize, text: String| {
        let key_file = dir.join(format!("{n}.key"));
        std::fs::write(&key_file, text).unwrap();
        let s = seat::announce::Settings {
            beholder: "http://127.0.0.1:9".into(),
            endpoint: "https://play.example.net".into(),
            name: "Example".into(),
            region: String::new(),
            capacity: 5,
            identity: None,
            key_file,
        };
        s.open().map(drop)
    };
    for (n, app) in ["examplemp", "examplerecompmp"].into_iter().enumerate() {
        open(n, format!("secret_{app}_{seed}\n")).unwrap();
    }
    for (n, app) in ["example", "examplemp2", "other"].into_iter().enumerate() {
        let why = open(10 + n, format!("secret_{app}_{seed}")).unwrap_err();
        assert!(why.contains(app) && !why.contains(&seed), "{why}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}