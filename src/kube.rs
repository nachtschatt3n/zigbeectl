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

//! Thin `kubectl` wrapper for the operations that can't go over MQTT/HTTP:
//! pod/HelmRelease health, log tailing, and the scale/exec dance behind
//! `db snapshot|inject|rollback`.
//!
//! Command construction is isolated behind [`CommandRunner`] so the argv-building
//! and higher-level flows are unit-testable with a [`FakeRunner`] — no cluster
//! required. `mise exec -- kubectl …` prefixing is applied per config.

use anyhow::{Context, Result, bail};
use std::process::{Child, Command, Stdio};

use crate::config::KubeEffective;

/// Result of a one-shot command.
#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs external commands. Real code uses [`RealRunner`]; tests use a fake.
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CmdOutput>;
}

pub struct RealRunner;

impl CommandRunner for RealRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CmdOutput> {
        let out = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("running {program} {}", args.join(" ")))?;
        Ok(CmdOutput {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        })
    }
}

/// Build the `(program, args)` for a kubectl invocation, honouring `use_mise`.
/// Pure and unit-tested.
pub fn build_kubectl(cfg: &KubeEffective, kubectl_args: &[&str]) -> (String, Vec<String>) {
    if cfg.use_mise {
        let mut args = vec!["exec".to_string(), "--".to_string(), "kubectl".to_string()];
        args.extend(kubectl_args.iter().map(|s| s.to_string()));
        ("mise".to_string(), args)
    } else {
        (
            "kubectl".to_string(),
            kubectl_args.iter().map(|s| s.to_string()).collect(),
        )
    }
}

pub struct Kube<'a, R: CommandRunner> {
    cfg: &'a KubeEffective,
    runner: R,
}

impl<'a, R: CommandRunner> Kube<'a, R> {
    pub fn new(cfg: &'a KubeEffective, runner: R) -> Self {
        Kube { cfg, runner }
    }

    fn kubectl(&self, args: &[&str]) -> Result<CmdOutput> {
        let (program, full) = build_kubectl(self.cfg, args);
        self.runner.run(&program, &full)
    }

    /// Is the Zigbee2MQTT pod Ready?
    pub fn z2m_pod_ready(&self) -> Result<bool> {
        let out = self.kubectl(&[
            "-n",
            &self.cfg.namespace,
            "get",
            "pods",
            "-l",
            "app.kubernetes.io/name=zigbee2mqtt",
            "-o",
            "jsonpath={.items[0].status.containerStatuses[0].ready}",
        ])?;
        Ok(out.success && out.stdout.trim() == "true")
    }

    /// Is the Zigbee2MQTT HelmRelease `Ready=True`?
    pub fn z2m_helmrelease_ready(&self) -> Result<bool> {
        let out = self.kubectl(&[
            "-n",
            &self.cfg.namespace,
            "get",
            "helmrelease",
            &self.cfg.z2m_deploy,
            "-o",
            r#"jsonpath={.status.conditions[?(@.type=="Ready")].status}"#,
        ])?;
        Ok(out.success && out.stdout.trim() == "True")
    }

    /// One-shot log fetch (no follow). `container` is optional. `timestamps`
    /// prepends an RFC3339 time to each line so records can be time-ordered.
    pub fn logs(
        &self,
        deploy: &str,
        container: Option<&str>,
        since: Option<&str>,
        tail: Option<u32>,
        timestamps: bool,
    ) -> Result<String> {
        let target = format!("deploy/{deploy}");
        let mut args: Vec<String> = vec![
            "-n".into(),
            self.cfg.namespace.clone(),
            "logs".into(),
            target,
        ];
        if let Some(c) = container {
            args.push("-c".into());
            args.push(c.to_string());
        }
        if timestamps {
            args.push("--timestamps".into());
        }
        if let Some(s) = since {
            args.push(format!("--since={s}"));
        }
        if let Some(t) = tail {
            args.push(format!("--tail={t}"));
        }
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let out = self.kubectl(&refs)?;
        if !out.success {
            bail!("kubectl logs {deploy} failed: {}", out.stderr.trim());
        }
        Ok(out.stdout)
    }

    /// Scale the Zigbee2MQTT deployment to `replicas`. Reserved for the guided
    /// DB-recovery flows; exercised by tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn scale_z2m(&self, replicas: u32) -> Result<()> {
        let out = self.kubectl(&[
            "-n",
            &self.cfg.namespace,
            "scale",
            &format!("deploy/{}", self.cfg.z2m_deploy),
            &format!("--replicas={replicas}"),
        ])?;
        if !out.success {
            bail!(
                "scaling {} to {replicas} failed: {}",
                self.cfg.z2m_deploy,
                out.stderr.trim()
            );
        }
        Ok(())
    }

    /// Snapshot `/data/database.db` inside the Z2M pod to a dated backup.
    pub fn db_snapshot(&self, backup_name: &str) -> Result<String> {
        let dest = format!("/data/{backup_name}");
        let out = self.kubectl(&[
            "-n",
            &self.cfg.namespace,
            "exec",
            &format!("deploy/{}", self.cfg.z2m_deploy),
            "--",
            "cp",
            "/data/database.db",
            &dest,
        ])?;
        if !out.success {
            bail!("db snapshot failed: {}", out.stderr.trim());
        }
        Ok(dest)
    }
}

/// Spawn a `kubectl logs -f` child with stdout piped, for the log follower.
pub fn spawn_logs_follow(
    cfg: &KubeEffective,
    deploy: &str,
    container: Option<&str>,
    since: Option<&str>,
) -> Result<Child> {
    let target = format!("deploy/{deploy}");
    let mut kargs: Vec<String> = vec![
        "-n".into(),
        cfg.namespace.clone(),
        "logs".into(),
        "-f".into(),
        "--timestamps".into(),
        target,
    ];
    if let Some(c) = container {
        kargs.push("-c".into());
        kargs.push(c.to_string());
    }
    if let Some(s) = since {
        kargs.push(format!("--since={s}"));
    }
    let karg_refs: Vec<&str> = kargs.iter().map(|s| s.as_str()).collect();
    let (program, args) = build_kubectl(cfg, &karg_refs);
    let child = Command::new(&program)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("spawning {program} logs -f {deploy}"))?;
    Ok(child)
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::cell::RefCell;

    /// Records invocations and returns canned outputs in order.
    pub struct FakeRunner {
        pub calls: RefCell<Vec<(String, Vec<String>)>>,
        pub outputs: RefCell<Vec<CmdOutput>>,
    }

    impl FakeRunner {
        pub fn new(outputs: Vec<CmdOutput>) -> Self {
            FakeRunner {
                calls: RefCell::new(Vec::new()),
                outputs: RefCell::new(outputs),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<CmdOutput> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            let mut outs = self.outputs.borrow_mut();
            if outs.is_empty() {
                Ok(CmdOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            } else {
                Ok(outs.remove(0))
            }
        }
    }

    pub fn ok(stdout: &str) -> CmdOutput {
        CmdOutput {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn cfg(use_mise: bool) -> KubeEffective {
        KubeEffective {
            use_mise,
            ..Default::default()
        }
    }

    #[test]
    fn build_kubectl_with_mise_prefix() {
        let (p, a) = build_kubectl(&cfg(true), &["get", "pods"]);
        assert_eq!(p, "mise");
        assert_eq!(a, vec!["exec", "--", "kubectl", "get", "pods"]);
    }

    #[test]
    fn build_kubectl_without_mise() {
        let (p, a) = build_kubectl(&cfg(false), &["get", "pods"]);
        assert_eq!(p, "kubectl");
        assert_eq!(a, vec!["get", "pods"]);
    }

    #[test]
    fn pod_ready_true() {
        let cfg = cfg(false);
        let runner = FakeRunner::new(vec![ok("true")]);
        let kube = Kube::new(&cfg, runner);
        assert!(kube.z2m_pod_ready().unwrap());
    }

    #[test]
    fn helmrelease_ready_true() {
        let cfg = cfg(false);
        let runner = FakeRunner::new(vec![ok("True")]);
        let kube = Kube::new(&cfg, runner);
        assert!(kube.z2m_helmrelease_ready().unwrap());
    }

    #[test]
    fn logs_builds_expected_args() {
        let cfg = cfg(false);
        let runner = FakeRunner::new(vec![ok("line1\nline2\n")]);
        let kube = Kube::new(&cfg, runner);
        let out = kube
            .logs("mosquitto", Some("app"), Some("10m"), Some(50), true)
            .unwrap();
        assert!(out.contains("line1"));
        // Inspect the recorded call.
        let calls = kube.runner.calls.borrow();
        let (_prog, args) = &calls[0];
        assert!(args.contains(&"deploy/mosquitto".to_string()));
        assert!(args.contains(&"-c".to_string()));
        assert!(args.contains(&"app".to_string()));
        assert!(args.iter().any(|a| a == "--since=10m"));
        assert!(args.iter().any(|a| a == "--tail=50"));
    }

    #[test]
    fn scale_failure_surfaces_stderr() {
        let cfg = cfg(false);
        let runner = FakeRunner::new(vec![CmdOutput {
            success: false,
            stdout: String::new(),
            stderr: "forbidden".into(),
        }]);
        let kube = Kube::new(&cfg, runner);
        let err = kube.scale_z2m(0).unwrap_err().to_string();
        assert!(err.contains("forbidden"));
    }
}
