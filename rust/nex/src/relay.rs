// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The relay: players whose NATs never let them meet send each other's packets through here.
//!
//! A relayed packet is a 44-byte header, then what the player would have sent directly. All numbers are little-endian:
//!
//! | at | size | what                                                                      |
//! |----|------|---------------------------------------------------------------------------|
//! | 0  | 2    | `f5 d0`                                                                   |
//! | 2  | 2    | kind (low 4 bits): 0 carries a packet                                     |
//! | 4  | 4+4  | public addresses of the sender and of the receiver                        |
//! | 12 | 2+2  | their ports: those of their connections to this server                    |
//! | 16 | 4    | the game server's id, masked                                              |
//! | 20 | 4    | the session's id, masked                                                  |
//! | 24 | 4    | when it was sent, on the clock GetRelaySignatureKey gave                  |
//! | 28 | 16   | MD5 of the session's key, the header so far and the first bytes |
//!
//! The packet goes on unchanged, and its receiver checks the signature; this server does not. What keeps the relay
//! from strangers is [`Service::relay`]: both ends must be signed in and share a room.

use std::io::Result;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;

use tokio::net::UdpSocket;

use crate::service::Service;

const HEADER: usize = 44;
const GAME_SERVER_MASK: u32 = 0xdb31_9579;

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    /// Where games reach the relay.
    pub address: Ipv4Addr,
    pub port: u16,
    /// The game's server id, which its relayed packets carry.
    pub game_server: u32,
}

/// The ends of a relayed packet, by the addresses the players registered from (their connections, not their UDP ports).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub from: SocketAddrV4,
    pub to: SocketAddrV4,
}

fn route(packet: &[u8], game_server: u32) -> Option<Route> {
    if packet.len() <= HEADER || packet[..2] != [0xf5, 0xd0] {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([packet[i], packet[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([packet[i], packet[i + 1], packet[i + 2], packet[i + 3]]);
    (u32_at(16) ^ GAME_SERVER_MASK == game_server).then(|| Route {
        from: SocketAddrV4::new(u32_at(4).into(), u16_at(12)),
        to: SocketAddrV4::new(u32_at(8).into(), u16_at(14)),
    })
}

/// Relays until the future is dropped.
pub(crate) async fn run(socket: UdpSocket, service: Arc<Service>, game_server: u32) {
    let mut buf = [0; 2048];
    loop {
        // An error here is about an earlier packet (a game that closed its port).
        let Ok((n, seen)) = socket.recv_from(&mut buf).await else {
            tokio::task::yield_now().await;
            continue;
        };
        let packet = &buf[..n];
        let route = route(packet, game_server);
        match route.and_then(|r| service.relay(r, seen, n)) {
            Some(to) => {
                let _ = socket.send_to(packet, to).await;
            }
            None => tracing::debug!(%seen, n, ?route, header = ?&packet[..n.min(HEADER)], "not relayed"),
        }
    }
}

pub(crate) async fn bind(config: &Config) -> Result<UdpSocket> {
    UdpSocket::bind(config.listen).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header() {
        let mut p = vec![0; HEADER + 1];
        p[..16].copy_from_slice(&[0xf5, 0xd0, 0, 0, 4, 3, 2, 1, 8, 7, 6, 5, 0x61, 0xea, 0x62, 0xea]);
        p[16..20].copy_from_slice(&(7 ^ GAME_SERVER_MASK).to_le_bytes());
        let ends = Route { from: "1.2.3.4:60001".parse().unwrap(), to: "5.6.7.8:60002".parse().unwrap() };
        assert_eq!(route(&p, 7), Some(ends));
        assert_eq!(route(&p, 8), None, "another game");
        assert_eq!(route(&p[..HEADER], 7), None, "nothing inside");
        p[0] = 0;
        assert_eq!(route(&p, 7), None);
    }
}