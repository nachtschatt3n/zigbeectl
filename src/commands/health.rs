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

//! `health` — aggregate read-only health snapshot across the whole stack.
//!
//! Each check is independent and failure-tolerant: a broker outage still lets the
//! kube/HTTP checks run, and vice-versa. The coordinator is never flagged for
//! being absent from `bridge/devices` (that's by design), and the router's mesh
//! membership is judged by the **network map** (links + `failed` + `lastSeen`) —
//! not availability (false by design) or `ethernet` (core power/LAN only). The
//! map scan adds ~30–60s; `--quick` skips it.

use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;

use super::Ctx;
use super::bridge;
use super::coordinator::tcp_reachable;
use crate::kube::{Kube, RealRunner};
use crate::slzb::SlzbClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
    Info,
}

impl Status {
    fn as_str(&self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
            Status::Info => "INFO",
        }
    }
}

fn check(name: &str, status: Status, detail: impl Into<String>) -> Value {
    json!({ "check": name, "status": status.as_str(), "detail": detail.into() })
}

/// Days without a `lastSeen` update before a router counts as dropped.
const ROUTER_STALE_DAYS: f64 = 2.0;

/// Classify a router's mesh membership from its network-map node.
///
/// The SOP §4f drop fingerprint is **0 links + a stale `lastSeen`** — a `failed`
/// entry on its own is NOT a drop: `routingTable` (and often `lqi`) reads fail
/// routinely on healthy routers, including mains-powered Hue lights. Flagging any
/// `failed` entry produced a FAIL on a router with 12 links seen seconds ago, so
/// `failed` is reported as detail and only *escalated* when links are also absent.
fn router_mesh_status(links: usize, failed: &[String], age_days: Option<f64>) -> (Status, String) {
    let stale = age_days.is_some_and(|d| d > ROUTER_STALE_DAYS);
    match (links, stale) {
        (0, _) => (
            Status::Fail,
            " — NO links: router is not in the mesh (SOP §4f recovery ladder)".into(),
        ),
        (_, true) => (
            Status::Fail,
            format!(" — has links but not heard from in >{ROUTER_STALE_DAYS:.0}d"),
        ),
        _ if failed.iter().any(|f| f == "lqi") => (
            Status::Warn,
            " — in the mesh, but its neighbour table (lqi) could not be read".into(),
        ),
        _ => (Status::Ok, String::new()),
    }
}

/// Returns a process exit code: 0 = all clear, 1 = at least one FAIL.
pub fn run(ctx: &Ctx, quick: bool) -> Result<i32> {
    let mut checks: Vec<Value> = Vec::new();
    let now_ms = chrono::Utc::now().timestamp_millis();

    // --- Kubernetes: pod + HelmRelease ---
    let kube = Kube::new(&ctx.cfg.kube, RealRunner);
    match kube.z2m_pod_ready() {
        Ok(true) => checks.push(check("z2m pod", Status::Ok, "Ready 1/1")),
        Ok(false) => checks.push(check("z2m pod", Status::Fail, "not Ready")),
        Err(e) => checks.push(check(
            "z2m pod",
            Status::Info,
            format!("kubectl error: {e}"),
        )),
    }
    match kube.z2m_helmrelease_ready() {
        Ok(true) => checks.push(check("z2m helmrelease", Status::Ok, "Ready=True")),
        Ok(false) => checks.push(check("z2m helmrelease", Status::Warn, "not Ready")),
        Err(e) => checks.push(check(
            "z2m helmrelease",
            Status::Info,
            format!("kubectl error: {e}"),
        )),
    }

    // --- MQTT: state, permit_join, devices ---
    match ctx.mqtt() {
        Ok(mqtt) => {
            match mqtt.read_retained("bridge/state", ctx.read_timeout()) {
                Ok(v) => {
                    let online = v.get("state").and_then(|s| s.as_str()) == Some("online");
                    checks.push(check(
                        "bridge state",
                        if online { Status::Ok } else { Status::Fail },
                        v.to_string(),
                    ));
                }
                Err(e) => checks.push(check("bridge state", Status::Fail, e.to_string())),
            }

            match mqtt.read_retained("bridge/info", ctx.read_timeout()) {
                Ok(info) => {
                    let permit = info.get("permit_join").and_then(|p| p.as_bool());
                    match permit {
                        Some(false) => checks.push(check("permit_join", Status::Ok, "closed")),
                        Some(true) => checks.push(check(
                            "permit_join",
                            Status::Warn,
                            "OPEN — close it when idle",
                        )),
                        None => checks.push(check("permit_join", Status::Info, "unknown")),
                    }
                }
                Err(e) => checks.push(check("permit_join", Status::Info, e.to_string())),
            }

            match mqtt.read_retained("bridge/devices", ctx.read_timeout()) {
                Ok(Value::Array(devs)) => {
                    let total = devs.len();
                    let failed: Vec<String> = devs
                        .iter()
                        .filter(|d| {
                            d.get("interview_completed").and_then(|v| v.as_bool()) == Some(false)
                        })
                        .filter_map(|d| {
                            d.get("ieee_address")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                        })
                        .collect();
                    checks.push(check(
                        "device inventory",
                        Status::Ok,
                        format!("{total} devices"),
                    ));
                    if failed.is_empty() {
                        checks.push(check("interviews", Status::Ok, "all completed"));
                    } else {
                        checks.push(check(
                            "interviews",
                            Status::Fail,
                            format!("interview_completed=false: {}", failed.join(", ")),
                        ));
                    }
                }
                Ok(_) => checks.push(check(
                    "device inventory",
                    Status::Info,
                    "unexpected payload",
                )),
                Err(e) => checks.push(check("device inventory", Status::Info, e.to_string())),
            }
        }
        Err(e) => checks.push(check("mqtt", Status::Fail, format!("connect failed: {e}"))),
    }

    // --- Coordinator ---
    if let Some(coord) = &ctx.cfg.coordinator {
        let reachable = tcp_reachable(&coord.host, coord.serial_port, Duration::from_secs(2));
        checks.push(check(
            "coordinator serial",
            if reachable { Status::Ok } else { Status::Fail },
            format!(
                "{}:{} {}",
                coord.host,
                coord.serial_port,
                if reachable {
                    "reachable"
                } else {
                    "UNREACHABLE"
                }
            ),
        ));
        if let Ok(slzb) = SlzbClient::new(&coord.host) {
            match slzb.ha_sensors() {
                Ok(s) => {
                    let eth = crate::slzb::sensor_field(&s, "ethernet").and_then(|v| v.as_bool());
                    checks.push(check(
                        "coordinator ethernet",
                        match eth {
                            Some(true) => Status::Ok,
                            Some(false) => Status::Warn,
                            None => Status::Info,
                        },
                        format!("ethernet={eth:?}"),
                    ));
                }
                Err(e) => checks.push(check("coordinator http", Status::Warn, e.to_string())),
            }
        }
    }

    // --- Router ---
    if let Some(router) = &ctx.cfg.router
        && let Ok(slzb) = SlzbClient::new(&router.host)
    {
        match slzb.ha_sensors() {
            Ok(s) => {
                let eth = crate::slzb::sensor_field(&s, "ethernet").and_then(|v| v.as_bool());
                checks.push(check(
                    "router ethernet",
                    match eth {
                        Some(true) => Status::Ok,
                        Some(false) => Status::Warn,
                        None => Status::Info,
                    },
                    format!("ethernet={eth:?} (core power/LAN only — see 'router mesh')"),
                ));
            }
            Err(e) => checks.push(check("router http", Status::Info, e.to_string())),
        }
    }

    // --- Router mesh membership (the authoritative liveness signal) ---
    // ethernet=true only proves the SLZB core is powered/on-LAN; a router can be
    // out of the Zigbee mesh for weeks while still answering HTTP. The network
    // map is the only reliable signal (router availability is false by design).
    if let Some(router) = &ctx.cfg.router
        && let Some(ieee) = router.ieee.as_deref()
    {
        if quick {
            checks.push(check(
                "router mesh",
                Status::Info,
                "skipped (--quick); run `zigbeectl bridge map` for mesh liveness",
            ));
        } else {
            match ctx
                .mqtt()
                .and_then(|m| bridge::fetch_mesh(&m, true, ctx.map_timeout()))
            {
                Ok(mesh) => match bridge::mesh_node(&mesh, ieee) {
                    Some(node) => {
                        let links = bridge::mesh_link_count(&mesh, ieee);
                        let failed = bridge::node_failed(node);
                        let age_days = bridge::node_last_seen(node)
                            .map(|ms| (now_ms - ms) as f64 / 86_400_000.0);
                        let age = age_days
                            .map(|d| format!("{d:.1}d"))
                            .unwrap_or_else(|| "?".into());
                        let (status, note) = router_mesh_status(links, &failed, age_days);
                        checks.push(check(
                            "router mesh",
                            status,
                            format!("{links} links, failed={failed:?}, lastSeen {age}{note}"),
                        ));
                    }
                    // The configured IEEE isn't in the map. Most often this is
                    // config drift, not a missing router: an SLZB that loses its
                    // network NV rejoins under a *different* (sometimes zeroed)
                    // IEEE. List the routers that ARE present so the mismatch is
                    // obvious instead of cryptic.
                    None => {
                        let routers: Vec<String> = mesh
                            .get("nodes")
                            .and_then(|n| n.as_array())
                            .map(|nodes| {
                                nodes
                                    .iter()
                                    .filter(|n| {
                                        n.get("type").and_then(|t| t.as_str()) == Some("Router")
                                    })
                                    .map(|n| {
                                        format!(
                                            "{} ({})",
                                            n.get("ieeeAddr")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("?"),
                                            n.get("friendlyName")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("?")
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        checks.push(check(
                            "router mesh",
                            Status::Warn,
                            format!(
                                "configured router.ieee {ieee} is not in the network map — likely \
                                 config drift (an SLZB that loses its NV rejoins under a new IEEE). \
                                 Routers present: [{}]. Fix with `zigbeectl config set router.ieee <ieee>`.",
                                routers.join(", ")
                            ),
                        ));
                    }
                },
                Err(e) => checks.push(check(
                    "router mesh",
                    Status::Info,
                    format!("network map unavailable: {e}"),
                )),
            }
        }
    }

    let fails = checks.iter().filter(|c| c["status"] == "FAIL").count();
    let warns = checks.iter().filter(|c| c["status"] == "WARN").count();

    // Summary (only in table mode; machine formats get the raw array).
    if matches!(ctx.format, crate::output::OutputFormat::Table) {
        ctx.render(
            &Value::Array(checks.clone()),
            &["check", "status", "detail"],
        )?;
        println!();
        println!(
            "summary: {} checks, {fails} FAIL, {warns} WARN",
            checks.len(),
        );
    } else {
        ctx.render(&Value::Array(checks), &["check", "status", "detail"])?;
    }

    // Exit code so `health` is usable in cron/monitoring: 1 on any FAIL.
    Ok(if fails > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn healthy_router_with_benign_failed_entry_is_ok() {
        // Real case: 12 links, seen seconds ago, only routingTable unreadable.
        // This previously FAILed — the regression this test locks down.
        let (status, _) = router_mesh_status(12, &s(&["routingTable"]), Some(0.0));
        assert_eq!(status, Status::Ok);
    }

    #[test]
    fn no_links_is_a_drop() {
        let (status, note) = router_mesh_status(0, &s(&["lqi", "routingTable"]), Some(44.7));
        assert_eq!(status, Status::Fail);
        assert!(note.contains("NO links"));
    }

    #[test]
    fn links_but_stale_last_seen_is_a_drop() {
        let (status, _) = router_mesh_status(3, &[], Some(9.0));
        assert_eq!(status, Status::Fail);
    }

    #[test]
    fn unreadable_lqi_with_links_is_only_a_warning() {
        let (status, _) = router_mesh_status(1, &s(&["lqi", "routingTable"]), Some(1.4));
        assert_eq!(status, Status::Warn);
    }

    #[test]
    fn clean_router_is_ok_and_missing_last_seen_is_tolerated() {
        assert_eq!(router_mesh_status(5, &[], Some(0.2)).0, Status::Ok);
        // No lastSeen at all must not be treated as stale.
        assert_eq!(router_mesh_status(5, &[], None).0, Status::Ok);
    }
}
