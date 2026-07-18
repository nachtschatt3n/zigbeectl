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

//! `permit-join` subcommands: open / close / status.

use anyhow::{Result, bail};
use serde_json::json;

use super::Ctx;
use crate::guards;

pub fn open(ctx: &Ctx, time: u16, watch: bool) -> Result<()> {
    let payload = guards::permit_join_open_payload(time);
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/bridge/request/permit_join: {payload}{}",
            ctx.cfg.base_topic,
            if watch {
                " (then watch bridge/event)"
            } else {
                ""
            }
        ));
        return Ok(());
    }
    if !guards::confirm(
        &format!(
            "Open the Zigbee pairing window for {time}s? New devices can join while it's open."
        ),
        ctx.assume_yes,
    )? {
        bail!("aborted");
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json("bridge/request/permit_join", &payload)?;
    ctx.note(&format!(
        "permit_join OPEN for {time}s — remember to `zigbeectl permit-join close` when done."
    ));

    if watch {
        // Stream join/interview events for the duration of the window.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(time as u64);
        super::events::stream(ctx, &mqtt, Some(deadline))?;
        ctx.note("pairing window elapsed; run `zigbeectl permit-join close` if not auto-closed.");
    }
    Ok(())
}

pub fn close(ctx: &Ctx) -> Result<()> {
    // Always {"time":0}; the builder cannot emit {"value":false}.
    let payload = guards::permit_join_close_payload();
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would publish to {}/bridge/request/permit_join: {payload}",
            ctx.cfg.base_topic
        ));
        return Ok(());
    }
    let mqtt = ctx.mqtt()?;
    mqtt.publish_json("bridge/request/permit_join", &payload)?;
    ctx.note("permit_join CLOSED");
    Ok(())
}

pub fn status(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let info = mqtt.read_retained("bridge/info", ctx.read_timeout())?;
    let permit = info.get("permit_join").cloned().unwrap_or(json!(null));
    let timeout = info
        .get("permit_join_timeout")
        .cloned()
        .unwrap_or(json!(null));
    ctx.render(
        &json!({ "permit_join": permit, "permit_join_timeout": timeout }),
        &[],
    )
}
