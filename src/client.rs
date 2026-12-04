//! `wattwatch status` and `wattwatch watch`: read the daemon's socket.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

async fn connect(socket: &Path) -> Result<BufReader<UnixStream>> {
    let stream =
        UnixStream::connect(socket).await.with_context(|| format!("no daemon on {} (is `wattwatch run` running?)", socket.display()))?;
    Ok(BufReader::new(stream))
}

pub async fn status(socket: &Path, json: bool) -> Result<()> {
    let mut reader = connect(socket).await?;
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if json {
        print!("{line}");
    } else {
        print!("{}", human(&serde_json::from_str(&line)?));
    }
    Ok(())
}

/// Prints one JSON line per change until the daemon goes away.
pub async fn watch(socket: &Path) -> Result<()> {
    let mut reader = connect(socket).await?;
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();
    while reader.read_line(&mut line).await? > 0 {
        stdout.write_all(line.as_bytes()).await?;
        stdout.flush().await?;
        line.clear();
    }
    Ok(())
}

fn duration(min: f64) -> String {
    let m = min as u64;
    if m >= 60 { format!("{}h{:02}m", m / 60, m % 60) } else { format!("{m}m") }
}

/// The snapshot for a terminal, a line per device.
fn human(snapshot: &Value) -> String {
    match snapshot["devices"].as_array() {
        Some(devices) if !devices.is_empty() => devices.iter().map(|d| format!("{}\n", describe(d))).collect(),
        _ => "no devices configured\n".to_owned(),
    }
}

fn describe(device: &Value) -> String {
    let label = device["label"].as_str().unwrap_or_default();
    let model = device["model"].as_str().unwrap_or("EcoFlow");
    if !device["online"].as_bool().unwrap_or(false) {
        return format!("{label} ({model}): offline");
    }
    let s = &device["summary"];
    let mut parts = Vec::new();
    if let Some(soc) = s["soc"].as_f64() {
        parts.push(format!("{soc:.0}%"));
    }
    if let Some(state) = s["state"].as_str() {
        parts.push(state.to_owned());
    }
    match s["grid"].as_bool() {
        Some(true) => parts.push("grid".into()),
        Some(false) => parts.push("ON BATTERY".into()),
        None => {}
    }
    if let (Some(i), Some(o)) = (s["input_w"].as_f64(), s["output_w"].as_f64()) {
        parts.push(format!("in {i:.0} W, out {o:.0} W"));
    }
    if let Some(m) = s["discharge_remaining_min"].as_f64() {
        parts.push(format!("{} left", duration(m)));
    }
    if let Some(m) = s["charge_remaining_min"].as_f64() {
        parts.push(format!("full in {}", duration(m)));
    }
    format!("{label} ({model}): {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn describes_each_device_on_a_line() {
        let snapshot = json!({"version": 1, "devices": [
            {"label": "PC", "model": "DELTA Pro 3", "online": true, "summary": {
                "soc": 98.9, "state": "idle", "grid": true, "input_w": 296.0, "output_w": 297.4,
                "charge_remaining_min": null, "discharge_remaining_min": null}},
            {"label": "Router", "model": "RIVER 3 Plus", "online": true, "summary": {
                "soc": 64.0, "state": "discharging", "grid": false, "input_w": 0.0, "output_w": 18.0,
                "discharge_remaining_min": 460.0}},
            {"label": "Shed", "model": null, "online": true, "summary": {"state": "charging", "charge_remaining_min": 45.0}},
            {"label": "Van", "model": "DELTA 3", "online": false, "summary": {"soc": 50.0}},
        ]});
        let expected = "PC (DELTA Pro 3): 99%, idle, grid, in 296 W, out 297 W\n\
                        Router (RIVER 3 Plus): 64%, discharging, ON BATTERY, in 0 W, out 18 W, 7h40m left\n\
                        Shed (EcoFlow): charging, full in 45m\n\
                        Van (DELTA 3): offline\n";
        assert_eq!(human(&snapshot), expected);
    }

    #[test]
    fn says_so_when_there_is_nothing_to_show() {
        assert_eq!(human(&json!({"version": 1, "devices": []})), "no devices configured\n");
        assert_eq!(human(&json!({})), "no devices configured\n");
    }
}
