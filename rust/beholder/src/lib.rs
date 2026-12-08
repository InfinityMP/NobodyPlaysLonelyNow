//! Beholder: the public directory of a product's seat servers.
//!
//! Seat servers announce themselves every 30 s with an Ed25519-signed body ([`wire`]); launchers
//! read `GET /beholder/v1/servers` ([`http`]). Listings live in memory ([`directory`]) and expire
//! 90 s after their last announce. The beholder never contacts an announced endpoint and never
//! measures latency: a listing is a hint, the launcher checks the server it picks.

pub mod directory;
pub mod http;
pub mod wire;

/// The product's release, sent as `version`.
pub fn version() -> &'static str {
    product::get().version
}
