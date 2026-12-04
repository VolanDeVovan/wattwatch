use std::collections::HashSet;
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
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        let mut names = HashSet::new();
        for d in &self.devices {
            if !names.insert(&d.name) {
                bail!("device name {:?} is used twice", d.name);
            }
        }
        Ok(())
    }

    pub fn socket_path(&self) -> PathBuf {
        self.socket.clone().unwrap_or_else(default_socket_path)
    }

    pub fn state_path(&self) -> PathBuf {
        self.state_file.clone().unwrap_or_else(default_state_path)
    }
}

impl Broker {
    /// The first line of `password_file`, if one is configured.
    pub fn password(&self) -> Result<Option<String>> {
        let Some(path) = &self.password_file else { return Ok(None) };
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Some(text.lines().next().unwrap_or_default().to_owned()))
    }
}

/// An XDG base directory: `$var`, else `$HOME/<home_fallback>`, else the
/// current directory.
fn xdg_dir(var: &str, home_fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(home_fallback)))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_config_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("wattwatch/config.toml")
}

fn default_state_path() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state").join("wattwatch/state.json")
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
        assert_eq!(c.broker.port, 1883);
        assert_eq!(c.stale_after_secs, 60);
        assert!(matches!(&c.devices[0].kind, DeviceKind::Ecoflow { serial, .. } if serial.starts_with("MR51")));
    }

    const BROKER: &str = "[broker]\nhost = \"h\"\n";

    fn with_device(keys: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(&format!("{BROKER}[[device]]\nname = \"a\"\n{keys}\n"))
    }

    #[test]
    fn minimal_config_gets_defaults() {
        let c = with_device("type = \"ecoflow\"\nserial = \"S\"").unwrap();
        assert_eq!((c.broker.port, c.stale_after_secs), (1883, 60));
        assert!(c.broker.username.is_none() && c.publish.is_none() && c.devices[0].label.is_none());
    }

    #[test]
    fn rejects_what_it_does_not_know() {
        assert!(with_device("type = \"toaster\"\nserial = \"S\"").is_err());
        assert!(with_device("type = \"ecoflow\"").is_err());
        assert!(with_device("type = \"ecoflow\"\nserial = \"S\"\nserail = \"S\"").is_err());
        assert!(toml::from_str::<Config>(&format!("{BROKER}prot = 1\n")).is_err());
    }

    #[test]
    fn rejects_a_repeated_device_name() {
        let device = "[[device]]\nname = \"a\"\ntype = \"ecoflow\"\nserial = \"S\"\n";
        let c: Config = toml::from_str(&format!("{BROKER}{device}{device}")).unwrap();
        assert!(c.validate().is_err());
    }
}
