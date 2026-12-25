// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The NAT check: UDP servers a game asks from where it is seen and who can answer it.
//!
//! A message is four big-endian 32-bit words, the first its kind. The answer repeats the kind, then says the port and
//! the address the question came from and the address it was sent to. Where the answer comes from is the test: some
//! kinds ask for another port or another address of the server. A game compares two servers, so a server on two
//! addresses tells it more; on one, every NAT looks as open as that address shows.

use std::io::Result;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, PoisonError};

use gateway::limits::PerIp;
use tokio::net::UdpSocket;
use tokio::task::JoinSet;

/// Where a console's game asks.
const PORT: u16 = 10025;
const OTHER_PORT: u16 = 10125;
/// Its games also send here, only to open their NAT. Nothing answers.
const SILENT_PORTS: [u16; 2] = [33334, 33335];

const FROM_OTHER_ADDRESS: u32 = 2;
const FROM_OTHER_PORT: [u32; 2] = [3, 102];

fn answer(question: &[u8], from: SocketAddr, public_ip: Option<Ipv4Addr>, asked: Ipv4Addr) -> Option<(u32, [u8; 16])> {
    let kind = u32::from_be_bytes(question.get(..16)?[..4].try_into().ok()?);
    let IpAddr::V4(seen) = from.ip().to_canonical() else { return None };
    let mut out = [0; 16];
    out[..4].copy_from_slice(&kind.to_be_bytes());
    out[4..8].copy_from_slice(&u32::from(from.port()).to_be_bytes());
    out[8..12].copy_from_slice(&public_ip.unwrap_or(seen).octets());
    out[12..].copy_from_slice(&asked.octets());
    Some((kind, out))
}

/// Binds the servers on `addresses` (one or two) and serves them until the answer is dropped. Each one's other port is
/// 10125 beside 10025, else the next one: a game that is told where to ask needs only one address, with two pairs of
/// ports. `public_ip` replaces the address games are seen from.
pub async fn serve(addresses: &[SocketAddrV4], public_ip: Option<Ipv4Addr>) -> Result<JoinSet<()>> {
    let mut sockets = Vec::new();
    let mut silent = Vec::new();
    for address in addresses {
        let (ip, port) = (*address.ip(), address.port());
        let other = if port == PORT { OTHER_PORT } else { port.saturating_add(1) };
        let main = Arc::new(UdpSocket::bind(address).await?);
        let other = Arc::new(UdpSocket::bind((ip, other)).await?);
        sockets.push((ip, main, other));
        if port == PORT {
            for port in SILENT_PORTS {
                silent.push(UdpSocket::bind((ip, port)).await?);
            }
        }
    }
    let limit = Arc::new(Mutex::new(PerIp::new(200.0, 400.0)));
    let mut tasks = JoinSet::new();
    for (i, (ip, main, other)) in sockets.iter().enumerate() {
        let (_, _, elsewhere) = &sockets[(i + 1) % sockets.len()];
        for (socket, other_port) in [(main, other), (other, main)] {
            let (socket, other_port, elsewhere, ip) = (socket.clone(), other_port.clone(), elsewhere.clone(), *ip);
            let limit = limit.clone();
            tasks.spawn(async move {
                let mut buf = [0; 64];
                loop {
                    // An error here is about an earlier answer (a game that closed its port).
                    let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                        tokio::task::yield_now().await;
                        continue;
                    };
                    if !limit.lock().unwrap_or_else(PoisonError::into_inner).allow(from.ip()) {
                        continue;
                    }
                    let Some((kind, out)) = answer(&buf[..n], from, public_ip, ip) else { continue };
                    let through = match kind {
                        FROM_OTHER_ADDRESS => &elsewhere,
                        k if FROM_OTHER_PORT.contains(&k) => &other_port,
                        _ => &socket,
                    };
                    let _ = through.send_to(&out, from).await;
                }
            });
        }
    }
    for socket in silent {
        // Read, so that the sender is never told the port is closed.
        tasks.spawn(async move {
            let mut buf = [0; 64];
            loop {
                if socket.recv_from(&mut buf).await.is_err() {
                    tokio::task::yield_now().await;
                }
            }
        });
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_address_is_two_servers() {
        let at = |port| SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        // Four ports in a row that are free: the system may keep any block of them for somebody else.
        let (mut found, mut p) = (None, 20000);
        while found.is_none() && p < 48000 {
            p += 100;
            found = serve(&[at(p), at(p + 2)], None).await.ok();
        }
        let _tasks = found.expect("four free ports");
        let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for (kind, to, from) in [(101, p, p), (102, p, p + 1), (103, p + 2, p + 2), (2, p, p + 3)] {
            let mut q = [0; 16];
            q[3] = kind;
            game.send_to(&q, at(to)).await.unwrap();
            let mut a = [0; 64];
            let (n, who) = game.recv_from(&mut a).await.unwrap();
            assert_eq!((n, who), (16, SocketAddr::V4(at(from))), "{kind}");
        }
    }

    #[test]
    fn answers() {
        let mut q = [0; 16];
        q[3] = 101;
        let from = "10.1.2.3:513".parse().unwrap();
        let asked = Ipv4Addr::new(192, 0, 2, 1);
        let (kind, a) = answer(&q, from, None, asked).unwrap();
        assert_eq!((kind, a), (101, [0, 0, 0, 101, 0, 0, 2, 1, 10, 1, 2, 3, 192, 0, 2, 1]));
        let (_, a) = answer(&q, from, Some(Ipv4Addr::LOCALHOST), asked).unwrap();
        assert_eq!(a[8..12], [127, 0, 0, 1]);
        assert!(answer(&q[..15], from, None, asked).is_none());
    }
}
