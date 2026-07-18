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

//! `router` subcommands: status / restart-radio / reconnect / reboot.
//!
//! The SLZB router reports `availability:false` in Z2M (CC2652 routers fail the
//! ZDO availability ping), so `status` judges it by its `bridge/devices` row and
//! `/ha_sensors ethernet` — not by availability, which is unreliable by design.

use anyhow::Result;
use serde_json::{Value, json};

use super::Ctx;
use super::coordinator::control;
use super::device;
use crate::guards;
use crate::slzb::{SlzbAction, SlzbClient};

pub fn status(ctx: &Ctx) -> Result<()> {
    let router = ctx.cfg.require_router()?.clone();
    let slzb = SlzbClient::new(&router.host)?;
    let ha_sensors = slzb.ha_sensors().ok();
    let ping = slzb.ping().unwrap_or(false);

    // Router's row in bridge/devices (best-effort).
    let device_row: Option<Value> = ctx.mqtt().ok().and_then(|m| {
        m.read_retained("bridge/devices", ctx.read_timeout())
            .ok()
            .and_then(|v| match v {
                Value::Array(devs) => router
                    .ieee
                    .as_deref()
                    .and_then(|ieee| guards::resolve_device(&devs, ieee).cloned())
                    .map(|d| device::flatten_device(&d)),
                _ => None,
            })
    });

    let out = json!({
        "host": router.host,
        "ieee": router.ieee,
        "http_ping": ping,
        "ethernet": ha_sensors.as_ref().and_then(|s| crate::slzb::sensor_field(s, "ethernet").cloned()),
        "ha_sensors": ha_sensors,
        "device": device_row,
        "note": "router availability is unreliable by design; judge liveness by \
                 bridge map links + last_seen, not availability pings",
    });
    ctx.render(&out, &[])
}

pub fn restart_radio(ctx: &Ctx) -> Result<()> {
    let router = ctx.cfg.require_router()?.clone();
    control(ctx, &router.host, SlzbAction::ZigbeeRestart, "router")
}

pub fn reconnect(ctx: &Ctx) -> Result<()> {
    let router = ctx.cfg.require_router()?.clone();
    control(ctx, &router.host, SlzbAction::RouterReconnect, "router")
}

pub fn reboot(ctx: &Ctx) -> Result<()> {
    let router = ctx.cfg.require_router()?.clone();
    control(ctx, &router.host, SlzbAction::Reboot, "router")
}
