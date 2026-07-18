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

//! Configuration loading and resolution.
//!
//! Two scopes are supported, mirroring `unifictl`:
//! - **user**: `~/.config/zigbeectl/config.yaml` (override dir via `ZIGBEECTL_CONFIG_DIR`)
//! - **local**: `./.zigbeectl.yaml` in the current working directory
//!
//! The local scope overrides the user scope field-by-field. [`resolve`] then
//! applies sensible defaults and any CLI-provided overrides, returning a fully
//! populated [`Effective`] the rest of the program can use without `Option`s.

use anyhow::{Context, Result, bail};
use dirs::config_dir;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use thiserror::Error;

pub const DEFAULT_BASE_TOPIC: &str = "zigbee2mqtt";
pub const DEFAULT_BROKER_PORT: u16 = 1883;
pub const DEFAULT_COORDINATOR_SERIAL_PORT: u16 = 6638;
pub const EXAMPLE_CONFIG: &str = include_str!("../config.example.yaml");

/// Raw, on-disk configuration. Every field is optional so partial configs and
/// scope merges work cleanly.
#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct Config {
    pub broker: Option<BrokerConfig>,
    pub base_topic: Option<String>,
    pub coordinator: Option<CoordinatorConfig>,
    pub router: Option<RouterConfig>,
    pub kube: Option<KubeConfig>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct BrokerConfig {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct CoordinatorConfig {
    pub host: Option<String>,
    pub serial_port: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct RouterConfig {
    pub host: Option<String>,
    pub ieee: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct KubeConfig {
    pub namespace: Option<String>,
    pub mosquitto_deploy: Option<String>,
    pub mosquitto_container: Option<String>,
    pub z2m_deploy: Option<String>,
    pub use_mise: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Local,
    User,
}

#[derive(Debug, Error)]
#[allow(clippy::enum_variant_names)]
pub enum ConfigError {
    #[error("could not locate a writable config directory for the current user")]
    MissingConfigDir,
    #[error(
        "no broker configured; run `zigbeectl config init` then set broker.host, or pass --broker <host[:port]>"
    )]
    MissingBroker,
    #[error(
        "no {role} host configured; set {role}.host in your config (see `zigbeectl config init`)"
    )]
    MissingDeviceHost { role: &'static str },
}

/// Fully-resolved broker connection details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerEffective {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl BrokerEffective {
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorEffective {
    pub host: String,
    pub serial_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterEffective {
    pub host: String,
    pub ieee: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeEffective {
    pub namespace: String,
    pub mosquitto_deploy: String,
    pub mosquitto_container: String,
    pub z2m_deploy: String,
    pub use_mise: bool,
}

impl Default for KubeEffective {
    fn default() -> Self {
        KubeEffective {
            namespace: "home-automation".to_string(),
            mosquitto_deploy: "mosquitto".to_string(),
            mosquitto_container: "app".to_string(),
            z2m_deploy: "zigbee2mqtt".to_string(),
            use_mise: true,
        }
    }
}

/// A fully-resolved configuration with defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    pub broker: BrokerEffective,
    pub base_topic: String,
    pub coordinator: Option<CoordinatorEffective>,
    pub router: Option<RouterEffective>,
    pub kube: KubeEffective,
}

impl Effective {
    /// Coordinator details or a descriptive error if unset.
    pub fn require_coordinator(&self) -> Result<&CoordinatorEffective> {
        self.coordinator
            .as_ref()
            .ok_or(ConfigError::MissingDeviceHost {
                role: "coordinator",
            })
            .map_err(Into::into)
    }

    /// Router details or a descriptive error if unset.
    pub fn require_router(&self) -> Result<&RouterEffective> {
        self.router
            .as_ref()
            .ok_or(ConfigError::MissingDeviceHost { role: "router" })
            .map_err(Into::into)
    }
}

/// Overrides supplied on the command line (global flags).
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub broker: Option<String>,
    pub base_topic: Option<String>,
}

pub fn config_path(scope: Scope, cwd: &Path) -> Result<PathBuf> {
    match scope {
        Scope::Local => Ok(cwd.join(".zigbeectl.yaml")),
        Scope::User => {
            if let Ok(custom) = env::var("ZIGBEECTL_CONFIG_DIR") {
                return Ok(PathBuf::from(custom).join("config.yaml"));
            }
            let base = config_dir().ok_or(ConfigError::MissingConfigDir)?;
            Ok(base.join("zigbeectl").join("config.yaml"))
        }
    }
}

pub fn load(cwd: &Path) -> Result<Config> {
    let user = read_if_exists(&config_path(Scope::User, cwd)?)?.unwrap_or_default();
    let local = read_if_exists(&config_path(Scope::Local, cwd)?)?.unwrap_or_default();
    Ok(merge(user, local))
}

/// Load a single scope's config (unmerged), defaulting to empty if absent.
pub fn load_scope(scope: Scope, cwd: &Path) -> Result<Config> {
    Ok(read_if_exists(&config_path(scope, cwd)?)?.unwrap_or_default())
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn save(scope: Scope, config: &Config, cwd: &Path) -> Result<PathBuf> {
    let path = config_path(scope, cwd)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {parent:?}"))?;
    }
    let serialized = serde_yaml::to_string(config).context("serializing config")?;
    fs::write(&path, serialized).with_context(|| format!("writing {path:?}"))?;
    Ok(path)
}

/// Resolve the merged config plus CLI overrides into an [`Effective`].
pub fn resolve(cwd: &Path, overrides: &Overrides) -> Result<Effective> {
    let merged = load(cwd)?;
    resolve_config(merged, overrides)
}

/// Split of [`resolve`] that operates on an already-loaded [`Config`] so it can
/// be unit-tested without touching the filesystem.
pub fn resolve_config(merged: Config, overrides: &Overrides) -> Result<Effective> {
    let mut broker = merged.broker.unwrap_or_default();

    // --broker host[:port] override.
    if let Some(raw) = &overrides.broker {
        let (host, port) = parse_broker(raw)?;
        broker.host = Some(host);
        if let Some(p) = port {
            broker.port = Some(p);
        }
    }

    let host = broker.host.clone().ok_or(ConfigError::MissingBroker)?;
    let broker = BrokerEffective {
        host,
        port: broker.port.unwrap_or(DEFAULT_BROKER_PORT),
        username: broker.username,
        password: broker.password,
    };

    let base_topic = overrides
        .base_topic
        .clone()
        .or(merged.base_topic)
        .unwrap_or_else(|| DEFAULT_BASE_TOPIC.to_string());

    let coordinator = match merged.coordinator {
        Some(c) => c.host.map(|host| CoordinatorEffective {
            host,
            serial_port: c.serial_port.unwrap_or(DEFAULT_COORDINATOR_SERIAL_PORT),
        }),
        None => None,
    };

    let router = match merged.router {
        Some(r) => r.host.map(|host| RouterEffective { host, ieee: r.ieee }),
        None => None,
    };

    let kube = {
        let k = merged.kube.unwrap_or_default();
        let d = KubeEffective::default();
        KubeEffective {
            namespace: k.namespace.unwrap_or(d.namespace),
            mosquitto_deploy: k.mosquitto_deploy.unwrap_or(d.mosquitto_deploy),
            mosquitto_container: k.mosquitto_container.unwrap_or(d.mosquitto_container),
            z2m_deploy: k.z2m_deploy.unwrap_or(d.z2m_deploy),
            use_mise: k.use_mise.unwrap_or(d.use_mise),
        }
    };

    Ok(Effective {
        broker,
        base_topic,
        coordinator,
        router,
        kube,
    })
}

/// Parse a broker override: `host`, `host:port`, `[ipv6]`, or `[ipv6]:port`.
/// A bare IPv6 literal (multiple colons, no brackets) is treated as a host.
pub fn parse_broker(raw: &str) -> Result<(String, Option<u16>)> {
    let raw = raw.trim();
    // Bracketed IPv6: [addr] or [addr]:port
    if let Some(rest) = raw.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("unterminated '[' in broker {raw:?}"))?;
        let port = match tail.strip_prefix(':') {
            Some(p) if !p.is_empty() => Some(
                p.parse()
                    .with_context(|| format!("invalid broker port in {raw:?}"))?,
            ),
            _ => None,
        };
        return Ok((host.to_string(), port));
    }
    // Bare IPv6 literal (2+ colons) has no port.
    if raw.matches(':').count() > 1 {
        return Ok((raw.to_string(), None));
    }
    match raw.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            let port: u16 = port
                .parse()
                .with_context(|| format!("invalid broker port in {raw:?}"))?;
            Ok((host.to_string(), Some(port)))
        }
        _ => Ok((raw.to_string(), None)),
    }
}

/// Set a dotted config key on a [`Config`] (for `zigbeectl config set`).
pub fn set_key(cfg: &mut Config, key: &str, value: &str) -> Result<()> {
    let v = value.to_string();
    let parse_port = |v: &str| -> Result<u16> {
        v.parse()
            .with_context(|| format!("expected a port number, got {v:?}"))
    };
    match key {
        "broker.host" => cfg.broker.get_or_insert_with(Default::default).host = Some(v),
        "broker.port" => {
            cfg.broker.get_or_insert_with(Default::default).port = Some(parse_port(&v)?)
        }
        "broker.username" => cfg.broker.get_or_insert_with(Default::default).username = Some(v),
        "broker.password" => cfg.broker.get_or_insert_with(Default::default).password = Some(v),
        "base_topic" => cfg.base_topic = Some(v),
        "coordinator.host" => cfg.coordinator.get_or_insert_with(Default::default).host = Some(v),
        "coordinator.serial_port" => {
            cfg.coordinator
                .get_or_insert_with(Default::default)
                .serial_port = Some(parse_port(&v)?)
        }
        "router.host" => cfg.router.get_or_insert_with(Default::default).host = Some(v),
        "router.ieee" => cfg.router.get_or_insert_with(Default::default).ieee = Some(v),
        "kube.namespace" => cfg.kube.get_or_insert_with(Default::default).namespace = Some(v),
        "kube.mosquitto_deploy" => {
            cfg.kube
                .get_or_insert_with(Default::default)
                .mosquitto_deploy = Some(v)
        }
        "kube.mosquitto_container" => {
            cfg.kube
                .get_or_insert_with(Default::default)
                .mosquitto_container = Some(v)
        }
        "kube.z2m_deploy" => cfg.kube.get_or_insert_with(Default::default).z2m_deploy = Some(v),
        "kube.use_mise" => {
            cfg.kube.get_or_insert_with(Default::default).use_mise = Some(
                v.parse()
                    .with_context(|| format!("expected true/false, got {v:?}"))?,
            )
        }
        other => bail!(
            "unknown config key {other:?}. Known keys: broker.{{host,port,username,password}}, \
             base_topic, coordinator.{{host,serial_port}}, router.{{host,ieee}}, \
             kube.{{namespace,mosquitto_deploy,mosquitto_container,z2m_deploy,use_mise}}"
        ),
    }
    Ok(())
}

fn read_if_exists(path: &Path) -> Result<Option<Config>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents = fs::read_to_string(path).with_context(|| format!("reading {path:?}"))?;
    let config = serde_yaml::from_str(&contents).with_context(|| format!("parsing {path:?}"))?;
    Ok(Some(config))
}

fn merge(user: Config, local: Config) -> Config {
    Config {
        broker: merge_opt(user.broker, local.broker, merge_broker),
        base_topic: local.base_topic.or(user.base_topic),
        coordinator: merge_opt(user.coordinator, local.coordinator, |u, l| {
            CoordinatorConfig {
                host: l.host.or(u.host),
                serial_port: l.serial_port.or(u.serial_port),
            }
        }),
        router: merge_opt(user.router, local.router, |u, l| RouterConfig {
            host: l.host.or(u.host),
            ieee: l.ieee.or(u.ieee),
        }),
        kube: merge_opt(user.kube, local.kube, |u, l| KubeConfig {
            namespace: l.namespace.or(u.namespace),
            mosquitto_deploy: l.mosquitto_deploy.or(u.mosquitto_deploy),
            mosquitto_container: l.mosquitto_container.or(u.mosquitto_container),
            z2m_deploy: l.z2m_deploy.or(u.z2m_deploy),
            use_mise: l.use_mise.or(u.use_mise),
        }),
    }
}

fn merge_broker(u: BrokerConfig, l: BrokerConfig) -> BrokerConfig {
    BrokerConfig {
        host: l.host.or(u.host),
        port: l.port.or(u.port),
        username: l.username.or(u.username),
        password: l.password.or(u.password),
    }
}

fn merge_opt<T>(user: Option<T>, local: Option<T>, f: impl FnOnce(T, T) -> T) -> Option<T> {
    match (user, local) {
        (Some(u), Some(l)) => Some(f(u, l)),
        (Some(u), None) => Some(u),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;
    use tempfile::tempdir;

    static ENV_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap()
    }

    #[test]
    fn merges_user_and_local_with_local_winning() {
        let _g = lock();
        let cwd = tempdir().unwrap();
        unsafe {
            env::set_var("ZIGBEECTL_CONFIG_DIR", cwd.path().join("cfg"));
        }
        fs::create_dir_all(cwd.path().join("cfg")).unwrap();

        let user = Config {
            broker: Some(BrokerConfig {
                host: Some("10.0.0.1".into()),
                port: Some(1883),
                username: Some("u".into()),
                password: None,
            }),
            base_topic: Some("zigbee2mqtt".into()),
            coordinator: Some(CoordinatorConfig {
                host: Some("10.0.0.20".into()),
                serial_port: None,
            }),
            router: None,
            kube: None,
        };
        save(Scope::User, &user, cwd.path()).unwrap();

        // Local overrides only the broker host and adds a router.
        let local = Config {
            broker: Some(BrokerConfig {
                host: Some("192.168.55.15".into()),
                port: None,
                username: None,
                password: None,
            }),
            base_topic: None,
            coordinator: None,
            router: Some(RouterConfig {
                host: Some("192.168.32.21".into()),
                ieee: Some("0xabc".into()),
            }),
            kube: None,
        };
        save(Scope::Local, &local, cwd.path()).unwrap();

        let eff = resolve(cwd.path(), &Overrides::default()).unwrap();
        assert_eq!(eff.broker.host, "192.168.55.15"); // local wins
        assert_eq!(eff.broker.port, 1883); // preserved from user
        assert_eq!(eff.broker.username.as_deref(), Some("u")); // preserved from user
        assert_eq!(eff.base_topic, "zigbee2mqtt");
        assert_eq!(eff.coordinator.as_ref().unwrap().host, "10.0.0.20");
        assert_eq!(eff.coordinator.as_ref().unwrap().serial_port, 6638); // default
        assert_eq!(eff.router.as_ref().unwrap().host, "192.168.32.21");
        assert_eq!(eff.kube.mosquitto_container, "app"); // default
    }

    #[test]
    fn errors_when_no_broker() {
        let _g = lock();
        let cwd = tempdir().unwrap();
        unsafe {
            env::set_var("ZIGBEECTL_CONFIG_DIR", cwd.path().join("cfg2"));
        }
        fs::create_dir_all(cwd.path().join("cfg2")).unwrap();
        let err = resolve(cwd.path(), &Overrides::default()).unwrap_err();
        assert!(err.to_string().contains("no broker configured"));
    }

    #[test]
    fn broker_override_parses_host_and_port() {
        assert_eq!(
            parse_broker("192.168.1.5:1884").unwrap(),
            ("192.168.1.5".to_string(), Some(1884))
        );
        assert_eq!(
            parse_broker("mqtt.local").unwrap(),
            ("mqtt.local".to_string(), None)
        );
        assert!(parse_broker("host:notaport").is_err());
    }

    #[test]
    fn broker_override_handles_ipv6() {
        // Bare IPv6 literal → host, no port.
        assert_eq!(
            parse_broker("fe80::1").unwrap(),
            ("fe80::1".to_string(), None)
        );
        // Bracketed IPv6 with port.
        assert_eq!(
            parse_broker("[fe80::1]:1884").unwrap(),
            ("fe80::1".to_string(), Some(1884))
        );
        // Bracketed IPv6 without port.
        assert_eq!(parse_broker("[::1]").unwrap(), ("::1".to_string(), None));
    }

    #[test]
    fn set_key_updates_fields_and_rejects_unknown() {
        let mut cfg = Config::default();
        set_key(&mut cfg, "broker.host", "10.0.0.9").unwrap();
        set_key(&mut cfg, "broker.port", "1884").unwrap();
        set_key(&mut cfg, "router.ieee", "0xdead").unwrap();
        set_key(&mut cfg, "kube.use_mise", "false").unwrap();
        assert_eq!(
            cfg.broker.as_ref().unwrap().host.as_deref(),
            Some("10.0.0.9")
        );
        assert_eq!(cfg.broker.as_ref().unwrap().port, Some(1884));
        assert_eq!(cfg.router.as_ref().unwrap().ieee.as_deref(), Some("0xdead"));
        assert_eq!(cfg.kube.as_ref().unwrap().use_mise, Some(false));
        assert!(set_key(&mut cfg, "broker.port", "notaport").is_err());
        assert!(set_key(&mut cfg, "bogus.key", "x").is_err());
    }

    #[test]
    fn cli_override_applies_over_config() {
        let cfg = Config {
            broker: Some(BrokerConfig {
                host: Some("1.2.3.4".into()),
                port: Some(1883),
                username: None,
                password: None,
            }),
            ..Default::default()
        };
        let overrides = Overrides {
            broker: Some("9.9.9.9:1999".into()),
            base_topic: Some("zb2".into()),
        };
        let eff = resolve_config(cfg, &overrides).unwrap();
        assert_eq!(eff.broker.host, "9.9.9.9");
        assert_eq!(eff.broker.port, 1999);
        assert_eq!(eff.base_topic, "zb2");
    }

    #[test]
    fn example_config_parses() {
        let cfg: Config = serde_yaml::from_str(EXAMPLE_CONFIG).unwrap();
        let eff = resolve_config(cfg, &Overrides::default()).unwrap();
        assert_eq!(eff.base_topic, "zigbee2mqtt");
        assert_eq!(eff.broker.port, 1883);
        assert!(eff.coordinator.is_some());
        assert!(eff.router.is_some());
    }
}
