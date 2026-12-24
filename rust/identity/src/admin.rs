// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! What an operator asks of their running server, on the same machine: its admin API, which answers loopback only. The
//! programs' `admin` command.

/// `admin`'s arguments: the config file (`--config`, else `usual`), and the others.
pub fn args<'a>(all: &'a [String], usual: &str) -> Result<(String, Vec<&'a str>), Box<dyn std::error::Error>> {
    let (mut file, mut rest) = (usual.to_string(), Vec::new());
    let mut it = all.iter();
    while let Some(a) = it.next() {
        if a == "--config" {
            file = it.next().ok_or("--config needs a file")?.clone();
        } else {
            rest.push(a.as_str());
        }
    }
    Ok((file, rest))
}

/// Asks the server with these accounts, bound at `bind` with its calls under `prefix`, and prints its answer.
pub async fn run(registry: &config::RegistryCfg, bind: &str, prefix: &str, rest: &[&str], usage: &str) -> Result<(), Box<dyn std::error::Error>> {
    let token_file = registry.admin_token_file.as_ref().ok_or("set [registry] admin_token_file in the config")?;
    let token = std::fs::read_to_string(token_file)?.trim().to_string();
    // The admin API answers loopback only; a 0.0.0.0 bind is reached on
    // 127.0.0.1 (Windows can't connect to 0.0.0.0).
    let mut addr: std::net::SocketAddr = bind.parse().map_err(|_| "bad bind address in the config")?;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let base = format!("http://{addr}{prefix}/admin/profiles");
    let reports = format!("http://{addr}{prefix}/admin/reports");
    let bans = format!("http://{addr}{prefix}/admin/bans");
    let http = reqwest::Client::new();
    let id = |s: &str| s.parse::<i64>().map_err(|_| format!("not a report id: {s}"));
    let res = match rest {
        ["list"] => http.get(&base).bearer_auth(&token).send().await?,
        ["bans"] => http.get(&bans).bearer_auth(&token).send().await?,
        ["unban", target] => {
            http.post(&bans).bearer_auth(&token).json(&serde_json::json!({"action": "unban", "target": target})).send().await?
        }
        ["ban", target, reason @ ..] => {
            let body = serde_json::json!({"action": "ban", "target": target, "reason": reason.join(" ")});
            http.post(&bans).bearer_auth(&token).json(&body).send().await?
        }
        ["reports"] => http.get(&reports).bearer_auth(&token).send().await?,
        ["reports", status] => http.get(&reports).query(&[("status", status)]).bearer_auth(&token).send().await?,
        ["close-report", n, outcome @ ..] => {
            let body = serde_json::json!({"action": "close", "id": id(n)?, "outcome": outcome.join(" ")});
            http.post(&reports).bearer_auth(&token).json(&body).send().await?
        }
        ["delete-report", n] => {
            http.post(&reports).bearer_auth(&token).json(&serde_json::json!({"action": "delete", "id": id(n)?})).send().await?
        }
        [action @ ("register" | "reset-pin" | "release" | "unlink-discord"), name] => {
            http.post(&base).bearer_auth(&token).json(&serde_json::json!({"action": action, "name": name})).send().await?
        }
        _ => return Err(usage.into()),
    };
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("{status}: {}", body["error"]["message"].as_str().unwrap_or("error")).into());
    }
    if let Some(list) = body["bans"].as_array() {
        if list.is_empty() {
            println!("no bans");
        }
        for b in list {
            let when = |k: &str| b[k].as_u64().map(utc).unwrap_or_default();
            let (kind, value, name) = (b["kind"].as_str().unwrap_or(""), b["value"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or(""));
            let what = match kind {
                "ip" if name.is_empty() => format!("ip   {value}"),
                "ip" => format!("ip   {value} (with {name})"),
                _ => format!("name {name}"),
            };
            let ends = if b["expires"].is_null() { "permanent".to_string() } else { format!("until {}", when("expires")) };
            println!("{what}  banned {}  {ends}  {}", when("created"), b["reason"].as_str().unwrap_or(""));
            if let Some(d) = b["detail"].as_str().filter(|d| !d.is_empty()) {
                println!("    {d}");
            }
        }
    } else if let Some(list) = body["reports"].as_array() {
        if list.is_empty() {
            println!("no reports");
        }
        for r in list {
            let when = |k: &str| r[k].as_u64().map(utc).unwrap_or_default();
            println!(
                "#{} {} [{}] {} reported {} (registered {}) for {} ({})",
                r["id"],
                when("created"),
                r["status"].as_str().unwrap_or(""),
                r["reporter"].as_str().unwrap_or(""),
                r["reported"].as_str().unwrap_or(""),
                when("reportedCreated"),
                r["reason"].as_str().unwrap_or(""),
                r["kind"].as_str().unwrap_or("voice"),
            );
            if let Some(d) = r["details"].as_str().filter(|d| !d.is_empty()) {
                println!("    \"{}\"", d.replace('\n', "\n    "));
            }
            if let Some(o) = r["outcome"].as_str() {
                println!("    closed {}: {o}", when("closed"));
            }
        }
    } else if let Some(list) = body["profiles"].as_array() {
        for p in list {
            println!(
                "{:<16} last seen {}{}",
                p["name"].as_str().unwrap_or(""),
                p["lastSeen"],
                if p["reserved"].as_bool() == Some(true) { "  (reserved)" } else { "" }
            );
        }
    } else if let Some(pin) = body["pin"].as_str() {
        println!("{}: PIN {pin}  (give it to the player; it is not shown again)", body["name"].as_str().unwrap_or(""));
    } else {
        println!("done");
    }
    Ok(())
}

/// Seconds since 1970 as `YYYY-MM-DD HH:MM UTC`.
pub fn utc(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(super::utc(1_795_478_400 + 3_660), "2026-11-24 01:01 UTC");
    }
}
