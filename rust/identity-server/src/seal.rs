// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! `identity-server seal`: on an operator's own computer, the seal of what they approved on the site (docs/identity-provider.md
//! "The seal"). The site is not believed here: it says what waits, and its operator says what they looked at.

use std::collections::HashMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use identity::seal::{file_hash, newer, text, File, Key};
use serde_json::Value;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub const USAGE: &str = "\
usage: identity-server seal new-key [--key FILE]
       identity-server seal --identity URL [--key FILE] [--files FOLDER]

  new-key      makes the key that seals what you approve, kept in FILE under a passphrase
  --identity   your network's Identity Provider, e.g. https://id.example.net
  --key        the key's file (default: seal.key in your own folder)
  --files      where the files are that you looked at (default: your Downloads folder)

Without new-key: shows what was approved on the site and waits for a seal, says of each file whether you have that very one,
asks about each version, and sends the seals. What it sealed is written down beside the key (seal.log), and it tells you when
a file or a version is one from before. Never run it on a server, and keep the key off every server.";

/// A version that waits, as the Identity Provider tells of it.
struct Item {
    platform: String,
    app: String,
    name: String,
    developer: String,
    version: String,
    approved: Option<u64>,
    from: String,
    files: Vec<File>,
    /// What the seal signs.
    text: String,
}

/// A stranger's text, for a terminal: nothing in it moves the cursor, or turns the line around.
fn plain(v: &Value) -> String {
    let odd = |c: &char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    v.as_str().unwrap_or_default().chars().filter(|c| !odd(c)).take(200).collect()
}

/// The versions in `GET seals`, and how many of them this program can't read.
fn waiting(answer: &Value) -> Res<(Vec<Item>, usize)> {
    let list = answer["waiting"].as_array().filter(|_| answer["format"] == 1).ok_or("that server's answer isn't a list of what waits for a seal")?;
    let read = |v: &Value| {
        let files: Vec<File> = serde_json::from_value(v["files"].clone()).ok()?;
        let (platform, app, version) = (v["platform"].as_str()?, v["app"].as_str()?, v["version"].as_str()?);
        let mut developer = plain(&v["developer"]);
        if v["verified"] == true {
            developer += ", verified";
        }
        let text = text(platform, app, version, &files)?;
        Some(Item { platform: platform.into(), app: app.into(), version: version.into(), name: plain(&v["name"]), developer, approved: v["approved"].as_u64(), from: plain(&v["from"]), files, text })
    };
    let mut items: Vec<Item> = list.iter().filter_map(read).collect();
    let odd = list.len() - items.len();
    items.sort_by_key(|i| i.approved); // an app's older version first, or the newer one would have taken its place
    Ok((items, odd))
}

/// Which of the files are in `folder`, by hash. Only those of the right size are read.
fn have(folder: &Path, items: &[Item]) -> HashMap<String, PathBuf> {
    let sizes: std::collections::HashSet<u64> = items.iter().flat_map(|i| i.files.iter().map(|f| f.size)).collect();
    let there = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
    there
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && sizes.contains(&m.len())))
        .filter_map(|p| Some((file_hash(&p).ok()?, p)))
        .collect()
}

/// What was sealed here before, a line for each file: when, its hash, and what it was sealed as.
struct Log(PathBuf);

impl Log {
    /// What its operator should know before they seal this one: a server that was broken into can offer an old file under a new
    /// name, or an old version again, and they do have those files.
    fn odd(&self, item: &Item) -> Vec<String> {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        let mut said = Vec::new();
        for l in text.lines() {
            let [_, hash, platform, app, version, target] = l.split(' ').collect::<Vec<_>>()[..] else { continue };
            let same = platform == item.platform && app == item.app;
            if item.files.iter().any(|f| f.sha256 == hash) && !(same && version == item.version) {
                said.push(format!("You sealed one of these very files before, as {app} {version} ({platform})."));
            }
            if same && newer(version, &item.version) && item.files.iter().any(|f| f.target == target) {
                said.push(format!("You sealed a newer version of it before: {version}."));
            }
        }
        said.sort();
        said.dedup();
        said
    }

    fn add(&self, item: &Item, now: u64) -> std::io::Result<()> {
        let lines: String = item.files.iter().map(|f| format!("{now} {} {} {} {} {}\n", f.sha256, item.platform, item.app, item.version, f.target)).collect();
        std::fs::OpenOptions::new().create(true).append(true).open(&self.0)?.write_all(lines.as_bytes())
    }
}

/// `path` in the user's own folder.
fn own(path: &str) -> Res<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).ok_or("this computer doesn't say where your folder is: use --key and --files")?;
    Ok(Path::new(&home).join(path))
}

fn line(question: &str) -> Res<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut said = String::new();
    if std::io::stdin().lock().read_line(&mut said)? == 0 {
        return Err("nobody answered".into());
    }
    Ok(said.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(windows)]
fn echo(on: bool) {
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE};
    // SAFETY: plain calls about this process's own console, whose mode goes to a variable of this function.
    unsafe {
        let console = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(console, &mut mode) != 0 {
            SetConsoleMode(console, if on { mode | ENABLE_ECHO_INPUT } else { mode & !ENABLE_ECHO_INPUT });
        }
    }
}

#[cfg(not(windows))]
fn echo(on: bool) {
    let _ = std::process::Command::new("stty").arg(if on { "echo" } else { "-echo" }).status();
}

/// What is typed isn't shown.
fn secret(question: &str) -> Res<String> {
    if !std::io::stdin().is_terminal() {
        return line(question);
    }
    echo(false);
    let said = line(question);
    echo(true);
    println!();
    said
}

fn new_key(file: &Path) -> Res<()> {
    if file.exists() {
        return Err(format!("{} is there already, and a key is never written over", file.display()).into());
    }
    println!("A passphrase opens the key each time you seal something. Nobody can tell you what it was.");
    let passphrase = secret("Passphrase (12 characters or more): ")?;
    if passphrase.chars().count() < 12 {
        return Err("that is too short".into());
    }
    if secret("The same again: ")? != passphrase {
        return Err("those are two different ones".into());
    }
    let (key, kept) = Key::make(&passphrase)?;
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(file)?.write_all(kept.as_bytes())?;
    println!(
        "\nThe key is in {}.\n\
         Copy that file to another place now, such as a USB stick. If it is lost, nothing can be sealed before players have a\n\
         launcher that knows a new key.\n\n\
         Its public half, for [apps] seal_key, the launcher and the console's app:\n  {}",
        file.display(),
        key.public()
    );
    Ok(())
}

fn size(bytes: u64) -> String {
    if bytes < 1_000_000 { format!("{} KB", bytes.div_ceil(1000)) } else { format!("{:.1} MB", bytes as f64 / 1e6) }
}

/// Shows one version; whether every file of it is one its operator has.
fn show(item: &Item, folder: &Path, have: &HashMap<String, PathBuf>) -> bool {
    println!("{} ({}), version {}, {}", item.name, item.app, item.version, if item.platform == "pc" { "files for the PC" } else { "a patch for the console" });
    println!("  by {}", item.developer);
    if let Some(at) = item.approved {
        println!("  approved on the site {}", identity::admin::utc(at));
    }
    println!("  {}", item.from);
    for f in &item.files {
        println!("  {}: {}, SHA-256 {}", f.target, size(f.size), f.sha256);
        match have.get(&f.sha256) {
            Some(p) => println!("    you have this very file: {}", p.display()),
            None => println!("    NOT among your files in {}", folder.display()),
        }
    }
    item.files.iter().all(|f| have.contains_key(&f.sha256))
}

pub async fn run(args: &[String]) -> Res<()> {
    let (mut identity, mut key, mut files, mut make) = (None, None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "new-key" => {
                make = true;
                continue;
            }
            "--identity" => &mut identity,
            "--key" => &mut key,
            "--files" => &mut files,
            _ => return Err(USAGE.into()),
        };
        *slot = Some(it.next().ok_or(USAGE)?.clone());
    }
    let file = key.map_or_else(|| own("seal.key"), |k| Ok(k.into()))?;
    if make {
        return new_key(&file);
    }
    let identity = identity.ok_or(USAGE)?.trim_end_matches('/').to_string();
    let here = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|h| identity.starts_with(h));
    if !config::base_url(&identity) || !(here || identity.starts_with("https://")) {
        return Err("--identity is like https://id.example.net, without a path".into());
    }
    let kept = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e} (identity-server seal new-key makes one)", file.display()))?;
    let folder = files.map_or_else(|| own("Downloads"), |f| Ok(f.into()))?;

    let seals = format!("{identity}{}/seals", identity::provider::PREFIX);
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(30)).build()?;
    let (items, odd) = waiting(&http.get(&seals).send().await?.error_for_status()?.json().await?)?;
    if odd > 0 {
        println!("{odd} of what waits can't be read by this program: is there a newer one?\n");
    }
    if items.is_empty() {
        println!("Nothing waits for your seal.");
        return Ok(());
    }
    println!("Seal only what you looked at yourself. A seal can't be taken back, though a version can be withdrawn on the site.\n");
    let have = have(&folder, &items);
    let log = Log(file.with_extension("log"));
    let mut chosen = Vec::new();
    for (n, item) in items.iter().enumerate() {
        println!("{} of {}", n + 1, items.len());
        let there = show(item, &folder, &have);
        if !there {
            println!("  Its files on the site may be others than those you looked at. Get them from its page there first, and run this again.");
        }
        let odd = log.odd(item);
        odd.iter().for_each(|o| println!("  CAREFUL: {o}"));
        let yes = if there && odd.is_empty() {
            ["y", "yes"].contains(&line("  Seal it? (y/n) ")?.trim().to_lowercase().as_str())
        } else {
            line(&format!("  To seal it all the same, write {}: ", item.app))?.trim() == item.app
        };
        println!("{}\n", if yes { "  To be sealed." } else { "  Left as it is." });
        if yes {
            chosen.push(item);
        }
    }
    if chosen.is_empty() {
        return Ok(());
    }
    let key = Key::open(&kept, &secret(&format!("Passphrase of {}: ", file.display()))?)?;
    let (mut failed, mut wrong_key) = (0, false);
    for item in chosen {
        let body = serde_json::json!({"platform": item.platform, "app": item.app, "version": item.version, "seal": key.seal(&item.text)});
        let res = http.post(&seals).json(&body).send().await;
        // The seal may have arrived though no answer came: written down too, or that file could come back later without a word.
        if res.as_ref().map_or(true, |r| r.status().is_success()) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            if let Err(e) = log.add(item, now) {
                println!("  It could not be written down in {}: {e}", log.0.display());
            }
        }
        let res = match res {
            Ok(res) => res,
            Err(e) => {
                println!("{} {} for {}: no answer ({e}). Run this again to see whether it still waits.", item.app, item.version, item.platform);
                failed += 1;
                continue;
            }
        };
        if res.status().is_success() {
            println!("{} {} for {} is sealed.", item.app, item.version, item.platform);
        } else {
            let status = res.status();
            let why: Value = res.json().await.unwrap_or_default();
            println!("{} {} for {} was not taken: {status} {}", item.app, item.version, item.platform, plain(&why["error"]["message"]));
            wrong_key |= why["error"]["code"] == "SEAL_INVALID";
            failed += 1;
        }
    }
    match failed {
        0 => Ok(()),
        _ if wrong_key => Err(format!("{failed} not sealed. Is it still approved, and is this key the network's seal_key? It is {}", key.public()).into()),
        _ => Err(format!("{failed} not sealed").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_waits_is_read_and_nothing_in_it_moves_the_terminal() {
        let file = json!({"target": "windows-x64", "size": 5, "sha256": "ab".repeat(32)});
        let item = |platform: &str, version: &str| {
            json!({"platform": platform, "app": "starblazer", "name": "Star\u{1b}[2J \u{202e}Blazer", "developer": "Dev", "verified": true, "version": version,
                   "approved": 1, "from": "https://x\r\ny", "files": [file], "new": "field"})
        };
        let (items, odd) = waiting(&json!({"format": 1, "waiting": [item("pc", "1.2.0"), item("toaster", "1.2.0"), item("pc", "1\n2"), {}]})).unwrap();
        assert_eq!((items.len(), odd), (1, 3));
        let i = &items[0];
        assert_eq!((i.name.as_str(), i.developer.as_str(), i.from.as_str()), ("Star[2J Blazer", "Dev, verified", "https://xy"));
        assert_eq!(i.text, format!("infinity seal 1\npc\nstarblazer\n1.2.0\n{}  5  windows-x64\n", "ab".repeat(32)));
        for bad in [json!({}), json!({"format": 2, "waiting": []}), json!({"format": 1})] {
            assert!(waiting(&bad).is_err());
        }
    }

    #[test]
    fn a_file_or_a_version_from_before_is_told() {
        let log = Log(std::env::temp_dir().join(format!("npln-seal-{}.log", std::process::id())));
        let _ = std::fs::remove_file(&log.0);
        let item = |app: &str, version: &str, two: &str| {
            let v = json!({"format": 1, "waiting": [{"platform": "pc", "app": app, "version": version, "files": [{"target": "linux-x64", "size": 5, "sha256": two.repeat(32)}]}]});
            waiting(&v).unwrap().0.remove(0)
        };
        let first = item("starblazer", "1.2.0", "ab");
        assert!(log.odd(&first).is_empty());
        log.add(&first, 1).unwrap();
        log.add(&item("starblazer", "1.10.0", "cd"), 2).unwrap();
        assert!(log.odd(&item("starblazer", "1.11.0", "ef")).is_empty());
        assert!(log.odd(&item("starblazer", "1.10.0", "cd")).is_empty(), "the same again, for a new key");
        assert_eq!(log.odd(&item("starblazer", "1.12.0", "ab")), ["You sealed one of these very files before, as starblazer 1.2.0 (pc)."]);
        assert_eq!(log.odd(&item("eves", "1.0.0", "cd")).len(), 1);
        assert_eq!(log.odd(&item("starblazer", "1.3.0", "ef")), ["You sealed a newer version of it before: 1.10.0."]);
        std::fs::remove_file(&log.0).unwrap();
    }

    #[test]
    fn a_file_is_known_by_its_bytes() {
        let folder = std::env::temp_dir().join(format!("npln-seal-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("right.zip"), "hello").unwrap();
        std::fs::write(folder.join("same size.zip"), "hallo").unwrap();
        std::fs::write(folder.join("other.zip"), "hello you").unwrap();
        let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let v = json!({"format": 1, "waiting": [{"platform": "pc", "app": "starblazer", "version": "1.2.0", "files": [{"target": "linux-x64", "size": 5, "sha256": hash}]}]});
        let found = have(&folder, &waiting(&v).unwrap().0);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found.get(hash).unwrap().file_name().unwrap(), "right.zip");
        assert_eq!(found.len(), 2);
    }
}
