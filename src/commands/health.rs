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
//! being absent from `bridge/devices` (that's by design), and the router is
//! judged by its `bridge/devices` row rather than availability.

use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;

use super::Ctx;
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

pub fn run(ctx: &Ctx) -> Result<()> {
    let mut checks: Vec<Value> = Vec::new();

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
                    format!("ethernet={eth:?} (mesh liveness: use `bridge map`)"),
                ));
            }
            Err(e) => checks.push(check("router http", Status::Info, e.to_string())),
        }
    }

    // Summary (only in table mode; machine formats get the raw array).
    if matches!(ctx.format, crate::output::OutputFormat::Table) {
        let fails = checks.iter().filter(|c| c["status"] == "FAIL").count();
        let warns = checks.iter().filter(|c| c["status"] == "WARN").count();
        ctx.render(
            &Value::Array(checks.clone()),
            &["check", "status", "detail"],
        )?;
        println!();
        println!(
            "summary: {} checks, {} FAIL, {} WARN",
            checks.len(),
            fails,
            warns
        );
        Ok(())
    } else {
        ctx.render(&Value::Array(checks), &["check", "status", "detail"])
    }
}
