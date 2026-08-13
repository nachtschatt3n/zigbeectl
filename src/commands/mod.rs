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

//! Command implementations and the shared execution context.

pub mod bridge;
pub mod coordinator;
pub mod db;
pub mod device;
pub mod events;
pub mod group;
pub mod health;
pub mod logs;
pub mod permit_join;
pub mod router;

use anyhow::Result;
use std::time::Duration;

use crate::config::Effective;
use crate::mqtt::MqttClient;
use crate::output::{OutputFormat, RenderOpts, render};

/// Everything a command needs: resolved config, output settings, and the global
/// safety flags.
pub struct Ctx {
    pub cfg: Effective,
    pub format: OutputFormat,
    pub render: RenderOpts,
    pub assume_yes: bool,
    pub dry_run: bool,
    /// Override for retained/response reads (`--timeout`), in seconds.
    pub timeout: Option<u64>,
    /// Override for the network-map scan (`--map-timeout`), in seconds.
    pub map_timeout: Option<u64>,
}

impl Ctx {
    /// Connect to the broker.
    pub fn mqtt(&self) -> Result<MqttClient> {
        MqttClient::connect(&self.cfg.broker, &self.cfg.base_topic)
    }

    /// Default timeout for a retained/response read (overridable with `--timeout`).
    pub fn read_timeout(&self) -> Duration {
        Duration::from_secs(self.timeout.unwrap_or(8))
    }

    /// Timeout for a network-map scan (overridable with `--map-timeout`).
    /// Generous by default: a scan grows with mesh size and Zigbee2MQTT
    /// serialises them, so back-to-back requests queue behind each other.
    pub fn map_timeout(&self) -> Duration {
        Duration::from_secs(self.map_timeout.unwrap_or(150))
    }

    /// Render a value using the context's format and options.
    pub fn render(&self, value: &serde_json::Value, default_columns: &[&str]) -> Result<()> {
        render(value, self.format, &self.render, default_columns)
    }

    /// Print a line unless output is machine-format (json/csv/raw/llm), so status
    /// chatter doesn't corrupt piped output.
    pub fn note(&self, msg: &str) {
        if matches!(self.format, OutputFormat::Table) {
            println!("{msg}");
        }
    }
}

/// `ghost-scan`: ping configured SLZB units and compare against `bridge/devices`
/// to surface orphan rows (SOP §8 Diagnose 2).
pub fn ghost_scan(ctx: &Ctx) -> Result<()> {
    use crate::slzb::SlzbClient;
    use serde_json::json;

    let mut hosts: Vec<(&str, String)> = Vec::new();
    if let Some(c) = &ctx.cfg.coordinator {
        hosts.push(("coordinator", c.host.clone()));
    }
    if let Some(r) = &ctx.cfg.router {
        hosts.push(("router", r.host.clone()));
    }

    let responders: Vec<serde_json::Value> = hosts
        .iter()
        .filter(|(_, host)| {
            SlzbClient::new(host)
                .and_then(|c| c.ping())
                .unwrap_or(false)
        })
        .map(|(role, host)| json!({ "role": role, "host": host }))
        .collect();

    let device_count = ctx
        .mqtt()
        .and_then(|m| m.read_retained("bridge/devices", ctx.read_timeout()))
        .ok()
        .and_then(|v| v.as_array().map(|a| a.len()));

    let out = json!({
        "physical_slzb_responders": responders,
        "z2m_device_count": device_count,
        "note": "compare physical_slzb_responders to the number of SLZB units you own; \
                 any extra SLZB row in bridge/devices without a physical match is a ghost \
                 (soft-remove after closing permit_join)."
    });
    ctx.render(&out, &[])
}
