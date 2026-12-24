// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The server: listening itself ([`Server`]), or served the connections a host program accepted ([`Hosted`]).

use std::io::{Error, ErrorKind, Result};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gateway::limits::Connections;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{interval_at, sleep_until, timeout, Instant};
use tokio_rustls::TlsAcceptor;

use crate::prudp::Connection;
use crate::rmc::Call;
use crate::service::{Accounts, Admitted, Client, Extension, Service};
use crate::ws::WebSocket;

/// How long a game may take to connect, and one write to it.
const PATIENCE: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(5);
/// After a message comes another ping, this soon: a game can leave the last message of several unread until more comes.
const NUDGE: Duration = Duration::from_millis(50);
/// A game that says nothing this long (not even to a ping) is gone.
const SILENCE: Duration = Duration::from_secs(60);
/// The most bytes one read of a raw stream takes.
const READ: usize = 16 * 1024;

/// The game's server, wherever its connections come from.
#[derive(Debug, Clone)]
pub struct Config {
    /// The game's NEX access key.
    pub access_key: String,
    /// Where games reach this server: the secure stream the sign-in ticket names.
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
    /// What room codes are made of: at least ten different digits and capital letters, as the game's keyboard takes
    /// them. Empty: numbers.
    pub code_alphabet: String,
}

/// Where [`Server`] takes connections itself: TLS WebSockets.
#[derive(Debug, Clone)]
pub struct Listen {
    pub listen: SocketAddr,
    /// The certificate games are shown, and its key (PEM).
    pub certificate: PathBuf,
    pub key: PathBuf,
}

/// How a connection a host program hands over ([`Hosted::serve`]) carries PRUDP Lite. Neither is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// The packets one after the other, as they are.
    Lite,
    /// In a WebSocket, as over TLS but without it.
    WebSocket,
}

/// A connection a host program accepted itself, and what it knows of it.
#[derive(Debug, Clone)]
pub struct Handed {
    /// Where the game is seen from. Its stations and the relay know it by this, whatever socket carries it.
    pub peer: SocketAddr,
    pub framing: Framing,
    /// Who the player is, when the host already knows: its game's token is then not looked at.
    pub admitted: Option<Admitted>,
}

/// The game's server with no listener of its own: it serves the connections a host program hands it.
pub struct Hosted {
    service: Arc<Service>,
    access_key: String,
    slots: Arc<Semaphore>,
    links: AtomicU64,
    _udp: JoinSet<()>,
}

impl Hosted {
    /// The NAT check and the relay, if `config` has them, listen at once. Calls this crate does not answer go to
    /// `extension`, if any.
    pub async fn new(config: &Config, accounts: impl Accounts, extension: Option<Box<dyn Extension>>) -> Result<Self> {
        if !crate::rooms::code_alphabet_ok(&config.code_alphabet) {
            let e = format!("room codes cannot be made of {:?}: at least ten different digits and capital letters", config.code_alphabet);
            return Err(Error::new(ErrorKind::InvalidInput, e));
        }
        let relay = config.relay.clone();
        let mut service = Service::new(Box::new(accounts), &config.address, config.port, relay, config.public_ip, config.no_common_data.clone())
            .with_code_alphabet(&config.code_alphabet);
        if let Some(extension) = extension {
            service = service.with_extension(extension);
        }
        let service = Arc::new(service);
        let mut udp = crate::natcheck::serve(&config.nat_check, config.public_ip).await?;
        if let Some(relay) = &config.relay {
            let socket = crate::relay::bind(relay).await?;
            udp.spawn(crate::relay::run(socket, service.clone(), relay.game_server));
        }
        Ok(Self {
            service,
            access_key: config.access_key.clone(),
            slots: Arc::new(Semaphore::new(config.max_connections)),
            links: AtomicU64::new(0),
            _udp: udp,
        })
    }

    /// What answers the calls. It knows the rooms and the players, also while connections are served.
    pub fn service(&self) -> Arc<Service> {
        self.service.clone()
    }

    /// Serves one connection until it ends. Refused at once when as many as the config allows are served already.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(&self, stream: S, handed: Handed) -> Result<()> {
        let Ok(_slot) = self.slots.clone().try_acquire_owned() else {
            return Err(Error::other("too many connections"));
        };
        match handed.framing {
            Framing::Lite => self.converse(Raw::new(stream), handed.peer, handed.admitted).await,
            Framing::WebSocket => {
                let ws = timeout(PATIENCE, WebSocket::accept(stream)).await??;
                self.converse(ws, handed.peer, handed.admitted).await
            }
        }
    }

    async fn converse<L: Link>(&self, mut link: L, peer: SocketAddr, admitted: Option<Admitted>) -> Result<()> {
        let id = self.links.fetch_add(1, Ordering::Relaxed);
        let (push, mut pushed) = mpsc::unbounded_channel();
        let mut client = Client { link: id, peer, pid: None, push, admitted };
        let outcome = converse(&mut link, &mut client, &mut pushed, &self.service, &self.access_key).await;
        self.service.disconnected(&client);
        if let Err(e) = &outcome {
            tracing::debug!(link = id, "connection ended: {e}");
        }
        outcome
    }
}

/// The game's server listening itself, for TLS WebSockets.
pub struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    hosted: Arc<Hosted>,
    per_ip: Arc<Connections>,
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
    pub async fn bind(config: &Config, listen: &Listen, accounts: impl Accounts) -> Result<Self> {
        Self::bind_with(config, listen, accounts, None).await
    }

    /// [`Server::bind`] for a game that answers some calls itself: those this crate does not go to `extension`.
    pub async fn bind_with(config: &Config, listen: &Listen, accounts: impl Accounts, extension: Option<Box<dyn Extension>>) -> Result<Self> {
        let tls = tls(&listen.certificate, &listen.key)?;
        Ok(Self {
            listener: TcpListener::bind(listen.listen).await?,
            tls,
            hosted: Arc::new(Hosted::new(config, accounts, extension).await?),
            per_ip: Arc::default(),
        })
    }

    /// What answers the calls. It knows the rooms, also while the server runs.
    pub fn service(&self) -> Arc<Service> {
        self.hosted.service()
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until the future is dropped, and every connection with it.
    pub async fn run(self) {
        let mut connections = JoinSet::new();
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
            // Refused before anything is spent on it.
            let Ok(slot) = self.hosted.slots.clone().try_acquire_owned() else {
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
            let (tls, hosted) = (self.tls.clone(), self.hosted.clone());
            connections.spawn(async move {
                let opened = async {
                    socket.set_nodelay(true)?;
                    timeout(PATIENCE, async { WebSocket::accept(tls.accept(socket).await?).await }).await?
                };
                match opened.await {
                    Ok(ws) => {
                        let _ = hosted.converse(ws, peer, None).await;
                    }
                    Err(e) => tracing::debug!(%peer, "connection not opened: {e}"),
                }
                drop((slot, guard));
            });
        }
    }
}

/// What PRUDP Lite comes over: whole packets or pieces of them, in order.
trait Link {
    /// What came next; `None` once the other side is done. Nothing is lost when the future is dropped before.
    async fn receive(&mut self) -> Result<Option<Vec<u8>>>;
    async fn send(&mut self, data: &[u8]) -> Result<()>;
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link for WebSocket<S> {
    async fn receive(&mut self) -> Result<Option<Vec<u8>>> {
        WebSocket::receive(self).await
    }

    async fn send(&mut self, data: &[u8]) -> Result<()> {
        WebSocket::send(self, data).await
    }
}

/// A stream with the packets as they are: they say their own size, which [`Connection`] reads.
struct Raw<S> {
    stream: S,
    buffer: Vec<u8>,
}

impl<S> Raw<S> {
    fn new(stream: S) -> Self {
        Self { stream, buffer: Vec::new() }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link for Raw<S> {
    async fn receive(&mut self) -> Result<Option<Vec<u8>>> {
        self.buffer.reserve(READ);
        // `read_buf` takes nothing when dropped before it is done.
        if self.stream.read_buf(&mut self.buffer).await? == 0 {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut self.buffer)))
    }

    async fn send(&mut self, data: &[u8]) -> Result<()> {
        self.stream.write_all(data).await?;
        self.stream.flush().await
    }
}

async fn converse<L: Link>(
    link: &mut L,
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
    // Kicked by a call: its answer goes out, then the connection ends.
    let mut kicked = false;
    loop {
        tokio::select! {
            data = link.receive() => {
                let Some(data) = data? else { return Ok(()) };
                heard = Instant::now();
                let mut pid = client.pid;
                let messages = connection
                    .receive(&data, &mut |port, request| {
                        let (who, answer) = service.connect(client, port, request)?;
                        pid = who;
                        Ok(answer)
                    })
                    .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
                client.pid = pid;
                let called = !messages.is_empty();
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
                        error = answer.as_ref().and_then(|a| a.as_ref().err()).map(|e| format!("{:#x}", e.0)),
                        silent = answer.is_none(),
                        "call"
                    );
                    if let Some(answer) = answer {
                        connection.send(&call.answer(&answer));
                        nudge = Some(Instant::now() + NUDGE);
                    }
                }
                if called && service.kicked(client) {
                    tracing::info!(pid = client.pid, "kicked: connection ended");
                    kicked = true;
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
            timeout(PATIENCE, link.send(&packet)).await??;
        }
        if connection.is_closed() || kicked {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    struct Anyone;

    impl Accounts for Anyone {
        fn sign_in(&self, _: IpAddr, _: &str, _: &str) -> Option<u64> {
            None
        }
        fn may_play(&self, _: u64) -> bool {
            true
        }
    }

    fn config(max_connections: usize) -> Config {
        Config {
            access_key: "key".into(),
            address: "192.0.2.1".into(),
            port: 60001,
            nat_check: Vec::new(),
            relay: None,
            public_ip: None,
            max_connections,
            no_common_data: Vec::new(),
            code_alphabet: String::new(),
        }
    }

    /// A game's first packet: SYN, to the sign-in stream (port 1), from its port 31, with minor version 5.
    const SYN: [u8; 18] = [0x80, 6, 0, 0, 0xaa, 31, 1, 0, 0x40, 0, 0, 0, 0, 4, 5, 0, 0, 0];

    fn handed(framing: Framing) -> Handed {
        Handed { peer: "10.99.0.2:50000".parse().unwrap(), framing, admitted: None }
    }

    #[tokio::test]
    async fn a_host_hands_over_a_raw_stream() {
        let hosted = Arc::new(Hosted::new(&config(1), Anyone, None).await.unwrap());
        let (mut game, server) = tokio::io::duplex(4096);
        let serving = tokio::spawn({
            let hosted = hosted.clone();
            async move { hosted.serve(server, handed(Framing::Lite)).await }
        });
        // In two pieces: a stream need not keep packets whole.
        game.write_all(&SYN[..5]).await.unwrap();
        game.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        game.write_all(&SYN[5..]).await.unwrap();
        let mut answer = [0u8; 12];
        game.read_exact(&mut answer).await.unwrap();
        // SYN acknowledged, from the stream asked for to the game's port, with the options after it.
        assert_eq!((answer[0], answer[5], answer[6], answer[8]), (0x80, 1, 31, 0x10));
        let mut options = vec![0u8; answer[1].into()];
        game.read_exact(&mut options).await.unwrap();

        // One connection at most: another is refused while it lasts.
        let (_other, server) = tokio::io::duplex(64);
        assert!(hosted.serve(server, handed(Framing::Lite)).await.is_err());
        drop(game);
        serving.await.unwrap().unwrap();
        let (mut game, server) = tokio::io::duplex(64);
        let serving = tokio::spawn(async move { hosted.serve(server, handed(Framing::Lite)).await });
        game.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(serving.await.unwrap().is_err(), "not PRUDP");
    }

    #[tokio::test]
    async fn or_a_websocket_without_tls() {
        let hosted = Hosted::new(&config(4), Anyone, None).await.unwrap();
        let (game, server) = tokio::io::duplex(4096);
        let (mut read, mut write) = tokio::io::split(game);
        let game = async move {
            write.write_all(b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: a\r\n\r\n").await.unwrap();
            let mut got = Vec::new();
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                read.read_exact(&mut byte).await.unwrap();
                got.push(byte[0]);
            }
            // The SYN in one masked binary frame.
            let mut frame = vec![0x82, 0x80 | SYN.len() as u8, 0, 0, 0, 0];
            frame.extend_from_slice(&SYN);
            write.write_all(&frame).await.unwrap();
            let mut head = [0u8; 2];
            read.read_exact(&mut head).await.unwrap();
            let mut answer = vec![0u8; usize::from(head[1])];
            read.read_exact(&mut answer).await.unwrap();
            write.write_all(&[0x88, 0x80, 0, 0, 0, 0]).await.unwrap(); // goodbye
            // The server says goodbye back: there must be somebody to hear it.
            let mut goodbye = [0u8; 2];
            read.read_exact(&mut goodbye).await.unwrap();
            (head[0], answer[5], answer[6], answer[8], goodbye)
        };
        let (served, told) = tokio::join!(hosted.serve(server, handed(Framing::WebSocket)), game);
        served.unwrap();
        assert_eq!(told, (0x82, 1, 31, 0x10, [0x88, 0]));
    }
}
