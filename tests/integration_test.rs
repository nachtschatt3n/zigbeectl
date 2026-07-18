// zigbeectl - CLI for operating a Zigbee2MQTT mesh and SLZB hardware
// Copyright (C) 2026 Mathias Uhl <mathiasuhl@gmx.de>
//
// This program is free software: you can redistribute it and/or modify it under
// the terms of the GNU General Public License as published by the Free Software
// Foundation, either version 3 of the License, or (at your option) any later
// version. See <https://www.gnu.org/licenses/>.

//! Black-box tests that spawn the built binary. No cluster/broker required — they
//! exercise the CLI surface: help text, examples, guarded-command messaging, and
//! completion generation.

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

/// A command with an isolated, empty config dir so tests never touch real config.
fn zctl() -> Command {
    let mut cmd = Command::cargo_bin("zigbeectl").unwrap();
    let dir = tempdir().unwrap();
    cmd.env("ZIGBEECTL_CONFIG_DIR", dir.path());
    // Keep the tempdir alive for the duration of the process by leaking it.
    std::mem::forget(dir);
    cmd
}

#[test]
fn top_help_has_explainer_and_examples() {
    zctl()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Zigbee2MQTT"))
        .stdout(predicate::str::contains("EXAMPLES:"))
        .stdout(predicate::str::contains("zigbeectl health"));
}

#[test]
fn version_flag_works() {
    zctl().arg("--version").assert().success();
}

#[test]
fn every_group_help_renders() {
    for group in [
        "device",
        "permit-join",
        "bridge",
        "coordinator",
        "router",
        "db",
        "group",
        "events",
        "logs",
        "health",
        "config",
        "ghost-scan",
    ] {
        zctl()
            .args([group, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Usage"));
    }
}

#[test]
fn new_device_subcommands_exist() {
    for sub in [
        "state",
        "availability",
        "interview",
        "configure",
        "bind",
        "ota",
    ] {
        zctl()
            .args(["device", sub, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Usage"));
    }
}

#[test]
fn config_set_writes_key() {
    let dir = tempdir().unwrap();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "set", "broker.host", "10.9.8.7"])
        .assert()
        .success()
        .stdout(predicate::str::contains("set broker.host"));
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "show", "-o", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("10.9.8.7"));
}

#[test]
fn health_help_documents_quick_and_exit() {
    zctl()
        .args(["health", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--quick"));
}

#[test]
fn bind_dry_run_prints_payload() {
    let dir = tempdir().unwrap();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "init"])
        .assert()
        .success();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args([
            "device",
            "bind",
            "SwitchA",
            "LampB",
            "--cluster",
            "genOnOff",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("genOnOff"));
}

#[test]
fn device_help_documents_force_preflight() {
    zctl()
        .args(["device", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("pre-flight"))
        .stdout(predicate::str::contains("EXAMPLES:"));
}

#[test]
fn permit_join_help_documents_close_payload() {
    zctl()
        .args(["permit-join", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("time"));
}

#[test]
fn completion_generates_bash() {
    zctl()
        .args(["completion", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("zigbeectl"));
}

#[test]
fn config_path_prints_locations() {
    zctl()
        .args(["config", "path"])
        .assert()
        .success()
        .stdout(predicate::str::contains("user:"))
        .stdout(predicate::str::contains("local:"));
}

#[test]
fn config_init_then_show() {
    let dir = tempdir().unwrap();
    // init writes the starter config...
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("wrote starter config"));
    // ...and show masks + renders it.
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "show", "-o", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("zigbee2mqtt"));
}

#[test]
fn missing_broker_errors_cleanly() {
    // No config at all -> device list should fail with a helpful message.
    zctl()
        .args(["device", "list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no broker configured"));
}

#[test]
fn dry_run_permit_join_open_does_not_connect() {
    // With a config present but --dry-run, open should print intent and exit 0
    // without contacting any broker.
    let dir = tempdir().unwrap();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "init"])
        .assert()
        .success();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["permit-join", "open", "--time", "30", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[dry-run]"))
        .stdout(predicate::str::contains("\"time\":30"));
}

#[test]
fn dry_run_db_inject_shows_snapshot_and_sequence() {
    let dir = tempdir().unwrap();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args(["config", "init"])
        .assert()
        .success();
    Command::cargo_bin("zigbeectl")
        .unwrap()
        .env("ZIGBEECTL_CONFIG_DIR", dir.path())
        .args([
            "db",
            "inject",
            "0x00124b0031dffd19",
            "SLZB-06P7",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("[dry-run]"))
        .stdout(predicate::str::contains("SLZB-06P7"));
}
