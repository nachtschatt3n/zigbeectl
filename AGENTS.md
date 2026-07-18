# AGENTS.md — zigbeectl

Guidance for AI agents (and humans) working on this repository.

## What this is

`zigbeectl` is a Rust CLI for operating a Zigbee2MQTT mesh and its SLZB
coordinator/router hardware. It is a sibling of `unifictl` and follows the same
patterns: synchronous clients (no async runtime), YAML config with a user/local
two-scope merge, a hand-rolled output dispatcher, and matrix release CI.

## Build / lint / test

```bash
make lint     # cargo fmt --all -- --check  +  cargo clippy --all-targets -- -W clippy::all
make test     # cargo test --all-targets
make build    # cargo build --release
```

CI must be green before tagging. A `vX.Y.Z` tag (matching `Cargo.toml`'s version)
drives `release.yml`, which builds all platforms and publishes to crates.io (only
if `CRATES_IO_TOKEN` is set).

## Architecture

- `src/config.rs` — config schema, two-scope merge, `Effective` resolution.
- `src/output.rs` — `OutputFormat` + the `render`/`print_table`/`print_csv`/`print_llm` dispatcher.
- `src/mqtt.rs` — `rumqttc` sync client; event loop on a thread → `mpsc` for real timeouts. Topic/payload helpers are pure and tested.
- `src/slzb.rs` — SLZB HTTP client (`/ha_sensors`, `/metrics`, `/api2`). Write-action codes intentionally unmapped.
- `src/kube.rs` — `kubectl` wrapper behind a `CommandRunner` trait (`FakeRunner` in tests).
- `src/guards.rs` — the safety layer: payload builders + pre-flight checks.
- `src/commands/*.rs` — one module per command group; `main.rs` is the clap tree + dispatch only.

## Hard rules — do not weaken these

These encode `docs/sops/zigbee2mqtt.md` from the cberg homelab and are enforced by
`guards.rs`:

1. **permit_join close is always `{"time":0}`.** Never add a `{"value":false}` path.
2. **Force-remove requires the 3-step pre-flight** (`force_remove_preflight`) + confirmation.
3. **No SLZB Flash-Mode / radio-mode command may ever exist.** `SlzbAction` has no such variant; `code()` returning a Flash-Mode value is forbidden.
4. **DB mutations snapshot first.** `db inject`/`db rollback` snapshot before anything and do not auto-run the live-mesh edit — they emit the sequence.
5. **Coordinator absent from `bridge/devices` is normal**; the router's availability is unreliable — judge it by the network map. `health` must not flag these.

Every guard has a unit test asserting the rule. If you change a guard, the test
must change with a clear justification.

## Adding the SLZB write-action codes (open item)

`SlzbAction::code()` returns `None` for reboot / Zigbee-Restart / Router-Reconnect
because the `/api2?action=…&cmd=…` codes aren't documented. To wire them:

1. Open the SLZB-OS web UI (Settings and Tools → General settings) with browser
   automation + network capture; record the exact `/api2` request each button fires.
2. Map them in `SlzbAction::code()`. **Never** map the "Zigbee Flash Mode" button.
3. Add a test; document the codes in the README open-items section.

## Conventions

- Keep everything synchronous — do not introduce tokio/async into command paths.
- New network/kube I/O gets a pure, unit-tested helper (topic builder, arg builder, parser) so it's testable without live infra.
- Machine output formats (json/csv/raw/llm) must stay clean — status chatter goes through `Ctx::note`, which only prints in table mode.
