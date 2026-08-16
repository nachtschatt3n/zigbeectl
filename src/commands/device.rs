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

//! `device` subcommands: list / show / rename / remove / stale.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Duration;

use super::Ctx;
use crate::guards;

const DEVICE_COLUMNS: &[&str] = &[
    "ieee_address",
    "friendly_name",
    "type",
    "model",
    "interview_completed",
    "last_seen",
];

/// Read the `bridge/devices` array from the broker.
pub fn read_devices(ctx: &Ctx) -> Result<Vec<Value>> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.read_retained("bridge/devices", ctx.read_timeout())?;
    match v {
        Value::Array(a) => Ok(a),
        other => bail!("expected an array from bridge/devices, got: {other}"),
    }
}

/// Lift `definition.model`/`vendor` to top-level `model`/`vendor` so they render
/// as table columns.
pub fn flatten_device(dev: &Value) -> Value {
    let mut out = dev.clone();
    if let Some(obj) = out.as_object_mut()
        && let Some(def) = dev.get("definition")
    {
        if let Some(model) = def.get("model") {
            obj.insert("model".into(), model.clone());
        }
        if let Some(vendor) = def.get("vendor") {
            obj.insert("vendor".into(), vendor.clone());
        }
    }
    out
}

pub fn list(ctx: &Ctx) -> Result<()> {
    let devices = read_devices(ctx)?;
    let flat: Vec<Value> = devices.iter().map(flatten_device).collect();
    ctx.render(&Value::Array(flat), DEVICE_COLUMNS)
}

pub fn show(ctx: &Ctx, id: &str) -> Result<()> {
    let devices = read_devices(ctx)?;
    match guards::resolve_device(&devices, id) {
        Some(d) => ctx.render(d, &[]),
        None => bail!("no device matching {id:?} in bridge/devices"),
    }
}

pub fn rename(ctx: &Ctx, from: &str, to: &str) -> Result<()> {
    let payload = guards::device_rename_payload(from, to);
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/bridge/request/device/rename: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json("bridge/request/device/rename", &payload)?;
    ctx.note(&format!("renamed {from:?} -> {to:?}"));
    Ok(())
}

pub fn remove(ctx: &Ctx, id: &str, force: bool) -> Result<()> {
    // Force-remove requires the 3-step pre-flight: snapshot the device list,
    // verify the IEEE resolves to a real device, then confirm.
    if force {
        let devices = read_devices(ctx)?;
        let dev = guards::force_remove_preflight(&devices, id)?;
        ctx.note("force-remove pre-flight — target device:");
        ctx.render(dev, &[])?;
        ctx.note(
            "force-remove leaves the device's NV claiming membership; it may keep beaconing.\n\
             This is rarely correct — prefer a soft remove.",
        );
        if ctx.dry_run {
            ctx.note(&format!(
                "[dry-run] would publish to {}/bridge/request/device/remove: {}",
                ctx.cfg.base_topic,
                guards::device_remove_payload(id, true)
            ));
            return Ok(());
        }
        if !guards::confirm(
            &format!("Proceed with FORCE remove of {id:?}?"),
            ctx.assume_yes,
        )? {
            bail!("aborted");
        }
    } else if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/bridge/request/device/remove: {}",
            ctx.cfg.base_topic,
            guards::device_remove_payload(id, false)
        ));
        return Ok(());
    }

    let payload = guards::device_remove_payload(id, force);
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json("bridge/request/device/remove", &payload)?;
    ctx.note(&format!(
        "{} remove requested for {id:?}",
        if force { "FORCE" } else { "soft" }
    ));
    Ok(())
}

pub fn stale(ctx: &Ctx, days: f64) -> Result<()> {
    let devices = read_devices(ctx)?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let threshold_ms = (days * 86_400_000.0) as i64;

    // `bridge/devices` has no `last_seen` on many installs (this one included);
    // the network map's `lastSeen` is the authoritative signal for sleepy/absent
    // devices, so fetch it when any device lacks a bridge-level last_seen.
    let need_map = devices.iter().any(|d| last_seen_ms(d).is_none());
    let mesh = if need_map {
        ctx.note("bridge/devices lacks last_seen; fetching network map for lastSeen…");
        ctx.mqtt()
            .and_then(|m| super::bridge::fetch_mesh(&m, false, ctx.map_timeout()))
            .ok()
    } else {
        None
    };
    let mesh_last_seen = |ieee: &str| -> Option<i64> {
        mesh.as_ref()
            .and_then(|m| super::bridge::mesh_node(m, ieee))
            .and_then(super::bridge::node_last_seen)
    };

    let mut stale: Vec<Value> = Vec::new();
    for d in &devices {
        let ieee = d.get("ieee_address").and_then(|v| v.as_str()).unwrap_or("");
        let (last_ms, source) = match last_seen_ms(d) {
            Some(ms) => (Some(ms), "bridge/devices"),
            None => (mesh_last_seen(ieee), "network-map"),
        };
        if let Some(last_ms) = last_ms {
            let age = now_ms - last_ms;
            if age > threshold_ms {
                let mut row = flatten_device(d);
                if let Some(obj) = row.as_object_mut() {
                    obj.insert(
                        "age_days".into(),
                        serde_json::json!(format!("{:.1}", age as f64 / 86_400_000.0)),
                    );
                    obj.insert("last_seen_source".into(), serde_json::json!(source));
                }
                stale.push(row);
            }
        }
    }
    stale.sort_by(|a, b| {
        let pa: f64 = a["age_days"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        let pb: f64 = b["age_days"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
    });
    ctx.render(
        &Value::Array(stale),
        &[
            "ieee_address",
            "friendly_name",
            "type",
            "age_days",
            "last_seen_source",
        ],
    )
}

/// Read a device's live retained state (`zigbee2mqtt/<friendly_name>`).
pub fn state(ctx: &Ctx, name: &str) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    match mqtt.read_retained(name, ctx.read_timeout()) {
        Ok(v) => ctx.render(&v, &[]),
        Err(e) => bail!(
            "{e}\nNo retained state on zigbee2mqtt/{name}. Z2M only retains device state when \
             `retain: true` is set (globally or per-device) — it is off by default, so a sleepy \
             sensor that hasn't reported recently has no retained message. Enable retain, or use \
             `zigbeectl device availability {name:?}` / `zigbeectl events` to watch live."
        ),
    }
}

/// Read a device's availability (`zigbee2mqtt/<friendly_name>/availability`).
pub fn availability(ctx: &Ctx, name: &str) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.read_retained(&format!("{name}/availability"), ctx.read_timeout())?;
    ctx.render(&v, &[])
}

/// Write attributes to a device (`zigbee2mqtt/<name>/set`).
///
/// This is how device-side settings are changed (e.g. a Tuya soil sensor's
/// `temperature_unit`). Z2M has no response topic for `/set`, so the write is
/// fire-and-forget; verify with `device get` or by watching the next report.
pub fn set(ctx: &Ctx, name: &str, json: &str) -> Result<()> {
    let payload: Value = serde_json::from_str(json)
        .with_context(|| format!("SET payload must be a JSON object, got {json:?}"))?;
    if !payload.is_object() {
        bail!("SET payload must be a JSON object, e.g. '{{\"temperature_unit\":\"celsius\"}}'");
    }
    let topic = format!("{name}/set");
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/{topic}: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json(&topic, &payload)?;
    ctx.note(&format!("set {payload} on {name:?}"));
    Ok(())
}

/// Ask a device to report attributes now (`zigbee2mqtt/<name>/get`).
pub fn get(ctx: &Ctx, name: &str, json: &str) -> Result<()> {
    let payload: Value = serde_json::from_str(json)
        .with_context(|| format!("GET payload must be a JSON object, got {json:?}"))?;
    let topic = format!("{name}/get");
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/{topic}: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json(&topic, &payload)?;
    ctx.note(&format!("requested {payload} from {name:?}"));
    Ok(())
}

/// Re-run the device interview (non-destructive; try this before `db inject`).
pub fn interview(ctx: &Ctx, id: &str) -> Result<()> {
    request(
        ctx,
        "device/interview",
        serde_json::json!({ "id": id }),
        Duration::from_secs(60),
    )
}

/// Re-run device configuration (bindings + reporting).
pub fn configure(ctx: &Ctx, id: &str) -> Result<()> {
    request(
        ctx,
        "device/configure",
        serde_json::json!({ "id": id }),
        Duration::from_secs(45),
    )
}

/// Set per-device options from a JSON object string.
pub fn options(ctx: &Ctx, id: &str, options_json: &str) -> Result<()> {
    let options: Value = serde_json::from_str(options_json)
        .with_context(|| format!("--options must be a JSON object, got {options_json:?}"))?;
    request(
        ctx,
        "device/options",
        serde_json::json!({ "id": id, "options": options }),
        ctx.read_timeout(),
    )
}

/// Bind clusters from one endpoint to another.
pub fn bind(ctx: &Ctx, from: &str, to: &str, clusters: &[String], unbind: bool) -> Result<()> {
    let mut payload = serde_json::json!({ "from": from, "to": to });
    if !clusters.is_empty() {
        payload["clusters"] = serde_json::json!(clusters);
    }
    let sub = if unbind {
        "device/unbind"
    } else {
        "device/bind"
    };
    request(ctx, sub, payload, Duration::from_secs(30))
}

/// Check for or apply an OTA firmware update.
pub fn ota(ctx: &Ctx, id: &str, apply: bool) -> Result<()> {
    if apply
        && !ctx.dry_run
        && !guards::confirm(
            &format!(
                "Start OTA firmware update of {id:?}? This can take many minutes and must not be interrupted."
            ),
            ctx.assume_yes,
        )?
    {
        bail!("aborted");
    }
    let sub = if apply {
        "device/ota_update/update"
    } else {
        "device/ota_update/check"
    };
    let timeout = if apply {
        Duration::from_secs(600)
    } else {
        Duration::from_secs(30)
    };
    request(ctx, sub, serde_json::json!({ "id": id }), timeout)
}

/// Shared request/response helper for `bridge/request/<sub>` → `bridge/response/<sub>`.
fn request(ctx: &Ctx, sub: &str, payload: Value, timeout: Duration) -> Result<()> {
    let req = format!("bridge/request/{sub}");
    let resp = format!("bridge/response/{sub}");
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would request {}/{req}: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    let v = mqtt.request_response(&req, &payload, &resp, timeout)?;
    ctx.render(&v, &[])
}

/// Extract `last_seen` as epoch millis, accepting either a numeric epoch or an
/// ISO-8601 string.
pub fn last_seen_ms(dev: &Value) -> Option<i64> {
    match dev.get("last_seen") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.timestamp_millis()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flatten_lifts_model_and_vendor() {
        let d = json!({
            "ieee_address": "0x1",
            "definition": {"model": "SLZB-06P7", "vendor": "SMLIGHT"}
        });
        let f = flatten_device(&d);
        assert_eq!(f["model"], "SLZB-06P7");
        assert_eq!(f["vendor"], "SMLIGHT");
    }

    #[test]
    fn flatten_tolerates_missing_definition() {
        let d = json!({"ieee_address": "0x1"});
        let f = flatten_device(&d);
        assert_eq!(f["ieee_address"], "0x1");
        assert!(f.get("model").is_none());
    }

    #[test]
    fn last_seen_from_number() {
        assert_eq!(
            last_seen_ms(&json!({"last_seen": 1_700_000_000_000i64})),
            Some(1_700_000_000_000)
        );
    }

    #[test]
    fn last_seen_from_iso() {
        let d = json!({"last_seen": "2026-01-01T00:00:00Z"});
        assert!(last_seen_ms(&d).is_some());
    }

    #[test]
    fn last_seen_missing_is_none() {
        assert_eq!(last_seen_ms(&json!({})), None);
    }
}
