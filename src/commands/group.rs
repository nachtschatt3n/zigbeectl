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

//! `group` — Zigbee groups: list / create / remove / rename / add-member /
//! remove-member, over `bridge/groups` and `bridge/request/group/*`.

use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;

use super::Ctx;

const GROUP_COLUMNS: &[&str] = &["id", "friendly_name"];

pub fn list(ctx: &Ctx) -> Result<()> {
    let mqtt = ctx.mqtt()?;
    let v = mqtt.read_retained("bridge/groups", ctx.read_timeout())?;
    ctx.render(&v, GROUP_COLUMNS)
}

pub fn create(ctx: &Ctx, name: &str, id: Option<u32>) -> Result<()> {
    let mut payload = json!({ "friendly_name": name });
    if let Some(i) = id {
        payload["id"] = json!(i);
    }
    request(ctx, "group/add", payload)
}

pub fn remove(ctx: &Ctx, group: &str) -> Result<()> {
    request(ctx, "group/remove", json!({ "id": group }))
}

pub fn rename(ctx: &Ctx, from: &str, to: &str) -> Result<()> {
    request(ctx, "group/rename", json!({ "from": from, "to": to }))
}

pub fn add_member(ctx: &Ctx, group: &str, device: &str) -> Result<()> {
    request(
        ctx,
        "group/members/add",
        json!({ "group": group, "device": device }),
    )
}

pub fn remove_member(ctx: &Ctx, group: &str, device: &str) -> Result<()> {
    request(
        ctx,
        "group/members/remove",
        json!({ "group": group, "device": device }),
    )
}

fn request(ctx: &Ctx, sub: &str, payload: Value) -> Result<()> {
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
    let v = mqtt.request_response(&req, &payload, &resp, Duration::from_secs(15))?;
    ctx.render(&v, &[])
}
