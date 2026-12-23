// SPDX-License-Identifier: MIT
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the MIT license (rust/identity-token/LICENSE), unlike the rest of NobodyPlaysLonelyNow.
//! Identity tokens: an Identity Provider's word that a player signed in, addressed to one game server.
//!
//!   nplnid1.<payload>.<sig>
//!
//! `payload` is base64url (no padding) of compact JSON [`Claims`]; `sig` is base64url (no padding) of the Ed25519
//! signature over the ASCII bytes `nplnid1.<payload>`. The prefix is the same for every product: one Identity
//! Provider serves every game of a network.
//!
//! `aud` is the public seat endpoint of the one server the token is for. A game server takes only tokens addressed to
//! itself, so no server can replay a player's token at another. A server checks tokens with the Identity Provider's
//! public keys (`GET /identity/v1/keys`) and never needs to call it while a player takes a seat.
//!
//! This crate does no I/O: fetching the keys, and asking again whether seated players still play
//! (`POST /identity/v1/seats/check`), are the server's (`seat::remote` and `seat::recheck` do both).

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier as _, VerifyingKey};
use serde::{Deserialize, Serialize};

/// What every identity token starts with, before its first dot.
pub const PREFIX: &str = "nplnid1";
/// Longest token a server must accept.
pub const MAX_LEN: usize = 1024;
/// How long a token lasts unless the Identity Provider's config says otherwise.
pub const DEFAULT_TTL_SECS: u64 = 600;
/// How far a server's clock may be ahead of or behind the Identity Provider's.
pub const SKEW_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub v: u32,
    /// The Identity Provider's public URL.
    pub iss: String,
    pub kid: String,
    /// The profile's name key (lower case): the same player whatever the name's spelling.
    pub sub: String,
    /// The account id: the same for the profile's whole life, never another's, while a name can be freed and
    /// registered by someone else. What a server keeps for a player, it keeps under (`iss`, `uid`). `None`: from an
    /// Identity Provider older than account ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The name as the player registered it.
    pub name: String,
    /// The public seat endpoint of the server the token is for.
    pub aud: String,
    /// The game it is for, by the id the Identity Provider keeps it under. A server takes only its own game's
    /// ([`Claims::for_game`]), so a key that plays one game takes no seat in another. `None`: the player's software did
    /// not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
    /// The app the player signed in to with its app key, when it asked for this token: whoever answers it tells nobody's
    /// Discord id. `None`: the player's own launcher, or a game from before apps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub iat: u64,
    pub exp: u64,
}

impl Claims {
    /// These claims at a server of the game with one of these ids: [`TokenError::WrongGame`] when the token is for
    /// another game. One that names no game is good for any.
    pub fn for_game(self, ids: &[&str]) -> Result<Claims, TokenError> {
        match &self.game {
            Some(g) if !ids.contains(&g.as_str()) => Err(TokenError::WrongGame),
            _ => Ok(self),
        }
    }
}

/// Who a token is for, and where: what [`Issuer::issue`] signs.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    /// The profile's name key.
    pub sub: &'a str,
    /// The account id.
    pub uid: &'a str,
    pub name: &'a str,
    /// The server's public seat endpoint.
    pub aud: &'a str,
    pub game: Option<&'a str>,
    /// The app that asks for it ([`Claims::app`]).
    pub app: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    TooLong,
    Malformed,
    /// Signed by a key this verifier doesn't know: fetch the Identity Provider's keys again.
    UnknownKey,
    BadSignature,
    WrongIssuer,
    WrongAudience,
    WrongGame,
    Expired,
    WrongVersion,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TokenError::TooLong => "identity token too long",
            TokenError::Malformed => "malformed identity token",
            TokenError::UnknownKey => "identity token signed by an unknown key",
            TokenError::BadSignature => "bad identity token signature",
            TokenError::WrongIssuer => "identity token from another Identity Provider",
            TokenError::WrongAudience => "identity token for another server",
            TokenError::WrongGame => "identity token for another game",
            TokenError::Expired => "identity token expired",
            TokenError::WrongVersion => "unsupported identity token version",
        })
    }
}
impl std::error::Error for TokenError {}

/// Whether `aud` can name a server: `http(s)://host[:port]`, no path, query or user info, at most 200 characters.
/// Private and loopback addresses are allowed: a LAN server is a server too.
pub fn valid_audience(aud: &str) -> bool {
    let Some(rest) = aud.strip_prefix("https://").or_else(|| aud.strip_prefix("http://")) else { return false };
    aud.len() <= 200
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
        && !rest.starts_with(':')
}

/// An Ed25519 public key in base64url.
fn public_key(b64: &str) -> Result<VerifyingKey, TokenError> {
    let b: [u8; 32] = B64.decode(b64.trim()).ok().and_then(|b| b.try_into().ok()).ok_or(TokenError::Malformed)?;
    VerifyingKey::from_bytes(&b).map_err(|_| TokenError::Malformed)
}

/// The Identity Provider's signing key, its id and its public URL.
pub struct Issuer {
    iss: String,
    kid: String,
    key: SigningKey,
    ttl_secs: u64,
    /// Its earlier public URLs: tokens it signed under them still read as its own (`[identity] also_issuer`).
    also: Vec<String>,
    /// Its other keys, by id: the one it will sign with next, or the one it signed with before.
    others: Vec<(String, VerifyingKey)>,
}

impl Issuer {
    pub fn new(iss: impl Into<String>, kid: impl Into<String>, key: SigningKey, ttl_secs: u64) -> Self {
        Self { iss: iss.into(), kid: kid.into(), key, ttl_secs, also: Vec::new(), others: Vec::new() }
    }

    /// From the 32-byte seed encoded as base64url (`server keygen`).
    pub fn from_seed_b64(iss: impl Into<String>, kid: impl Into<String>, seed: &str, ttl_secs: u64) -> Result<Self, TokenError> {
        let seed: [u8; 32] = B64.decode(seed.trim()).ok().and_then(|b| b.try_into().ok()).ok_or(TokenError::Malformed)?;
        Ok(Self::new(iss, kid, SigningKey::from_bytes(&seed), ttl_secs))
    }

    pub fn iss(&self) -> &str {
        &self.iss
    }

    /// Read tokens it signed under these earlier public URLs as its own too: after it moved, a seated player's token
    /// still names the old one. It signs only as `iss`.
    pub fn also_issuers(mut self, also: &[String]) -> Self {
        self.also = also.iter().filter(|a| **a != self.iss).cloned().collect();
        self
    }

    /// Its public URLs, the one it signs as first.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.iss).chain(&self.also).map(String::as_str)
    }

    /// Whether it has another public URL than the one it signs as.
    pub fn has_other_names(&self) -> bool {
        !self.also.is_empty()
    }

    /// Publish this key too (base64url Ed25519 public key), and read tokens it signed as its own. That is how a signing
    /// key is replaced with nobody signed out: publish the next one, give the servers time to fetch it, sign with it
    /// while the old one stays published, then drop the old one.
    pub fn also_key(mut self, kid: &str, key_b64: &str) -> Result<Self, TokenError> {
        if kid.is_empty() || kid == self.kid || self.others.iter().any(|(k, _)| k == kid) {
            return Err(TokenError::Malformed);
        }
        self.others.push((kid.into(), public_key(key_b64)?));
        Ok(self)
    }

    /// Every key it publishes, as (id, base64url public key): the one it signs with first.
    pub fn public_keys(&self) -> Vec<(&str, String)> {
        let others = self.others.iter().map(|(kid, key)| (kid.as_str(), B64.encode(key.as_bytes())));
        std::iter::once((self.kid.as_str(), self.public_key_b64())).chain(others).collect()
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    pub fn ttl_secs(&self) -> u64 {
        self.ttl_secs
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(self.key.verifying_key().as_bytes())
    }

    /// Which of its names a request reached it by: the one of its URLs (`iss`, then its others) whose host is `host`
    /// (the request's Host header, port and case aside); `iss` when none is. An Identity Provider that moved answers
    /// on its old name as before (the issuer in its keys, its status and the tokens it signs there), so a server or a
    /// launcher that knows only the old name never sees the new one; on the new name it is the new one.
    pub fn name_for_host(&self, host: Option<&str>) -> &str {
        let bare = |h: &str| h.trim().trim_end_matches('.').rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map_or(h.trim(), |(h, _)| h).to_ascii_lowercase();
        let Some(host) = host.map(bare).filter(|h| !h.is_empty()) else { return &self.iss };
        let of = |url: &str| bare(url.split_once("://").map_or(url, |(_, r)| r));
        std::iter::once(&self.iss).chain(&self.also).find(|u| of(u) == host).unwrap_or(&self.iss)
    }

    /// A token for the profile `name` (its key `sub`, its account id `uid`), addressed to the server `aud`. `now` in seconds.
    pub fn sign(&self, sub: &str, uid: &str, name: &str, aud: &str, now: u64) -> String {
        self.sign_as(&self.iss.clone(), sub, uid, name, aud, now)
    }

    /// The same, naming `iss` as its issuer: one of its own names (`name_for_host`).
    pub fn sign_as(&self, iss: &str, sub: &str, uid: &str, name: &str, aud: &str, now: u64) -> String {
        self.issue(iss, &Subject { sub, uid, name, aud, game: None, app: None }, now)
    }

    /// A token for `who`, naming `iss` (one of its own names) as its issuer. `now` in seconds.
    pub fn issue(&self, iss: &str, who: &Subject, now: u64) -> String {
        let iss = if iss == self.iss || self.also.iter().any(|a| a == iss) { iss } else { &self.iss };
        let claims = Claims {
            v: 1,
            iss: iss.to_string(),
            kid: self.kid.clone(),
            sub: who.sub.into(),
            uid: Some(who.uid.into()),
            name: who.name.into(),
            aud: who.aud.into(),
            game: who.game.map(Into::into),
            app: who.app.map(Into::into),
            iat: now,
            exp: now + self.ttl_secs,
        };
        let payload = B64.encode(serde_json::to_vec(&claims).expect("claims serialize"));
        let input = format!("{PREFIX}.{payload}");
        let sig = self.key.sign(input.as_bytes());
        format!("{input}.{}", B64.encode(sig.to_bytes()))
    }
    /// A verifier that knows this issuer's keys.
    pub fn verifier(&self) -> Verifier {
        let mut v = Verifier::new(&self.iss).also_issuers(&self.also);
        v.keys.push((self.kid.clone(), self.key.verifying_key()));
        v.keys.extend(self.others.iter().cloned());
        v
    }
}

/// An Identity Provider's public keys, as a game server keeps them.
#[derive(Clone, Debug)]
pub struct Verifier {
    iss: String,
    /// The same Identity Provider's other public URLs: tokens naming one of them are its own too.
    also: Vec<String>,
    keys: Vec<(String, VerifyingKey)>,
}

impl Verifier {
    pub fn new(iss: impl Into<String>) -> Self {
        Self { iss: iss.into(), also: vec![], keys: vec![] }
    }

    /// Take tokens naming these other URLs of the same Identity Provider (the one it had before it moved, or the one
    /// it moves to) as their issuer too. The keys are the same: only the name differs.
    pub fn also_issuers(mut self, also: &[String]) -> Self {
        self.also = also.iter().filter(|a| **a != self.iss).cloned().collect();
        self
    }

    pub fn iss(&self) -> &str {
        &self.iss
    }

    /// Whether `iss` names this Identity Provider: its URL or one of its others.
    pub fn is_issuer(&self, iss: &str) -> bool {
        iss == self.iss || self.also.iter().any(|a| a == iss)
    }

    /// Trust `key_b64` (base64url Ed25519 public key) under `kid`.
    pub fn add(&mut self, kid: &str, key_b64: &str) -> Result<(), TokenError> {
        let key = public_key(key_b64)?;
        self.keys.retain(|(k, _)| k != kid);
        self.keys.push((kid.into(), key));
        Ok(())
    }

    /// The claims of `token`, signed by a known key of this Identity Provider, not expired (`now` in seconds), and
    /// addressed to `aud` (`None`: to any server; the Identity Provider itself reads its tokens so).
    pub fn verify(&self, token: &str, aud: Option<&str>, now: u64) -> Result<Claims, TokenError> {
        let claims = self.verify_signed(token, aud)?;
        if now > claims.exp + SKEW_SECS || claims.iat > now + SKEW_SECS {
            return Err(TokenError::Expired);
        }
        Ok(claims)
    }

    /// The claims of `token`, signed by a known key of this Identity Provider and addressed to `aud`, however old:
    /// proof that the player gave it to that server once (the Identity Provider asks no more when a server checks
    /// whether its seated players still play, `identity::provider`).
    pub fn verify_signed(&self, token: &str, aud: Option<&str>) -> Result<Claims, TokenError> {
        if token.len() > MAX_LEN {
            return Err(TokenError::TooLong);
        }
        let mut parts = token.split('.');
        let (Some(prefix), Some(payload), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(TokenError::Malformed);
        };
        if prefix != PREFIX {
            return Err(TokenError::Malformed);
        }
        let claims: Claims = B64
            .decode(payload)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or(TokenError::Malformed)?;
        if claims.v != 1 {
            return Err(TokenError::WrongVersion);
        }
        let key = self.keys.iter().find(|(k, _)| *k == claims.kid).map(|(_, key)| key).ok_or(TokenError::UnknownKey)?;
        let sig: [u8; 64] = B64.decode(sig).ok().and_then(|b| b.try_into().ok()).ok_or(TokenError::Malformed)?;
        key.verify(format!("{prefix}.{payload}").as_bytes(), &Signature::from_bytes(&sig))
            .map_err(|_| TokenError::BadSignature)?;
        if !self.is_issuer(&claims.iss) {
            return Err(TokenError::WrongIssuer);
        }
        if aud.is_some_and(|a| a != claims.aud) {
            return Err(TokenError::WrongAudience);
        }
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISS: &str = "https://id.example.net";
    const AUD: &str = "https://play.example.net:8000";

    fn issuer(seed: u8) -> Issuer {
        Issuer::new(ISS, "id1", SigningKey::from_bytes(&[seed; 32]), 600)
    }

    #[test]
    fn a_token_is_good_only_at_its_server_while_fresh() {
        let i = issuer(1);
        let t = i.sign("ana", "u1", "Ana", AUD, 1000);
        assert!(t.starts_with("nplnid1.") && t.len() < MAX_LEN);
        let v = i.verifier();
        let c = v.verify(&t, Some(AUD), 1000).unwrap();
        assert_eq!((c.sub.as_str(), c.uid.as_deref(), c.name.as_str(), c.exp), ("ana", Some("u1"), "Ana", 1600));
        assert_eq!(v.verify(&t, None, 1600 + SKEW_SECS).unwrap().aud, AUD);
        assert_eq!(v.verify(&t, Some("https://play.example.net:8001"), 1000), Err(TokenError::WrongAudience));
        assert_eq!(v.verify(&t, Some(AUD), 1601 + SKEW_SECS), Err(TokenError::Expired));
        assert_eq!(v.verify(&t, Some(AUD), 1000 - SKEW_SECS - 1), Err(TokenError::Expired));
    }

    #[test]
    fn an_old_token_still_proves_whose_it_is_but_only_for_its_server() {
        let (i, other) = (issuer(1), issuer(2));
        let v = i.verifier();
        let old = i.sign("ana", "u1", "Ana", AUD, 1000);
        assert_eq!(v.verify(&old, Some(AUD), 1_000_000), Err(TokenError::Expired));
        assert_eq!(v.verify_signed(&old, Some(AUD)).unwrap().uid.as_deref(), Some("u1"));
        assert_eq!(v.verify_signed(&old, Some("https://play.example.net:8001")), Err(TokenError::WrongAudience));
        assert_eq!(v.verify_signed(&other.sign("ana", "u1", "Ana", AUD, 1000), Some(AUD)), Err(TokenError::BadSignature));
    }

    #[test]
    fn an_identity_provider_that_moved_still_reads_its_old_name() {
        const NEW: &str = "https://id.example.org";
        let key = || SigningKey::from_bytes(&[1; 32]);
        let (old, moved) = (Issuer::new(ISS, "id1", key(), 600), Issuer::new(NEW, "id1", key(), 600));
        let (before, after) = (old.sign("ana", "u1", "Ana", AUD, 1000), moved.sign("ana", "u1", "Ana", AUD, 1000));
        // A server that knows only one name takes only that one.
        assert_eq!(moved.verifier().verify(&before, Some(AUD), 1000), Err(TokenError::WrongIssuer));
        // The Identity Provider after the move, with its old name: both read, and it signs only as the new one.
        let idp = Issuer::new(NEW, "id1", key(), 600).also_issuers(&[ISS.into(), NEW.into()]);
        assert_eq!(idp.verifier().verify_signed(&before, Some(AUD)).unwrap().iss, ISS);
        assert_eq!(idp.verifier().verify(&after, Some(AUD), 1000).unwrap().iss, NEW);
        assert_eq!(idp.sign("ana", "u1", "Ana", AUD, 1000), after);
        // A server on either name with the other one too: both read, before and after the move.
        for v in [moved.verifier().also_issuers(&[ISS.into()]), old.verifier().also_issuers(&[NEW.into()])] {
            assert!(v.verify(&before, Some(AUD), 1000).is_ok() && v.verify(&after, Some(AUD), 1000).is_ok());
            assert!(v.is_issuer(ISS) && v.is_issuer(NEW) && !v.is_issuer("https://id.example.com"));
        }
        // It answers as the name it was reached by: the old host gets the old name, port and case aside.
        assert_eq!(idp.name_for_host(Some("id.example.net")), ISS);
        assert_eq!(idp.name_for_host(Some("ID.Example.NET:443")), ISS);
        assert_eq!(idp.name_for_host(Some("id.example.org")), NEW);
        for other in [None, Some(""), Some("127.0.0.1:7999"), Some("id.example.com")] {
            assert_eq!(idp.name_for_host(other), NEW, "{other:?}");
        }
        assert_eq!(idp.sign_as(ISS, "ana", "u1", "Ana", AUD, 1000), before);
        // Never under a name that isn't its own.
        assert_eq!(idp.sign_as("https://id.example.com", "ana", "u1", "Ana", AUD, 1000), after);
        // Another name with the same key is still another Identity Provider.
        let elsewhere = Issuer::new("https://id.example.com", "id1", key(), 600).sign("ana", "u1", "Ana", AUD, 1000);
        assert_eq!(moved.verifier().also_issuers(&[ISS.into()]).verify(&elsewhere, Some(AUD), 1000), Err(TokenError::WrongIssuer));
    }

    #[test]
    fn forged_or_foreign_tokens_are_refused() {
        let (i, other) = (issuer(1), issuer(2));
        let v = i.verifier();
        // Another key under the same kid: the signature fails.
        assert_eq!(v.verify(&other.sign("ana", "u1", "Ana", AUD, 1000), Some(AUD), 1000), Err(TokenError::BadSignature));
        // A kid this verifier never saw: fetch the keys again.
        let stranger = Issuer::new(ISS, "id2", SigningKey::from_bytes(&[3; 32]), 600);
        assert_eq!(v.verify(&stranger.sign("ana", "u1", "Ana", AUD, 1000), Some(AUD), 1000), Err(TokenError::UnknownKey));
        // The same key under another issuer's URL.
        let mut elsewhere = Verifier::new("https://id.other.net");
        elsewhere.add("id1", &i.public_key_b64()).unwrap();
        assert_eq!(elsewhere.verify(&i.sign("ana", "u1", "Ana", AUD, 1000), Some(AUD), 1000), Err(TokenError::WrongIssuer));
        // A changed payload.
        let t = i.sign("ana", "u1", "Ana", AUD, 1000);
        let mut parts: Vec<&str> = t.split('.').collect();
        let forged = B64.encode(br#"{"v":1,"iss":"https://id.example.net","kid":"id1","sub":"bia","name":"Bia","aud":"https://play.example.net:8000","iat":1000,"exp":1600}"#);
        parts[1] = &forged;
        assert_eq!(v.verify(&parts.join("."), Some(AUD), 1000), Err(TokenError::BadSignature));
        for bad in ["", "nplnid1.x", "npln1.a.b", "nplnid1.a.b.c"] {
            assert_eq!(v.verify(bad, Some(AUD), 1000), Err(TokenError::Malformed), "{bad}");
        }
        assert_eq!(v.verify(&"a".repeat(MAX_LEN + 1), None, 0), Err(TokenError::TooLong));
    }

    /// A token of an Identity Provider older than account ids is still good; one with claims added later is too.
    #[test]
    fn claims_may_be_missing_or_new() {
        let i = issuer(1);
        for (extra, uid) in [("", None), (r#","uid":"u1","later":[1]"#, Some("u1"))] {
            let payload = format!(r#"{{"v":1,"iss":"{ISS}","kid":"id1","sub":"ana","name":"Ana","aud":"{AUD}","iat":1000,"exp":1600{extra}}}"#);
            let input = format!("{PREFIX}.{}", B64.encode(payload));
            let t = format!("{input}.{}", B64.encode(i.key.sign(input.as_bytes()).to_bytes()));
            assert_eq!(i.verifier().verify(&t, Some(AUD), 1000).unwrap().uid.as_deref(), uid);
        }
    }

    /// A token that names its game is good only at that game's servers; one that names none is good at any, and has not
    /// changed by a byte.
    #[test]
    fn a_token_for_one_game_is_no_good_in_another() {
        let i = issuer(1);
        let who = Subject { sub: "ana", uid: "u1", name: "Ana", aud: AUD, game: None, app: None };
        let plain = i.issue(ISS, &who, 1000);
        assert_eq!(plain, i.sign("ana", "u1", "Ana", AUD, 1000));
        assert!(!String::from_utf8(B64.decode(plain.split('.').nth(1).unwrap()).unwrap()).unwrap().contains("game"));
        let read = |t: &str| i.verifier().verify(t, Some(AUD), 1000).unwrap();
        assert!(read(&plain).for_game(&["starfoxmp"]).is_ok());
        let t = i.issue(ISS, &Subject { game: Some("starfoxmp"), ..who }, 1000);
        assert_eq!(read(&t).game.as_deref(), Some("starfoxmp"));
        assert!(read(&t).for_game(&["star-fox", "starfoxmp"]).is_ok());
        assert_eq!(read(&t).for_game(&["mkwmp"]), Err(TokenError::WrongGame));
        // The longest there can be still fits what servers take.
        let long = "a".repeat(16);
        let (aud, uid, game) = (format!("https://{}.example.net:65535", "a".repeat(174)), "f".repeat(32), "g".repeat(24));
        assert!(aud.len() == 200 && valid_audience(&aud));
        let t = i.issue(ISS, &Subject { sub: &long, uid: &uid, name: &long, aud: &aud, game: Some(&game), app: Some(&game) }, 4_000_000_000);
        assert!(t.len() < MAX_LEN, "{}", t.len());
    }

    /// The signing key is replaced and nobody has to sign in again: a server reads the old key's tokens and the new
    /// one's at every step.
    #[test]
    fn a_signing_key_is_replaced_step_by_step() {
        let key = |seed: u8| SigningKey::from_bytes(&[seed; 32]);
        let public = |seed: u8| B64.encode(key(seed).verifying_key().as_bytes());
        let before = Issuer::new(ISS, "id1", key(1), 600);
        let announced = Issuer::new(ISS, "id1", key(1), 600).also_key("id2", &public(2)).unwrap();
        let after = Issuer::new(ISS, "id2", key(2), 600).also_key("id1", &public(1)).unwrap();
        let token = |i: &Issuer| i.sign("ana", "u1", "Ana", AUD, 1000);
        // What each step publishes, as a server fetches it.
        let server = |i: &Issuer| {
            let mut v = Verifier::new(ISS);
            i.public_keys().iter().for_each(|(kid, k)| v.add(kid, k).unwrap());
            v
        };
        assert_eq!(announced.public_keys(), [("id1", public(1)), ("id2", public(2))]);
        assert_eq!(after.public_keys(), [("id2", public(2)), ("id1", public(1))]);
        assert_eq!(server(&before).verify(&token(&after), Some(AUD), 1000), Err(TokenError::UnknownKey), "it fetches the keys again then");
        for v in [server(&announced), server(&after), announced.verifier(), after.verifier()] {
            for t in [token(&before), token(&announced), token(&after)] {
                assert!(v.verify(&t, Some(AUD), 1000).is_ok());
            }
        }
        for (kid, k) in [("", public(2)), ("id1", public(2)), ("id2", "no key".to_string())] {
            assert!(Issuer::new(ISS, "id1", key(1), 600).also_key(kid, &k).is_err(), "{kid}");
        }
    }

    #[test]
    fn keys_travel_as_base64url() {
        let i = issuer(4);
        let mut v = Verifier::new(ISS);
        v.add(i.kid(), &i.public_key_b64()).unwrap();
        assert!(v.verify(&i.sign("ana", "u1", "Ana", AUD, 5), Some(AUD), 5).is_ok());
        assert_eq!(v.add("k", "not a key"), Err(TokenError::Malformed));
    }

    #[test]
    fn audiences() {
        for ok in [AUD, "http://192.168.1.5:8000", "https://play.example.net", "http://[2001:db8::1]:8000"] {
            assert!(valid_audience(ok), "{ok}");
        }
        for bad in ["play.example.net", "https://play.example.net/", "https://", "ftp://x.net", "https://a.net/seat", "https://u@a.net"] {
            assert!(!valid_audience(bad), "{bad}");
        }
    }
}
