//! `wattwatch run`: subscribes to the broker, decodes what devices send, and
//! serves snapshots on a Unix socket.
//!
//! Socket protocol: on connect the daemon writes the current snapshot as one
//! JSON line, then a new line whenever anything changes. Clients only read.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde::Serialize;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::config::{Config, DeviceKind};
use crate::ecoflow::{self, Summary, Telemetry};

#[derive(Serialize)]
pub struct Snapshot {
    pub version: u32,
    pub devices: Vec<DeviceSnapshot>,
}

#[derive(Serialize)]
pub struct DeviceSnapshot {
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub serial: String,
    pub model: Option<String>,
    pub online: bool,
    /// Unix time of the last message, seconds.
    pub last_seen: Option<u64>,
    pub summary: Summary,
    pub fields: BTreeMap<String, Value>,
    pub unknown: BTreeMap<String, Value>,
}

struct Device {
    name: String,
    label: String,
    serial: String,
    model: Option<String>,
    filter: String,
    telemetry: Telemetry,
    last_seen: Option<u64>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// MQTT topic filter match (`+` and a trailing `#`).
fn matches(filter: &str, topic: &str) -> bool {
    let mut t = topic.split('/');
    for f in filter.split('/') {
        match f {
            "#" => return true,
            "+" => {
                if t.next().is_none() {
                    return false;
                }
            }
            f => {
                if t.next() != Some(f) {
                    return false;
                }
            }
        }
    }
    t.next().is_none()
}

impl Device {
    fn snapshot(&self, stale: u64) -> DeviceSnapshot {
        DeviceSnapshot {
            name: self.name.clone(),
            label: self.label.clone(),
            kind: "ecoflow",
            serial: self.serial.clone(),
            model: self.model.clone(),
            online: self.last_seen.is_some_and(|t| now().saturating_sub(t) <= stale),
            last_seen: self.last_seen,
            summary: self.telemetry.summary(),
            fields: self.telemetry.fields.clone(),
            unknown: self.telemetry.unknown.clone(),
        }
    }
}

pub async fn run(config: Config) -> Result<()> {
    let mut devices: Vec<Device> = config
        .devices
        .iter()
        .map(|d| match &d.kind {
            DeviceKind::Ecoflow { serial, model } => Device {
                name: d.name.clone(),
                label: d.label.clone().unwrap_or_else(|| d.name.clone()),
                serial: serial.clone(),
                model: model.clone().or_else(|| ecoflow::model(serial).map(str::to_owned)),
                filter: ecoflow::topic_filter(serial),
                telemetry: Telemetry::default(),
                last_seen: None,
            },
        })
        .collect();
    let state_path = config.state_file.clone().unwrap_or_else(crate::config::default_state_path);
    load_state(&state_path, &mut devices);
    let mut dirty = false;
    let mut saved_at = 0u64;
    let stale = config.stale_after_secs;
    let render = |devices: &[Device]| {
        serde_json::to_string(&Snapshot { version: 1, devices: devices.iter().map(|d| d.snapshot(stale)).collect() })
            .expect("snapshot serialises")
    };

    let socket = config.socket.clone().unwrap_or_else(crate::config::default_socket_path);
    let (tx, rx) = watch::channel(render(&devices));
    serve(&socket, rx)?;

    let host = hostname();
    let client_id = config.broker.client_id.clone().unwrap_or_else(|| format!("wattwatch-{host}"));
    let mut opts = MqttOptions::new(client_id, &config.broker.host, config.broker.port);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_max_packet_size(1 << 20, 1 << 20);
    if let Some(user) = &config.broker.username {
        opts.set_credentials(user, config.password()?.unwrap_or_default());
    }
    let (client, mut events) = AsyncClient::new(opts, 64);
    let publish_prefix = config.publish.as_ref().map(|p| p.prefix.trim_end_matches('/').to_owned());

    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut published: BTreeMap<String, String> = BTreeMap::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if dirty && now().saturating_sub(saved_at) >= 30 {
                    save_state(&state_path, &devices);
                    (dirty, saved_at) = (false, now());
                }
                // Online flags age with time, not only with messages.
                tx.send_if_modified(|cur| {
                    let next = render(&devices);
                    if *cur == next { false } else { *cur = next; true }
                });
            }
            event = events.poll() => match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    info!(broker = %config.broker.host, "connected");
                    for d in &devices {
                        client.subscribe(&d.filter, QoS::AtMostOnce).await?;
                    }
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    let Some(d) = devices.iter_mut().find(|d| matches(&d.filter, &p.topic)) else { continue };
                    match d.telemetry.ingest(&p.payload) {
                        Ok(_) => {
                            d.last_seen = Some(now());
                            dirty = true;
                        }
                        Err(e) => debug!(topic = %p.topic, "undecodable payload: {e:#}"),
                    }
                    let snapshot = render(&devices);
                    if let Some(prefix) = &publish_prefix {
                        for d in &devices {
                            let body = serde_json::to_string(&d.snapshot(stale))?;
                            if published.get(&d.name) != Some(&body) {
                                client.publish(format!("{prefix}/{}/state", d.name), QoS::AtMostOnce, true, body.clone()).await?;
                                published.insert(d.name.clone(), body);
                            }
                        }
                    }
                    tx.send_if_modified(|cur| if *cur == snapshot { false } else { *cur = snapshot; true });
                }
                Ok(_) => {}
                Err(e) => {
                    warn!("broker: {e}; retrying in 5 s");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    save_state(&state_path, &devices);
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

/// Stations send a full report only when they connect, so the last known
/// fields are kept across daemon restarts, by serial number.
#[derive(Serialize, serde::Deserialize, Default)]
struct Saved {
    fields: BTreeMap<String, Value>,
    last_seen: Option<u64>,
}

fn load_state(path: &Path, devices: &mut [Device]) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let Ok(mut saved) = serde_json::from_str::<BTreeMap<String, Saved>>(&text) else {
        warn!(path = %path.display(), "ignoring unreadable state file");
        return;
    };
    for d in devices {
        if let Some(s) = saved.remove(&d.serial) {
            d.telemetry.fields = s.fields;
            d.last_seen = s.last_seen;
        }
    }
}

fn save_state(path: &Path, devices: &[Device]) {
    let saved: BTreeMap<&str, Saved> =
        devices.iter().map(|d| (d.serial.as_str(), Saved { fields: d.telemetry.fields.clone(), last_seen: d.last_seen })).collect();
    let write = || -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(&saved)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    };
    if let Err(e) = write() {
        warn!(path = %path.display(), "saving state: {e:#}");
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "host".into())
}

fn serve(path: &Path, rx: watch::Receiver<String>) -> Result<()> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        anyhow::bail!("another wattwatch already serves {}", path.display());
    }
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    info!(socket = %path.display(), "serving");
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { continue };
            let mut rx = rx.clone();
            tokio::spawn(async move {
                loop {
                    let line = format!("{}\n", *rx.borrow_and_update());
                    if stream.write_all(line.as_bytes()).await.is_err() || rx.changed().await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn topic_filters() {
        assert!(matches("/sys/+/SN/#", "/sys/28/SN/thing/property/post"));
        assert!(!matches("/sys/+/SN/#", "/sys/28/OTHER/thing/property/post"));
        assert!(matches("a/+", "a/b"));
        assert!(!matches("a/+", "a/b/c"));
    }
}
