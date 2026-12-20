// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! The values and structures the served calls carry.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::stream::{Malformed, Reader, Result, Writer};

/// A station's address: `prudp:/address=...;port=...;PID=...`. Parameters keep their order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationUrl {
    scheme: String,
    params: Vec<(String, String)>,
}

impl StationUrl {
    pub fn parse(text: &str) -> Result<Self> {
        let (scheme, rest) = text.split_once(":/").ok_or(Malformed)?;
        let params = rest
            .split(';')
            .filter(|p| !p.is_empty())
            .map(|p| p.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())).ok_or(Malformed))
            .collect::<Result<_>>()?;
        Ok(Self { scheme: scheme.to_owned(), params })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn number(&self, key: &str) -> Option<u64> {
        self.get(key)?.parse().ok()
    }

    pub fn set(&mut self, key: &str, value: impl fmt::Display) {
        let value = value.to_string();
        match self.params.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => self.params.push((key.to_owned(), value)),
        }
    }
}

impl fmt::Display for StationUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:/", self.scheme)?;
        for (i, (k, v)) in self.params.iter().enumerate() {
            write!(f, "{}{k}={v}", if i == 0 { "" } else { ";" })?;
        }
        Ok(())
    }
}

/// A date packed in 64 bits, in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DateTime(pub u64);

impl DateTime {
    pub fn now() -> Self {
        Self::from_unix(Self::unix_now())
    }

    pub fn unix_now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    pub fn from_unix(secs: u64) -> Self {
        let (days, s) = (secs / 86400, secs % 86400);
        // Days to a civil date, with years that start in March (so a leap day ends its year).
        let z = days + 719_468;
        let (era, doe) = (z / 146_097, z % 146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = era * 400 + yoe + u64::from(month <= 2);
        Self((s % 60) | ((s / 60 % 60) << 6) | ((s / 3600) << 12) | (day << 17) | (month << 22) | (year << 26))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Variant {
    None,
    Int(i64),
    Double(f64),
    Bool(bool),
    Text(String),
    Date(DateTime),
    Uint(u64),
}

impl Variant {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        Ok(match r.u8()? {
            0 => Self::None,
            1 => Self::Int(r.i64()?),
            2 => Self::Double(r.f64()?),
            3 => Self::Bool(r.bool()?),
            4 => Self::Text(r.string()?),
            5 => Self::Date(DateTime(r.u64()?)),
            6 => Self::Uint(r.u64()?),
            _ => return Err(Malformed),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            Self::None => w.u8(0),
            Self::Int(v) => (w.u8(1), w.i64(*v)).1,
            Self::Double(v) => (w.u8(2), w.f64(*v)).1,
            Self::Bool(v) => (w.u8(3), w.bool(*v)).1,
            Self::Text(v) => (w.u8(4), w.string(v)).1,
            Self::Date(v) => (w.u8(5), w.u64(v.0)).1,
            Self::Uint(v) => (w.u8(6), w.u64(*v)).1,
        }
    }
}

pub type Params = Vec<(String, Variant)>;

fn read_params(r: &mut Reader<'_>) -> Result<Params> {
    let (_, mut r) = r.structure()?;
    r.list(|r| Ok((r.string()?, Variant::read(r)?)))
}

fn write_map(w: &mut Writer, params: &Params) {
    w.list(params, |w, (k, v)| {
        w.string(k);
        v.write(w);
    });
}

/// A room, as the game sees it (`Gathering` and `MatchmakeSession`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatchmakeSession {
    pub id: u32,
    pub owner: u64,
    pub host: u64,
    pub min_participants: u16,
    pub max_participants: u16,
    pub participation_policy: u32,
    pub policy_argument: u32,
    pub flags: u32,
    pub state: u32,
    pub description: String,
    pub game_mode: u32,
    pub attribs: Vec<u32>,
    pub open_participation: bool,
    pub matchmake_system: u32,
    pub application_data: Vec<u8>,
    pub num_participants: u32,
    pub progress_score: u8,
    pub session_key: Vec<u8>,
    pub option: u32,
    pub params: Params,
    pub started_time: DateTime,
    pub user_password: String,
    pub refer_gid: u32,
    pub user_password_enabled: bool,
    pub system_password_enabled: bool,
    pub codeword: String,
}

impl MatchmakeSession {
    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        let (_, mut g) = r.structure()?;
        let (_, mut s) = r.structure()?;
        Ok(Self {
            id: g.u32()?,
            owner: g.u64()?,
            host: g.u64()?,
            min_participants: g.u16()?,
            max_participants: g.u16()?,
            participation_policy: g.u32()?,
            policy_argument: g.u32()?,
            flags: g.u32()?,
            state: g.u32()?,
            description: g.string()?,
            game_mode: s.u32()?,
            attribs: s.list(|r| r.u32())?,
            open_participation: s.bool()?,
            matchmake_system: s.u32()?,
            application_data: s.buffer()?.to_vec(),
            num_participants: s.u32()?,
            progress_score: s.u8()?,
            session_key: s.buffer()?.to_vec(),
            option: s.u32()?,
            params: read_params(&mut s)?,
            started_time: DateTime(s.u64()?),
            user_password: s.string()?,
            refer_gid: s.u32()?,
            user_password_enabled: s.bool()?,
            system_password_enabled: s.bool()?,
            codeword: s.string()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.structure(0, |w| {
            w.u32(self.id);
            w.u64(self.owner);
            w.u64(self.host);
            w.u16(self.min_participants);
            w.u16(self.max_participants);
            w.u32(self.participation_policy);
            w.u32(self.policy_argument);
            w.u32(self.flags);
            w.u32(self.state);
            w.string(&self.description);
        });
        w.structure(0, |w| {
            w.u32(self.game_mode);
            w.list(&self.attribs, |w, v| w.u32(*v));
            w.bool(self.open_participation);
            w.u32(self.matchmake_system);
            w.buffer(&self.application_data);
            w.u32(self.num_participants);
            w.u8(self.progress_score);
            w.buffer(&self.session_key);
            w.u32(self.option);
            w.structure(0, |w| write_map(w, &self.params));
            w.u64(self.started_time.0);
            w.string(&self.user_password);
            w.u32(self.refer_gid);
            w.bool(self.user_password_enabled);
            w.bool(self.system_password_enabled);
            w.string(&self.codeword);
        });
    }
}

/// What a search accepts. Numbers are text: empty (any), `n`, or `low,high`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SearchCriteria {
    pub attribs: Vec<String>,
    pub game_mode: String,
    pub min_participants: String,
    pub max_participants: String,
    pub matchmake_system: String,
    pub vacant_only: bool,
    pub exclude_locked: bool,
    pub vacant_participants: u16,
    /// Leave out rooms with a password their owner chose, or one the server made. A search that matches players
    /// leaves both out whatever it says; one that lists rooms leaves them out only when it says so.
    pub exclude_user_password: bool,
    pub exclude_system_password: bool,
    pub refer_gid: u32,
    pub codeword: String,
    /// Of the rooms found, from which one and how many, when the search says.
    pub result_range: Option<(u32, u32)>,
}

impl SearchCriteria {
    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        let (_, mut r) = r.structure()?;
        let mut c = Self {
            attribs: r.list(|r| r.string())?,
            game_mode: r.string()?,
            min_participants: r.string()?,
            max_participants: r.string()?,
            matchmake_system: r.string()?,
            vacant_only: r.bool()?,
            exclude_locked: r.bool()?,
            ..Self::default()
        };
        r.bool()?; // exclude_non_host_pid
        r.u32()?; // selection_method: the closest rating is always taken
        c.vacant_participants = r.u16()?;
        read_params(&mut r)?;
        c.exclude_user_password = r.bool()?;
        c.exclude_system_password = r.bool()?;
        c.refer_gid = r.u32()?;
        c.codeword = r.string()?;
        if !r.is_empty() {
            let (_, mut range) = r.structure()?;
            c.result_range = Some((range.u32()?, range.u32()?));
        }
        Ok(c)
    }
}

/// `AutoMatchmakeParam`: join a room that fits, or open `session`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AutoMatchmake {
    pub session: MatchmakeSession,
    /// A room the player must already be in (0: none).
    pub shared_room: u32,
    pub join_message: String,
    /// Players at this console: guests take a place each.
    pub players: u16,
    pub criteria: Vec<SearchCriteria>,
}

impl AutoMatchmake {
    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        let (_, mut r) = r.structure()?;
        let want = Self::read_room(&mut r)?;
        Ok(Self { criteria: r.list(SearchCriteria::read)?, ..want })
    }

    /// `CreateMatchmakeSessionParam`: the same without a search.
    pub fn read_create(r: &mut Reader<'_>) -> Result<Self> {
        Self::read_room(&mut r.structure()?.1)
    }

    fn read_room(r: &mut Reader<'_>) -> Result<Self> {
        let session = MatchmakeSession::read(r)?;
        r.list(|r| r.u64())?; // other players to bring along
        let shared_room = r.u32()?;
        r.u32()?; // options
        let join_message = r.string()?;
        let players = r.u16()?;
        Ok(Self { session, shared_room, join_message, players, criteria: Vec::new() })
    }
}

/// `JoinMatchmakeSessionParam`: join one room by its id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Join {
    pub room: u32,
    /// A room the player must already be in (0: none).
    pub shared_room: u32,
    /// The player is already in the room, and only asks for it again.
    pub again: bool,
    pub password: String,
    pub message: String,
    pub players: u16,
}

impl Join {
    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        let (_, mut r) = r.structure()?;
        let room = r.u32()?;
        r.list(|r| r.u64())?; // other players to bring along
        let shared_room = r.u32()?;
        r.u32()?; // options
        let again = r.u8()? == 1;
        let password = r.string()?;
        r.string()?; // a system password: no room here has one
        Ok(Self { room, shared_room, again, password, message: r.string()?, players: r.u16()? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notification {
    pub source: u64,
    pub kind: u32,
    pub param1: u64,
    pub param2: u64,
    pub text: String,
    pub param3: u64,
}

impl Notification {
    pub fn write(&self, w: &mut Writer) {
        w.structure(1, |w| {
            w.u64(self.source);
            w.u32(self.kind);
            w.u64(self.param1);
            w.u64(self.param2);
            w.string(&self.text);
            w.u64(self.param3);
            write_map(w, &Vec::new());
        });
    }
}

/// The name and contents of a `DataHolder`, a structure sent with its type.
pub fn read_data_holder<'a>(r: &mut Reader<'a>) -> Result<(String, Reader<'a>)> {
    let name = r.string()?;
    let mut outer = Reader::new(r.buffer()?);
    Ok((name, Reader::new(outer.buffer()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_urls_keep_their_order() {
        let text = "prudp:/address=10.0.0.2;port=50;natm=0";
        let mut url = StationUrl::parse(text).unwrap();
        assert_eq!(url.to_string(), text);
        url.set("port", 60);
        url.set("PID", 7);
        assert_eq!(url.to_string(), "prudp:/address=10.0.0.2;port=60;natm=0;PID=7");
        assert_eq!((url.number("port"), url.number("address"), url.get("x")), (Some(60), None, None));
        assert!(StationUrl::parse("no scheme").is_err());
        assert!(StationUrl::parse("prudp:/novalue").is_err());
    }

    #[test]
    fn dates() {
        let parts = |d: DateTime| {
            let v = d.0;
            (v >> 26, v >> 22 & 15, v >> 17 & 31, v >> 12 & 31, v >> 6 & 63, v & 63)
        };
        assert_eq!(parts(DateTime::from_unix(0)), (1970, 1, 1, 0, 0, 0));
        assert_eq!(parts(DateTime::from_unix(951_782_399)), (2000, 2, 28, 23, 59, 59));
        assert_eq!(parts(DateTime::from_unix(951_782_400)), (2000, 2, 29, 0, 0, 0));
        assert_eq!(parts(DateTime::from_unix(1_735_689_599)), (2024, 12, 31, 23, 59, 59));
    }

    #[test]
    fn sessions_survive_a_round_trip() {
        let s = MatchmakeSession {
            id: 5,
            owner: 1,
            host: 2,
            attribs: vec![1, 2, 3],
            session_key: vec![9; 32],
            params: vec![("@SR".into(), Variant::Bool(true)), ("@GIR".into(), Variant::Int(3))],
            codeword: "x".into(),
            ..Default::default()
        };
        let mut w = Writer::new();
        s.write(&mut w);
        assert_eq!(MatchmakeSession::read(&mut Reader::new(&w.finish())).unwrap(), s);
    }
}
