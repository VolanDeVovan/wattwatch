//! `wattwatch capture`: a one-shot MQTT-over-TLS stand-in for the vendor's
//! broker. The device connects to it as it would to the cloud; we record its
//! login and which topics it subscribes and publishes to, which is everything
//! needed to bridge it (see `bridge-config`).
//!
//! It speaks just enough MQTT (3.1.1 and 5) to keep the device talking:
//! CONNACK, SUBACK, PUBACK and PINGRESP, all successes.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{self, pki_types::PrivateKeyDer};
use tokio_rustls::server::TlsStream;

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

impl Capture {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    fn save(&self, path: &Path) -> Result<()> {
        write_private(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Writes a file only its owner can read: captures and keys hold secrets.
fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    // `mode` only applies to a file it creates.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(contents)?;
    Ok(())
}

const VENDOR_NAMES: &[&str] = &["mqtt-e.ecoflow.com", "mqtt.ecoflow.com", "*.ecoflow.com"];

/// A self-signed certificate for the vendor's broker names. EcoFlow stations
/// do not verify it.
fn self_signed() -> Result<rcgen::CertifiedKey<rcgen::KeyPair>> {
    Ok(rcgen::generate_simple_self_signed(VENDOR_NAMES.iter().map(|s| s.to_string()).collect::<Vec<_>>())?)
}

/// MQTT control packet types, the high nibble of a packet's first byte.
mod packet {
    pub const CONNECT: u8 = 1;
    pub const PUBLISH: u8 = 3;
    pub const SUBSCRIBE: u8 = 8;
    pub const PINGREQ: u8 = 12;
    pub const DISCONNECT: u8 = 14;
}

/// Reads one packet: its first byte and its body.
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

/// Reads the fields of a packet body.
struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn at_end(&self) -> bool {
        self.pos >= self.buf.len()
    }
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
    let mut c = Cursor::new(body);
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

/// What to do after a packet from the device.
#[derive(Debug, PartialEq)]
enum Reply {
    Send(Vec<u8>),
    Nothing,
    /// The device said goodbye.
    Close,
}

impl Capture {
    /// Records what a packet after CONNECT tells us and picks the answer that
    /// keeps the device talking. `first` is the packet's first byte.
    fn observe(&mut self, first: u8, body: &[u8]) -> Result<Reply> {
        let mut c = Cursor::new(body);
        match first >> 4 {
            packet::PUBLISH => {
                let topic = c.string()?;
                let qos = (first >> 1) & 3;
                // QoS 1 gets a PUBACK, QoS 2 a PUBREC.
                let reply = if qos > 0 {
                    let [hi, lo] = c.u16()?.to_be_bytes();
                    Reply::Send(vec![if qos == 1 { 0x40 } else { 0x50 }, 2, hi, lo])
                } else {
                    Reply::Nothing
                };
                self.publishes.insert(topic);
                Ok(reply)
            }
            packet::SUBSCRIBE => {
                let v5 = self.protocol == 5;
                let id = c.u16()?;
                if v5 {
                    c.skip_properties()?;
                }
                let mut topics = 0;
                while !c.at_end() {
                    self.subscriptions.insert(c.string()?);
                    c.u8()?; // options
                    topics += 1;
                }
                // SUBACK: the id, no properties, and "granted QoS 0" per topic.
                let mut ack = id.to_be_bytes().to_vec();
                if v5 {
                    ack.push(0);
                }
                ack.extend(std::iter::repeat_n(0u8, topics));
                let mut reply = vec![0x90, ack.len() as u8];
                reply.extend(ack);
                Ok(Reply::Send(reply))
            }
            packet::PINGREQ => Ok(Reply::Send(vec![0xd0, 0])),
            packet::DISCONNECT => Ok(Reply::Close),
            _ => Ok(Reply::Nothing),
        }
    }
}

// ring's provider lacks post-quantum key exchange; the devices do not offer it either.
#[allow(deprecated)]
fn tls_acceptor() -> Result<TlsAcceptor> {
    let key = self_signed()?;
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()))?;
    Ok(TlsAcceptor::from(Arc::new(tls)))
}

/// Waits for a connection that opens with an MQTT CONNECT and accepts it.
async fn accept_device(listener: &TcpListener, acceptor: &TlsAcceptor, seconds: u64) -> Result<(Capture, TlsStream<TcpStream>)> {
    loop {
        let (tcp, peer) = listener.accept().await?;
        let mut stream = match acceptor.accept(tcp).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{peer}: TLS handshake failed: {e}");
                continue;
            }
        };
        match read_packet(&mut stream).await {
            Ok((first, body)) if first >> 4 == packet::CONNECT => {
                let capture = parse_connect(&body)?;
                let connack: &[u8] = if capture.protocol == 5 { &[0x20, 3, 0, 0, 0] } else { &[0x20, 2, 0, 0] };
                stream.write_all(connack).await?;
                eprintln!("{peer}: CONNECT as {:?}, listening {seconds} s for its topics", capture.client_id);
                return Ok((capture, stream));
            }
            Ok(_) | Err(_) => eprintln!("{peer}: not an MQTT CONNECT"),
        }
    }
}

/// Answers the device until `duration` has passed or it goes away.
async fn record<S: AsyncReadExt + AsyncWriteExt + Unpin>(capture: &mut Capture, stream: &mut S, duration: Duration) -> Result<()> {
    let deadline = tokio::time::sleep(duration);
    tokio::pin!(deadline);
    loop {
        let (first, body) = tokio::select! {
            _ = &mut deadline => return Ok(()),
            packet = read_packet(stream) => match packet {
                Ok(packet) => packet,
                Err(_) => return Ok(()),
            },
        };
        match capture.observe(first, &body)? {
            Reply::Send(bytes) => stream.write_all(&bytes).await?,
            Reply::Nothing => {}
            Reply::Close => return Ok(()),
        }
    }
}

pub async fn run(listen: &str, out: &Path, seconds: u64) -> Result<()> {
    let acceptor = tls_acceptor()?;
    let listener = TcpListener::bind(listen).await.with_context(|| format!("binding {listen}"))?;
    eprintln!("waiting for a device on {listen} (TLS); point its MQTT traffic here");

    let (mut capture, mut stream) = accept_device(&listener, &acceptor, seconds).await?;
    record(&mut capture, &mut stream, Duration::from_secs(seconds)).await?;

    capture.save(out).with_context(|| format!("writing {}", out.display()))?;
    // Never the password itself.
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
    write_private(&dir.join("server.key"), key.signing_key.serialize_pem().as_bytes())?;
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

    fn capture(protocol: u8) -> Capture {
        Capture {
            client_id: "SN1".into(),
            username: None,
            password: None,
            protocol,
            subscriptions: BTreeSet::new(),
            publishes: BTreeSet::new(),
        }
    }

    fn string(s: &str) -> Vec<u8> {
        let mut out = (s.len() as u16).to_be_bytes().to_vec();
        out.extend(s.as_bytes());
        out
    }

    #[test]
    fn parses_v4_connect_with_a_will_and_no_login() {
        let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 4, 0x04, 0, 60];
        for s in ["SN1", "will/topic", "bye"] {
            body.extend(string(s));
        }
        let c = parse_connect(&body).unwrap();
        assert_eq!((c.protocol, c.client_id.as_str()), (4, "SN1"));
        assert_eq!((c.username, c.password), (None, None));
        assert!(parse_connect(&body[..12]).is_err());
    }

    #[test]
    fn records_and_acknowledges_subscriptions() {
        for (protocol, properties) in [(4, vec![]), (5, vec![0])] {
            let mut c = capture(protocol);
            let mut body = vec![0x12, 0x34];
            body.extend(&properties);
            for topic in ["/sys/28/SN1/thing/property/cmd", "/sys/28/SN1/thing/property/post_reply"] {
                body.extend(string(topic));
                body.push(1);
            }
            let Reply::Send(suback) = c.observe(0x82, &body).unwrap() else { panic!("no SUBACK") };
            let mut expected = vec![0x12, 0x34];
            expected.extend(&properties);
            expected.extend([0, 0]);
            assert_eq!(suback[..2], [0x90, expected.len() as u8]);
            assert_eq!(suback[2..], expected);
            assert_eq!(c.subscriptions.len(), 2);
        }
    }

    #[test]
    fn records_publishes_and_acknowledges_by_qos() {
        let mut c = capture(5);
        let mut body = string("/sys/28/SN1/thing/property/post");
        body.extend([0xab, 0xcd, 0, 1, 2, 3]);
        assert_eq!(c.observe(0x30, &body).unwrap(), Reply::Nothing);
        assert_eq!(c.observe(0x32, &body).unwrap(), Reply::Send(vec![0x40, 2, 0xab, 0xcd]));
        assert_eq!(c.observe(0x34, &body).unwrap(), Reply::Send(vec![0x50, 2, 0xab, 0xcd]));
        assert_eq!(c.publishes.into_iter().collect::<Vec<_>>(), ["/sys/28/SN1/thing/property/post"]);
    }

    #[test]
    fn answers_pings_and_stops_on_disconnect() {
        let mut c = capture(4);
        assert_eq!(c.observe(0xc0, &[]).unwrap(), Reply::Send(vec![0xd0, 0]));
        assert_eq!(c.observe(0xe0, &[]).unwrap(), Reply::Close);
        assert_eq!(c.observe(0x62, &[0, 1]).unwrap(), Reply::Nothing);
        assert!(c.observe(0x82, &[0x12]).is_err());
    }

    #[test]
    fn private_files_stay_private_when_overwritten() {
        let path = std::env::temp_dir().join(format!("wattwatch-test-{}-private", std::process::id()));
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let contents = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((mode, contents.as_slice()), (0o600, b"new".as_slice()));
    }
}
