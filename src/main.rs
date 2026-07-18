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

mod commands;
mod config;
mod guards;
mod kube;
mod mqtt;
mod output;
mod slzb;

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use std::io;

use commands::Ctx;
use commands::logs::Level;
use config::{Overrides, Scope};
use output::{OutputFormat, RenderOpts};

const ABOUT: &str = "Operate a Zigbee2MQTT mesh and its SLZB coordinator/router hardware.";

const LONG_ABOUT: &str = "\
zigbeectl is a command-line tool for operating a Zigbee2MQTT home-automation mesh:
list and manage devices, open/close pairing, inspect the network map, watch a
unified log stream across the broker/Z2M/adapter, and safely drive the SLZB
coordinator/router hardware — with the dangerous operations gated behind the same
guards a seasoned operator would apply (force-remove pre-flight, permit_join that
can only ever close with {\"time\":0}, snapshot-before-DB-edit, and no path to the
destructive SLZB Flash-Mode).

It talks to the MQTT broker that Zigbee2MQTT publishes to, the SLZB devices over
HTTP, and (for db/health/logs) the Kubernetes deployment via kubectl. Configure it
once with `zigbeectl config init`.";

const TOP_EXAMPLES: &str = "\
EXAMPLES:
  zigbeectl config init                 # write a starter config, then edit it
  zigbeectl health                       # one-shot health snapshot of the stack
  zigbeectl device list                  # all devices as a table
  zigbeectl logs -f                       # unified live tail across all sources
  zigbeectl bridge map --routes          # network map with routing (30–60s)
  zigbeectl permit-join open --time 120  # open pairing for 2 minutes (guarded)
  zigbeectl permit-join close            # always sends {\"time\":0}

Global flags (e.g. -o json, --filter, --dry-run, --yes) work on every subcommand.";

#[derive(Parser)]
#[command(
    name = "zigbeectl",
    version,
    about = ABOUT,
    long_about = LONG_ABOUT,
    after_help = TOP_EXAMPLES,
    propagate_version = true
)]
struct Cli {
    /// Output format.
    #[arg(short, long, global = true, value_enum, default_value_t = OutputFormat::Table)]
    output: OutputFormat,

    /// Override the broker as host[:port].
    #[arg(long, global = true)]
    broker: Option<String>,

    /// Override the Zigbee2MQTT base topic.
    #[arg(long, global = true)]
    base_topic: Option<String>,

    /// Comma-separated columns for table/csv output.
    #[arg(long, global = true)]
    columns: Option<String>,

    /// Sort table rows by this field.
    #[arg(long, global = true)]
    sort_by: Option<String>,

    /// Keep only rows whose JSON contains this substring.
    #[arg(long, global = true)]
    filter: Option<String>,

    /// Keep only rows whose JSON matches this regex.
    #[arg(long, global = true)]
    filter_regex: Option<String>,

    /// Skip confirmation prompts on guarded actions.
    #[arg(long, global = true)]
    r#yes: bool,

    /// Show what a mutating command would do without doing it.
    #[arg(long, global = true)]
    dry_run: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the local configuration.
    #[command(subcommand)]
    Config(ConfigCmd),

    /// Inspect and manage Zigbee devices.
    #[command(
        subcommand,
        long_about = "List, inspect, rename, and remove Zigbee devices via the Z2M bridge.",
        after_help = "EXAMPLES:\n  zigbeectl device list\n  zigbeectl device show \"Kitchen Sensor\"\n  zigbeectl device rename 0x00124b00 \"Living Room\"\n  zigbeectl device remove 0x00124b00              # soft remove (recommended)\n  zigbeectl device remove 0x00124b00 --force      # guarded: runs the 3-step pre-flight\n  zigbeectl device stale --days 5"
    )]
    Device(DeviceCmd),

    /// Open, close, or check the pairing window.
    #[command(
        subcommand,
        name = "permit-join",
        long_about = "Control the Zigbee pairing window. Opening is guarded and confirmed; \
                      closing always sends {\"time\":0} (never {\"value\":false}, which Z2M ignores).",
        after_help = "EXAMPLES:\n  zigbeectl permit-join status\n  zigbeectl permit-join open --time 120\n  zigbeectl permit-join close"
    )]
    PermitJoin(PermitJoinCmd),

    /// Query the Z2M bridge (info/state/health/map/devices).
    #[command(
        subcommand,
        long_about = "Read bridge state and metadata, or request a network map.",
        after_help = "EXAMPLES:\n  zigbeectl bridge info\n  zigbeectl bridge state\n  zigbeectl bridge health\n  zigbeectl bridge map --routes    # request/response round-trip, 30–60s"
    )]
    Bridge(BridgeCmd),

    /// Inspect or control the SLZB coordinator.
    #[command(
        subcommand,
        long_about = "Read the SLZB coordinator over HTTP and check serial reachability. \
                      reboot is guarded (and its /api2 code is not yet mapped — see README).",
        after_help = "EXAMPLES:\n  zigbeectl coordinator status\n  zigbeectl coordinator ping\n  zigbeectl coordinator reboot --dry-run"
    )]
    Coordinator(CoordinatorCmd),

    /// Inspect or control the SLZB mesh router.
    #[command(
        subcommand,
        long_about = "Read the SLZB router; note its availability is unreliable by design, so \
                      judge liveness via `bridge map`. Control actions are guarded.",
        after_help = "EXAMPLES:\n  zigbeectl router status\n  zigbeectl router restart-radio --dry-run\n  zigbeectl router reconnect"
    )]
    Router(RouterCmd),

    /// Database recovery operations (snapshot / inject / rollback).
    #[command(
        subcommand,
        long_about = "Snapshot and recover /data/database.db. `snapshot` runs; `inject`/`rollback` \
                      snapshot first then print the exact SOP §4d/§11 sequence for you to run — \
                      zigbeectl never auto-runs a destructive live-mesh DB edit.",
        after_help = "EXAMPLES:\n  zigbeectl db snapshot\n  zigbeectl db inject 0x00124b0031dffd19 SLZB-06P7\n  zigbeectl db rollback database.db.bak-2026-07-14-preinj"
    )]
    Db(DbCmd),

    /// Unified, time-ordered logs across mosquitto, Z2M, and SLZB.
    #[command(
        long_about = "One pane over the whole stack: mosquitto + Z2M via kubectl, live Z2M lines \
                      via MQTT bridge/logging under --follow, and SLZB telemetry headers.",
        after_help = "EXAMPLES:\n  zigbeectl logs --tail 50\n  zigbeectl logs -f\n  zigbeectl logs --source z2m,mosquitto --level warn\n  zigbeectl logs --since 15m"
    )]
    Logs {
        /// Follow the logs live (Ctrl-C to stop).
        #[arg(short, long)]
        follow: bool,
        /// Only logs newer than this (e.g. 10m, 1h).
        #[arg(long)]
        since: Option<String>,
        /// Show only the last N lines per source.
        #[arg(long)]
        tail: Option<u32>,
        /// Comma-separated sources: z2m,mosquitto,coordinator,router,mqtt.
        #[arg(long)]
        source: Option<String>,
        /// Minimum level: debug|info|warn|error.
        #[arg(long)]
        level: Option<String>,
    },

    /// Aggregate health snapshot of the whole stack.
    #[command(
        long_about = "Read-only checks across pod/HelmRelease, bridge state, permit_join, device \
                      inventory + interviews, coordinator serial + ethernet, router ethernet, and \
                      router mesh membership (via the network map — the only reliable router-drop \
                      signal). Use --quick to skip the ~30–60s network-map scan.",
        after_help = "EXAMPLES:\n  zigbeectl health\n  zigbeectl health --quick\n  zigbeectl health -o json"
    )]
    Health {
        /// Skip the network-map scan (faster, but won't catch a router that has
        /// dropped out of the mesh).
        #[arg(long)]
        quick: bool,
    },

    /// Detect ghost devices by comparing SLZB responders to bridge/devices.
    #[command(name = "ghost-scan", after_help = "EXAMPLES:\n  zigbeectl ghost-scan")]
    GhostScan,

    /// Generate a shell completion script.
    Completion {
        /// Shell to generate for.
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Write a starter config to the user config path (won't overwrite).
    Init,
    /// Show the effective config (secrets masked).
    Show,
    /// Print the config file paths zigbeectl reads.
    Path,
}

#[derive(Subcommand)]
enum DeviceCmd {
    /// List all devices.
    List,
    /// Show one device by IEEE address or friendly name.
    Show { id: String },
    /// Rename a device.
    Rename { from: String, to: String },
    /// Remove a device (soft by default).
    Remove {
        id: String,
        /// Force-remove (guarded: runs the 3-step pre-flight + confirmation).
        #[arg(long)]
        force: bool,
    },
    /// List devices not seen within N days.
    Stale {
        #[arg(long, default_value_t = 5.0)]
        days: f64,
    },
}

#[derive(Subcommand)]
enum PermitJoinCmd {
    /// Open the pairing window (guarded).
    Open {
        #[arg(long, default_value_t = 254)]
        time: u16,
    },
    /// Close the pairing window.
    Close,
    /// Show whether pairing is open.
    Status,
}

#[derive(Subcommand)]
enum BridgeCmd {
    /// bridge/info.
    Info,
    /// bridge/state.
    State,
    /// bridge/health.
    Health,
    /// bridge/devices (alias of `device list`).
    Devices,
    /// Request a network map.
    Map {
        /// Include routing tables.
        #[arg(long)]
        routes: bool,
    },
}

#[derive(Subcommand)]
enum CoordinatorCmd {
    /// HTTP + serial + bridge/info.coordinator status.
    Status,
    /// Liveness probe (/api2 ok).
    Ping,
    /// Full device reboot (guarded).
    Reboot,
}

#[derive(Subcommand)]
enum RouterCmd {
    /// HTTP + bridge/devices row status.
    Status,
    /// Radio-only "Zigbee Restart" (guarded).
    RestartRadio,
    /// "Router Reconnect" (guarded).
    Reconnect,
    /// Full device reboot (guarded).
    Reboot,
}

#[derive(Subcommand)]
enum DbCmd {
    /// Snapshot /data/database.db (runs immediately).
    Snapshot,
    /// Guided DB injection for an interview-failing router.
    Inject { ieee: String, model: String },
    /// Guided restore from a named backup.
    Rollback { backup: String },
}

fn build_ctx(cli: &Cli) -> Result<Ctx> {
    let cwd = std::env::current_dir().context("resolving current directory")?;
    let overrides = Overrides {
        broker: cli.broker.clone(),
        base_topic: cli.base_topic.clone(),
    };
    let cfg = config::resolve(&cwd, &overrides)?;
    let render = RenderOpts {
        columns: cli
            .columns
            .as_ref()
            .map(|c| c.split(',').map(|s| s.trim().to_string()).collect()),
        sort_by: cli.sort_by.clone(),
        filter: cli.filter.clone(),
        filter_regex: cli.filter_regex.clone(),
    };
    Ok(Ctx {
        cfg,
        format: cli.output,
        render,
        assume_yes: cli.r#yes,
        dry_run: cli.dry_run,
    })
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    // Commands that don't need a resolved config.
    match &cli.command {
        Command::Completion { shell } => {
            let mut cmd = Cli::command();
            clap_complete::generate(*shell, &mut cmd, "zigbeectl", &mut io::stdout());
            return Ok(());
        }
        Command::Config(ConfigCmd::Init) => return config_init(),
        Command::Config(ConfigCmd::Path) => return config_path_cmd(),
        _ => {}
    }

    let ctx = build_ctx(&cli)?;

    match &cli.command {
        Command::Config(ConfigCmd::Show) => config_show(&ctx),
        Command::Config(_) => unreachable!("handled above"),

        Command::Device(cmd) => match cmd {
            DeviceCmd::List => commands::device::list(&ctx),
            DeviceCmd::Show { id } => commands::device::show(&ctx, id),
            DeviceCmd::Rename { from, to } => commands::device::rename(&ctx, from, to),
            DeviceCmd::Remove { id, force } => commands::device::remove(&ctx, id, *force),
            DeviceCmd::Stale { days } => commands::device::stale(&ctx, *days),
        },

        Command::PermitJoin(cmd) => match cmd {
            PermitJoinCmd::Open { time } => commands::permit_join::open(&ctx, *time),
            PermitJoinCmd::Close => commands::permit_join::close(&ctx),
            PermitJoinCmd::Status => commands::permit_join::status(&ctx),
        },

        Command::Bridge(cmd) => match cmd {
            BridgeCmd::Info => commands::bridge::info(&ctx),
            BridgeCmd::State => commands::bridge::state(&ctx),
            BridgeCmd::Health => commands::bridge::health(&ctx),
            BridgeCmd::Devices => commands::bridge::devices(&ctx),
            BridgeCmd::Map { routes } => commands::bridge::map(&ctx, *routes),
        },

        Command::Coordinator(cmd) => match cmd {
            CoordinatorCmd::Status => commands::coordinator::status(&ctx),
            CoordinatorCmd::Ping => commands::coordinator::ping(&ctx),
            CoordinatorCmd::Reboot => commands::coordinator::reboot(&ctx),
        },

        Command::Router(cmd) => match cmd {
            RouterCmd::Status => commands::router::status(&ctx),
            RouterCmd::RestartRadio => commands::router::restart_radio(&ctx),
            RouterCmd::Reconnect => commands::router::reconnect(&ctx),
            RouterCmd::Reboot => commands::router::reboot(&ctx),
        },

        Command::Db(cmd) => match cmd {
            DbCmd::Snapshot => commands::db::snapshot(&ctx),
            DbCmd::Inject { ieee, model } => commands::db::inject(&ctx, ieee, model),
            DbCmd::Rollback { backup } => commands::db::rollback(&ctx, backup),
        },

        Command::Logs {
            follow,
            since,
            tail,
            source,
            level,
        } => {
            let lvl = match level {
                Some(s) => Some(Level::parse(s).with_context(|| {
                    format!("invalid --level {s:?} (use debug|info|warn|error)")
                })?),
                None => None,
            };
            commands::logs::run(
                &ctx,
                *follow,
                since.as_deref(),
                *tail,
                source.as_deref(),
                lvl,
            )
        }

        Command::Health { quick } => commands::health::run(&ctx, *quick),
        Command::GhostScan => commands::ghost_scan(&ctx),
        Command::Completion { .. } => unreachable!("handled above"),
    }
}

fn config_init() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let path = config::config_path(Scope::User, &cwd)?;
    if path.exists() {
        println!("config already exists at {}", path.display());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, config::EXAMPLE_CONFIG)
        .with_context(|| format!("writing {}", path.display()))?;
    println!("wrote starter config to {}", path.display());
    println!("edit it, then run `zigbeectl health`.");
    Ok(())
}

fn config_path_cmd() -> Result<()> {
    let cwd = std::env::current_dir()?;
    println!(
        "user:  {}",
        config::config_path(Scope::User, &cwd)?.display()
    );
    println!(
        "local: {}",
        config::config_path(Scope::Local, &cwd)?.display()
    );
    Ok(())
}

fn config_show(ctx: &Ctx) -> Result<()> {
    let mask = |s: &Option<String>| s.as_ref().map(|_| "*****".to_string());
    let cfg = &ctx.cfg;
    let value = serde_json::json!({
        "broker": {
            "host": cfg.broker.host,
            "port": cfg.broker.port,
            "username": cfg.broker.username,
            "password": mask(&cfg.broker.password),
        },
        "base_topic": cfg.base_topic,
        "coordinator": cfg.coordinator.as_ref().map(|c| serde_json::json!({
            "host": c.host, "serial_port": c.serial_port,
        })),
        "router": cfg.router.as_ref().map(|r| serde_json::json!({
            "host": r.host, "ieee": r.ieee,
        })),
        "kube": {
            "namespace": cfg.kube.namespace,
            "mosquitto_deploy": cfg.kube.mosquitto_deploy,
            "mosquitto_container": cfg.kube.mosquitto_container,
            "z2m_deploy": cfg.kube.z2m_deploy,
            "use_mise": cfg.kube.use_mise,
        },
    });
    ctx.render(&value, &[])
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
