//! The player's identity: gamertags and their PINs, consent to the privacy policy, friends, reports and bans
//! (`registry`), the launcher's sign-ins (`presence`), the policy itself (`privacy`), what a name may be (`names`) and
//! the rate limits that guard all of it (`limits`).
//!
//! A seat server with its own accounts embeds this crate; an Identity Provider serves it to the game servers that
//! trust it (docs/identity-provider.md).

pub mod discord;
pub mod guessing;
pub mod http;
pub mod limits;
pub mod names;
pub mod oauth;
pub mod presence;
pub mod privacy;
pub mod provider;
pub mod registry;
pub mod serve;

/// Identity tokens, in a crate of their own: a game server that only checks them needs nothing else of this one.
pub use identity_token as token;
