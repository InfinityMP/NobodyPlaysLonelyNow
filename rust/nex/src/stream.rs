// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! NEX's little-endian byte streams.

use std::fmt;

/// The bytes are not what their format says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed data")
    }
}

impl std::error::Error for Malformed {}

pub type Result<T> = std::result::Result<T, Malformed>;

pub struct Reader<'a>(&'a [u8]);

macro_rules! numbers {
    ($($name:ident: $t:ty),*) => {
        impl Reader<'_> {
            $(pub fn $name(&mut self) -> Result<$t> {
                let raw = self.bytes(std::mem::size_of::<$t>())?;
                Ok(<$t>::from_le_bytes(raw.try_into().map_err(|_| Malformed)?))
            })*
        }
        impl Writer {
            $(pub fn $name(&mut self, v: $t) {
                self.0.extend_from_slice(&v.to_le_bytes());
            })*
        }
    };
}
numbers!(u8: u8, u16: u16, u32: u32, u64: u64, i64: i64, f64: f64);

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self(data)
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(Malformed);
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    pub fn buffer(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()?;
        self.bytes(n as usize)
    }

    pub fn string(&mut self) -> Result<String> {
        let n = self.u16()?;
        let raw = self.bytes(n.into())?;
        let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
        String::from_utf8(raw.to_vec()).map_err(|_| Malformed)
    }

    pub fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let n = self.u32()? as usize;
        // Every item takes at least a byte: a count no data can back never reserves memory.
        if n > self.0.len() {
            return Err(Malformed);
        }
        (0..n).map(|_| item(self)).collect()
    }

    /// The next structure's version and contents. Fields a newer version adds at its end are left unread.
    pub fn structure(&mut self) -> Result<(u8, Reader<'a>)> {
        let version = self.u8()?;
        Ok((version, Reader(self.buffer()?)))
    }
}

#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.0.extend_from_slice(v);
    }

    pub fn bool(&mut self, v: bool) {
        self.u8(v.into());
    }

    pub fn buffer(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.bytes(v);
    }

    /// Text with its terminator. Longer than the 16-bit size can say, it is cut at a character.
    pub fn string(&mut self, v: &str) {
        let mut end = v.len().min(usize::from(u16::MAX) - 1);
        while !v.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16 + 1);
        self.bytes(&v.as_bytes()[..end]);
        self.u8(0);
    }

    pub fn list<T>(&mut self, items: &[T], mut item: impl FnMut(&mut Self, &T)) {
        self.u32(items.len() as u32);
        for i in items {
            item(self, i);
        }
    }

    pub fn structure(&mut self, version: u8, fields: impl FnOnce(&mut Self)) {
        let mut inner = Self::new();
        fields(&mut inner);
        self.u8(version);
        self.buffer(&inner.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_carry_their_terminator() {
        let mut w = Writer::new();
        w.string("ab");
        w.string("");
        let data = w.finish();
        assert_eq!(data, [3, 0, b'a', b'b', 0, 1, 0, 0]);
        let mut r = Reader::new(&data);
        assert_eq!((r.string().unwrap(), r.string().unwrap()), ("ab".into(), String::new()));
        assert!(r.is_empty());
    }

    #[test]
    fn lying_sizes_are_refused() {
        assert_eq!(Reader::new(&[0xff, 0xff, 0xff, 0xff, 1]).list(|r| r.u8()), Err(Malformed));
        assert_eq!(Reader::new(&[9, 0, 0, 0, 1]).buffer(), Err(Malformed));
        assert!(Reader::new(&[0, 9, 0, 0, 0]).structure().is_err());
    }
}
