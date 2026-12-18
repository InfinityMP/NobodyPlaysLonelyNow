// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Remote calls: a message names a protocol, a method and a call id, and carries the method's arguments.

use crate::stream::{Malformed, Reader, Result, Writer};

pub const SUCCESS: u32 = 0x0001_0001;

/// Why a call failed, as the game is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub u32);

impl Error {
    pub const NOT_IMPLEMENTED: Self = Self(0x8001_0002);
    pub const INVALID_INDEX: Self = Self(0x8001_0008);
    pub const INVALID_ARGUMENT: Self = Self(0x8001_000a);
    pub const SESSION_VOID: Self = Self(0x8003_0073);
    pub const SESSION_FULL: Self = Self(0x8003_00c8);
    pub const NOT_PARTICIPATED: Self = Self(0x8003_00d4);
    pub const WRONG_PASSWORD: Self = Self(0x8003_00d5);
    pub const ALREADY_PARTICIPATED: Self = Self(0x8003_00d8);
    pub const NOT_FRIEND: Self = Self(0x8003_00da);
    pub const SESSION_CLOSED: Self = Self(0x8003_00db);
    pub const INVALID_OPERATION: Self = Self(0x8003_00d3);
    pub const PERMISSION_DENIED: Self = Self(0x8003_00d9);
    pub const VALIDATION_FAILED: Self = Self(0x8068_0007);
}

impl From<Malformed> for Error {
    fn from(_: Malformed) -> Self {
        Self::INVALID_ARGUMENT
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub protocol: u16,
    pub method: u32,
    pub id: u32,
    pub body: Vec<u8>,
}

fn message(protocol: u16, request: u8, rest: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::new();
    if protocol < 0x7f {
        w.u8(protocol as u8 | request);
    } else {
        w.u8(0x7f | request);
        w.u16(protocol);
    }
    rest(&mut w);
    let mut out = Writer::new();
    out.buffer(&w.finish());
    out.finish()
}

impl Call {
    /// The call in `data`; `None` when it is an answer (this server's own calls expect none).
    pub fn parse(data: &[u8]) -> Result<Option<Self>> {
        let mut outer = Reader::new(data);
        let mut r = Reader::new(outer.buffer()?);
        let first = r.u8()?;
        if first & 0x80 == 0 {
            return Ok(None);
        }
        let protocol = match first & 0x7f {
            0x7f => r.u16()?,
            p => p.into(),
        };
        let (id, method) = (r.u32()?, r.u32()?);
        Ok(Some(Self { protocol, method, id, body: r.rest().to_vec() }))
    }

    pub fn encode(&self) -> Vec<u8> {
        message(self.protocol, 0x80, |w| {
            w.u32(self.id);
            w.u32(self.method);
            w.bytes(&self.body);
        })
    }

    pub fn answer(&self, result: &std::result::Result<Vec<u8>, Error>) -> Vec<u8> {
        message(self.protocol, 0, |w| match result {
            Ok(body) => {
                w.bool(true);
                w.u32(self.id);
                w.u32(self.method | 0x8000);
                w.bytes(body);
            }
            Err(e) => {
                w.bool(false);
                w.u32(e.0);
                w.u32(self.id);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_and_answers() {
        let call = Call { protocol: 0x6d, method: 40, id: 7, body: vec![1, 2] };
        let raw = call.encode();
        assert_eq!(raw, [11, 0, 0, 0, 0xed, 7, 0, 0, 0, 40, 0, 0, 0, 1, 2]);
        assert_eq!(Call::parse(&raw).unwrap(), Some(call.clone()));
        assert_eq!(call.answer(&Ok(vec![3])), [11, 0, 0, 0, 0x6d, 1, 7, 0, 0, 0, 40, 0x80, 0, 0, 3]);
        let failed = call.answer(&Err(Error::SESSION_VOID));
        assert_eq!(failed, [10, 0, 0, 0, 0x6d, 0, 0x73, 0, 3, 0x80, 7, 0, 0, 0]);
        assert_eq!(Call::parse(&failed).unwrap(), None);
        assert!(Call::parse(&raw[..8]).is_err());
        let far = Call { protocol: 0x7f, ..call };
        assert_eq!(Call::parse(&far.encode()).unwrap(), Some(far));
    }
}
