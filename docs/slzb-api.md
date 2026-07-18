# SLZB-06 HTTP API reference

What zigbeectl knows about the SMLIGHT SLZB-06 adapter HTTP API, and where it
came from. The web-interface `/api2` endpoints are **not officially documented**
(SMLIGHT states they are "for internal use by the web interface system" and "may
change without notice"), so the action/cmd codes here are sourced from SMLIGHT's
own Python library, `pysmlight`, which Home Assistant's `smlight` integration
uses.

Sources:
- `pysmlight` (auth source of truth for the codes): <https://github.com/smlight-tech/pysmlight> (`pysmlight/web.py`, `pysmlight/const.py`)
- SLZB-OS API endpoints manual: <https://smlight.tech/support/manuals/books/slzb-os/page/slzb-os-api-endpoints>
- ESP32 firmware: <https://github.com/smlight-dev/slzb-06-firmware>

## Stable / documented read endpoints

| Method | Path | Purpose |
|---|---|---|
| GET | `/ha_info` | Device info (model, firmware, MAC). Used by zigbeectl as the **liveness probe**. |
| GET | `/ha_sensors` | Structured telemetry: `ethernet` (PoE link), `uptime` (ESP32 core seconds), `zb_temp` (radio temp), etc. |
| GET | `/metrics` | Prometheus-format metrics (plaintext). |
| GET | `/events` (legacy) or `:81` (modern, ≥ v2.6.8.dev26) | **Server-Sent Events** live stream. Consumed by `zigbeectl logs -f --source coord,router`. Events include `LOG_STR` (plain log line), `WHTNW` (firmware info), `ZB_FW_*`, `REBOOT`, `EVENT_INET_STATE`; `: PING` comments are keepalives. zigbeectl auto-detects modern-then-legacy. |

## Control endpoint: `GET /api2`

`GET /api2?action=<A>&cmd=<C>[&idx=<N>]` where `action=4` is `API_CMD` and `idx`
selects the radio (0 on single-radio SLZB-06 units). Responds with `ok` on success.

`Actions` enum: `API_GET_PAGE=0`, `API_CMD=4`, `API_FLASH_ZB=6`, `API_FLASH_ESP=8`.

### Commands (`cmd=`) under `action=4`

| cmd | Name | zigbeectl | Notes |
|---|---|---|---|
| 0 | `CMD_ZB_ROUTER_RECON` | `router reconnect` | Re-commission the router radio. **Not a ping** — do not use as a liveness probe. |
| 1 | `CMD_ZB_RST` | `router restart-radio` / radio restart | Radio-only reset (`zb_temp` jumps, core uptime unchanged). |
| 3 | `CMD_ESP_RES` | `coordinator/router reboot` | Full ESP32 device reset (drops off LAN ~10–20s). |
| 2 | `CMD_ZB_BSL` | **FORBIDDEN** | Radio bootloader / Flash-Mode — risks wiping the IEEE NV. Never issued. |
| 9 | `CMD_HARD_RESET` | **FORBIDDEN** | Factory reset. Never issued. |
| 11 | `CMD_ZB_IEEE_WRITE` | **FORBIDDEN** | Overwrite the radio IEEE. Never issued. |

The forbidden commands are listed in `src/slzb.rs::api::FORBIDDEN` and are not
representable by the `SlzbAction` enum; `control()` also refuses them at runtime.

### Other actions (not wired)

| action | Name | Notes |
|---|---|---|
| 0 | `API_GET_PAGE` (`page=`) | Structured web-UI pages: `DASHBOARD=0`, `MODE=1`, `NETWORK=2`, `SECURITY=4`, `SETTINGS_OTA=7`, `SETTINGS_LED=8`, `BACKUP_RESTORE=31`, `BLE=32`. Could power richer `status` output. |
| 8 | `API_FLASH_ESP` (`fwUrl=`) | OTA-flash the ESP32 firmware. Out of scope (dangerous). |
| 6 | `API_FLASH_ZB` (`baud`,`fwUrl`,`fwType`,`fwVer`,`fwCh`,`zbChipIdx`) | OTA-flash the Zigbee radio. Out of scope (dangerous). |

## Historical note

`docs/sops/zigbee2mqtt.md` (cberg homelab) used `GET /api2?action=4&cmd=0` as a
liveness probe. Per pysmlight that is `CMD_ZB_ROUTER_RECON` — a router reconnect,
not a benign read. zigbeectl uses `GET /ha_info` for liveness instead; the SOP's
probe should be updated to match.
