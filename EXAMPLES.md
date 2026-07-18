# zigbeectl — worked examples

End-to-end recipes that mirror the procedures in the cberg homelab
`docs/sops/zigbee2mqtt.md`, so the CLI and the SOP stay in lockstep. Each recipe
assumes `zigbeectl config init` has been run and the config points at your mesh.

Every mutating command supports `--dry-run` (print intent, change nothing) and
`--yes` (skip the confirmation prompt, for automation). Try each recipe with
`--dry-run` first.

---

## 1. Re-pair a new sensor (SOP §5 Example A)

```bash
# See the mesh before
zigbeectl device list

# Open the pairing window (guarded + confirmed), press the device's pair button
zigbeectl permit-join open --time 254

# Watch the join land live
zigbeectl logs -f --source z2m

# Once it appears, name it and close the window
zigbeectl device rename 0x00124b00XXXXXXXX "Living Room Sensor"
zigbeectl permit-join close

# Confirm the window is closed
zigbeectl permit-join status
```

---

## 2. Recover a router that dropped off the mesh (SOP §4f)

The SLZB router reports `availability:false` by design, so judge it by the
network map, not availability.

```bash
# Is the core still on the LAN and powered? (want ethernet:true)
zigbeectl router status

# Is the radio actually in the mesh? Look for the router node's links + last_seen
zigbeectl bridge map --routes

# Least-invasive first: radio-only restart, then re-check the map
zigbeectl router restart-radio      # guarded ("Zigbee Restart", never Flash-Mode)
zigbeectl bridge map --routes

# Still no links? escalate on the ladder
zigbeectl router reconnect
zigbeectl router reboot
```

> If the write actions report "not yet wired", the SLZB `/api2` codes haven't
> been mapped yet — perform the button from the SLZB web UI for now. `status`,
> `ping`, and the network-map read paths work regardless.

---

## 3. DB-inject an interview-failing SLZB router (SOP §4d)

For a router stuck at `interview_completed=false` / `Interview failed because can
not get node descriptor` — **do not reflash**; inject the DB row instead.

```bash
# Confirm the failure
zigbeectl device show 0x00124b0031dffd19

# Snapshot first, then get the exact filled-in recovery sequence to run
zigbeectl db inject 0x00124b0031dffd19 SLZB-06P7

# (run the printed scale-to-0 + edit + scale-to-1 sequence, then verify)
zigbeectl device show 0x00124b0031dffd19
zigbeectl bridge map
```

zigbeectl snapshots `/data/database.db` before anything and never auto-runs the
live-mesh edit — it prints the sequence for you to review and execute.

---

## 4. Tail a live incident across the whole stack

```bash
# Everything, merged and colour-coded by source
zigbeectl logs -f

# Only warnings and errors from Z2M + the broker
zigbeectl logs -f --source z2m,mosquitto --level warn

# Last 100 lines, time-ordered, no follow
zigbeectl logs --tail 100
```

---

## 5. Daily health snapshot

```bash
zigbeectl health                 # human-readable table + summary line
zigbeectl health -o json | jq '.[] | select(.status=="FAIL")'
```

---

## 6. Find and clean up a ghost device (SOP §8 Diagnose 2)

```bash
# Compare physical SLZB responders to Z2M's device rows
zigbeectl ghost-scan

# If a row has no physical unit behind it, soft-remove it (never --force a ghost)
zigbeectl permit-join close
zigbeectl device remove 0x00124b00XXXXXXXX
```

---

## 7. Scripting / machine output

```bash
# Pipe device inventory as JSON
zigbeectl device list -o json | jq -r '.[].ieee_address'

# CSV of stale devices for a spreadsheet
zigbeectl device stale --days 7 -o csv > stale.csv

# Narrow a table to specific columns, filtered and sorted
zigbeectl device list --columns ieee_address,friendly_name,type --sort-by type --filter Router
```
