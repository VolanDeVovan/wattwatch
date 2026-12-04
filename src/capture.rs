//! `wattwatch capture`: a one-shot MQTT-over-TLS stand-in for the vendor's
//! broker. The device connects to it as it would to the cloud; we record its
//! login and which topics it subscribes and publishes to, which is everything
//! needed to bridge it (see `bridge-config`).
//!
//! It speaks just enough MQTT (3.1.1 and 5) to keep the device talking:
//! CONNACK, SUBACK, PUBACK and PINGRESP, all successes.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{self, pki_types::PrivateKeyDer};

#[derive(Debug, Serialize, Deserialize)]
pub struct Capture {
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    /// 4 = MQTT 3.1.1, 5 = MQTT 5.
    pub protocol: u8,
    pub subscriptions: BTreeSet<String>,
    pub publishes: BTreeSet<String>,
}

pub const VENDOR_NAMES: &[&str] = &["mqtt-e.ecoflow.com", "mqtt.ecoflow.com", "*.ecoflow.com"];

/// A self-signed certificate for the vendor's broker names. EcoFlow stations
/// do not verify it.
pub fn self_signed() -> Result<rcgen::CertifiedKey<rcgen::KeyPair>> {
    Ok(rcgen::generate_simple_self_signed(VENDOR_NAMES.iter().map(|s| s.to_string()).collect::<Vec<_>>())?)
}

async fn read_packet<S: AsyncReadExt + Unpin>(s: &mut S) -> Result<(u8, Vec<u8>)> {
    let kind = s.read_u8().await?;
    let mut len = 0usize;
    for shift in (0..28).step_by(7) {
        let b = s.read_u8().await?;
        len |= usize::from(b & 0x7f) << shift;
        if b < 0x80 {
            let mut body = vec![0; len];
            s.read_exact(&mut body).await?;
            return Ok((kind, body));
        }
    }
    bail!("bad remaining length")
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn u8(&mut self) -> Result<u8> {
        let b = *self.buf.get(self.pos).context("short packet")?;
        self.pos += 1;
        Ok(b)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from(self.u8()?) << 8 | u16::from(self.u8()?))
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = usize::from(self.u16()?);
        let b = self.buf.get(self.pos..self.pos + n).context("short packet")?;
        self.pos += n;
        Ok(b)
    }
    fn string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    fn varint(&mut self) -> Result<usize> {
        let mut v = 0;
        for shift in (0..28).step_by(7) {
            let b = self.u8()?;
            v |= usize::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        bail!("bad varint")
    }
    /// MQTT 5 property block.
    fn skip_properties(&mut self) -> Result<()> {
        let n = self.varint()?;
        self.pos += n;
        Ok(())
    }
}

fn parse_connect(body: &[u8]) -> Result<Capture> {
    let mut c = Cursor { buf: body, pos: 0 };
    c.string()?; // "MQTT"
    let protocol = c.u8()?;
    let flags = c.u8()?;
    c.u16()?; // keep-alive
    if protocol == 5 {
        c.skip_properties()?;
    }
    let client_id = c.string()?;
    if flags & 0x04 != 0 {
        if protocol == 5 {
            c.skip_properties()?;
        }
        c.string()?; // will topic
        c.bytes()?; // will payload
    }
    let username = if flags & 0x80 != 0 { Some(c.string()?) } else { None };
    let password = if flags & 0x40 != 0 { Some(c.string()?) } else { None };
    Ok(Capture { client_id, username, password, protocol, subscriptions: BTreeSet::new(), publishes: BTreeSet::new() })
}

// ring's provider lacks post-quantum key exchange; the devices do not offer it either.
#[allow(deprecated)]
pub async fn run(listen: &str, out: &Path, seconds: u64) -> Result<()> {
    let key = self_signed()?;
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()))?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind(listen).await.with_context(|| format!("binding {listen}"))?;
    eprintln!("waiting for a device on {listen} (TLS); point its MQTT traffic here");

    let mut capture = loop {
        let (tcp, peer) = listener.accept().await?;
        let mut stream = match acceptor.accept(tcp).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{peer}: TLS handshake failed: {e}");
                continue;
            }
        };
        match read_packet(&mut stream).await {
            Ok((k, body)) if k >> 4 == 1 => {
                let capture = parse_connect(&body)?;
                let ack: &[u8] = if capture.protocol == 5 { &[0x20, 3, 0, 0, 0] } else { &[0x20, 2, 0, 0] };
                stream.write_all(ack).await?;
                eprintln!("{peer}: CONNECT as {:?}, listening {seconds} s for its topics", capture.client_id);
                break (capture, stream);
            }
            Ok(_) | Err(_) => eprintln!("{peer}: not an MQTT CONNECT"),
        }
    };
    let v5 = capture.0.protocol == 5;
    let stream = &mut capture.1;
    let deadline = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);
    loop {
        let packet = tokio::select! {
            _ = &mut deadline => break,
            p = read_packet(stream) => match p { Ok(p) => p, Err(_) => break },
        };
        let (kind, body) = packet;
        let mut c = Cursor { buf: &body, pos: 0 };
        match kind >> 4 {
            3 => {
                let topic = c.string()?;
                let qos = (kind >> 1) & 3;
                if qos > 0 {
                    let id = c.u16()?;
                    stream.write_all(&[if qos == 1 { 0x40 } else { 0x50 }, 2, (id >> 8) as u8, id as u8]).await?;
                }
                capture.0.publishes.insert(topic);
            }
            8 => {
                let id = c.u16()?;
                if v5 {
                    c.skip_properties()?;
                }
                let mut n = 0;
                while c.pos < body.len() {
                    capture.0.subscriptions.insert(c.string()?);
                    c.u8()?;
                    n += 1;
                }
                let mut ack = vec![(id >> 8) as u8, id as u8];
                if v5 {
                    ack.push(0);
                }
                ack.extend(std::iter::repeat_n(0u8, n));
                let mut packet = vec![0x90, ack.len() as u8];
                packet.extend(ack);
                stream.write_all(&packet).await?;
            }
            12 => stream.write_all(&[0xd0, 0]).await?,
            14 => break,
            _ => {}
        }
    }
    let capture = capture.0;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(out)
        .with_context(|| format!("writing {}", out.display()))?;
    serde_json::to_writer_pretty(&mut file, &capture)?;
    eprintln!(
        "saved to {}: client id {}, user {}, password {} chars, {} subscriptions, {} publish topics",
        out.display(),
        capture.client_id,
        capture.username.as_deref().unwrap_or("-"),
        capture.password.as_ref().map_or(0, String::len),
        capture.subscriptions.len(),
        capture.publishes.len(),
    );
    Ok(())
}

pub fn write_cert(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let key = self_signed()?;
    std::fs::write(dir.join("server.crt"), key.cert.pem())?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dir.join("server.key"))?
        .write_all(key.signing_key.serialize_pem().as_bytes())?;
    eprintln!("wrote {0}/server.crt and {0}/server.key", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v5_connect_with_login() {
        let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 5, 0xc2, 0, 120, 0];
        for s in ["SN1", "device-x", "secret"] {
            body.extend([0, s.len() as u8]);
            body.extend(s.as_bytes());
        }
        let c = parse_connect(&body).unwrap();
        assert_eq!(c.protocol, 5);
        assert_eq!(c.client_id, "SN1");
        assert_eq!(c.username.as_deref(), Some("device-x"));
        assert_eq!(c.password.as_deref(), Some("secret"));
    }
}
