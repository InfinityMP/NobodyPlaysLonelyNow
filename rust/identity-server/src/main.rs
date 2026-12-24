// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! An Identity Provider's own program: the gamertags, PINs and friends that a network's game servers trust, and its apps
//! (docs/identity-provider.md).
//!
//!   identity-server serve [config/identity.toml]
//!   identity-server keygen [kid]        print a new signing key for identity tokens
//!   identity-server seal [new-key] ...  on an operator's own computer: seals what they approved (`seal --help`)
//!   identity-server admin ...           manage the running one, on the same machine

mod seal;

use base64::Engine as _;

const USAGE: &str = "usage: identity-server --version | identity-server serve [identity.toml] | identity-server keygen [kid] | identity-server seal [new-key] [options] (see identity-server seal --help) | identity-server admin <list|register|reset-pin|release|unlink-discord> [name] [--config file] | identity-server admin <reports [open|closed|all]|close-report <id> [outcome...]|delete-report <id>> [--config file] | identity-server admin <bans|unban <name|ip>|ban <name|ip> [reason...]> [--config file]";
const CONFIG: &str = "config/identity.toml";
/// What it is built on, said at its start and with `--version`: where its players find the source.
const NOTICE: &str = "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow\n\
    Free software under the GNU AGPL, version 3 or later, with additional terms (ADDITIONAL-TERMS.md); no warranty.";

/// The private seed, for `[token] private_key_file`, and the public key.
fn keygen(kid: &str) {
    let key = ed25519_dalek::SigningKey::from_bytes(&rand::random());
    let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.to_bytes());
    println!("# private seed: save to the file named by [token] private_key_file; never share it\n{seed}");
    println!("# public key: as [token] also_keys lists it\n{kid}:{}", identity_token::Issuer::new("", kid, key, 0).public_key_b64());
}

async fn serve(file: &str) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = config::IdentityConfig::load(file)?;
    let version = env!("CARGO_PKG_VERSION").into();
    identity::program::install(identity::program::Program { name: cfg.identity.name.clone(), env_prefix: "IDENTITY".into(), version });
    identity::serve::serve(&cfg).await
}

async fn admin(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (file, rest) = identity::admin::args(args, CONFIG)?;
    let cfg = config::IdentityConfig::load(&file)?;
    identity::admin::run(&cfg.registry, &cfg.identity.bind, identity::provider::PREFIX, &rest, USAGE).await
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words[..] {
        ["--version" | "version"] => {
            println!("identity-server {}\n{NOTICE}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["serve"] | ["serve", _] => {
            eprintln!("{NOTICE}");
            serve(words.get(1).unwrap_or(&CONFIG)).await
        }
        ["keygen"] | ["keygen", _] => {
            keygen(words.get(1).unwrap_or(&"id1"));
            Ok(())
        }
        ["seal", "--help" | "-h"] => {
            println!("{}", seal::USAGE);
            Ok(())
        }
        ["seal", ..] => seal::run(&args[1..]).await,
        ["admin", ..] => admin(&args[1..]).await,
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("identity-server: {e}");
        std::process::exit(1);
    }
}
