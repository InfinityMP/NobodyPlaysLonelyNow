// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The tickets between the sign-in stream and the secure one.
//!
//! Signing in answers a ticket only the player can open (with the source key sent beside it). Inside are a session key
//! and a second ticket only this server can open, which the player shows when it connects to the secure stream. The
//! ciphers are the protocol's own (RC4, HMAC-MD5); what keeps them from prying eyes is the TLS around them.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};

use crate::stream::{Malformed, Reader, Result, Writer};
use crate::types::DateTime;

pub type Key = [u8; 16];
const SESSION_KEY: usize = 32;
const MAC: usize = 16;
/// Seconds a ticket is good for.
const LIFETIME: u64 = 120;

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn md5(parts: &[&[u8]]) -> Key {
    let mut h = Md5::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

pub fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> Hmac<Md5> {
    let mut m = <Hmac<Md5> as Mac>::new_from_slice(key).expect("HMAC takes a key of any size");
    for p in parts {
        m.update(p);
    }
    m
}

fn rc4(key: &[u8], data: &mut [u8]) {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j.into());
    }
    let (mut i, mut j) = (0u8, 0u8);
    for b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(i.into(), j.into());
        *b ^= s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
    }
}

pub fn seal(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    rc4(key, &mut out);
    let mac = hmac_md5(key, &[&out]).finalize().into_bytes();
    out.extend_from_slice(&mac);
    out
}

pub fn open(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let (body, mac) = data.split_at_checked(data.len().wrapping_sub(MAC)).ok_or(Malformed)?;
    hmac_md5(key, &[body]).verify_slice(mac).map_err(|_| Malformed)?;
    let mut out = body.to_vec();
    rc4(key, &mut out);
    Ok(out)
}

/// The ticket that lets `pid` connect to `target`, this server's secure stream, sealed with `source_key`.
pub fn issue(secret: &Key, source_key: &[u8], pid: u64, target: u64) -> Vec<u8> {
    issue_at(secret, source_key, pid, target, unix_now())
}

fn issue_at(secret: &Key, source_key: &[u8], pid: u64, target: u64, now: u64) -> Vec<u8> {
    let session_key: [u8; SESSION_KEY] = rand::random();
    let mut inner = Writer::new();
    inner.u64(DateTime::from_unix(now).0);
    inner.u64(pid);
    inner.bytes(&session_key);
    let salt: Key = rand::random();
    let mut internal = Writer::new();
    internal.buffer(&salt);
    internal.buffer(&seal(&md5(&[secret, &salt]), &inner.finish()));
    let mut w = Writer::new();
    w.bytes(&session_key);
    w.u64(target);
    w.buffer(&internal.finish());
    seal(source_key, &w.finish())
}

/// Checks what a player sends to connect to the secure stream: its pid, and the answer that proves this server could
/// open the ticket.
pub fn accept(secret: &Key, request: &[u8]) -> Result<(u64, Vec<u8>)> {
    let mut r = Reader::new(request);
    let mut internal = Reader::new(r.buffer()?);
    let proof = r.buffer()?;

    let salt = internal.buffer()?;
    let inner = open(&md5(&[secret, salt]), internal.buffer()?)?;
    let mut inner = Reader::new(&inner);
    // Packed dates order as their times do.
    let (issued, pid) = (inner.u64()?, inner.u64()?);
    if issued < DateTime::from_unix(unix_now().saturating_sub(LIFETIME)).0 {
        return Err(Malformed);
    }
    let proof = open(inner.bytes(SESSION_KEY)?, proof)?;
    let mut proof = Reader::new(&proof);
    if proof.u64()? != pid {
        return Err(Malformed);
    }
    proof.u32()?; // the player's connection id
    let check = proof.u32()?;
    let mut answer = Writer::new();
    answer.u32(4);
    answer.u32(check.wrapping_add(1));
    Ok((pid, answer.finish()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const SECRET: Key = [7; 16];

    /// What a game does with the ticket.
    pub(crate) fn connect(ticket: &[u8], source_key: &[u8], pid: u64, check: u32) -> Vec<u8> {
        let plain = open(source_key, ticket).unwrap();
        let mut r = Reader::new(&plain);
        let session_key = r.bytes(SESSION_KEY).unwrap();
        assert_eq!(r.u64().unwrap(), 2);
        let mut proof = Writer::new();
        proof.u64(pid);
        proof.u32(1);
        proof.u32(check);
        let mut w = Writer::new();
        w.buffer(r.buffer().unwrap());
        w.buffer(&seal(session_key, &proof.finish()));
        w.finish()
    }

    #[test]
    fn rc4_known_answer() {
        let mut data = *b"Plaintext";
        rc4(b"Key", &mut data);
        assert_eq!(data, [0xbb, 0xf3, 0x16, 0xe8, 0xd9, 0x40, 0xaf, 0x0a, 0xd3]);
    }

    #[test]
    fn a_ticket_connects_its_player_only() {
        let ticket = issue(&SECRET, b"source", 42, 2);
        let (pid, answer) = accept(&SECRET, &connect(&ticket, b"source", 42, u32::MAX)).unwrap();
        assert_eq!((pid, answer), (42, vec![4, 0, 0, 0, 0, 0, 0, 0]));
        assert!(accept(&SECRET, &connect(&ticket, b"source", 43, 1)).is_err());
        assert!(accept(&[8; 16], &connect(&ticket, b"source", 42, 1)).is_err());
        assert!(open(b"other", &ticket).is_err());
        assert!(accept(&SECRET, &[]).is_err());
        assert!(open(b"k", &[0; 5]).is_err());
    }

    #[test]
    fn an_old_ticket_is_refused() {
        let ticket = issue_at(&SECRET, b"source", 42, 2, unix_now() - LIFETIME - 5);
        assert!(accept(&SECRET, &connect(&ticket, b"source", 42, 1)).is_err());
    }
}
