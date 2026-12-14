//! Seat server: N seats, a FIFO queue, signed tickets and the session-only
//! friend graph, served over HTTP. The binary
//! (`main.rs`) loads config and serves [`http::router`].

pub mod announce;
pub mod http;
pub mod modver;
pub mod recheck;
pub mod remote;
pub mod roster;
pub mod serve;

// The accounts are the identity crate's; a seat server with its own accounts embeds them.
pub use identity::{limits, names, presence, privacy, registry};

pub use serve::{keygen, serve};
