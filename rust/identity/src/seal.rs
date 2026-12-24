// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The seal (docs/identity-provider.md "The seal"): an Ed25519 signature of what an operator approved, by a key that is on
//! no server. The launcher and the console's app know its public half and take nothing without it, so whoever gets into
//! this server can still give players no file that nobody looked at. `identity-server seal` makes the key and the seals.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::apps::valid_id;
use crate::crossplay::{is_hash, version_of, PC, SWITCH};

/// A file that a seal is about: the system or the game it is for, and which bytes it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub target: String,
    pub size: u64,
    pub sha256: String,
}

/// What is signed, the one way to write it. None for what nothing here is called: a line of it could say something else.
pub fn text(platform: &str, app: &str, version: &str, files: &[File]) -> Option<String> {
    let plain = |f: &File| is_hash(&f.sha256) && (1..=24).contains(&f.target.len()) && f.target.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if ![PC, SWITCH].contains(&platform) || !valid_id(app) || version_of(version).is_none() || files.is_empty() || !files.iter().all(plain) {
        return None;
    }
    let mut lines: Vec<String> = files.iter().map(|f| format!("{}  {}  {}\n", f.sha256, f.size, f.target)).collect();
    lines.sort();
    Some(format!("infinity seal 1\n{platform}\n{app}\n{version}\n{}", lines.concat()))
}

fn bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    B64.decode(text).ok()?.try_into().ok()
}

/// Whether `seal` is this text's, by `key` (its public half, base64url).
pub fn good(key: &str, text: &str, seal: &str) -> bool {
    let key = bytes(key).and_then(|k| VerifyingKey::from_bytes(&k).ok());
    let seal = bytes(seal).map(|s| Signature::from_bytes(&s));
    matches!((key, seal), (Some(k), Some(s)) if k.verify_strict(text.as_bytes(), &s).is_ok())
}

/// Whether version `a` comes after `b`.
pub fn newer(a: &str, b: &str) -> bool {
    matches!((version_of(a), version_of(b)), (Some(a), Some(b)) if a > b)
}

/// The SHA-256 of a file, as the lists have it.
pub fn file_hash(path: &std::path::Path) -> std::io::Result<String> {
    let mut sum = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut sum)?;
    Ok(sum.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The key itself, on its owner's computer.
pub struct Key(SigningKey);

/// What a passphrase costs whoever guesses it: 256 MB and about a second for each.
const COST: (u32, u32) = (256 * 1024, 3);
const HEAD: &str = "infinity seal key 1";

/// 32 bytes of the passphrase, which hide the key in its file.
fn pad(passphrase: &str, salt: &[u8; 16], (memory, passes): (u32, u32)) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    Params::new(memory, passes, 1, Some(32))
        .and_then(|p| Argon2::new(Algorithm::Argon2id, Version::V0x13, p).hash_password_into(passphrase.as_bytes(), salt, &mut out))
        .map_err(|e| format!("the passphrase could not be worked out: {e}"))?;
    Ok(out)
}

fn xor(a: [u8; 32], b: [u8; 32]) -> [u8; 32] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

impl Key {
    /// A new key, and the text of the file it is kept in: worth nothing without the passphrase.
    pub fn make(passphrase: &str) -> Result<(Key, String), String> {
        Self::make_at(passphrase, COST)
    }

    fn make_at(passphrase: &str, cost: (u32, u32)) -> Result<(Key, String), String> {
        let (mut seed, mut salt) = ([0u8; 32], [0u8; 16]);
        rand::rngs::OsRng.fill(&mut seed);
        rand::rngs::OsRng.fill(&mut salt);
        let key = Key(SigningKey::from_bytes(&seed));
        let kept = xor(seed, pad(passphrase, &salt, cost)?);
        let file = format!(
            "# The key that seals what this network approves (`identity-server seal`). It opens with its passphrase alone. Keep a copy in\n\
             # another place, and never put it on a server.\n\
             {HEAD}\npublic {}\ncost {} {}\nsalt {}\nkept {}\n",
            key.public(), cost.0, cost.1, B64.encode(salt), B64.encode(kept)
        );
        Ok((key, file))
    }

    pub fn open(file: &str, passphrase: &str) -> Result<Key, String> {
        let mut lines = file.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty());
        let mut word = |name: &str| lines.next().and_then(|l| l.strip_prefix(name)).map(|l| l.trim().to_string());
        let read = (|| {
            word(HEAD)?;
            let public = word("public ")?;
            let cost = word("cost ")?;
            let (memory, passes) = cost.split_once(' ')?;
            let cost = (memory.parse().ok().filter(|m| *m <= 4 * COST.0)?, passes.parse().ok().filter(|p| *p <= 100)?);
            Some((public, cost, bytes::<16>(&word("salt ")?)?, bytes::<32>(&word("kept ")?)?))
        })();
        let (public, cost, salt, kept) = read.ok_or("that file isn't a key for sealing, or it is damaged")?;
        let key = Key(SigningKey::from_bytes(&xor(kept, pad(passphrase, &salt, cost)?)));
        if key.public() != public {
            return Err("that isn't its passphrase".into());
        }
        Ok(key)
    }

    /// What `[apps] seal_key` is, and what the launcher and the console's app are built with.
    pub fn public(&self) -> String {
        B64.encode(self.0.verifying_key().as_bytes())
    }

    pub fn seal(&self, text: &str) -> String {
        B64.encode(self.0.sign(text.as_bytes()).to_bytes())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A key of no use.
    pub(crate) fn key(n: u8) -> Key {
        Key(SigningKey::from_bytes(&[n; 32]))
    }

    fn files() -> Vec<File> {
        let file = |two: &str, size: u64, target: &str| File { target: target.into(), size, sha256: two.repeat(32) };
        vec![file("11", 1000, "windows-x64"), file("0a", 2000, "linux-x64")]
    }

    /// The launcher's tests have the same seal of the same text, by the same key, made with neither program.
    #[test]
    fn the_launcher_reads_it_the_same_way() {
        let text = text(PC, "starblazer", "1.2.0", &files()).unwrap();
        assert_eq!(text, format!("infinity seal 1\npc\nstarblazer\n1.2.0\n{}  2000  linux-x64\n{}  1000  windows-x64\n", "0a".repeat(32), "11".repeat(32)));
        let (key, seal) = ("ToZRB4exjjEQv6InFciHK6BXNs_kEqNI2jwVNW_rX-A", "0zVZsxnkaMuPiOl-yvJYjIPtIas3YskmP7Hbg3d15MlFjW0dqV9_t1JRkNWY6EHaGgT2RhFBqJvuhx85da4RDQ");
        assert!(good(key, &text, seal));
        assert!(!good(key, &text.replace("1000", "1001"), seal));
        assert!(!good(key, &text, &seal.replacen('0', "1", 1)) && !good(key, &text, "") && !good("", &text, seal));
        assert!(!good(&super::tests::key(3).public(), &text, seal));
    }

    #[test]
    fn nothing_odd_is_sealed() {
        let f = files();
        let one = |change: &dyn Fn(&mut File)| {
            let mut f = files();
            change(&mut f[0]);
            f
        };
        assert!(text(SWITCH, "starblazer", "1.2.0-rc.1", &f).is_some());
        for (platform, app, version, files) in [
            ("toaster", "starblazer", "1.2.0", f.clone()),
            (PC, "star\nblazer", "1.2.0", f.clone()),
            (PC, "starblazer", "1.2.0\n", f.clone()),
            (PC, "starblazer", "1.2", f.clone()),
            (PC, "starblazer", "1.2.0", vec![]),
            (PC, "starblazer", "1.2.0", one(&|f| f.sha256 = "AB".repeat(32))),
            (PC, "starblazer", "1.2.0", one(&|f| f.target = "windows x64".into())),
            (PC, "starblazer", "1.2.0", one(&|f| f.target = String::new())),
        ] {
            assert_eq!(text(platform, app, version, &files), None, "{app} {version}");
        }
    }

    #[test]
    fn a_key_opens_with_its_passphrase_alone() {
        let (key, file) = Key::make_at("correct horse battery", (64, 1)).unwrap();
        let again = Key::open(&file.replace('\n', "\r\n"), "correct horse battery").unwrap();
        assert_eq!((again.public(), again.seal("x")), (key.public(), key.seal("x")));
        assert!(good(&key.public(), "x", &again.seal("x")));
        assert!(!file.contains(&B64.encode(key.0.to_bytes())));
        for (file, passphrase, why) in [
            (file.clone(), "correct horse batterx", "isn't its passphrase"),
            (file.replace("salt ", "sold "), "correct horse battery", "damaged"),
            (file.replace("cost 64", "cost 99999999"), "correct horse battery", "damaged"),
            (file.replace(&key.public(), &super::tests::key(3).public()), "correct horse battery", "isn't its passphrase"),
            ("hello".into(), "x", "isn't a key"),
        ] {
            let no = Key::open(&file, passphrase).err().unwrap();
            assert!(no.contains(why), "{no}");
        }
    }
}
