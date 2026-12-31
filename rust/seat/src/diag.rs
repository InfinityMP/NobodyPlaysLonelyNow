// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What a player's game says went wrong for them (a communication error, say), for whoever looks into it: the seat
//! writes it to its log as one line and keeps nothing (`POST /seat/v1/sessions/:id/diag`). The game sees its own
//! errors, which the servers never do: the line puts them beside the lobby's.
//!
//! A report is a flat JSON object: `kind` (what went wrong, the game's word), any fields of the game's (a string, a
//! number, true or false, null, or a list of those), and `log`, the last lines of the game's own log. Addresses in it
//! are cut out ([`redact`]) even when the game has done so, and the seat adds what it knows itself: the player, their
//! lobby room and whether they host it.

use serde_json::{Map, Value};

use crate::limits::Limit;
use crate::roster::RoomView;

/// The largest body taken (axum answers 413 past it).
pub const MAX_BODY: usize = 12 * 1024;
/// One report a minute per player: a second one in the same minute is refused (429), and the game may count it in the next.
pub const PER_PLAYER: Limit = Limit { max: 1, window_ms: 60_000 };
/// And from every player together.
pub const ALL_PLAYERS: Limit = Limit { max: 30, window_ms: 60_000 };

const MAX_FIELDS: usize = 30;
const MAX_KEY: usize = 32;
const MAX_KIND: usize = 32;
const MAX_TEXT: usize = 256;
const MAX_LIST: usize = 16;
pub const MAX_LOG_LINES: usize = 40;
pub const MAX_LOG_LINE: usize = 240;

/// The report as it goes into the log, or why it is refused (400 DATA_INVALID).
pub fn check(body: Value) -> Result<(String, Map<String, Value>), String> {
    let Value::Object(fields) = body else { return Err("a JSON object".into()) };
    if fields.keys().filter(|k| *k != "kind" && *k != "log").count() > MAX_FIELDS {
        return Err(format!("at most {MAX_FIELDS} fields besides kind and log"));
    }
    let kind = match fields.get("kind") {
        Some(Value::String(k)) if word(k, MAX_KIND) => k.clone(),
        _ => return Err(format!("kind: 1 to {MAX_KIND} of a-z, 0-9, _ and -")),
    };
    let mut out = Map::new();
    for (key, v) in fields {
        if key == "kind" {
            continue;
        }
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || key.is_empty() || key.len() > MAX_KEY {
            return Err(format!("{key:?}: a field's name is 1 to {MAX_KEY} of A-Z, a-z, 0-9 and _"));
        }
        let v = if key == "log" {
            match v {
                Value::Array(lines) if lines.len() <= MAX_LOG_LINES && lines.iter().all(Value::is_string) => Value::Array(
                    lines.iter().map(|l| Value::String(text(l.as_str().unwrap_or(""), MAX_LOG_LINE))).collect(),
                ),
                _ => return Err(format!("log: at most {MAX_LOG_LINES} strings")),
            }
        } else {
            match v {
                Value::Array(items) if items.len() <= MAX_LIST && items.iter().all(scalar) => {
                    Value::Array(items.into_iter().map(clean).collect())
                }
                Value::Array(_) => return Err(format!("{key}: a list of at most {MAX_LIST} strings, numbers, true, false or null")),
                Value::Object(_) => return Err(format!("{key}: no objects inside a report")),
                v => clean(v),
            }
        };
        out.insert(key, v);
    }
    Ok((kind, out))
}

fn word(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

fn scalar(v: &Value) -> bool {
    !matches!(v, Value::Array(_) | Value::Object(_))
}

fn clean(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(text(&s, MAX_TEXT)),
        v => v,
    }
}

/// `s` with control characters as spaces and addresses cut out, then at most `max` characters of it (cut first, an
/// address across the cut would keep three of its numbers).
fn text(s: &str, max: usize) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    redact(&s).chars().take(max).collect()
}

/// `s` with every IPv4 or IPv6 address (and its port) as `<ip>`. A run of digits, hex letters, dots, colons and brackets
/// is one when it holds four dot-separated numbers of at most 255, or has three or more colons between hex groups of at
/// most four (a time, 18:52:09, has two).
pub fn redact(s: &str) -> String {
    let addr_char = |c: char| c.is_ascii_hexdigit() || matches!(c, '.' | ':' | '[' | ']');
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if is_addr(run) {
            out.push_str("<ip>");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in s.chars() {
        if addr_char(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn is_addr(run: &str) -> bool {
    let r = run.trim_matches(|c| matches!(c, '[' | ']' | '.' | ':'));
    if r.is_empty() {
        return false;
    }
    if has_quad(r) {
        return true;
    }
    // IPv6: the first group may carry hex letters of the word before it (id2001:db8::1), so only its last four count.
    let mut groups: Vec<&str> = r.split([':', '[', ']']).collect();
    if let Some(g) = groups.first_mut() {
        if g.len() > 4 {
            *g = &g[g.len() - 4..];
        }
    }
    r.matches(':').count() >= 3
        && groups.iter().all(|g| g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit()))
        && r.bytes().any(|b| b.is_ascii_hexdigit())
}

/// Four dot-separated numbers of at most 255 anywhere in `r`, wherever its digits start (d203.0.113.9 too): an IPv4,
/// with or without a port, or inside an IPv6 (::ffff:1.2.3.4).
fn has_quad(r: &str) -> bool {
    let b = r.as_bytes();
    (0..b.len()).filter(|&i| b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit())).any(|i| {
        let mut j = i;
        for group in 1..=4 {
            let s = j;
            while j < b.len() && b[j].is_ascii_digit() && j - s < 4 {
                j += 1;
            }
            if j == s || j - s > 3 || r[s..j].parse::<u16>().map_or(true, |v| v > 255) {
                return false;
            }
            if group == 4 {
                return true;
            }
            if b.get(j) != Some(&b'.') {
                return false;
            }
            j += 1;
        }
        false
    })
}

/// The line the seat logs: the player, what the lobby last said of their room (`-` when it said nothing in the last
/// minute) and whether they are its mesh host (the first of the room's ussids, which come in join order), then the report.
pub fn line(name: &str, room: Option<&RoomView>, platform: Option<u8>, kind: &str, report: &Map<String, Value>) -> String {
    let lobby = room.map(|r| r.lobby.chars().take(8).collect::<String>()).unwrap_or_else(|| "-".into());
    let host = room.map(|r| (r.ussids.first() == Some(&r.ussid)).to_string()).unwrap_or_else(|| "-".into());
    let state = room.and_then(|r| r.state.clone()).unwrap_or_else(|| "-".into());
    let platform = platform.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
    // The game's log last, after its fields (a map prints its keys in order).
    let mut fields = report.clone();
    let log = fields.remove("log").map(|l| format!(" log={l}")).unwrap_or_default();
    let fields = Value::Object(fields);
    format!("diag: {name} kind={kind} lobby={lobby} host={host} room_state={state} platform={platform} report={fields}{log}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn addresses_are_cut_out() {
        assert_eq!(redact("pia: peer 203.0.113.9:5000 joined"), "pia: peer <ip> joined");
        assert_eq!(redact("at [2001:db8::1]:443 and ::ffff:10.0.0.1"), "at <ip> and <ip>");
        assert_eq!(redact("fe80::1ff:fe23:4567:890a%eth0"), "<ip>%eth0");
        // not addresses
        assert_eq!(redact("18:52:09.862 race 1.9.0 v2.1.3 0xdeadbeef"), "18:52:09.862 race 1.9.0 v2.1.3 0xdeadbeef");
        assert_eq!(redact("error 0x8001 at main+0x1a2b3c"), "error 0x8001 at main+0x1a2b3c");
        assert_eq!(redact("999.1.1.1 is no address"), "999.1.1.1 is no address");
        // glued to the word before it
        assert_eq!(redact("id1.2.3.4 nat_d203.0.113.9 0xa1.2.3.4, ip=1.2.3.4,"), "i<ip> nat_<ip> 0x<ip>, ip=<ip>,");
        assert_eq!(redact("bad2001:db8::1 up"), "<ip> up");
    }

    #[test]
    fn an_address_across_the_cut_is_cut_out_first() {
        let line = format!("{}203.0.113.9 tail", "x".repeat(MAX_LOG_LINE - 5));
        let (_, r) = check(json!({"kind": "x", "log": [line]})).unwrap();
        let got = r["log"][0].as_str().unwrap();
        assert!(!got.contains("203.0") && got.len() == MAX_LOG_LINE, "{got}");
    }

    #[test]
    fn a_report_is_flat_and_bounded() {
        let ok = json!({"kind": "comm_error", "error": "0x2b1", "isHost": true, "raceSecs": 31.5, "lobby": null,
                        "frames": ["main+0x10", "main+0x20"], "log": ["a 203.0.113.9 b", "c\u{1}d"]});
        let (kind, r) = check(ok).unwrap();
        assert_eq!(kind, "comm_error");
        assert_eq!(r["log"], json!(["a <ip> b", "c d"]));
        assert!(!r.contains_key("kind"));

        for bad in [
            json!([1]),
            json!({"error": "x"}),
            json!({"kind": "Comm Error"}),
            json!({"kind": "x", "nested": {"a": 1}}),
            json!({"kind": "x", "bad key": 1}),
            json!({"kind": "x", "log": vec!["l"; MAX_LOG_LINES + 1]}),
            json!({"kind": "x", "log": [1]}),
            json!({"kind": "x", "frames": vec![1; MAX_LIST + 1]}),
            json!({"kind": "x", "frames": [[1]]}),
        ] {
            assert!(check(bad.clone()).is_err(), "{bad}");
        }
        let (_, r) = check(json!({"kind": "x", "note": "y".repeat(1000), "log": ["z".repeat(1000)]})).unwrap();
        assert_eq!(r["note"].as_str().unwrap().len(), MAX_TEXT);
        assert_eq!(r["log"][0].as_str().unwrap().len(), MAX_LOG_LINE);
    }

    #[test]
    fn the_line_says_the_room_and_the_host() {
        let room = RoomView { lobby: "9836b38d-40c4-41a1-9b7b-32f001bcfa38".into(), ussid: 30, ussids: vec![30, 49], state: Some("choosing".into()), ..Default::default() };
        let (kind, r) = check(json!({"kind": "comm_error", "error": "0x2b1"})).unwrap();
        assert_eq!(
            line("Ana", Some(&room), Some(1), &kind, &r),
            r#"diag: Ana kind=comm_error lobby=9836b38d host=true room_state=choosing platform=1 report={"error":"0x2b1"}"#
        );
        let guest = RoomView { ussid: 49, ..room };
        assert!(line("Bia", Some(&guest), None, &kind, &r).contains("host=false room_state=choosing platform=-"));
        assert!(line("Cid", None, None, &kind, &r).contains("lobby=- host=- room_state=-"));
        let (kind, r) = check(json!({"kind": "comm_error", "log": ["a", "b"], "zeta": 1, "error": "e"})).unwrap();
        assert!(line("Ana", None, None, &kind, &r).ends_with(r#"report={"error":"e","zeta":1} log=["a","b"]"#));
    }
}
