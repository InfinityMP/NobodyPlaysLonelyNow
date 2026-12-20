// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! PRUDP Lite, the server's side of one connection, without any I/O.
//!
//! The stream below is TCP (a WebSocket), so packets come whole and in order: nothing is ever sent again, and the
//! acknowledgements a game batches for seconds are read and dropped. A peer that went away shows as silence, which is
//! for whoever owns the socket to time.

use hmac::Mac;

use crate::kerberos::{hmac_md5, md5};
use crate::stream::{Malformed, Reader, Result, Writer};

const SYN: u16 = 0;
const CONNECT: u16 = 1;
const DATA: u16 = 2;
const DISCONNECT: u16 = 3;
const PING: u16 = 4;
/// The keep-alive some games send over a stream in place of PING, answered the same way.
const STREAM_PING: u16 = 8;

const ACK: u16 = 0x1;
const RELIABLE: u16 = 0x2;
const NEED_ACK: u16 = 0x4;
const HAS_SIZE: u16 = 0x8;
const MULTI_ACK: u16 = 0x200;

const OPTION_SUPPORT: u8 = 0;
const OPTION_CONNECTION_SIGNATURE: u8 = 1;
const OPTION_LITE_SIGNATURE: u8 = 128;

const MAGIC: u8 = 0x80;
const HEADER: usize = 12;
const MINOR_VERSION: u32 = 5;
const FRAGMENT: usize = 1300;
/// The most bytes a message may take once its fragments are together.
const MAX_MESSAGE: usize = 256 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
struct Packet {
    kind: u16,
    flags: u16,
    /// Stream types of the source (high half) and the destination.
    types: u8,
    source_port: u8,
    dest_port: u8,
    fragment: u8,
    id: u16,
    support: Option<u32>,
    connection_signature: Option<[u8; 16]>,
    lite_signature: Option<[u8; 16]>,
    payload: Vec<u8>,
}

impl Packet {
    /// The packet `buf` starts with and its size; `None` while it is not all there.
    fn decode(buf: &[u8]) -> Result<Option<(Self, usize)>> {
        if buf.first().is_some_and(|b| *b != MAGIC) {
            return Err(Malformed);
        }
        if buf.len() < HEADER {
            return Ok(None);
        }
        let mut r = Reader::new(&buf[1..]);
        let (options, payload) = (usize::from(r.u8()?), usize::from(r.u16()?));
        let size = HEADER + options + payload;
        if buf.len() < size {
            return Ok(None);
        }
        let mut p = Self {
            types: r.u8()?,
            source_port: r.u8()?,
            dest_port: r.u8()?,
            fragment: r.u8()?,
            ..Self::default()
        };
        let type_flags = r.u16()?;
        (p.kind, p.flags) = (type_flags & 0xf, type_flags >> 4);
        p.id = r.u16()?;
        let mut o = Reader::new(r.bytes(options)?);
        while !o.is_empty() {
            let (kind, n) = (o.u8()?, o.u8()?);
            let value = o.bytes(n.into())?;
            match kind {
                OPTION_SUPPORT => p.support = Some(u32::from_le_bytes(value.try_into().map_err(|_| Malformed)?)),
                OPTION_CONNECTION_SIGNATURE => {
                    p.connection_signature = Some(value.try_into().map_err(|_| Malformed)?);
                }
                OPTION_LITE_SIGNATURE => p.lite_signature = Some(value.try_into().map_err(|_| Malformed)?),
                _ => {}
            }
        }
        p.payload = r.bytes(payload)?.to_vec();
        Ok(Some((p, size)))
    }

    fn encode(&self) -> Vec<u8> {
        let mut o = Writer::new();
        if let Some(v) = self.support {
            o.u8(OPTION_SUPPORT);
            o.u8(4);
            o.u32(v);
        }
        for (kind, v) in [
            (OPTION_CONNECTION_SIGNATURE, &self.connection_signature),
            (OPTION_LITE_SIGNATURE, &self.lite_signature),
        ] {
            if let Some(v) = v {
                o.u8(kind);
                o.u8(16);
                o.bytes(v);
            }
        }
        let o = o.finish();
        let mut w = Writer::new();
        w.u8(MAGIC);
        w.u8(o.len() as u8);
        w.u16(self.payload.len() as u16);
        w.u8(self.types);
        w.u8(self.source_port);
        w.u8(self.dest_port);
        w.u8(self.fragment);
        w.u16(self.kind | self.flags << 4);
        w.u16(self.id);
        w.bytes(&o);
        w.bytes(&self.payload);
        w.finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    /// The game knows our signature.
    Greeted,
    Connected,
    Closed,
}

/// Decides a CONNECT: given the port asked for and the request, the answer to send.
pub type Login<'a> = dyn FnMut(u8, &[u8]) -> Result<Vec<u8>> + 'a;

pub struct Connection {
    access_key: [u8; 16],
    signature: [u8; 16],
    state: State,
    types: u8,
    local_port: u8,
    remote_port: u8,
    buffer: Vec<u8>,
    message: Vec<u8>,
    next_in: u16,
    next_out: u16,
    next_ping: u16,
    connect_ack: Vec<u8>,
    out: Vec<Vec<u8>>,
}

impl Connection {
    pub fn new(access_key: &str) -> Self {
        Self {
            access_key: md5(&[access_key.as_bytes()]),
            signature: rand::random(),
            state: State::New,
            types: 0,
            local_port: 0,
            remote_port: 0,
            buffer: Vec::new(),
            message: Vec::new(),
            next_in: 2, // CONNECT was 1
            next_out: 1,
            next_ping: 1,
            connect_ack: Vec::new(),
            out: Vec::new(),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    pub fn is_connected(&self) -> bool {
        self.state == State::Connected
    }

    /// The packets to send, in order.
    pub fn take_outgoing(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.out)
    }

    /// Takes what the socket read and answers the messages it completes. After an error the connection is of no use.
    pub fn receive(&mut self, data: &[u8], login: &mut Login<'_>) -> Result<Vec<Vec<u8>>> {
        self.buffer.extend_from_slice(data);
        let mut messages = Vec::new();
        let mut used = 0;
        while let Some((packet, size)) = Packet::decode(&self.buffer[used..])? {
            used += size;
            if self.state != State::Closed {
                self.packet(packet, login, &mut messages)?;
            }
        }
        self.buffer.drain(..used);
        Ok(messages)
    }

    fn packet(&mut self, p: Packet, login: &mut Login<'_>, messages: &mut Vec<Vec<u8>>) -> Result<()> {
        if p.flags & (ACK | MULTI_ACK) != 0 {
            return Ok(());
        }
        match (p.kind, self.state) {
            (SYN, State::New | State::Greeted) => {
                let minor = (p.support.ok_or(Malformed)? & 0xff).min(MINOR_VERSION);
                self.types = p.types.rotate_left(4);
                (self.local_port, self.remote_port) = (p.dest_port, p.source_port);
                self.state = State::Greeted;
                let mut ack = self.answer(&p);
                ack.support = Some(minor); // and none of the optional functions
                ack.connection_signature = Some(self.signature);
                self.out.push(ack.encode());
            }
            (_, State::New) => return Err(Malformed),
            _ if (p.source_port, p.dest_port) != (self.remote_port, self.local_port) => return Err(Malformed),
            (CONNECT, State::Greeted) => {
                let signature = p.lite_signature.ok_or(Malformed)?;
                hmac_md5(&self.access_key, &[&self.access_key, &self.signature])
                    .verify_slice(&signature)
                    .map_err(|_| Malformed)?;
                let support = p.support.filter(|s| *s <= MINOR_VERSION).ok_or(Malformed)?;
                if p.id != 1 || p.fragment != 0 {
                    return Err(Malformed);
                }
                let mut ack = self.answer(&p);
                ack.flags |= HAS_SIZE;
                ack.support = Some(support);
                ack.payload = login(self.local_port, &p.payload)?;
                self.state = State::Connected;
                self.connect_ack = ack.encode();
                self.out.push(self.connect_ack.clone());
            }
            (CONNECT, State::Connected) => self.out.push(self.connect_ack.clone()),
            (DATA | DISCONNECT | PING | STREAM_PING, State::Connected) => {
                if p.flags & NEED_ACK != 0 {
                    let ack = self.answer(&p).encode();
                    // Nobody answers the acknowledgement of a goodbye: games expect it three times.
                    for _ in 0..if p.kind == DISCONNECT { 3 } else { 1 } {
                        self.out.push(ack.clone());
                    }
                }
                if p.flags & RELIABLE != 0 {
                    match p.id.wrapping_sub(self.next_in) as i16 {
                        0 => self.next_in = self.next_in.wrapping_add(1),
                        ..0 => return Ok(()), // sent again
                        _ => return Err(Malformed),
                    }
                }
                match p.kind {
                    DISCONNECT => self.state = State::Closed,
                    DATA if p.flags & RELIABLE != 0 => {
                        self.message.extend_from_slice(&p.payload);
                        if self.message.len() > MAX_MESSAGE {
                            return Err(Malformed);
                        }
                        if p.fragment == 0 {
                            messages.push(std::mem::take(&mut self.message));
                        }
                    }
                    _ => {}
                }
            }
            // A stream carries whole packets: one of a kind not known here is left unanswered, not taken for garbage.
            (kind, State::Connected) if !matches!(kind, SYN | CONNECT) => {
                tracing::debug!(kind, flags = p.flags, "a packet of a kind not known here");
            }
            _ => return Err(Malformed),
        }
        Ok(())
    }

    fn outgoing(&self, kind: u16, flags: u16, id: u16) -> Packet {
        Packet {
            kind,
            flags,
            id,
            types: self.types,
            source_port: self.local_port,
            dest_port: self.remote_port,
            ..Packet::default()
        }
    }

    fn answer(&self, p: &Packet) -> Packet {
        Packet { fragment: p.fragment, ..self.outgoing(p.kind, ACK, p.id) }
    }

    pub fn send(&mut self, message: &[u8]) {
        if self.state != State::Connected {
            return;
        }
        let mut parts = message.chunks(FRAGMENT).peekable();
        let mut fragment = 1u8;
        while let Some(part) = parts.next() {
            let mut p = self.outgoing(DATA, RELIABLE | NEED_ACK | HAS_SIZE, self.next_out);
            self.next_out = self.next_out.wrapping_add(1);
            p.fragment = if parts.peek().is_some() { fragment } else { 0 };
            fragment = fragment.checked_add(1).unwrap_or(1);
            p.payload = part.to_vec();
            self.out.push(p.encode());
        }
    }

    pub fn ping(&mut self) {
        if self.state == State::Connected {
            let p = self.outgoing(PING, NEED_ACK, self.next_ping);
            self.next_ping = self.next_ping.wrapping_add(1);
            self.out.push(p.encode());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(raw: &[u8]) -> Packet {
        let (p, size) = Packet::decode(raw).unwrap().unwrap();
        assert_eq!(size, raw.len());
        p
    }

    fn from_game(kind: u16, flags: u16, id: u16) -> Packet {
        Packet { kind, flags, id, types: 0xaa, source_port: 31, dest_port: 2, ..Packet::default() }
    }

    fn receive(c: &mut Connection, p: &Packet) -> Result<Vec<Vec<u8>>> {
        c.receive(&p.encode(), &mut |port, request| {
            assert_eq!((port, request), (2, &b"login"[..]));
            Ok(b"welcome".to_vec())
        })
    }

    fn connected() -> Connection {
        let mut c = Connection::new("key");
        receive(&mut c, &Packet { support: Some(0x1ff05), ..from_game(SYN, NEED_ACK, 0) }).unwrap();
        let ack = decode(&c.take_outgoing()[0]);
        assert_eq!((ack.kind, ack.flags, ack.source_port, ack.dest_port), (SYN, ACK, 2, 31));
        assert_eq!(ack.support, Some(5));
        let key = md5(&[b"key"]);
        let sig = hmac_md5(&key, &[&key, &ack.connection_signature.unwrap()]).finalize().into_bytes();
        let connect = Packet {
            support: Some(5),
            lite_signature: Some(sig.into()),
            payload: b"login".to_vec(),
            ..from_game(CONNECT, RELIABLE | NEED_ACK | HAS_SIZE, 1)
        };
        receive(&mut c, &connect).unwrap();
        assert!(c.is_connected());
        assert_eq!(decode(&c.take_outgoing()[0]).payload, b"welcome");
        c
    }

    fn data(id: u16, fragment: u8, payload: &[u8]) -> Packet {
        Packet { fragment, payload: payload.to_vec(), ..from_game(DATA, RELIABLE | NEED_ACK | HAS_SIZE, id) }
    }

    #[test]
    fn messages_both_ways() {
        let mut c = connected();
        assert!(receive(&mut c, &data(2, 1, b"ab")).unwrap().is_empty());
        assert_eq!(receive(&mut c, &data(3, 0, b"cd")).unwrap(), [b"abcd".to_vec()]);
        assert!(receive(&mut c, &data(3, 0, b"cd")).unwrap().is_empty(), "sent again");
        let acks: Vec<_> = c.take_outgoing().iter().map(|p| decode(p)).map(|p| (p.flags, p.id, p.fragment)).collect();
        assert_eq!(acks, [(ACK, 2, 1), (ACK, 3, 0), (ACK, 3, 0)]);

        c.send(&[1; FRAGMENT * 2 + 1]);
        let sent: Vec<_> = c.take_outgoing().iter().map(|p| decode(p)).collect();
        assert_eq!(sent.iter().map(|p| (p.id, p.fragment)).collect::<Vec<_>>(), [(1, 1), (2, 2), (3, 0)]);
        assert_eq!(sent[2].payload.len(), 1);
    }

    #[test]
    fn packets_may_come_in_pieces_and_batched_acks_are_dropped() {
        let mut c = connected();
        let ack = Packet { payload: vec![0, 0, 9, 0], ..from_game(DATA, MULTI_ACK | HAS_SIZE, 0) };
        let raw = [ack.encode(), data(2, 0, b"hi").encode()].concat();
        let mut got = Vec::new();
        for b in raw {
            got.extend(c.receive(&[b], &mut |_, _| unreachable!()).unwrap());
        }
        assert_eq!(got, [b"hi".to_vec()]);
        assert_eq!(c.take_outgoing().len(), 1);
    }

    #[test]
    fn a_stream_s_keep_alive_is_answered_and_unknown_kinds_are_left() {
        let mut c = connected();
        assert!(receive(&mut c, &from_game(STREAM_PING, NEED_ACK, 7)).unwrap().is_empty());
        let acks: Vec<_> = c.take_outgoing().iter().map(|p| decode(p)).map(|p| (p.kind, p.flags, p.id)).collect();
        assert_eq!(acks, [(STREAM_PING, ACK, 7)]);
        assert!(receive(&mut c, &from_game(STREAM_PING, 0, 8)).unwrap().is_empty());
        assert!(receive(&mut c, &from_game(9, NEED_ACK, 1)).unwrap().is_empty());
        assert!(c.take_outgoing().is_empty(), "no acknowledgement asked, and a kind not known");
        assert_eq!(receive(&mut c, &data(2, 0, b"still")).unwrap(), [b"still".to_vec()]);
        let mut before = Connection::new("key");
        assert!(receive(&mut before, &from_game(STREAM_PING, NEED_ACK, 1)).is_err(), "not before it connected");
    }

    #[test]
    fn a_goodbye_closes() {
        let mut c = connected();
        receive(&mut c, &from_game(DISCONNECT, RELIABLE | NEED_ACK, 2)).unwrap();
        assert!(c.is_closed());
        assert_eq!(c.take_outgoing().len(), 3);
        c.send(b"late");
        assert!(c.take_outgoing().is_empty());
    }

    #[test]
    fn what_breaks_the_protocol_is_refused() {
        let mut c = Connection::new("key");
        assert!(receive(&mut c, &data(2, 0, b"early")).is_err());
        let mut c = Connection::new("key");
        receive(&mut c, &Packet { support: Some(5), ..from_game(SYN, NEED_ACK, 0) }).unwrap();
        let forged = Packet {
            support: Some(5),
            lite_signature: Some([0; 16]),
            ..from_game(CONNECT, RELIABLE | NEED_ACK, 1)
        };
        assert!(receive(&mut c, &forged).is_err());
        assert!(receive(&mut connected(), &data(9, 0, b"gap")).is_err());
        assert!(Connection::new("key").receive(b"GET /", &mut |_, _| unreachable!()).is_err());
    }
}
