// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
//! Messages of `nn.npln.leaderboard.v1` and `nn.npln.appconfig.v1` (contracts/), for a game that answers them
//! ([`crate::GameRules::call`]). Field numbers are those of the game program's own serializers.

use crate::value::Fields;
use crate::wire::{self, Msg};

pub const GET_SEASON: &str = "/nn.npln.leaderboard.v1.LeaderboardService/GetSeason";
pub const GET_CATEGORY: &str = "/nn.npln.leaderboard.v1.LeaderboardService/GetCategory";
pub const GET_SCORE: &str = "/nn.npln.leaderboard.v1.LeaderboardService/GetScore";
pub const REGISTER_SCORE: &str = "/nn.npln.leaderboard.v1.LeaderboardService/RegisterScore";
pub const BROWSE: &str = "/nn.npln.leaderboard.v1.LeaderboardService/BrowseLeaderboard";
pub const GET_STORED: &str = "/nn.npln.ugcstore.v1.Ugcstore/GetDocument";
pub const COMMIT_STORED: &str = "/nn.npln.ugcstore.v1.Ugcstore/CommitDocuments";
pub const ISSUE_UPLOAD: &str = "/nn.npln.ugcstore.v1.Ugcstore/IssueUploadUri";
pub const ISSUE_ATTACHMENT: &str = "/nn.npln.ugcstore.v1.Ugcstore/IssueAttachmentUri";
pub const BULK_ISSUE_ATTACHMENT: &str = "/nn.npln.ugcstore.v1.Ugcstore/BulkIssueAttachmentUri";
pub const GET_HOLDER: &str = "/nn.npln.leaderboard.v1.LeaderboardService/GetHolder";
pub const UPDATE_HOLDER: &str = "/nn.npln.leaderboard.v1.LeaderboardService/UpdateHolder";
pub const FIND_CONFIG: &str = "/nn.npln.appconfig.v1.Appconfig/FindApplicationConfig";

/// `LeaderboardCategory {1 name, 2 season, 3 season}`, what a game asks for before it lists past seasons: the current
/// one and the oldest there is (live: it offers all from 3 to 2).
pub fn category(name: &str, current: u32, oldest: u32) -> Vec<u8> {
    Msg::new().bytes(1, name).varint(2, u64::from(current)).varint(3, u64::from(oldest)).into_bytes()
}

/// A season of a category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Season {
    /// `tenants/<t>/categories/<c>/seasons/<n>`.
    pub name: String,
    pub number: u32,
    pub start: u64,
    pub end: u64,
}

impl Season {
    pub fn encode(&self) -> Msg {
        Msg::new()
            .bytes(1, &self.name)
            .msg(4, &wire::seconds(self.start))
            .varint(5, u64::from(self.number))
            .msg(8, &wire::seconds(self.start))
            .msg(9, &wire::seconds(self.end))
    }
}

/// `FindApplicationConfigResponse {1 ApplicationConfig {1 name, 2 id, 3 values, 4 update time, 5 revision}}`.
pub fn application_config(id: &str, values: &Fields, updated: u64, revision: &str) -> Vec<u8> {
    let config = Msg::new()
        .bytes(1, format!("tenants/current/applicationConfigs/{id}"))
        .bytes(2, id)
        .msg(3, &values.encode())
        .msg(4, &wire::seconds(updated))
        .bytes(5, revision);
    Msg::new().msg(1, &config).into_bytes()
}

/// Whose scores a `BrowseLeaderboard` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Browse {
    /// These holders' (user ids).
    Holders(Vec<String>),
    /// `count` around this holder's.
    Around { holder: String, count: usize },
    /// `count` from the place `start` on (1 = the best).
    Range { start: usize, count: usize },
}

/// `BrowseLeaderboardRequest {1 season, oneof: 3 {1 repeated holder}, 4 {1 holder, 2 count}, 5 {1 start, 2 count}}`:
/// the season's name and whose scores. Which of `start` and `count` comes first in 5 is inferred.
pub fn parse_browse(buf: &[u8]) -> Option<(String, Browse)> {
    let season = wire::str_field(buf, 1).ok()??;
    let part = |n| wire::bytes_field(buf, n).ok().flatten();
    let number = |b: &[u8], n| wire::varint_field(b, n).ok().flatten().unwrap_or(0) as usize;
    let tail = |b: &[u8]| String::from_utf8_lossy(b).rsplit('/').next().unwrap_or_default().to_owned();
    let browse = if let Some(b) = part(3) {
        Browse::Holders(wire::repeated_bytes(b, 1).ok()?.into_iter().map(tail).collect())
    } else if let Some(b) = part(4) {
        Browse::Around { holder: tail(wire::bytes_field(b, 1).ok()??), count: number(b, 2) }
    } else {
        let b = part(5).unwrap_or_default();
        Browse::Range { start: number(b, 1).max(1), count: number(b, 2) }
    };
    Some((season, browse))
}

/// One line of a leaderboard.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Score {
    /// User id.
    pub holder: String,
    pub display_name: String,
    pub value: i64,
    pub rank: usize,
    /// Its place in the list: 1, 2, 3... also among equals.
    pub place: usize,
    pub updated: u64,
    /// What the game keeps beside the value.
    pub properties: Fields,
    /// What the game keeps of the player.
    pub holder_properties: Fields,
}

impl Score {
    /// `Score {1 name, 2 holder's name, 3 value, 5 properties, 6 time, 7 Holder {1 name, 3 display name, 4 properties,
    /// 5 user's name}, 8 {1 rank, 2 place}}`. The game knows a player's line by the holder's user (5): without it, it
    /// ignores the line (live). Score's 4 (a string) is left out: what it holds is not known.
    pub fn encode(&self, season: &str) -> Msg {
        let holder = format!("tenants/current/holders/{}", self.holder);
        let player = Msg::new()
            .bytes(1, &holder)
            .bytes(3, &self.display_name)
            .msg(4, &self.holder_properties.encode())
            .bytes(5, format!("tenants/current/users/{}", self.holder));
        Msg::new()
            .bytes(1, format!("{season}/scoreHolders/{}", self.holder))
            .bytes(2, &holder)
            .varint(3, self.value as u64)
            .msg(5, &self.properties.encode())
            .msg(6, &wire::seconds(self.updated))
            .msg(7, &player)
            .msg(8, &Msg::new().varint(1, self.rank as u64).varint(2, self.place as u64))
    }
}

/// `BrowseLeaderboardResponse {1 LeaderboardSnapshot {1 season's name, 2 repeated Score, 5 time, 6 scores in the
/// season}}`. The game aborts on a season name it cannot read (live).
pub fn snapshot(season: &str, scores: &[Score], total: usize, now: u64) -> Vec<u8> {
    let list = scores.iter().fold(Msg::new().bytes(1, season), |m, s| m.msg(2, &s.encode(season)));
    Msg::new().msg(1, &list.msg(5, &wire::seconds(now)).varint(6, total as u64)).into_bytes()
}
