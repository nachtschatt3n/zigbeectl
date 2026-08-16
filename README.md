# zigbeectl

[![CI](https://github.com/nachtschatt3n/zigbeectl/actions/workflows/ci.yml/badge.svg)](https://github.com/nachtschatt3n/zigbeectl/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/zigbeectl.svg)](https://crates.io/crates/zigbeectl)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)

**zigbeectl is a command-line tool for operating a [Zigbee2MQTT](https://www.zigbee2mqtt.io/) home-automation mesh** — list and manage devices, open/close pairing, inspect the network map, watch a unified log stream across the broker/Z2M/adapter, and safely recover the SLZB coordinator/router hardware — with the dangerous operations gated behind the same guards a seasoned operator would apply.

## Why it exists

Operating a Zigbee mesh from Kubernetes means memorising long, error-prone incantations:

```bash
kubectl -n home-automation exec deploy/mosquitto -c app -- mosquitto_pub \
  -h 127.0.0.1 -p 1883 -t zigbee2mqtt/bridge/request/permit_join -m '{"time": 0}'
curl -s http://192.168.32.21/ha_sensors | jq .ethernet
```

Those commands carry sharp edges that nothing enforces: `permit_join` must be closed with `{"time":0}` (not `{"value":false}`, which Zigbee2MQTT silently ignores); a `device/remove force:true` needs a 3-step pre-flight; the SLZB "Zigbee Flash Mode" button must never be hit; and database edits must snapshot-then-scale-to-0 first. zigbeectl packages that operational surface into one ergonomic, testable binary and turns the hard-won safety rules into **guards you can't accidentally bypass**.

## Architecture

```
                         ┌───────────────────────────┐
                         │         zigbeectl          │
                         └─────┬──────────┬────────┬──┘
                        MQTT   │     HTTP │ kubectl │
                               ▼          ▼         ▼
                   ┌──────────────┐  ┌────────┐  ┌──────────────────┐
                   │ mosquitto ──►│  │ SLZB   │  │ Kubernetes       │
                   │ Zigbee2MQTT  │  │ 06P10  │  │ (db/health/logs) │
                   │ bridge/*     │  │ 06P7   │  │                  │
                   └──────────────┘  └────────┘  └──────────────────┘
```

- **MQTT** — device management, pairing, bridge state/info/health, and the network map, over the broker Zigbee2MQTT publishes to.
- **HTTP** — SLZB adapter telemetry (`/ha_sensors`, `/metrics`) and liveness (`/api2`).
- **kubectl** — pod/HelmRelease health, unified logs, and the DB-recovery flows.

## Install

```bash
# From crates.io
cargo install zigbeectl

# From source
git clone https://github.com/nachtschatt3n/zigbeectl && cd zigbeectl
cargo install --path .
```

Prebuilt binaries for Linux/macOS/Windows (plus `.deb` and Arch packages) are attached to each [GitHub Release](https://github.com/nachtschatt3n/zigbeectl/releases).

## Quick start

```bash
zigbeectl config init          # writes ~/.config/zigbeectl/config.yaml
$EDITOR ~/.config/zigbeectl/config.yaml
zigbeectl health               # one-shot snapshot of the whole stack
```

## Configuration

zigbeectl reads a user config (`~/.config/zigbeectl/config.yaml`, override the dir with `ZIGBEECTL_CONFIG_DIR`) merged with an optional project-local `./.zigbeectl.yaml` (local wins field-by-field). Nothing is baked into the binary — point it at any mesh. See [`config.example.yaml`](config.example.yaml):

```yaml
broker:                    # MQTT broker Zigbee2MQTT publishes to
  host: 192.168.55.15
  port: 1883
  username: null           # optional; only if the broker enforces auth
  password: null
base_topic: zigbee2mqtt
coordinator:
  host: 192.168.32.20
  serial_port: 6638        # for the TCP reachability check
router:
  host: 192.168.32.21
  ieee: "0x000000020000001c"   # re-read after an SLZB NV loss: it rejoins under a NEW ieee
kube:                      # how db/health/logs reach the cluster
  namespace: home-automation
  mosquitto_deploy: mosquitto
  mosquitto_container: app # the Z2M/mosquitto container-name gotcha, once
  z2m_deploy: zigbee2mqtt
  use_mise: true           # prefix kubectl with `mise exec --`
```

Global flags work on every subcommand: `-o/--output {table,json,csv,raw,llm}`, `--broker host[:port]`, `--base-topic`, `--columns`, `--sort-by`, `--filter`, `--filter-regex`, `--dry-run`, `--yes`.

## Command reference

### device — inspect and manage devices
```bash
zigbeectl device list                      # all devices as a table
zigbeectl device show "Kitchen Sensor"     # one device by name or IEEE
zigbeectl device rename 0x00124b00 "Porch"
zigbeectl device remove 0x00124b00         # soft remove (recommended)
zigbeectl device remove 0x00124b00 --force # guarded: runs the 3-step pre-flight
zigbeectl device stale --days 5            # devices not seen in 5 days (uses network map)
zigbeectl device state "Porch Sensor"      # live retained values (needs Z2M retain:true)
zigbeectl device availability "Porch"      # online/offline
zigbeectl device set "Porch" '{"temperature_unit":"celsius"}'   # write a device setting
zigbeectl device get "Porch" '{"state":""}'                    # ask it to report now
zigbeectl device interview 0x00124b00      # re-interview (try before `db inject`)
zigbeectl device configure 0x00124b00      # re-run bindings + reporting
zigbeectl device options 0x00124b00 '{"retain":true}'
zigbeectl device bind SwitchA LampB --cluster genOnOff
zigbeectl device ota check 0x00124b00      # firmware; `ota update` is guarded
```

### permit-join — control pairing
```bash
zigbeectl permit-join status
zigbeectl permit-join open --time 120 --watch  # guarded; streams join/interview events
zigbeectl permit-join close                    # always sends {"time":0}
zigbeectl events                               # watch bridge/event live (any time)
```

### bridge — query the Z2M bridge
```bash
zigbeectl bridge info
zigbeectl bridge state
zigbeectl bridge health                    # retained per-device message stats
zigbeectl bridge health-check              # deterministic self-test (always responds)
zigbeectl bridge map --routes              # node summary table (raw via -o json), 30–60s
zigbeectl bridge restart                   # guarded: restart the Z2M process
```

### coordinator / router — SLZB hardware
```bash
zigbeectl coordinator status               # HTTP + serial reachability + bridge/info + device info
zigbeectl coordinator ping
zigbeectl coordinator backup               # NV backup before risky surgery
zigbeectl router status                    # judged by device row, not availability
zigbeectl router restart-radio             # guarded "Zigbee Restart" (radio-only)
zigbeectl router reconnect                 # guarded "Router Reconnect"
```

### group — Zigbee groups
```bash
zigbeectl group list
zigbeectl group create "Living Room" --id 5
zigbeectl group add-member "Living Room" "Corner Lamp"
zigbeectl group remove-member "Living Room" "Corner Lamp"
zigbeectl group remove "Living Room"
```

> The SLZB `/api2` control codes are taken from SMLIGHT's own [`pysmlight`](https://github.com/smlight-tech/pysmlight) library (`action=4` + `cmd=3` reboot / `cmd=1` radio-restart / `cmd=0` router-reconnect). The destructive commands — `cmd=2` bootloader/Flash-Mode, `cmd=9` factory reset, `cmd=11` IEEE write — are **not representable** by the CLI (see [Safety & guards](#safety--guards)). `ping`/`status` use the side-effect-free `GET /ha_info`, never `/api2`.

### db — recovery
```bash
zigbeectl db snapshot                                  # runs a safe exec cp
zigbeectl db inject 0x00124b0031dffd19 SLZB-06P7        # snapshot + emit §4d sequence
zigbeectl db rollback database.db.bak-2026-07-14-preinj # emit §11 sequence
```

### logs — unified view
```bash
zigbeectl logs --tail 50                   # merged, time-ordered (z2m + mosquitto)
zigbeectl logs -f                          # live tail across all sources
zigbeectl logs -f --source coord,router    # live SLZB /events SSE (LOG_STR, firmware, reboot)
zigbeectl logs --source z2m,mosquitto --level warn
```

Under `--follow`, `logs` streams the SLZB `/events` Server-Sent-Events feed for the
`coord`/`router` sources (auto-detecting the modern `:81` vs legacy `/events`
endpoint), alongside `kubectl logs` for z2m/mosquitto and MQTT `bridge/logging` for
live Z2M lines — all merged into one timestamped, colour-coded stream.

### health / ghost-scan
```bash
zigbeectl health                           # aggregate snapshot; includes a network-map
                                           #   router mesh-liveness check (~30–60s)
zigbeectl health --quick                   # skip the network-map scan
zigbeectl ghost-scan                       # find orphan rows vs physical SLZBs
```

`health` judges router mesh membership from the **network map** (links + `failed`
+ `lastSeen`), not from `ethernet`/availability — so a router that answers HTTP
but has silently dropped out of the mesh is caught (a real failure mode: a router
can be out of the mesh for weeks while still on the LAN). It **exits non-zero when
any check FAILs**, so it drops straight into cron/monitoring:

```bash
zigbeectl health --quick || notify "zigbee mesh degraded"
```

Global flags: `-o/--output {table,json,csv,raw,llm}`, `--broker`, `--base-topic`,
`--columns`, `--sort-by`, `--filter`, `--filter-regex`, `--timeout`,
`--map-timeout`, `--dry-run`, `--yes`. Config: `zigbeectl config {init,show,path,edit}`
or `zigbeectl config set broker.host 10.0.0.5`.

## Safety & guards

zigbeectl enforces the operational rules from `docs/sops/zigbee2mqtt.md` **by construction**:

- **permit_join close is always `{"time":0}`.** The payload builder cannot emit `{"value":false}`.
- **Force-remove runs a 3-step pre-flight.** `--force` snapshots the device list, requires the IEEE/name to resolve to a real listed device, prints it, and demands confirmation before adding `"force":true`.
- **No Flash-Mode / factory-reset / IEEE-write.** These destructive `/api2` commands (`cmd` 2, 9, 11) are not representable by `SlzbAction` and are listed in `api::FORBIDDEN`; `control()` refuses them even if reached. `router restart-radio` is hard-wired to "Zigbee Restart" (`cmd=1`).
- **Snapshot before DB edits.** `db inject`/`db rollback` snapshot `/data/database.db` first and never auto-run a scale-to-0 + edit on the live mesh — they emit the exact, filled-in recovery sequence for you to run.
- **Known-normal quirks aren't alarms.** `health` never flags the coordinator being absent from `bridge/devices` (by design) and judges the router's mesh membership by the network map (links + `failed` + `lastSeen`) rather than its (unreliable) availability or its `ethernet` state (core power/LAN only).

`--dry-run` shows exactly what any mutating command would send without sending it; `--yes` skips confirmation prompts for automation.

## Notes

- **SLZB integration** is wired from [`pysmlight`](https://github.com/smlight-tech/pysmlight): the `/api2` control codes (covered by tests) and the `/events` SSE stream now surfaced live in `zigbeectl logs -f --source coord,router`. See [`docs/slzb-api.md`](docs/slzb-api.md) for the full endpoint map.
- `device state` reads the retained `zigbee2mqtt/<name>` topic, which only exists when Z2M `retain: true` is set (off by default); otherwise use `device availability` or `events`.

## Development

```bash
make lint    # cargo fmt --check + clippy
make test    # cargo test --all-targets
make build   # release build
```

## License

GPL-3.0 — see [LICENSE](LICENSE).
