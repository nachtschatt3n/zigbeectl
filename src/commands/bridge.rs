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

use anyhow::Result;
use std::time::Duration;

use super::Ctx;
use super::device;
use crate::guards;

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

/// Request a raw network map and print the response. This is a request/response
/// round-trip and can take 30–60s on a busy mesh.
pub fn map(ctx: &Ctx, routes: bool) -> Result<()> {
    let payload = guards::networkmap_payload(routes);
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would request {}/bridge/request/networkmap: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    ctx.note("requesting network map (this can take 30–60s)…");
    let v = mqtt.request_response(
        "bridge/request/networkmap",
        &payload,
        "bridge/response/networkmap",
        Duration::from_secs(90),
    )?;
    ctx.render(&v, &[])
}
