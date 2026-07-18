// zigbeectl - CLI for operating a Zigbee2MQTT mesh and SLZB hardware
// Copyright (C) 2026 Mathias Uhl <mathiasuhl@gmx.de>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! `logs` — one unified, time-ordered, source-prefixed view across mosquitto,
//! Zigbee2MQTT, and the SLZB adapters.
//!
//! The record model + merge/filter/format are pure functions (unit-tested with
//! synthetic streams). The transports are: `kubectl logs --timestamps` for Z2M
//! and mosquitto history; MQTT `bridge/logging` for live Z2M lines under
//! `--follow`; and the SLZB `/events` SSE stream (`LOG_STR` + firmware/reboot
//! events) for the `coord`/`router` sources under `--follow`. In non-follow mode
//! the SLZB sources fall back to a one-shot `/ha_sensors` telemetry header.

use anyhow::Result;
use std::io::{BufRead, BufReader};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use super::Ctx;
use crate::kube::{Kube, RealRunner, spawn_logs_follow};
use crate::mqtt::parse_payload;
use crate::slzb::{SlzbClient, SseEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s.trim().to_lowercase().as_str() {
            "debug" | "trace" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" | "warning" => Some(Level::Warn),
            "error" | "err" | "fatal" => Some(Level::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Epoch millis if a timestamp was parsed; None sorts to the end.
    pub ts: Option<i64>,
    pub source: String,
    pub level: Option<Level>,
    pub line: String,
}

/// Detect a log level by scanning a line for level keywords.
pub fn detect_level(line: &str) -> Option<Level> {
    let l = line.to_lowercase();
    if l.contains("error") || l.contains("fatal") {
        Some(Level::Error)
    } else if l.contains("warn") {
        Some(Level::Warn)
    } else if l.contains("debug") {
        Some(Level::Debug)
    } else if l.contains("info") {
        Some(Level::Info)
    } else {
        None
    }
}

/// Parse a `kubectl logs --timestamps` line: an RFC3339 prefix then the message.
pub fn parse_kube_line(source: &str, raw: &str) -> Option<LogRecord> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    if raw.trim().is_empty() {
        return None;
    }
    let (ts, line) = match raw.split_once(' ') {
        Some((first, rest)) => match chrono::DateTime::parse_from_rfc3339(first) {
            Ok(dt) => (Some(dt.timestamp_millis()), rest.to_string()),
            Err(_) => (None, raw.to_string()),
        },
        None => (None, raw.to_string()),
    };
    let level = detect_level(&line);
    Some(LogRecord {
        ts,
        source: source.to_string(),
        level,
        line,
    })
}

/// Parse a Z2M `bridge/logging` MQTT payload (`{"level","message"}`).
pub fn parse_z2m_logging(payload: &[u8], now_ms: i64) -> Option<LogRecord> {
    let v = parse_payload(payload).ok()?;
    let message = v.get("message")?.as_str()?.to_string();
    let level = v
        .get("level")
        .and_then(|l| l.as_str())
        .and_then(Level::parse);
    Some(LogRecord {
        ts: Some(now_ms),
        source: "z2m".to_string(),
        level,
        line: message,
    })
}

/// Merge, filter by minimum level and selected sources, and time-order records.
/// Records without a timestamp keep their relative input order at the end.
pub fn merge_and_filter(
    mut records: Vec<LogRecord>,
    min_level: Option<Level>,
    sources: &[String],
) -> Vec<LogRecord> {
    records.retain(|r| {
        let by_source = sources.is_empty() || sources.iter().any(|s| s == &r.source);
        let by_level = match (min_level, r.level) {
            (Some(min), Some(lvl)) => lvl >= min,
            (Some(_), None) => true, // keep unclassified lines
            (None, _) => true,
        };
        by_source && by_level
    });
    // Stable sort: timestamped records ascending, None last, ties keep order.
    records.sort_by(|a, b| match (a.ts, b.ts) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    records
}

const RESET: &str = "\x1b[0m";

fn source_color(source: &str) -> &'static str {
    match source {
        "z2m" => "\x1b[36m",       // cyan
        "mqtt" => "\x1b[35m",      // magenta
        "mosquitto" => "\x1b[33m", // yellow
        "coord" => "\x1b[32m",     // green
        "router" => "\x1b[34m",    // blue
        _ => "\x1b[37m",
    }
}

/// Local `HH:MM:SS` for a record's timestamp, or spaces if it has none.
fn format_time(ts: Option<i64>) -> String {
    match ts.and_then(chrono::DateTime::from_timestamp_millis) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%H:%M:%S")
            .to_string(),
        None => "        ".to_string(),
    }
}

/// Format a record as `HH:MM:SS [source] line`, colored when `use_color`.
pub fn format_record(rec: &LogRecord, use_color: bool) -> String {
    let time = format_time(rec.ts);
    if use_color {
        format!(
            "\x1b[90m{}\x1b[0m {}[{:<9}]{} {}",
            time,
            source_color(&rec.source),
            rec.source,
            RESET,
            rec.line
        )
    } else {
        format!("{} [{:<9}] {}", time, rec.source, rec.line)
    }
}

/// Sources understood by `--source`.
pub fn wanted_sources(spec: Option<&str>) -> Vec<String> {
    match spec {
        None => Vec::new(), // empty = all
        Some(s) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    ctx: &Ctx,
    follow: bool,
    since: Option<&str>,
    tail: Option<u32>,
    source_spec: Option<&str>,
    level: Option<Level>,
) -> Result<()> {
    let sources = wanted_sources(source_spec);
    let use_color = matches!(ctx.format, crate::output::OutputFormat::Table);
    let want = |name: &str| sources.is_empty() || sources.iter().any(|s| s == name);

    if follow {
        return run_follow(ctx, since, &sources, level, use_color);
    }

    let kube = Kube::new(&ctx.cfg.kube, RealRunner);
    let mut records: Vec<LogRecord> = Vec::new();

    // SLZB telemetry headers (not a true log stream yet).
    if want("coord")
        && let Some(coord) = &ctx.cfg.coordinator
    {
        records.push(slzb_status_record("coord", &coord.host));
    }
    if want("router")
        && let Some(router) = &ctx.cfg.router
    {
        records.push(slzb_status_record("router", &router.host));
    }

    if want("z2m") {
        match kube.logs(&ctx.cfg.kube.z2m_deploy, None, since, tail, true) {
            Ok(text) => records.extend(text.lines().filter_map(|l| parse_kube_line("z2m", l))),
            Err(e) => ctx.note(&format!("[z2m] log fetch failed: {e}")),
        }
    }
    if want("mosquitto") {
        let c = ctx.cfg.kube.mosquitto_container.clone();
        match kube.logs(&ctx.cfg.kube.mosquitto_deploy, Some(&c), since, tail, true) {
            Ok(text) => {
                records.extend(text.lines().filter_map(|l| parse_kube_line("mosquitto", l)))
            }
            Err(e) => ctx.note(&format!("[mosquitto] log fetch failed: {e}")),
        }
    }

    let merged = merge_and_filter(records, level, &sources);
    for rec in &merged {
        println!("{}", format_record(rec, use_color));
    }
    Ok(())
}

fn slzb_status_record(source: &str, host: &str) -> LogRecord {
    let line = match SlzbClient::new(host).and_then(|c| c.ha_sensors()) {
        Ok(s) => format!(
            "telemetry ethernet={} uptime={} zb_temp={} (true log stream: pending endpoint mapping)",
            crate::slzb::sensor_field(&s, "ethernet")
                .map(|v| v.to_string())
                .unwrap_or_default(),
            crate::slzb::sensor_field(&s, "uptime")
                .map(|v| v.to_string())
                .unwrap_or_default(),
            crate::slzb::sensor_field(&s, "zb_temp")
                .map(|v| v.to_string())
                .unwrap_or_default(),
        ),
        Err(e) => format!("unreachable: {e}"),
    };
    LogRecord {
        ts: None,
        source: source.to_string(),
        level: None,
        line,
    }
}

/// Map an SLZB SSE event to a log record. `LOG_STR` is a plain log line; other
/// events (firmware progress, reboot, …) are shown as `<EVENT> data`. Ping/empty
/// events are dropped.
pub fn sse_to_record(source: &str, ev: &SseEvent) -> Option<LogRecord> {
    if ev.event.is_empty() && ev.data.trim().is_empty() {
        return None;
    }
    let line = if ev.event == "LOG_STR" || ev.event.is_empty() {
        ev.data.clone()
    } else if ev.data.is_empty() {
        format!("<{}>", ev.event)
    } else {
        format!("<{}> {}", ev.event, ev.data)
    };
    if line.trim().is_empty() {
        return None;
    }
    let level = detect_level(&line);
    Some(LogRecord {
        ts: Some(chrono::Utc::now().timestamp_millis()),
        source: source.to_string(),
        level,
        line,
    })
}

/// Follow mode: fan-out one reader thread per source into a single channel and
/// print in arrival order (global time-ordering isn't possible in a live tail).
fn run_follow(
    ctx: &Ctx,
    since: Option<&str>,
    sources: &[String],
    level: Option<Level>,
    use_color: bool,
) -> Result<()> {
    let want = |name: &str| sources.is_empty() || sources.iter().any(|s| s == name);
    let (tx, rx) = channel::<LogRecord>();

    // kubectl -f children for z2m + mosquitto.
    let mut children = Vec::new();
    let mut spawn_kube =
        |source: &'static str, deploy: String, container: Option<String>| match spawn_logs_follow(
            &ctx.cfg.kube,
            &deploy,
            container.as_deref(),
            since,
        ) {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let txc = tx.clone();
                    std::thread::spawn(move || {
                        let reader = BufReader::new(stdout);
                        for line in reader.lines().map_while(Result::ok) {
                            if let Some(rec) = parse_kube_line(source, &line)
                                && txc.send(rec).is_err()
                            {
                                break;
                            }
                        }
                    });
                }
                children.push(child);
            }
            Err(e) => ctx.note(&format!("[{source}] follow failed: {e}")),
        };
    if want("z2m") {
        spawn_kube("z2m", ctx.cfg.kube.z2m_deploy.clone(), None);
    }
    if want("mosquitto") {
        spawn_kube(
            "mosquitto",
            ctx.cfg.kube.mosquitto_deploy.clone(),
            Some(ctx.cfg.kube.mosquitto_container.clone()),
        );
    }

    // MQTT bridge/logging live stream (structured levels).
    if want("mqtt")
        && let Ok(mqtt) = ctx.mqtt()
    {
        let txc = tx.clone();
        std::thread::spawn(move || {
            let _ = mqtt.subscribe_stream("bridge/logging", None, move |m| {
                let now = chrono::Utc::now().timestamp_millis();
                if let Some(rec) = parse_z2m_logging(&m.payload, now) {
                    let _ = txc.send(rec);
                }
            });
        });
    }

    // SLZB SSE /events live streams (LOG_STR + firmware/reboot events).
    let spawn_slzb = |source: &'static str, host: String| {
        let txc = tx.clone();
        std::thread::spawn(move || {
            if let Ok(client) = SlzbClient::new(&host) {
                let _ = client.stream_events(|ev| {
                    if let Some(rec) = sse_to_record(source, &ev) {
                        let _ = txc.send(rec);
                    }
                });
            }
        });
    };
    if want("coord")
        && let Some(coord) = &ctx.cfg.coordinator
    {
        spawn_slzb("coord", coord.host.clone());
    }
    if want("router")
        && let Some(router) = &ctx.cfg.router
    {
        spawn_slzb("router", router.host.clone());
    }
    drop(tx);

    ctx.note("following logs (Ctrl-C to stop)…");
    // Print until all senders drop (children exit) — effectively until Ctrl-C.
    let deadline = Instant::now() + Duration::from_secs(60 * 60 * 24);
    while let Ok(rec) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        let keep = match (level, rec.level) {
            (Some(min), Some(lvl)) => lvl >= min,
            _ => true,
        };
        if keep {
            println!("{}", format_record(&rec, use_color));
        }
    }
    for mut c in children {
        let _ = c.kill();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_parse_and_order() {
        assert_eq!(Level::parse("WARN"), Some(Level::Warn));
        assert_eq!(Level::parse("nonsense"), None);
        assert!(Level::Error > Level::Warn);
        assert!(Level::Warn > Level::Info);
    }

    #[test]
    fn parse_kube_line_with_timestamp() {
        let rec = parse_kube_line("z2m", "2026-01-01T00:00:01.000Z info: joined device").unwrap();
        assert!(rec.ts.is_some());
        assert_eq!(rec.source, "z2m");
        assert_eq!(rec.level, Some(Level::Info));
        assert_eq!(rec.line, "info: joined device");
    }

    #[test]
    fn parse_kube_line_without_timestamp() {
        let rec = parse_kube_line("mosquitto", "plain line no ts").unwrap();
        assert!(rec.ts.is_none());
        assert_eq!(rec.line, "plain line no ts");
    }

    #[test]
    fn parse_kube_line_empty_is_none() {
        assert!(parse_kube_line("z2m", "   ").is_none());
    }

    #[test]
    fn parse_z2m_logging_payload() {
        let rec = parse_z2m_logging(br#"{"level":"warning","message":"hi"}"#, 42).unwrap();
        assert_eq!(rec.level, Some(Level::Warn));
        assert_eq!(rec.line, "hi");
        assert_eq!(rec.ts, Some(42));
        assert_eq!(rec.source, "z2m");
    }

    fn rec(ts: Option<i64>, source: &str, level: Option<Level>, line: &str) -> LogRecord {
        LogRecord {
            ts,
            source: source.into(),
            level,
            line: line.into(),
        }
    }

    #[test]
    fn merge_orders_by_timestamp_none_last() {
        let input = vec![
            rec(Some(30), "z2m", Some(Level::Info), "third"),
            rec(None, "coord", None, "no-ts"),
            rec(Some(10), "mosquitto", Some(Level::Info), "first"),
            rec(Some(20), "z2m", Some(Level::Info), "second"),
        ];
        let out = merge_and_filter(input, None, &[]);
        assert_eq!(out[0].line, "first");
        assert_eq!(out[1].line, "second");
        assert_eq!(out[2].line, "third");
        assert_eq!(out[3].line, "no-ts");
    }

    #[test]
    fn merge_filters_by_level() {
        let input = vec![
            rec(Some(1), "z2m", Some(Level::Info), "info"),
            rec(Some(2), "z2m", Some(Level::Error), "error"),
            rec(Some(3), "z2m", None, "unclassified"),
        ];
        let out = merge_and_filter(input, Some(Level::Warn), &[]);
        // Error passes, unclassified kept, Info dropped.
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|r| r.line == "error"));
        assert!(out.iter().any(|r| r.line == "unclassified"));
    }

    #[test]
    fn merge_filters_by_source() {
        let input = vec![
            rec(Some(1), "z2m", None, "a"),
            rec(Some(2), "mosquitto", None, "b"),
        ];
        let out = merge_and_filter(input, None, &["mosquitto".into()]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].line, "b");
    }

    #[test]
    fn wanted_sources_parses_csv() {
        assert_eq!(
            wanted_sources(Some("z2m, mosquitto")),
            vec!["z2m", "mosquitto"]
        );
        assert!(wanted_sources(None).is_empty());
    }

    #[test]
    fn sse_log_str_becomes_plain_line() {
        let ev = SseEvent {
            event: "LOG_STR".into(),
            data: "WARN radio reset".into(),
        };
        let r = sse_to_record("coord", &ev).unwrap();
        assert_eq!(r.source, "coord");
        assert_eq!(r.line, "WARN radio reset");
        assert_eq!(r.level, Some(Level::Warn));
    }

    #[test]
    fn sse_other_event_is_tagged() {
        let ev = SseEvent {
            event: "ZB_FW_prgs".into(),
            data: "42".into(),
        };
        assert_eq!(
            sse_to_record("router", &ev).unwrap().line,
            "<ZB_FW_prgs> 42"
        );
        // Empty/ping events are dropped.
        assert!(
            sse_to_record(
                "coord",
                &SseEvent {
                    event: String::new(),
                    data: String::new()
                }
            )
            .is_none()
        );
    }

    #[test]
    fn format_record_shows_time_and_source() {
        let r = rec(Some(1_000), "z2m", Some(Level::Info), "hello");
        let s = format_record(&r, false);
        assert!(s.contains("[z2m"));
        assert!(s.contains("hello"));
        // A parsed timestamp renders as HH:MM:SS.
        assert!(s.contains(':'));
        // A record without a timestamp still formats (blank time column).
        let r2 = rec(None, "coord", None, "telemetry");
        assert!(format_record(&r2, false).contains("[coord"));
    }
}
