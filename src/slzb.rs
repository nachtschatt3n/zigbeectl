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

//! HTTP access to SLZB-06 adapters (SMLIGHT coordinator/router).
//!
//! Read endpoints (`/ha_sensors`, `/metrics`, the `/api2?action=4&cmd=0` liveness
//! probe) are wired. The write-action `/api2` codes for reboot / Zigbee-Restart /
//! Router-Reconnect are **not yet mapped** — see [`SlzbAction::code`]. Until they
//! are captured from the device UI, the guarded control commands surface a clear
//! "not yet mapped" error instead of guessing an action code (guessing risks
//! hitting the destructive Flash-Mode path).

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::time::Duration;

/// A control action on an SLZB device. The concrete `/api2` action/cmd codes are
/// intentionally unmapped until captured from the SLZB-OS web UI (browser-MCP +
/// network capture). `Flash`/bootloader is deliberately **not** representable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlzbAction {
    /// Radio-only "Zigbee Restart" (CC2652 reset; least invasive).
    ZigbeeRestart,
    /// "Router Reconnect" — re-commission the router radio to its network.
    RouterReconnect,
    /// Full device reboot (ESP32 core + radio).
    Reboot,
}

impl SlzbAction {
    pub fn label(&self) -> &'static str {
        match self {
            SlzbAction::ZigbeeRestart => "Zigbee Restart (radio-only)",
            SlzbAction::RouterReconnect => "Router Reconnect",
            SlzbAction::Reboot => "device Reboot",
        }
    }

    /// The `(action, cmd)` pair for `/api2`, once captured. Returns `None` while
    /// the code is unmapped so callers fail safe instead of guessing.
    pub fn code(&self) -> Option<(u32, u32)> {
        // TODO(zigbeectl): capture these from the SLZB-OS UI (Settings and Tools
        // -> General settings) via browser-MCP + read_network_requests, then map
        // each button here. NEVER map the "Zigbee Flash Mode" button.
        None
    }
}

pub struct SlzbClient {
    base: String,
    http: reqwest::blocking::Client,
}

impl SlzbClient {
    pub fn new(host: &str) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(3))
            .build()
            .context("building HTTP client")?;
        Ok(SlzbClient {
            base: format!("http://{}", host.trim_end_matches('/')),
            http,
        })
    }

    /// `GET /ha_sensors` — structured telemetry (`ethernet`, `uptime`, `zb_temp`).
    pub fn ha_sensors(&self) -> Result<Value> {
        let url = format!("{}/ha_sensors", self.base);
        let resp = self
            .http
            .get(&url)
            .send()
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("GET {url} returned HTTP {status}");
        }
        resp.json()
            .with_context(|| format!("parsing JSON from {url}"))
    }

    /// `GET /metrics` — plaintext metrics. Part of the SLZB read surface;
    /// exercised by tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn metrics(&self) -> Result<String> {
        let url = format!("{}/metrics", self.base);
        let resp = self
            .http
            .get(&url)
            .send()
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("GET {url} returned HTTP {status}");
        }
        resp.text()
            .with_context(|| format!("reading body from {url}"))
    }

    /// Liveness probe: `GET /api2?action=4&cmd=0` returns the literal `ok`.
    pub fn ping(&self) -> Result<bool> {
        let body = self.api2(4, 0)?;
        Ok(body.trim() == "ok")
    }

    /// Raw `/api2?action=A&cmd=C` call; returns the response body.
    pub fn api2(&self, action: u32, cmd: u32) -> Result<String> {
        let url = format!("{}/api2", self.base);
        let resp = self
            .http
            .get(&url)
            .query(&[("action", action.to_string()), ("cmd", cmd.to_string())])
            .send()
            .with_context(|| format!("GET {url}?action={action}&cmd={cmd}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("GET {url} (action={action}) returned HTTP {status}");
        }
        resp.text().context("reading /api2 body")
    }

    /// Perform a guarded control action. Fails cleanly if the action code hasn't
    /// been mapped yet.
    pub fn control(&self, action: SlzbAction) -> Result<String> {
        match action.code() {
            Some((a, c)) => self.api2(a, c),
            None => Err(anyhow!(
                "SLZB action \"{}\" is not yet wired: its /api2 code has not been captured from the device UI.\n\
                 Run `zigbeectl {} status` to read the device, and perform the action from the SLZB web UI for now.\n\
                 (Mapping is a known open item; the destructive Flash-Mode action is intentionally never mapped.)",
                action.label(),
                if matches!(action, SlzbAction::RouterReconnect) {
                    "router"
                } else {
                    "coordinator"
                },
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    fn client_for(server: &MockServer) -> SlzbClient {
        // MockServer base_url is http://127.0.0.1:PORT; strip the scheme for new().
        let host = server.base_url().replace("http://", "");
        SlzbClient::new(&host).unwrap()
    }

    #[test]
    fn ha_sensors_parses_json() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET).path("/ha_sensors");
            then.status(200)
                .json_body(serde_json::json!({"ethernet": true, "uptime": 150, "zb_temp": 30}));
        });
        let c = client_for(&server);
        let v = c.ha_sensors().unwrap();
        m.assert();
        assert_eq!(v["ethernet"], true);
        assert_eq!(v["uptime"], 150);
    }

    #[test]
    fn metrics_returns_text() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/metrics");
            then.status(200).body("device_uptime 12345\n");
        });
        let c = client_for(&server);
        assert!(c.metrics().unwrap().contains("device_uptime"));
    }

    #[test]
    fn ping_true_on_ok() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET)
                .path("/api2")
                .query_param("action", "4")
                .query_param("cmd", "0");
            then.status(200).body("ok");
        });
        let c = client_for(&server);
        assert!(c.ping().unwrap());
    }

    #[test]
    fn ping_false_on_other_body() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/api2");
            then.status(200).body("busy");
        });
        let c = client_for(&server);
        assert!(!c.ping().unwrap());
    }

    #[test]
    fn control_is_unmapped_and_fails_safe() {
        let server = MockServer::start();
        let c = client_for(&server);
        let err = c.control(SlzbAction::Reboot).unwrap_err().to_string();
        assert!(err.contains("not yet wired"));
    }

    #[test]
    fn no_action_maps_to_flash_mode() {
        // There is deliberately no SlzbAction variant that reaches Flash-Mode,
        // and every mapped code is currently None.
        for a in [
            SlzbAction::ZigbeeRestart,
            SlzbAction::RouterReconnect,
            SlzbAction::Reboot,
        ] {
            assert!(a.code().is_none());
        }
    }
}
