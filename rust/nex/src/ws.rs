// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The server's side of a WebSocket, as much of it as games use: binary messages, pings and goodbyes.

use std::io::{Error, ErrorKind, Result};

use base64::Engine as _;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_REQUEST: usize = 8 * 1024;
const MAX_MESSAGE: usize = 256 * 1024;

const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

fn bad(what: &str) -> Error {
    Error::new(ErrorKind::InvalidData, what)
}

/// The `Sec-WebSocket-Accept` that answers an upgrade request.
fn accept_key(request: &str) -> Result<String> {
    let mut lines = request.split("\r\n");
    if !lines.next().is_some_and(|l| l.starts_with("GET ")) {
        return Err(bad("not a GET"));
    }
    let header = |name: &str| {
        request.split("\r\n").skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    if !header("Upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
        return Err(bad("not an upgrade to WebSocket"));
    }
    let key = header("Sec-WebSocket-Key").ok_or_else(|| bad("no WebSocket key"))?;
    let mut h = Sha1::new();
    h.update(key);
    h.update("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    Ok(base64::engine::general_purpose::STANDARD.encode(h.finalize()))
}

struct Frame {
    last: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// The frame `buf` starts with and its size; `None` while it is not all there.
fn frame(buf: &[u8]) -> Result<Option<(Frame, usize)>> {
    let [first, second, ..] = *buf else { return Ok(None) };
    let (size, mut at) = match second & 0x7f {
        126 => match buf.get(2..4) {
            Some(n) => (usize::from(u16::from_be_bytes([n[0], n[1]])), 4),
            None => return Ok(None),
        },
        127 => return Err(bad("a frame too long")),
        n => (n.into(), 2),
    };
    let mut mask = [0u8; 4];
    if second & 0x80 != 0 {
        let Some(m) = buf.get(at..at + 4) else { return Ok(None) };
        mask.copy_from_slice(m);
        at += 4;
    }
    let Some(payload) = buf.get(at..at + size) else { return Ok(None) };
    let payload = payload.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m).collect();
    Ok(Some((Frame { last: first & 0x80 != 0, opcode: first & 0xf, payload }, at + size)))
}

pub struct WebSocket<S> {
    stream: S,
    buffer: Vec<u8>,
    message: Option<Vec<u8>>,
    /// What is still to be written.
    out: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> WebSocket<S> {
    /// Answers the upgrade request that opens `stream`.
    pub async fn accept(mut stream: S) -> Result<Self> {
        let mut buffer = Vec::new();
        let end = loop {
            if let Some(i) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            if buffer.len() > MAX_REQUEST {
                return Err(bad("a request too long"));
            }
            if stream.read_buf(&mut buffer).await? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        };
        let request = std::str::from_utf8(&buffer[..end]).map_err(|_| bad("a request that is not text"))?;
        let key = match accept_key(request) {
            Ok(key) => key,
            Err(e) => {
                let refusal = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                stream.write_all(refusal).await?;
                stream.flush().await?;
                return Err(e);
            }
        };
        buffer.drain(..end + 4);
        let answer = format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: WebSocket\r\n\
             Sec-WebSocket-Accept: {key}\r\n\r\n"
        );
        stream.write_all(answer.as_bytes()).await?;
        stream.flush().await?;
        Ok(Self { stream, buffer, message: None, out: Vec::new() })
    }

    /// The next binary message; `None` once the other side is done. Nothing is lost when the future is dropped before
    /// a message is there.
    pub async fn receive(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            while let Some((f, size)) = frame(&self.buffer)? {
                self.buffer.drain(..size);
                match f.opcode {
                    BINARY | TEXT | CONTINUATION => {
                        if (f.opcode == CONTINUATION) != self.message.is_some() {
                            return Err(bad("a frame out of place"));
                        }
                        let message = self.message.get_or_insert_default();
                        message.extend_from_slice(&f.payload);
                        if message.len() > MAX_MESSAGE {
                            return Err(bad("a message too long"));
                        }
                        if f.last {
                            return Ok(self.message.take());
                        }
                    }
                    PING => self.queue(PONG, &f.payload),
                    PONG => {}
                    CLOSE => {
                        self.queue(CLOSE, &[]);
                        self.flush().await?;
                        return Ok(None);
                    }
                    _ => return Err(bad("a frame of unknown kind")),
                }
            }
            self.flush().await?;
            if self.stream.read_buf(&mut self.buffer).await? == 0 {
                return Ok(None);
            }
        }
    }

    pub async fn send(&mut self, data: &[u8]) -> Result<()> {
        self.queue(BINARY, data);
        self.flush().await
    }

    /// Writes what is queued. Dropped halfway, the next one goes on from there.
    async fn flush(&mut self) -> Result<()> {
        while !self.out.is_empty() {
            let n = self.stream.write(&self.out).await?;
            if n == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
            self.out.drain(..n);
        }
        self.stream.flush().await
    }

    fn queue(&mut self, opcode: u8, data: &[u8]) {
        let out = &mut self.out;
        out.push(0x80 | opcode);
        match u16::try_from(data.len()) {
            Ok(n @ 0..126) => out.push(n as u8),
            Ok(n) => {
                out.push(126);
                out.extend_from_slice(&n.to_be_bytes());
            }
            Err(_) => {
                out.push(127);
                out.extend_from_slice(&(data.len() as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_of_the_standard() {
        let request = "GET /chat HTTP/1.1\r\nHost: x\r\nupgrade: websocket\r\n\
                       Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==";
        assert_eq!(accept_key(request).unwrap(), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert!(accept_key("GET / HTTP/1.1\r\nHost: x").is_err());
        assert!(accept_key("POST / HTTP/1.1\r\nUpgrade: websocket").is_err());
    }

    #[tokio::test]
    async fn messages() {
        let (game, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let mut ws = WebSocket::accept(server).await.unwrap();
            let first = ws.receive().await.unwrap();
            ws.send(&[5; 200]).await.unwrap();
            (first, ws.receive().await.unwrap())
        });
        let (mut read, mut write) = tokio::io::split(game);
        write.write_all(b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: a\r\n\r\n").await.unwrap();
        // "Hello" masked and in two frames with a ping between them, then a goodbye.
        write.write_all(&[0x02, 0x83, 1, 2, 3, 4, b'H' ^ 1, b'e' ^ 2, b'l' ^ 3]).await.unwrap();
        write.write_all(&[0x89, 0x01, 7, 0x80, 0x02, b'l', b'o', 0x88, 0x00]).await.unwrap();
        assert_eq!(server.await.unwrap(), (Some(b"Hello".to_vec()), None));
        let mut got = Vec::new();
        read.read_to_end(&mut got).await.unwrap();
        let body = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(got[body..body + 7], [0x8a, 1, 7, 0x82, 126, 0, 200]);
        assert_eq!(got[got.len() - 2..], [0x88, 0]);
    }
}
