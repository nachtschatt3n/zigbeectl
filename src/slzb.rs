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
//! The `/api2` action/cmd codes are taken from SMLIGHT's own `pysmlight` library
//! (the one Home Assistant uses):
//! <https://github.com/smlight-tech/pysmlight>. Control is `GET /api2?action=4&cmd=<C>[&idx=<N>]`
//! where `action=4` is `API_CMD`.
//!
//! Wired commands: device reboot (`cmd=3`, CMD_ESP_RES), Zigbee radio restart
//! (`cmd=1`, CMD_ZB_RST), router reconnect (`cmd=0`, CMD_ZB_ROUTER_RECON).
//!
//! Deliberately **never** wired (destructive; not representable by [`SlzbAction`]):
//! `cmd=2` CMD_ZB_BSL (radio bootloader/Flash-Mode — wipes IEEE NV), `cmd=9`
//! CMD_HARD_RESET (factory reset), `cmd=11` CMD_ZB_IEEE_WRITE. See [`api::FORBIDDEN`].
//!
//! Note: `action=4&cmd=0` is Router-Reconnect, **not** a liveness probe — [`ping`]
//! uses the side-effect-free `GET /ha_info` instead.
//!
//! [`ping`]: SlzbClient::ping

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Duration;

/// SLZB-OS `/api2` numeric codes (from pysmlight's `const.py`).
pub mod api {
    /// `Actions.API_CMD` — the device-command action.
    pub const ACTION_CMD: u32 = 4;
    /// `Commands.CMD_ZB_ROUTER_RECON`.
    pub const CMD_ZB_ROUTER_RECON: u32 = 0;
    /// `Commands.CMD_ZB_RST` — radio-only restart.
    pub const CMD_ZB_RST: u32 = 1;
    /// `Commands.CMD_ESP_RES` — full ESP32 (device) reset.
    pub const CMD_ESP_RES: u32 = 3;
    /// Commands zigbeectl must never issue: CMD_ZB_BSL (2, bootloader/Flash-Mode),
    /// CMD_HARD_RESET (9, factory reset), CMD_ZB_IEEE_WRITE (11).
    pub const FORBIDDEN: [u32; 3] = [2, 9, 11];
}

/// A control action on an SLZB device. There is deliberately **no** variant for
/// the radio bootloader / Flash-Mode, factory reset, or IEEE write — those are
/// destructive and not representable here.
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

    /// The `/api2` request as `(action, cmd, idx)`. `idx` selects the radio on
    /// multi-radio units (0 for the single-radio SLZB-06 family).
    pub fn request(&self) -> (u32, u32, Option<u32>) {
        match self {
            SlzbAction::ZigbeeRestart => (api::ACTION_CMD, api::CMD_ZB_RST, Some(0)),
            SlzbAction::RouterReconnect => (api::ACTION_CMD, api::CMD_ZB_ROUTER_RECON, Some(0)),
            SlzbAction::Reboot => (api::ACTION_CMD, api::CMD_ESP_RES, None),
        }
    }
}

/// Extract a field from an `/ha_sensors` (or `/ha_info`) payload, tolerating the
/// `{"Sensors": {...}}` / `{"Info": {...}}` wrapper SLZB-OS uses.
pub fn sensor_field<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(v) = payload.get(key) {
        return Some(v);
    }
    for wrapper in ["Sensors", "Info"] {
        if let Some(v) = payload.get(wrapper).and_then(|w| w.get(key)) {
            return Some(v);
        }
    }
    None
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
        self.get_json("/ha_sensors")
    }

    /// `GET /ha_info` — device info (model, firmware, MAC, etc.).
    pub fn ha_info(&self) -> Result<Value> {
        self.get_json("/ha_info")
    }

    fn get_json(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base);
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

    /// Side-effect-free liveness probe via `GET /ha_info`. (Do NOT use
    /// `/api2?action=4&cmd=0` — that is Router-Reconnect, not a ping.) Returns
    /// false on any transport/HTTP error rather than erroring.
    pub fn ping(&self) -> Result<bool> {
        let url = format!("{}/ha_info", self.base);
        match self.http.get(&url).send() {
            Ok(r) => Ok(r.status().is_success()),
            Err(_) => Ok(false),
        }
    }

    /// Raw `/api2?action=A&cmd=C[&idx=I]` call; returns the response body.
    pub fn api2(&self, action: u32, cmd: u32, idx: Option<u32>) -> Result<String> {
        let url = format!("{}/api2", self.base);
        let mut query = vec![("action", action.to_string()), ("cmd", cmd.to_string())];
        if let Some(i) = idx {
            query.push(("idx", i.to_string()));
        }
        let resp = self
            .http
            .get(&url)
            .query(&query)
            .send()
            .with_context(|| format!("GET {url}?action={action}&cmd={cmd}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("GET {url} (action={action}, cmd={cmd}) returned HTTP {status}");
        }
        resp.text().context("reading /api2 body")
    }

    /// Perform a guarded control action.
    pub fn control(&self, action: SlzbAction) -> Result<String> {
        let (a, c, idx) = action.request();
        // Belt-and-braces: a mapped command must never be a destructive one.
        debug_assert!(
            !api::FORBIDDEN.contains(&c),
            "attempted to issue a forbidden SLZB command cmd={c}"
        );
        if api::FORBIDDEN.contains(&c) {
            bail!("refusing to issue destructive SLZB command cmd={c}");
        }
        self.api2(a, c, idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    fn client_for(server: &MockServer) -> SlzbClient {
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
    fn ping_uses_ha_info_not_api2() {
        let server = MockServer::start();
        // ping must hit /ha_info (side-effect free), never /api2.
        let info = server.mock(|when, then| {
            when.method(GET).path("/ha_info");
            then.status(200)
                .json_body(serde_json::json!({"model": "SLZB-06P10"}));
        });
        let c = client_for(&server);
        assert!(c.ping().unwrap());
        info.assert();
    }

    #[test]
    fn ping_false_on_error_status() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/ha_info");
            then.status(500);
        });
        let c = client_for(&server);
        assert!(!c.ping().unwrap());
    }

    #[test]
    fn reboot_hits_esp_reset_code() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET)
                .path("/api2")
                .query_param("action", "4")
                .query_param("cmd", "3"); // CMD_ESP_RES
            then.status(200).body("ok");
        });
        let c = client_for(&server);
        assert_eq!(c.control(SlzbAction::Reboot).unwrap().trim(), "ok");
        m.assert();
    }

    #[test]
    fn zigbee_restart_hits_rst_code_with_idx() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET)
                .path("/api2")
                .query_param("action", "4")
                .query_param("cmd", "1") // CMD_ZB_RST
                .query_param("idx", "0");
            then.status(200).body("ok");
        });
        let c = client_for(&server);
        c.control(SlzbAction::ZigbeeRestart).unwrap();
        m.assert();
    }

    #[test]
    fn router_reconnect_hits_recon_code() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET)
                .path("/api2")
                .query_param("action", "4")
                .query_param("cmd", "0"); // CMD_ZB_ROUTER_RECON
            then.status(200).body("ok");
        });
        let c = client_for(&server);
        c.control(SlzbAction::RouterReconnect).unwrap();
        m.assert();
    }

    #[test]
    fn sensor_field_tolerates_wrapper() {
        let flat = serde_json::json!({"ethernet": true});
        let wrapped = serde_json::json!({"Sensors": {"ethernet": true, "zb_temp": "48.7"}});
        let info = serde_json::json!({"Info": {"MAC": "aa:bb"}});
        assert_eq!(
            sensor_field(&flat, "ethernet"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            sensor_field(&wrapped, "ethernet"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(sensor_field(&wrapped, "zb_temp").unwrap(), "48.7");
        assert_eq!(sensor_field(&info, "MAC").unwrap(), "aa:bb");
        assert!(sensor_field(&wrapped, "missing").is_none());
    }

    #[test]
    fn no_action_maps_to_a_destructive_command() {
        // Every SlzbAction's cmd must be outside the forbidden set (BSL/hard-reset/
        // IEEE-write), guaranteeing no path to Flash-Mode or a wipe.
        for a in [
            SlzbAction::ZigbeeRestart,
            SlzbAction::RouterReconnect,
            SlzbAction::Reboot,
        ] {
            let (_, cmd, _) = a.request();
            assert!(
                !api::FORBIDDEN.contains(&cmd),
                "{a:?} maps to forbidden cmd {cmd}"
            );
        }
    }
}
