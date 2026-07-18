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

//! `coordinator` subcommands: status / ping / reboot.

use anyhow::{Result, bail};
use serde_json::json;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use super::Ctx;
use crate::guards;
use crate::slzb::{SlzbAction, SlzbClient};

/// TCP reachability check with a short timeout.
pub fn tcp_reachable(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs.any(|addr| TcpStream::connect_timeout(&addr, timeout).is_ok())
}

pub fn status(ctx: &Ctx) -> Result<()> {
    let coord = ctx.cfg.require_coordinator()?.clone();
    let slzb = SlzbClient::new(&coord.host)?;

    let ha_sensors = slzb.ha_sensors().ok();
    let ha_info = slzb.ha_info().ok();
    let ping = slzb.ping().unwrap_or(false);
    let serial_reachable = tcp_reachable(&coord.host, coord.serial_port, Duration::from_secs(2));

    // bridge/info.coordinator (best-effort — don't fail status if broker is down).
    let coordinator_info = ctx
        .mqtt()
        .and_then(|m| m.read_retained("bridge/info", ctx.read_timeout()))
        .ok()
        .and_then(|info| info.get("coordinator").cloned());

    let out = json!({
        "host": coord.host,
        "serial_port": coord.serial_port,
        "serial_reachable": serial_reachable,
        "http_ping": ping,
        "info": ha_info,
        "ha_sensors": ha_sensors,
        "coordinator": coordinator_info,
    });
    ctx.render(&out, &[])
}

pub fn ping(ctx: &Ctx) -> Result<()> {
    let coord = ctx.cfg.require_coordinator()?.clone();
    let slzb = SlzbClient::new(&coord.host)?;
    let alive = slzb.ping()?;
    ctx.render(&json!({ "host": coord.host, "alive": alive }), &[])
}

pub fn reboot(ctx: &Ctx) -> Result<()> {
    let coord = ctx.cfg.require_coordinator()?.clone();
    control(ctx, &coord.host, SlzbAction::Reboot, "coordinator")
}

/// Request a coordinator NV backup (`bridge/request/backup`). Take one before any
/// risky DB/router surgery. The response carries the base64 backup.
pub fn backup(ctx: &Ctx) -> Result<()> {
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would request {}/bridge/request/backup",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    let v = mqtt.request_response(
        "bridge/request/backup",
        &json!({}),
        "bridge/response/backup",
        std::time::Duration::from_secs(30),
    )?;
    ctx.note("coordinator backup created (Z2M also writes /data/coordinator_backup.json)");
    ctx.render(&v, &[])
}

/// Shared guarded control path for SLZB actions (used by coordinator + router).
pub fn control(ctx: &Ctx, host: &str, action: SlzbAction, role: &str) -> Result<()> {
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would perform {} on {role} ({host})",
            action.label()
        ));
        return Ok(());
    }
    if !guards::confirm(
        &format!("Perform {} on {role} ({host})?", action.label()),
        ctx.assume_yes,
    )? {
        bail!("aborted");
    }
    let slzb = SlzbClient::new(host)?;
    let body = slzb.control(action)?;
    ctx.note(&format!("{} on {role}: {}", action.label(), body.trim()));
    Ok(())
}
