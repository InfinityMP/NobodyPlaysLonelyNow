// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The server, listening.

use std::io::{Error, ErrorKind, Result};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gateway::limits::Connections;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{interval_at, sleep_until, timeout, Instant};
use tokio_rustls::TlsAcceptor;

use crate::prudp::Connection;
use crate::rmc::Call;
use crate::service::{Accounts, Client, Service};
use crate::ws::WebSocket;

/// How long a game may take to connect, and one write to it.
const PATIENCE: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(5);
/// After a message comes another ping, this soon: a game can leave the last message of several unread until more comes.
const NUDGE: Duration = Duration::from_millis(50);
/// A game that says nothing this long (not even to a ping) is gone.
const SILENCE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Config {
    /// The game's NEX access key.
    pub access_key: String,
    pub listen: SocketAddr,
    /// The certificate games are shown, and its key (PEM).
    pub certificate: PathBuf,
    pub key: PathBuf,
    /// Where games reach this server.
    pub address: String,
    pub port: u16,
    /// One or two addresses of this computer for the NAT check; none: no NAT check here.
    pub nat_check: Vec<std::net::SocketAddrV4>,
    /// Where players who cannot meet send their packets; none: they cannot play together.
    pub relay: Option<crate::relay::Config>,
    /// Says players are seen from this address, whatever theirs is. Only for tests on one computer.
    pub public_ip: Option<Ipv4Addr>,
    pub max_connections: usize,
    /// What friends who never played here are shown with, as the game would upload it. Empty: games may hide them.
    pub no_common_data: Vec<u8>,
}

pub struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    service: Arc<Service>,
    access_key: String,
    slots: Arc<Semaphore>,
    per_ip: Arc<Connections>,
    _udp: JoinSet<()>,
}

fn tls(certificate: &Path, key: &Path) -> Result<TlsAcceptor> {
    let bad = |path: &Path, e: &dyn std::fmt::Display| {
        Error::new(ErrorKind::InvalidData, format!("{}: {e}", path.display()))
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(certificate)
        .and_then(Iterator::collect)
        .map_err(|e| bad(certificate, &e))?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| bad(key, &e))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(Error::other)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(Error::other)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

impl Server {
    pub async fn bind(config: &Config, accounts: impl Accounts) -> Result<Self> {
        let relay = config.relay.clone();
        let service = Service::new(Box::new(accounts), &config.address, config.port, relay, config.public_ip, config.no_common_data.clone());
        let service = Arc::new(service);
        let mut udp = crate::natcheck::serve(&config.nat_check, config.public_ip).await?;
        if let Some(relay) = &config.relay {
            let socket = crate::relay::bind(relay).await?;
            udp.spawn(crate::relay::run(socket, service.clone(), relay.game_server));
        }
        Ok(Self {
            tls: tls(&config.certificate, &config.key)?,
            listener: TcpListener::bind(config.listen).await?,
            service,
            access_key: config.access_key.clone(),
            slots: Arc::new(Semaphore::new(config.max_connections)),
            per_ip: Arc::default(),
            _udp: udp,
        })
    }

    /// What answers the calls. It knows the rooms, also while the server runs.
    pub fn service(&self) -> Arc<Service> {
        self.service.clone()
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until the future is dropped, and every connection with it.
    pub async fn run(self) {
        let mut connections = JoinSet::new();
        let links = AtomicU64::new(0);
        loop {
            while connections.try_join_next().is_some() {}
            let (socket, peer) = match self.listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("accept: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                tracing::warn!("too many connections");
                continue;
            };
            let guard = match self.per_ip.admit(peer.ip().to_canonical()) {
                Ok(guard) => guard,
                Err(e) => {
                    tracing::debug!(%peer, "refused: {e}");
                    continue;
                }
            };
            let link = links.fetch_add(1, Ordering::Relaxed);
            let (tls, service, access_key) = (self.tls.clone(), self.service.clone(), self.access_key.clone());
            connections.spawn(async move {
                if let Err(e) = connection(socket, peer, link, &tls, &service, &access_key).await {
                    tracing::debug!(link, "connection ended: {e}");
                }
                drop((slot, guard));
            });
        }
    }
}

async fn connection(
    socket: TcpStream,
    peer: SocketAddr,
    link: u64,
    tls: &TlsAcceptor,
    service: &Service,
    access_key: &str,
) -> Result<()> {
    socket.set_nodelay(true)?;
    let mut ws = timeout(PATIENCE, async { WebSocket::accept(tls.accept(socket).await?).await }).await??;
    let (push, mut pushed) = mpsc::unbounded_channel();
    let mut client = Client { link, peer, pid: None, push };
    let outcome = converse(&mut ws, &mut client, &mut pushed, service, access_key).await;
    service.disconnected(&client);
    outcome
}

async fn converse<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocket<S>,
    client: &mut Client,
    pushed: &mut mpsc::UnboundedReceiver<crate::service::Push>,
    service: &Service,
    access_key: &str,
) -> Result<()> {
    let opened = Instant::now();
    let mut connection = Connection::new(access_key);
    let mut ping = interval_at(opened + PING, PING);
    let mut heard = opened;
    let mut nudge = None;
    let mut call_id = 0u32;
    loop {
        tokio::select! {
            data = ws.receive() => {
                let Some(data) = data? else { return Ok(()) };
                heard = Instant::now();
                let mut pid = client.pid;
                let messages = connection
                    .receive(&data, &mut |port, request| {
                        let (who, answer) = service.connect(port, request)?;
                        pid = who;
                        Ok(answer)
                    })
                    .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
                client.pid = pid;
                for m in messages {
                    let Some(call) = Call::parse(&m).map_err(|e| Error::new(ErrorKind::InvalidData, e))? else {
                        continue;
                    };
                    let answer = service.call(client, call.protocol, call.method, &call.body);
                    tracing::debug!(
                        link = client.link,
                        pid = client.pid,
                        protocol = call.protocol,
                        method = call.method,
                        error = answer.as_ref().err().map(|e| format!("{:#x}", e.0)),
                        "call"
                    );
                    connection.send(&call.answer(&answer));
                    nudge = Some(Instant::now() + NUDGE);
                }
            }
            // Never `None`: `client` holds a sender.
            Some(p) = pushed.recv() => {
                call_id = call_id.wrapping_add(1);
                tracing::debug!(link = client.link, pid = client.pid, protocol = p.protocol, method = p.method, "push");
                let call = Call { protocol: p.protocol, method: p.method, id: call_id, body: p.body };
                connection.send(&call.encode());
                nudge = Some(Instant::now() + NUDGE);
            }
            () = async { sleep_until(nudge.unwrap_or(opened)).await }, if nudge.is_some() => {
                nudge = None;
                connection.ping();
            }
            _ = ping.tick() => {
                let patience = if connection.is_connected() { SILENCE } else { PATIENCE };
                if heard.elapsed() > patience {
                    return Err(ErrorKind::TimedOut.into());
                }
                if !service.may_stay(client) {
                    tracing::info!(pid = client.pid, "no longer plays here");
                    return Ok(());
                }
                connection.ping();
            }
        }
        for packet in connection.take_outgoing() {
            timeout(PATIENCE, ws.send(&packet)).await??;
        }
        if connection.is_closed() {
            return Ok(());
        }
    }
}
