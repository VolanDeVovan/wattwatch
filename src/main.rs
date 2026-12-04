mod bridge;
mod capture;
mod client;
mod config;
mod daemon;
mod ecoflow;
mod proto;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

/// Local telemetry from power stations that normally only talk to their
/// vendor's cloud.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon: read devices from the broker, serve their state.
    Run {
        #[arg(long, short)]
        config: Option<PathBuf>,
    },
    /// Print the current state of every device.
    Status {
        /// The raw snapshot instead of a summary.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Print a JSON snapshot on every change (for bars and scripts).
    Watch {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Stand in for the vendor broker once and record a device's login and topics.
    Capture {
        /// Address to accept the device's TLS connection on.
        #[arg(long, default_value = "0.0.0.0:8883")]
        listen: String,
        /// Where to save the capture (JSON, mode 600; holds the password).
        #[arg(long, short)]
        out: PathBuf,
        /// How long to record topics after the device logs in.
        #[arg(long, default_value_t = 20)]
        seconds: u64,
    },
    /// Print Mosquitto bridge blocks for captured devices.
    BridgeConfig {
        /// Files written by `capture`.
        #[arg(required = true)]
        captures: Vec<PathBuf>,
        #[arg(long, default_value = "mqtt-e.ecoflow.com:8883")]
        remote: String,
        /// CA bundle the bridge verifies the cloud with.
        #[arg(long, default_value = "/etc/ssl/certs/ca-certificates.crt")]
        cafile: String,
    },
    /// Write a self-signed certificate for the vendor broker names (server.crt, server.key).
    Cert {
        #[arg(long, short)]
        out: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let socket = |s: Option<PathBuf>| s.unwrap_or_else(config::default_socket_path);
    match Cli::parse().command {
        Command::Run { config } => {
            let path = config.unwrap_or_else(config::default_config_path);
            daemon::run(config::Config::load(&path)?).await
        }
        Command::Status { json, socket: s } => client::status(&socket(s), json).await,
        Command::Watch { socket: s } => client::watch(&socket(s)).await,
        Command::Capture { listen, out, seconds } => capture::run(&listen, &out, seconds).await,
        Command::BridgeConfig { captures, remote, cafile } => {
            let captures = captures
                .iter()
                .map(|p| {
                    let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
                    Ok(serde_json::from_str(&text)?)
                })
                .collect::<Result<Vec<_>>>()?;
            print!("{}", bridge::render(&captures, &remote, &cafile));
            Ok(())
        }
        Command::Cert { out } => capture::write_cert(&out),
    }
}
