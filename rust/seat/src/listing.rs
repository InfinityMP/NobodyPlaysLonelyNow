// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What a seat server says of itself in a server directory, and the rules a directory has for it (Beholder's: its
//! docs/API.md): checked here before the first announce, so that a server refuses to start rather than be refused every
//! 30 s.

/// Largest `capacity` and `queued`.
pub const MAX_COUNT: u32 = 100_000;

/// What a server announces, before signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub endpoint: String,
    pub name: String,
    pub region: String,
    pub version: String,
    pub capacity: u32,
    pub seated: u32,
    pub queued: u32,
}

impl Listing {
    /// The field that breaks its rule.
    pub fn check(&self) -> Result<(), &'static str> {
        if !valid_endpoint(&self.endpoint) {
            return Err("endpoint");
        }
        let n = self.name.chars().count();
        if n == 0 || n > 48 || self.name.trim() != self.name || self.name.chars().any(char::is_control) {
            return Err("name");
        }
        if self.region.len() > 16 || !self.region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err("region");
        }
        let v = &self.version;
        if v.is_empty() || v.len() > 32 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)) {
            return Err("version");
        }
        if self.capacity == 0 || self.capacity > MAX_COUNT {
            return Err("capacity");
        }
        if self.seated > self.capacity {
            return Err("seated");
        }
        if self.queued > MAX_COUNT {
            return Err("queued");
        }
        Ok(())
    }
}
/// `http(s)://host[:port]`: no path (a lone `/` is not allowed either), query or user info; the
/// host a dotted ASCII DNS name or a public IPv4 literal (no `localhost`, private or loopback
/// address: a directory entry nobody else can reach is noise).
pub fn valid_endpoint(e: &str) -> bool {
    let Some(rest) = e.strip_prefix("https://").or_else(|| e.strip_prefix("http://")) else { return false };
    if e.len() > 200 || rest.is_empty() || rest.bytes().any(|b| b"/?#@\\ ".contains(&b) || b.is_ascii_control()) {
        return false;
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) || !matches!(p.parse::<u32>(), Ok(1..=65535)) {
            return false;
        }
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || ip.is_documentation() || ip.octets()[0] == 0);
    }
    // A DNS name: labels of [a-z0-9-], not starting or ending with '-', at least two of them,
    // the last not all digits (that would be a malformed IP).
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && host.len() <= 253
        && labels.iter().all(|l| {
            !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !labels.last().unwrap().bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_rules() {
        for ok in ["https://play.example.org", "http://93.184.216.34:7000", "https://a-b.example.org:443"] {
            assert!(valid_endpoint(ok), "{ok}");
        }
        for bad in [
            "play.example.org",
            "https://play.example.org/",
            "https://play.example.org/seat",
            "https://user@play.example.org",
            "https://localhost:7000",
            "http://127.0.0.1:7000",
            "http://192.168.1.5:7000",
            "https://play.example.org:0",
            "https://play.example.org:99999",
            "https://-bad.example.com",
            "https://1.2.3",
            "ftp://play.example.org",
        ] {
            assert!(!valid_endpoint(bad), "{bad}");
        }
    }

    #[test]
    fn field_rules() {
        let good = Listing { endpoint: "https://play.example.net".into(), name: "Example São Paulo".into(), region: "sa-east".into(), version: "1.3.0".into(), capacity: 50, seated: 3, queued: 0 };
        assert_eq!(good.check(), Ok(()));
        assert_eq!(Listing { seated: 51, ..good.clone() }.check(), Err("seated"));
        assert_eq!(Listing { name: " padded".into(), ..good.clone() }.check(), Err("name"));
        assert_eq!(Listing { region: "sa east".into(), ..good.clone() }.check(), Err("region"));
        assert_eq!(Listing { version: String::new(), ..good.clone() }.check(), Err("version"));
        assert_eq!(Listing { capacity: MAX_COUNT + 1, ..good }.check(), Err("capacity"));
    }
}