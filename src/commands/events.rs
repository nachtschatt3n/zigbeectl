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

//! `events` — stream `bridge/event` live (device joins/interviews/leaves), the
//! feedback you want while pairing.

use anyhow::Result;
use serde_json::Value;
use std::time::Instant;

use super::Ctx;
use crate::mqtt::{MqttClient, parse_payload};

/// Format one `bridge/event` payload as a concise human line.
pub fn format_event(v: &Value) -> String {
    let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("event");
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    let ieee = data
        .get("ieee_address")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let name = data
        .get("friendly_name")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let extra = data
        .get("status")
        .and_then(|x| x.as_str())
        .map(|s| format!(" status={s}"))
        .unwrap_or_default();
    format!("{kind:<28} {name} {ieee}{extra}")
        .trim_end()
        .to_string()
}

/// Stream events until `deadline` (or indefinitely). Shared by `events` and
/// `permit-join open --watch`.
pub fn stream(ctx: &Ctx, mqtt: &MqttClient, deadline: Option<Instant>) -> Result<()> {
    ctx.note("watching bridge/event (Ctrl-C to stop)…");
    mqtt.subscribe_stream("bridge/event", deadline, |m| {
        if let Ok(v) = parse_payload(&m.payload) {
            if matches!(ctx.format, crate::output::OutputFormat::Table) {
                println!("{}", format_event(&v));
            } else {
                // Machine formats: one compact JSON object per line (JSONL).
                if let Ok(s) = serde_json::to_string(&v) {
                    println!("{s}");
                }
            }
        }
    })
}

pub fn run(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    stream(ctx, &mqtt, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_event_joined() {
        let v = json!({"type": "device_joined", "data": {"ieee_address": "0x1", "friendly_name": "Sensor"}});
        let s = format_event(&v);
        assert!(s.contains("device_joined"));
        assert!(s.contains("Sensor"));
        assert!(s.contains("0x1"));
    }

    #[test]
    fn format_event_interview_status() {
        let v = json!({"type": "device_interview", "data": {"friendly_name": "X", "status": "successful"}});
        assert!(format_event(&v).contains("status=successful"));
    }
}
