// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! A NEX server for games on this computer, which lets anyone in: for development only, so it listens on loopback.
//!
//!     cargo run -p nex --example local -- <access key> <cert.pem> <key.pem> [listen port] [port told to games]
//!
//! `NEX_RELAY` is the game's server id in hexadecimal, and starts the relay on UDP port 12525. `NEX_NAT_CHECK` names the addresses of the NAT check (default `127.0.0.1,127.0.0.2`), `RUST_LOG` the log level.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use nex::{Accounts, Config, Listen, Server};

struct Anyone;

impl Accounts for Anyone {
    fn sign_in(&self, _peer: IpAddr, username: &str, _token: &str) -> Option<u64> {
        let mut h = DefaultHasher::new();
        username.hash(&mut h);
        Some(h.finish() & 0x7fff_ffff | 0x1000_0000)
    }

    fn may_play(&self, _pid: u64) -> bool {
        true
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "nex=debug,local=info".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [access_key, certificate, key, ports @ ..] = &args[..] else {
        return Err("usage: local <access key> <cert.pem> <key.pem> [listen port] [port told to games]".into());
    };
    let port = |i: usize, default: u16| ports.get(i).map_or(Ok(default), |p| p.parse());
    let nat_check = std::env::var("NEX_NAT_CHECK").unwrap_or_else(|_| "127.0.0.1:10025,127.0.0.2:10025".into());
    let relay = match std::env::var("NEX_RELAY") {
        Ok(id) => Some(nex::relay::Config {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 12525)),
            address: Ipv4Addr::LOCALHOST,
            port: 12525,
            game_server: u32::from_str_radix(&id, 16)?,
        }),
        Err(_) => None,
    };
    let listen = Listen {
        listen: SocketAddr::from((Ipv4Addr::LOCALHOST, port(0, 44300)?)),
        certificate: certificate.into(),
        key: key.into(),
    };
    let config = Config {
        access_key: access_key.clone(),
        address: "127.0.0.1".into(),
        port: port(1, 443)?,
        nat_check: nat_check.split(',').map(str::parse).collect::<Result<_, _>>()?,
        relay,
        // A public address equal to the game's own makes it skip ReplaceURL. This one reaches the same sockets.
        public_ip: Some(Ipv4Addr::new(127, 0, 0, 3)),
        max_connections: 64,
        no_common_data: Vec::new(),
        code_alphabet: String::new(),
        console_stations: None,
    };
    let server = Server::bind(&config, &listen, Anyone).await?;
    tracing::info!("ready on {}", server.local_addr()?);
    tokio::select! {
        () = server.run() => {}
        r = tokio::signal::ctrl_c() => r?,
    }
    Ok(())
}
