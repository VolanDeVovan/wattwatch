use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub broker: Broker,
    /// Where `run` serves snapshots; defaults to `$XDG_RUNTIME_DIR/wattwatch.sock`.
    pub socket: Option<PathBuf>,
    /// Last known telemetry, kept across restarts; defaults to
    /// `$XDG_STATE_HOME/wattwatch/state.json`.
    pub state_file: Option<PathBuf>,
    /// A device that has sent nothing for this long is shown offline.
    #[serde(default = "default_stale")]
    pub stale_after_secs: u64,
    pub publish: Option<Publish>,
    #[serde(rename = "device", default)]
    pub devices: Vec<Device>,
}

fn default_stale() -> u64 {
    60
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Broker {
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: Option<String>,
    /// File holding the password (first line), e.g. a sops secret.
    pub password_file: Option<PathBuf>,
    pub client_id: Option<String>,
}

fn default_port() -> u16 {
    1883
}

/// Republish each device's decoded state, retained, as JSON to
/// `<prefix>/<device name>/state`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    pub prefix: String,
}

// No deny_unknown_fields here: serde cannot combine it with `flatten`.
// DeviceKind rejects unknown keys instead.
#[derive(Debug, Deserialize)]
pub struct Device {
    /// Short id, used in topics and as the key in snapshots.
    pub name: String,
    /// Display name; defaults to `name`.
    pub label: Option<String>,
    #[serde(flatten)]
    pub kind: DeviceKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DeviceKind {
    Ecoflow {
        serial: String,
        /// Overrides the model guessed from the serial number.
        model: Option<String>,
    },
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let mut names = std::collections::HashSet::new();
        for d in &config.devices {
            if !names.insert(&d.name) {
                bail!("device name {:?} is used twice", d.name);
            }
        }
        Ok(config)
    }

    pub fn password(&self) -> Result<Option<String>> {
        let Some(path) = &self.broker.password_file else { return Ok(None) };
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Some(text.lines().next().unwrap_or_default().to_owned()))
    }
}

pub fn default_config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("wattwatch/config.toml")
}

pub fn default_state_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("wattwatch/state.json")
}

pub fn default_socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("wattwatch.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example() {
        let c: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
        assert_eq!(c.devices.len(), 2);
        assert!(matches!(&c.devices[0].kind, DeviceKind::Ecoflow { serial, .. } if serial.starts_with("MR51")));
    }
}
