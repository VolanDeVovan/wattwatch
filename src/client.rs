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

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn duration(min: f64) -> String {
    let m = min as u64;
    if m >= 60 { format!("{}h{:02}m", m / 60, m % 60) } else { format!("{m}m") }
}

fn human(snapshot: &Value) -> String {
    let mut out = String::new();
    let devices = snapshot["devices"].as_array().cloned().unwrap_or_default();
    if devices.is_empty() {
        out.push_str("no devices configured\n");
    }
    for d in devices {
        let s = &d["summary"];
        let model = d["model"].as_str().unwrap_or("EcoFlow");
        let label = d["label"].as_str().unwrap_or_default();
        if !d["online"].as_bool().unwrap_or(false) {
            out.push_str(&format!("{label} ({model}): offline\n"));
            continue;
        }
        let mut parts = Vec::new();
        if let Some(soc) = num(&s["soc"]) {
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
        if let (Some(i), Some(o)) = (num(&s["input_w"]), num(&s["output_w"])) {
            parts.push(format!("in {i:.0} W, out {o:.0} W"));
        }
        if let Some(m) = num(&s["discharge_remaining_min"]) {
            parts.push(format!("{} left", duration(m)));
        }
        if let Some(m) = num(&s["charge_remaining_min"]) {
            parts.push(format!("full in {}", duration(m)));
        }
        out.push_str(&format!("{label} ({model}): {}\n", parts.join(", ")));
    }
    out
}
