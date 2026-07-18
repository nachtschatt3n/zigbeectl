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

//! The safety layer: encodes the hard rules from `docs/sops/zigbee2mqtt.md` so
//! they are enforced by construction, not by memory.
//!
//! - `permit_join` close can only ever emit `{"time":0}` (never `{"value":false}`,
//!   which the SOP notes silently leaves the window open).
//! - `device/remove --force` requires the target IEEE to resolve to a real listed
//!   device (the 3-step pre-flight) plus explicit confirmation.
//! - There is no payload builder for the SLZB Flash-Mode / radio-mode action.
//! - DB mutations require a fresh snapshot first.

use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::io::{self, Write};

/// Build the `permit_join` OPEN payload. `time` is the window in seconds.
pub fn permit_join_open_payload(time: u16) -> Value {
    json!({ "value": true, "time": time })
}

/// Build the `permit_join` CLOSE payload. This is the ONLY close payload the tool
/// can produce — `{"time":0}` — because `{"value":false}` is silently ignored by
/// Zigbee2MQTT (SOP §4a).
pub fn permit_join_close_payload() -> Value {
    json!({ "time": 0 })
}

/// Build a `device/remove` payload. `force` is only ever set true after the
/// pre-flight in [`force_remove_preflight`].
pub fn device_remove_payload(id: &str, force: bool) -> Value {
    if force {
        json!({ "id": id, "force": true })
    } else {
        json!({ "id": id })
    }
}

pub fn device_rename_payload(from: &str, to: &str) -> Value {
    json!({ "from": from, "to": to })
}

pub fn networkmap_payload(routes: bool) -> Value {
    json!({ "type": "raw", "routes": routes })
}

/// Find a device in a `bridge/devices` array by IEEE address or friendly name.
pub fn resolve_device<'a>(devices: &'a [Value], id: &str) -> Option<&'a Value> {
    devices.iter().find(|d| {
        d.get("ieee_address").and_then(|v| v.as_str()) == Some(id)
            || d.get("friendly_name").and_then(|v| v.as_str()) == Some(id)
    })
}

/// The 3-step force-remove pre-flight: the target must resolve to a real device.
/// Returns the matched device (for display) or a descriptive error.
pub fn force_remove_preflight<'a>(devices: &'a [Value], id: &str) -> Result<&'a Value> {
    match resolve_device(devices, id) {
        Some(d) => Ok(d),
        None => bail!(
            "force-remove pre-flight failed: {id:?} does not match any device in bridge/devices.\n\
             A force-remove of a non-existent device can leave a ghost beaconing on the mesh.\n\
             Run `zigbeectl device list` to confirm the IEEE/friendly-name, or use a soft remove."
        ),
    }
}

/// Ensure a DB snapshot was taken this invocation before a mutating DB op.
pub fn require_snapshot(snapshot_taken: bool) -> Result<()> {
    if !snapshot_taken {
        bail!(
            "refusing to mutate /data/database.db without a fresh snapshot this run.\n\
             `zigbeectl db inject|rollback` always snapshots first — this is a bug if you see it."
        );
    }
    Ok(())
}

/// Prompt for confirmation on a guarded action. Returns Ok(true) to proceed.
/// `assume_yes` (from `--yes`) skips the prompt. Reads a line from stdin.
pub fn confirm(prompt: &str, assume_yes: bool) -> Result<bool> {
    if assume_yes {
        return Ok(true);
    }
    print!("{prompt} [y/N] ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let answer = line.trim().to_lowercase();
    Ok(answer == "y" || answer == "yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn close_payload_is_always_time_zero() {
        let p = permit_join_close_payload();
        assert_eq!(p, json!({"time": 0}));
        // It must never contain a `value:false` form.
        assert!(p.get("value").is_none());
    }

    #[test]
    fn open_payload_shape() {
        assert_eq!(
            permit_join_open_payload(254),
            json!({"value": true, "time": 254})
        );
    }

    #[test]
    fn remove_payload_soft_vs_force() {
        assert_eq!(device_remove_payload("0x1", false), json!({"id": "0x1"}));
        assert_eq!(
            device_remove_payload("0x1", true),
            json!({"id": "0x1", "force": true})
        );
    }

    #[test]
    fn resolve_device_by_ieee_and_name() {
        let devs = vec![
            json!({"ieee_address": "0xAAA", "friendly_name": "Kitchen"}),
            json!({"ieee_address": "0xBBB", "friendly_name": "Hallway"}),
        ];
        assert!(resolve_device(&devs, "0xBBB").is_some());
        assert!(resolve_device(&devs, "Kitchen").is_some());
        assert!(resolve_device(&devs, "0xZZZ").is_none());
    }

    #[test]
    fn force_preflight_rejects_unknown() {
        let devs = vec![json!({"ieee_address": "0xAAA"})];
        assert!(force_remove_preflight(&devs, "0xAAA").is_ok());
        let err = force_remove_preflight(&devs, "0xZZZ")
            .unwrap_err()
            .to_string();
        assert!(err.contains("pre-flight failed"));
    }

    #[test]
    fn snapshot_guard() {
        assert!(require_snapshot(true).is_ok());
        assert!(require_snapshot(false).is_err());
    }

    #[test]
    fn confirm_yes_shortcircuits() {
        assert!(confirm("proceed?", true).unwrap());
    }

    #[test]
    fn networkmap_payload_shape() {
        assert_eq!(
            networkmap_payload(true),
            json!({"type": "raw", "routes": true})
        );
    }
}
