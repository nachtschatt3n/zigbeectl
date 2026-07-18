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

//! `bridge` subcommands: info / state / health / map / devices.
//!
//! Also hosts the reusable network-map helpers ([`fetch_mesh`] and the `mesh_*`
//! accessors) that `health` and `device stale` rely on — the network map is the
//! only reliable signal for router mesh-membership and device `lastSeen` (the
//! router reports `availability:false` by design and `bridge/devices` has no
//! `last_seen` on this install).

use anyhow::{Result, anyhow};
use serde_json::Value;
use std::time::Duration;

use super::Ctx;
use super::device;
use crate::guards;
use crate::mqtt::MqttClient;

/// Request a network map and return the inner `{nodes, links}` object
/// (`data.value` of the response).
pub fn fetch_mesh(mqtt: &MqttClient, routes: bool, timeout: Duration) -> Result<Value> {
    let payload = guards::networkmap_payload(routes);
    let resp = mqtt.request_response(
        "bridge/request/networkmap",
        &payload,
        "bridge/response/networkmap",
        timeout,
    )?;
    resp.get("data")
        .and_then(|d| d.get("value"))
        .cloned()
        .ok_or_else(|| anyhow!("networkmap response missing data.value"))
}

/// The node object for `ieee` in a mesh `{nodes, links}` value.
pub fn mesh_node<'a>(mesh: &'a Value, ieee: &str) -> Option<&'a Value> {
    mesh.get("nodes")?
        .as_array()?
        .iter()
        .find(|n| n.get("ieeeAddr").and_then(|v| v.as_str()) == Some(ieee))
}

/// Count links touching `ieee` (as source or target).
pub fn mesh_link_count(mesh: &Value, ieee: &str) -> usize {
    let hit = |side: &str, l: &Value| {
        l.get(side)
            .and_then(|s| s.get("ieeeAddr"))
            .and_then(|v| v.as_str())
            == Some(ieee)
    };
    mesh.get("links")
        .and_then(|l| l.as_array())
        .map(|links| {
            links
                .iter()
                .filter(|l| hit("source", l) || hit("target", l))
                .count()
        })
        .unwrap_or(0)
}

/// A node's `lastSeen` epoch millis, if present.
pub fn node_last_seen(node: &Value) -> Option<i64> {
    node.get("lastSeen").and_then(|v| v.as_i64())
}

/// A node's `failed` list (e.g. `["lqi","routingTable"]`).
pub fn node_failed(node: &Value) -> Vec<String> {
    node.get("failed")
        .and_then(|f| f.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn info(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.read_retained("bridge/info", ctx.read_timeout())?;
    ctx.render(&v, &[])
}

pub fn state(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.read_retained("bridge/state", ctx.read_timeout())?;
    ctx.render(&v, &[])
}

pub fn health(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    // bridge/health is published periodically; give it a longer window.
    let v = mqtt.read_retained("bridge/health", Duration::from_secs(20))?;
    ctx.render(&v, &[])
}

/// Alias for `device list`.
pub fn devices(ctx: &Ctx) -> Result<()> {
    device::list(ctx)
}

/// Request a network map. In table mode, render a per-node summary (neighbor
/// links, `failed`, lastSeen age); in machine formats, emit the `{nodes, links}`
/// value. A request/response round-trip that can take 30–60s on a busy mesh.
pub fn map(ctx: &Ctx, routes: bool) -> Result<()> {
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would request {}/bridge/request/networkmap: {}",
            ctx.cfg.base_topic,
            guards::networkmap_payload(routes)
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    ctx.note("requesting network map (this can take 30–60s)…");
    let mesh = fetch_mesh(&mqtt, routes, ctx.map_timeout())?;

    if !matches!(ctx.format, crate::output::OutputFormat::Table) {
        return ctx.render(&mesh, &[]);
    }

    // Table summary, one row per node.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let empty = Vec::new();
    let nodes = mesh
        .get("nodes")
        .and_then(|n| n.as_array())
        .unwrap_or(&empty);
    let mut rows: Vec<Value> = nodes
        .iter()
        .map(|n| {
            let ieee = n.get("ieeeAddr").and_then(|v| v.as_str()).unwrap_or("");
            let failed = node_failed(n);
            let age = node_last_seen(n)
                .map(|ms| format!("{:.1}d", (now_ms - ms) as f64 / 86_400_000.0))
                .unwrap_or_else(|| "-".into());
            serde_json::json!({
                "friendly_name": n.get("friendlyName").and_then(|v| v.as_str()).unwrap_or(""),
                "ieee_address": ieee,
                "type": n.get("type").and_then(|v| v.as_str()).unwrap_or(""),
                "links": mesh_link_count(&mesh, ieee),
                "failed": if failed.is_empty() { String::new() } else { failed.join(",") },
                "last_seen": age,
            })
        })
        .collect();
    // Coordinator first, then routers, then the rest — each by descending links.
    rows.sort_by(|a, b| {
        let rank = |t: &Value| match t["type"].as_str() {
            Some("Coordinator") => 0,
            Some("Router") => 1,
            _ => 2,
        };
        rank(a).cmp(&rank(b)).then(
            b["links"]
                .as_i64()
                .unwrap_or(0)
                .cmp(&a["links"].as_i64().unwrap_or(0)),
        )
    });
    ctx.render(
        &Value::Array(rows),
        &[
            "friendly_name",
            "ieee_address",
            "type",
            "links",
            "failed",
            "last_seen",
        ],
    )
}

/// Restart the Zigbee2MQTT process via the bridge (cleaner than a kubectl scale).
pub fn restart(ctx: &Ctx) -> Result<()> {
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/bridge/request/restart",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    if !guards::confirm("Restart Zigbee2MQTT now?", ctx.assume_yes)? {
        anyhow::bail!("aborted");
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json("bridge/request/restart", &serde_json::json!({}))?;
    ctx.note("restart requested");
    Ok(())
}

/// Deterministic self-test via `bridge/request/health_check` (unlike the retained
/// `bridge/health`, this always responds).
pub fn health_check(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.request_response(
        "bridge/request/health_check",
        &serde_json::json!({}),
        "bridge/response/health_check",
        ctx.read_timeout(),
    )?;
    ctx.render(&v, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_mesh() -> Value {
        json!({
            "nodes": [
                {"ieeeAddr": "0xCOORD", "type": "Coordinator"},
                {"ieeeAddr": "0xROUTER", "type": "Router", "failed": ["lqi", "routingTable"], "lastSeen": 1000},
                {"ieeeAddr": "0xEND", "type": "EndDevice", "lastSeen": 2000}
            ],
            "links": [
                {"source": {"ieeeAddr": "0xCOORD"}, "target": {"ieeeAddr": "0xEND"}},
                {"source": {"ieeeAddr": "0xEND"}, "target": {"ieeeAddr": "0xCOORD"}}
            ]
        })
    }

    #[test]
    fn mesh_node_lookup() {
        let m = sample_mesh();
        assert!(mesh_node(&m, "0xROUTER").is_some());
        assert!(mesh_node(&m, "0xNOPE").is_none());
    }

    #[test]
    fn mesh_link_count_counts_both_sides() {
        let m = sample_mesh();
        assert_eq!(mesh_link_count(&m, "0xCOORD"), 2);
        assert_eq!(mesh_link_count(&m, "0xEND"), 2);
        assert_eq!(mesh_link_count(&m, "0xROUTER"), 0); // out of the mesh
    }

    #[test]
    fn node_failed_and_last_seen() {
        let m = sample_mesh();
        let router = mesh_node(&m, "0xROUTER").unwrap();
        assert_eq!(node_failed(router), vec!["lqi", "routingTable"]);
        assert_eq!(node_last_seen(router), Some(1000));
        let end = mesh_node(&m, "0xEND").unwrap();
        assert!(node_failed(end).is_empty());
    }
}
