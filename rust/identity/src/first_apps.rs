// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `[apps] first_apps`: the games a network has already when it turns `[apps]` on, entered from a file at start, for one
//! developer. By the operators' hand, so already approved if the file says so.

use std::path::Path;
use std::sync::atomic::Ordering;

use config::{FirstApp, FirstApps};

use crate::apps::{Act, Actor, App, Apps, Author, Done, Fields, Refused, Role};
use crate::db::Transaction;
use crate::registry::Registry;

/// Enters them as the Identity Provider starts. A mistake in the file keeps nobody from playing: it is logged, and until it is
/// mended only an operator makes an app, so that nobody takes the id of a game that isn't in yet.
pub fn at_start(r: &Registry, apps: &Apps, file: &Path, now: u64) {
    match FirstApps::load(file).map_err(|e| e.to_string()).and_then(|f| enter(r, &f, now)) {
        Ok(lines) => lines.iter().for_each(|l| println!("apps: {l}")),
        Err(e) => {
            eprintln!("identity: [apps] first_apps {}: {e}. Only an operator makes an app until this is mended", file.display());
            apps.incomplete.store(true, Ordering::Relaxed);
        }
    }
}

/// Enters those whose id isn't taken, all of them or none: a line about each, and about each taken one that isn't as the file
/// has it.
pub fn enter(r: &Registry, file: &FirstApps, now: u64) -> Result<Vec<String>, String> {
    let (mut lines, mut new) = (Vec::new(), Vec::new());
    for a in &file.app {
        match r.app(&a.id).map_err(|e| format!("{}: {}", a.id, e.message))? {
            Some(there) => lines.extend(another(a, &there, &file.owner)),
            None => {
                let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: reading {}: {e}; none was entered", a.id, p.display()));
                new.push((a, a.image.as_deref().map(read).transpose()?));
            }
        }
    }
    if new.is_empty() {
        return Ok(lines);
    }
    let discord = r.discord_of(&file.owner).ok_or_else(|| format!("{} is no gamertag tied to a Discord account", file.owner))?;
    let by = Actor { uid: r.uid(&file.owner).unwrap_or_default(), discord, role: Role::Operator };
    let entered = r.apps_tx(|tx| {
        let mut entered = Vec::new();
        for (a, image) in &new {
            let key = one(tx, a, image.as_deref(), &by, now).map_err(|e| Refused { message: format!("{}: {}; none was entered", a.id, e.message), ..e })?;
            entered.push(format!("{} ({}) entered for {}, {}: {key}", a.id, a.name, file.owner, if a.approved { "public" } else { "in test" }));
        }
        Ok(entered)
    });
    lines.extend(entered.map_err(|e| e.message)?);
    Ok(lines)
}

/// What is wrong with the app that has this id, if it may not be the file's. What its developer changes on the site is theirs.
fn another(a: &FirstApp, there: &App, owner: &str) -> Option<String> {
    let whose = there.developer.as_deref().unwrap_or("nobody");
    if !whose.eq_ignore_ascii_case(owner) {
        return Some(format!("LOOK: {} is there already, and it is {whose}'s, not {owner}'s: {}, {}", a.id, there.name, there.state()));
    }
    (a.approved && there.public.is_none()).then(|| format!("LOOK: {} is there already, but it was never approved", a.id))
}

/// Its app key.
fn one(tx: &Transaction, a: &FirstApp, image: Option<&[u8]>, by: &Actor, now: u64) -> Done<String> {
    let fields = Fields {
        name: Some(a.name.clone()),
        description: Some(a.description.clone()),
        contact: Some(a.contact.clone()),
        rooms: Some(a.rooms),
        servers: Some(a.servers.clone()),
        game_source: Some(a.game_source.clone()),
        server_source: Some(a.server_source.clone()),
        records: Some(a.records.clone()),
        form: Some(a.form.clone()),
        steamgriddb: Some(a.steamgriddb),
        authors: Some(a.authors.iter().map(|by| Author { name: by.name.clone(), link: by.link.clone() }).collect()),
    };
    let (_, key) = Registry::make_app_in(tx, &a.id, &a.kind, &fields, by, usize::MAX, now)?;
    if let Some(bytes) = image {
        Registry::set_app_image_in(tx, &a.id, bytes, by, now)?;
    }
    for s in &a.server {
        // Without a key a new secret one would be made, and nobody would see it.
        let key = Some(s.public_key.trim()).filter(|k| !k.is_empty()).unwrap_or("none");
        Registry::add_app_server_in(tx, &a.id, &s.name, &s.address, Some(key), by, now)?;
    }
    if a.approved {
        Registry::act_on_app_in(tx, &a.id, Act::Approve, "", by, None, now)?;
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "175928847299117063";
    /// Of RFC 8032's first example.
    const KEY: &str = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";

    /// A file and its picture, in a folder of their own while this lasts.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str, text: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("npln-first-apps-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("star.png"), crate::apps::tests::png(256)).unwrap();
            std::fs::write(dir.join("apps.toml"), text).unwrap();
            Self(dir)
        }

        fn enter(&self, r: &Registry, now: u64) -> Result<Vec<String>, String> {
            enter(r, &FirstApps::load(self.0.join("apps.toml")).unwrap(), now)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn game(id: &str, name: &str, more: &str) -> String {
        format!(
            "[[app]]\nid = \"{id}\"\nname = \"{name}\"\ndescription = \"Races.\"\ncontact = \"dev@example.net\"\nimage = \"star.png\"
             game_source = \"https://git.example.net/{id}\"\nserver_source = \"https://git.example.net/{id}\"\nsteamgriddb = 1234\napproved = true\n{more}\n"
        )
    }

    #[test]
    fn the_games_there_are_already_are_entered_once() {
        let r = Registry::open(None, &[], 0).unwrap();
        let servers = format!("servers = \"anyone\"\nform = \"recomp\"\nauthors = [{{ name = \"Ann\", link = \"https://ann.example\" }}]\n[[app.server]]\nname = \"Europe\"\naddress = \"https://eu.example.net\"\npublic_key = \"{KEY}\"");
        let text = format!("owner = \"Dev\"\n{}{}", game("starblazer", "Star Blazer", &servers), game("roomy", "Roomy", "rooms = true"));
        let both = Folder::new("once", &text);
        assert!(both.enter(&r, 10).unwrap_err().contains("no gamertag tied"));
        assert!(r.app("starblazer").unwrap().is_none());

        r.register_discord("Dev", DEV, 5).unwrap();
        let lines = both.enter(&r, 10).unwrap();
        assert!(lines.len() == 2 && lines[0].starts_with("starblazer (Star Blazer) entered for Dev, public: app_starblazer_"), "{lines:?}");
        let app = r.app("starblazer").unwrap().unwrap();
        assert_eq!((app.state(), app.developer.as_deref(), app.seen_image == app.image, app.changed <= app.looked), ("public", Some("Dev"), true, true));
        assert_eq!(r.app_servers("starblazer").unwrap()[0].public_key, KEY);
        assert!(r.app("roomy").unwrap().unwrap().rooms);
        assert_eq!((app.seen.form.as_str(), app.seen.steamgriddb, app.seen.authors[0].name.as_str()), ("recomp", 1234, "Ann"));

        // Again, after somebody changed one on the site: it stays as they left it.
        let dev = Actor { uid: r.uid("Dev").unwrap(), discord: DEV.into(), role: Role::Developer };
        r.change_app("starblazer", &Fields { description: Some("Fast races.".into()), ..Fields::default() }, &dev, 20).unwrap();
        assert!(both.enter(&r, 30).unwrap().is_empty());
        assert_eq!(r.app("starblazer").unwrap().unwrap().description, "Fast races.");
    }

    #[test]
    fn a_mistake_anywhere_enters_nothing() {
        let r = Registry::open(None, &[], 0).unwrap();
        r.register_discord("Dev", DEV, 5).unwrap();
        let no_key = "servers = \"listed\"\n[[app.server]]\nname = \"Europe\"\naddress = \"https://eu.example.net\"\npublic_key = \"\"";
        for (i, (bad, why)) in [
            (game("second", "Star Blazer", ""), "second: there is"),
            (game("second", "Second", no_key), "public key"),
            (game("second", "Second", "records = \"scores\""), "a records server"),
            (game("second", "Second", "").replace("star.png", "none.png"), "none.png"),
            (game("second", "Second", "").replace("Races.", ""), "needs a description"),
            (game("second", "Second", "").replace("1234", "0"), "SteamGridDB"),
        ]
        .into_iter()
        .enumerate()
        {
            let e = Folder::new(&format!("bad{i}"), &format!("owner = \"Dev\"\n{}{bad}", game("starblazer", "Star Blazer", ""))).enter(&r, 10).unwrap_err();
            assert!(e.contains(why) && e.ends_with("none was entered"), "{e}");
            assert!(r.app("starblazer").unwrap().is_none());
        }
        let apps = Apps::default();
        at_start(&r, &apps, Path::new("no such file.toml"), 10);
        assert!(apps.incomplete.load(Ordering::Relaxed));
    }

    #[test]
    fn an_id_somebody_else_has_is_told() {
        let r = Registry::open(None, &[], 0).unwrap();
        for (name, id) in [("Dev", DEV), ("Eve", "175928847299117064")] {
            r.register_discord(name, id, 5).unwrap();
        }
        let make = |name: &str, id: &str| {
            let by = Actor { uid: r.uid(name).unwrap(), discord: r.discord_of(name).unwrap(), role: Role::Developer };
            r.make_app(id, "game", &Fields { name: Some(id.into()), contact: Some("dev@example.net".into()), ..Fields::default() }, &by, 9, 6).unwrap();
        };
        make("Eve", "starblazer");
        make("Dev", "roomy");
        let all = format!("owner = \"dev\"\n{}{}{}", game("starblazer", "Star Blazer", ""), game("roomy", "Roomy", ""), game("third", "Third", ""));
        let lines = Folder::new("taken", &all).enter(&r, 10).unwrap();
        assert!(lines.len() == 3 && lines[0].contains("it is Eve's, not dev's") && lines[1].contains("roomy") && lines[1].contains("never approved"), "{lines:?}");
        assert!(lines[2].starts_with("third (Third) entered"), "{lines:?}");
    }
}
