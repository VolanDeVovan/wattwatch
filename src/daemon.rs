//! `wattwatch run`: subscribes to the broker, decodes what devices send, and
//! serves snapshots on a Unix socket.
//!
//! Socket protocol: on connect the daemon writes the current snapshot as one
//! JSON line, then a new line whenever anything changes. Clients only read.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::config::{Broker, Config};
use crate::device::Device;
use crate::snapshot::Snapshot;
use crate::state::StateFile;

/// How often state is saved and `online` flags are re-evaluated.
const TICK: Duration = Duration::from_secs(5);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// MQTT topic filter match (`+` and a trailing `#`).
fn topic_matches(filter: &str, topic: &str) -> bool {
    let mut levels = topic.split('/');
    for f in filter.split('/') {
        match f {
            "#" => return true,
            "+" => {
                if levels.next().is_none() {
                    return false;
                }
            }
            f => {
                if levels.next() != Some(f) {
                    return false;
                }
            }
        }
    }
    levels.next().is_none()
}

pub async fn run(config: Config) -> Result<()> {
    let mut devices: Vec<Device> = config.devices.iter().map(Device::from_config).collect();
    let state = StateFile::new(config.state_path());
    state.load(&mut devices);

    let (client, mut events) = AsyncClient::new(mqtt_options(&config.broker)?, 64);
    let socket = config.socket_path();
    let (snapshots, rx) = watch::channel(render(&devices, config.stale_after_secs));
    serve(&socket, rx)?;

    let mut daemon = Daemon {
        broker: config.broker.host.clone(),
        devices,
        stale_after: config.stale_after_secs,
        state,
        snapshots,
        client,
        republish: config.publish.as_ref().map(|p| Republish::new(&p.prefix)),
    };
    let result = daemon.run(&mut events).await;
    daemon.state.save(&daemon.devices, now());
    let _ = std::fs::remove_file(&socket);
    result
}

fn mqtt_options(broker: &Broker) -> Result<MqttOptions> {
    let client_id = broker.client_id.clone().unwrap_or_else(|| format!("wattwatch-{}", hostname()));
    let mut opts = MqttOptions::new(client_id, &broker.host, broker.port);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_max_packet_size(1 << 20, 1 << 20);
    if let Some(user) = &broker.username {
        opts.set_credentials(user, broker.password()?.unwrap_or_default());
    }
    Ok(opts)
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "host".into())
}

/// Resolves on SIGINT or SIGTERM, the latter being how systemd stops a service.
async fn shutdown_signal() -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {}
    }
    Ok(())
}

/// The socket line for the devices as they are now.
fn render(devices: &[Device], stale_after: u64) -> String {
    let now = now();
    let snapshot = Snapshot::new(devices.iter().map(|d| d.snapshot(now, stale_after)).collect());
    serde_json::to_string(&snapshot).expect("snapshot serialises")
}

/// Retained per-device copies of the snapshot on the broker (`[publish]`).
struct Republish {
    prefix: String,
    /// The last body sent per device name, to send only changes.
    sent: BTreeMap<String, String>,
}

impl Republish {
    fn new(prefix: &str) -> Self {
        Self { prefix: prefix.trim_end_matches('/').to_owned(), sent: BTreeMap::new() }
    }
}

struct Daemon {
    /// The broker's host, for the log.
    broker: String,
    devices: Vec<Device>,
    stale_after: u64,
    state: StateFile,
    snapshots: watch::Sender<String>,
    client: AsyncClient,
    republish: Option<Republish>,
}

impl Daemon {
    /// Runs until told to stop (`Ok`) or the MQTT client gives up (`Err`).
    /// A lost connection is neither: `events` reconnects on the next poll.
    async fn run(&mut self, events: &mut EventLoop) -> Result<()> {
        let mut tick = tokio::time::interval(TICK);
        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = tick.tick() => self.on_tick(),
                event = events.poll() => match event {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => self.on_connected().await?,
                    Ok(Event::Incoming(Packet::Publish(p))) => self.on_message(&p.topic, &p.payload).await?,
                    Ok(_) => {}
                    Err(e) => {
                        warn!("broker: {e}; retrying in {} s", RECONNECT_DELAY.as_secs());
                        tokio::time::sleep(RECONNECT_DELAY).await;
                    }
                },
                result = &mut shutdown => return result,
            }
        }
    }

    fn on_tick(&mut self) {
        self.state.save_if_due(&self.devices, now());
        // Online flags age with time, not only with messages.
        self.broadcast();
    }

    /// Subscriptions do not outlive a connection, so this runs on every one.
    async fn on_connected(&self) -> Result<()> {
        info!(broker = %self.broker, "connected");
        for device in &self.devices {
            self.client.subscribe(device.topic_filter(), QoS::AtMostOnce).await?;
        }
        Ok(())
    }

    async fn on_message(&mut self, topic: &str, payload: &[u8]) -> Result<()> {
        let Some(device) = self.devices.iter_mut().find(|d| topic_matches(d.topic_filter(), topic)) else { return Ok(()) };
        match device.ingest(payload, now()) {
            Ok(()) => self.state.mark_dirty(),
            Err(e) => debug!(topic, "undecodable payload: {e:#}"),
        }
        self.republish().await?;
        self.broadcast();
        Ok(())
    }

    /// Sends each device whose snapshot changed to `<prefix>/<name>/state`.
    async fn republish(&mut self) -> Result<()> {
        let Some(republish) = &mut self.republish else { return Ok(()) };
        let now = now();
        for device in &self.devices {
            let body = serde_json::to_string(&device.snapshot(now, self.stale_after))?;
            if republish.sent.get(device.name()) != Some(&body) {
                let topic = format!("{}/{}/state", republish.prefix, device.name());
                self.client.publish(topic, QoS::AtMostOnce, true, body.clone()).await?;
                republish.sent.insert(device.name().to_owned(), body);
            }
        }
        Ok(())
    }

    /// Hands socket clients a new line if the snapshot differs from the last.
    fn broadcast(&self) {
        let next = render(&self.devices, self.stale_after);
        self.snapshots.send_if_modified(|current| {
            let changed = *current != next;
            if changed {
                *current = next;
            }
            changed
        });
    }
}

/// Serves `rx` on a Unix socket at `path`: the current value on connect, then
/// every new one, a line each.
fn serve(path: &Path, rx: watch::Receiver<String>) -> Result<()> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        bail!("another wattwatch already serves {}", path.display());
    }
    // A socket nobody answers on is left over from a daemon that was killed.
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
    use super::topic_matches as matches;

    #[test]
    fn topic_filters() {
        assert!(matches("/sys/+/SN/#", "/sys/28/SN/thing/property/post"));
        assert!(!matches("/sys/+/SN/#", "/sys/28/OTHER/thing/property/post"));
        assert!(matches("a/+", "a/b"));
        assert!(!matches("a/+", "a/b/c"));
    }
}
