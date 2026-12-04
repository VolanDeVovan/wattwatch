//! `wattwatch bridge-config`: Mosquitto bridge blocks that keep a captured
//! device connected to its vendor cloud through the local broker, so the
//! vendor app keeps working.
//!
//! The bridge logs in to the cloud as the device itself (same client id, user
//! and password). Topics the device subscribes to come in; topics it publishes
//! go out. A device subscribes to `<topic>_reply` (or `<topic>/reply`) for
//! every `<topic>` it publishes, so the publish list also follows from the
//! subscriptions, which covers topics it did not happen to use while captured.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::capture::Capture;

pub fn render(captures: &[Capture], remote: &str, cafile: &str) -> String {
    let mut out = String::new();
    for c in captures {
        let incoming: BTreeSet<&str> = c.subscriptions.iter().map(String::as_str).collect();
        let mut outgoing: BTreeSet<&str> = c.publishes.iter().map(String::as_str).collect();
        for s in &incoming {
            if let Some(t) = s.strip_suffix("_reply").or_else(|| s.strip_suffix("/reply")) {
                outgoing.insert(t);
            }
        }
        outgoing.retain(|t| !incoming.contains(t));

        let _ = writeln!(out, "# {} — keeps the vendor cloud and app in the loop", c.client_id);
        let _ = writeln!(out, "connection cloud-{}", c.client_id);
        let _ = writeln!(out, "address {remote}");
        let _ = writeln!(out, "bridge_cafile {cafile}");
        let _ = writeln!(out, "bridge_protocol_version {}", if c.protocol == 5 { "mqttv50" } else { "mqttv311" });
        let _ = writeln!(out, "remote_clientid {}", c.client_id);
        if let Some(u) = &c.username {
            let _ = writeln!(out, "remote_username {u}");
        }
        if let Some(p) = &c.password {
            let _ = writeln!(out, "remote_password {p}");
        }
        for line in ["cleansession true", "try_private false", "notifications false", "start_type automatic", "restart_timeout 5 60"] {
            let _ = writeln!(out, "{line}");
        }
        for t in &incoming {
            let _ = writeln!(out, "topic {t} in 0");
        }
        for t in &outgoing {
            let _ = writeln!(out, "topic {t} out 0");
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_directions() {
        let c = Capture {
            client_id: "SN".into(),
            username: Some("device-1".into()),
            password: Some("pw".into()),
            protocol: 5,
            subscriptions: ["/sys/28/SN/thing/property/post_reply", "/sys/28/SN/thing/property/cmd", "/ota/x/inform/28/SN/reply"]
                .map(String::from)
                .into(),
            publishes: ["/sys/28/SN/thing/property/post".to_string()].into(),
        };
        let r = render(&[c], "mqtt-e.ecoflow.com:8883", "/etc/ssl/certs/ca-certificates.crt");
        assert!(r.contains("topic /sys/28/SN/thing/property/post_reply in 0"));
        assert!(r.contains("topic /sys/28/SN/thing/property/cmd in 0"));
        assert!(r.contains("topic /sys/28/SN/thing/property/post out 0"));
        assert!(r.contains("topic /ota/x/inform/28/SN out 0"));
        assert!(r.contains("bridge_protocol_version mqttv50"));
    }
}
