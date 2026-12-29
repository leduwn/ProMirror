//! Minimal Pure-Rust 64-bit Apple USB `usbmux` (v2) + `lockdownd` (`QueryType` /
//! `StartSession` + TLS client-certificate authentication) helper.
//!
//! When Windows binds `iPhone (Composite Parent)` to `libusb0.sys` (`ProMirror-Driver`),
//! Apple's `AppleMobileDeviceService` cannot reach USB Interface 1 (`usbmux`, `0xFF/0xFE/0x02`,
//! Bulk OUT `0x04` / Bulk IN `0x85`). On iOS, QuickTime CMIO (`0xFF/0x2A`, Bulk OUT `0x05` /
//! Bulk IN `0x86`) stays gated until a trusted host authenticates with `lockdownd`
//! (`StartSession` + TLS presenting `HostCertificate` & `HostPrivateKey`).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};

use crate::session::UsbTransport;
use crate::{Result, UsbIosError};

/// `usbmux` USB framing magic (`FUN_10026f50` line 30694).
pub const USBMUX_MAGIC: u32 = 0xFEED_FACE;
pub const MUX_PROTO_VERSION: u32 = 0;
pub const MUX_PROTO_CONTROL: u32 = 1;
pub const MUX_PROTO_SETUP: u32 = 2;
pub const MUX_PROTO_TCP: u32 = 6;

/// `DAT_1005f680` verified 1-byte `MUX_PROTO_SETUP` payload.
pub const MUX_SETUP_PAYLOAD: u8 = 0x07;

/// Standard iOS `lockdownd` TCP port over `usbmux`.
pub const LOCKDOWN_PORT: u16 = 62078;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_ACK: u8 = 0x10;

/// Pair record credentials loaded from `C:\ProgramData\Apple\Lockdown\<UDID>.plist`.
#[derive(Debug, Clone)]
pub struct LockdownPairRecord {
    pub host_id: String,
    pub system_buid: String,
    pub host_cert_der: Vec<u8>,
    pub host_key_der: Vec<u8>,
    pub path: PathBuf,
}

impl LockdownPairRecord {
    /// Locate and parse all candidate XML pair records for `udid` in Apple's Windows
    /// Lockdown directory (sorted newest first so fresh pair records win over stale ones).
    pub fn load_all_for_udid(udid: &str) -> Result<Vec<Self>> {
        let clean: String = udid
            .trim()
            .trim_end_matches('\0')
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if clean.is_empty() {
            return Err(UsbIosError::Transport(
                "empty iOS UDID for Lockdown lookup".into(),
            ));
        }

        let base = PathBuf::from(r"C:\ProgramData\Apple\Lockdown");
        let mut candidates = vec![base.join(format!("{clean}.plist"))];

        if clean.len() == 24 && !clean.contains('-') {
            let dashed = format!("{}-{}", &clean[..8], &clean[8..]);
            candidates.push(base.join(format!("{dashed}.plist")));
        } else if clean.contains('-') {
            let nodash = clean.replace('-', "");
            candidates.push(base.join(format!("{nodash}.plist")));
        }

        let mut records: Vec<(std::time::SystemTime, Self)> = Vec::new();
        for path in candidates {
            if let Ok(text) = std::fs::read_to_string(&path) {
                let Some(host_id) = extract_xml_plist_string(&text, "HostID") else {
                    continue;
                };
                let Some(system_buid) = extract_xml_plist_string(&text, "SystemBUID") else {
                    continue;
                };
                let Some(host_cert_pem) = extract_xml_plist_data_utf8(&text, "HostCertificate")
                else {
                    continue;
                };
                let Some(host_key_pem) = extract_xml_plist_data_utf8(&text, "HostPrivateKey")
                else {
                    continue;
                };
                let Some(host_cert_der) = pem_to_der(&host_cert_pem) else {
                    continue;
                };
                let Some(host_key_der) = pem_to_der(&host_key_pem) else {
                    continue;
                };
                let mtime = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                records.push((
                    mtime,
                    Self {
                        host_id,
                        system_buid,
                        host_cert_der,
                        host_key_der,
                        path,
                    },
                ));
            }
        }

        records.sort_by(|a, b| b.0.cmp(&a.0));
        let out: Vec<Self> = records.into_iter().map(|(_, r)| r).collect();
        if out.is_empty() {
            return Err(UsbIosError::Transport(format!(
                "no valid Apple Lockdown pair record found for UDID '{clean}' in C:\\ProgramData\\Apple\\Lockdown"
            )));
        }
        Ok(out)
    }

    /// Locate and parse the newest valid XML pair record for `udid`.
    pub fn load_for_udid(udid: &str) -> Result<Self> {
        Ok(Self::load_all_for_udid(udid)?.into_iter().next().unwrap())
    }
}

/// Extract `<key>{key}</key> ... <string>{value}</string>` from an XML plist.
pub fn extract_xml_plist_string(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let s_open = rest.find("<string>")? + "<string>".len();
    let after_open = &rest[s_open..];
    let s_close = after_open.find("</string>")?;
    Some(after_open[..s_close].trim().to_string())
}

/// Extract `<key>{key}</key> ... <data>{base64}</data>` and decode to UTF-8 text (PEM).
pub fn extract_xml_plist_data_utf8(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let d_open = rest.find("<data>")? + "<data>".len();
    let after_open = &rest[d_open..];
    let d_close = after_open.find("</data>")?;
    let compact: String = after_open[..d_close]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let raw = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()?;
    String::from_utf8(raw).ok()
}

/// Decode the first PEM block (`-----BEGIN ...-----` ... `-----END ...-----`) to raw DER bytes.
pub fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let mut b64 = String::new();
    let mut in_block = false;
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN ") {
            in_block = true;
            continue;
        }
        if trimmed.starts_with("-----END ") {
            break;
        }
        if in_block {
            b64.push_str(trimmed);
        }
    }
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// Accepts Apple's self-signed local USB `DeviceCertificate` during `lockdownd` TLS
/// (equivalent to `libimobiledevice` `SSL_VERIFY_NONE` over a direct local USB cable).
#[derive(Debug)]
struct LocalUsbDeviceCertVerifier;

impl ServerCertVerifier for LocalUsbDeviceCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Result of authenticating a trusted `lockdownd` TLS session over USB `usbmux`.
#[derive(Debug, Clone)]
pub struct LockdownSessionInfo {
    pub session_id: Option<String>,
    pub device_name: Option<String>,
    pub product_version: Option<String>,
    pub product_type: Option<String>,
    pub developer_mode: Option<bool>,
    pub password_protected: Option<bool>,
    pub trusted_host_attached: Option<bool>,
}

const LOCKDOWN_LABEL: &str = "iOSScreenCaptureAssistant";

/// Minimal USB `usbmux` v2 + single-stream TCP client over an arbitrary [`UsbTransport`]
/// bound to Interface 1 (`ep 0x04` / `0x85`).
pub struct UsbMuxClient<T: UsbTransport> {
    transport: T,
    timeout: Duration,
    tx_seq: u16,
    rx_seq: u16,
    rx_buf: Vec<u8>,
    local_port: u16,
    remote_port: u16,
    tcp_seq: u32,
    tcp_ack: u32,
    tcp_rx_data: Vec<u8>,
}

impl<T: UsbTransport> UsbMuxClient<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            timeout: Duration::from_millis(1000),
            tx_seq: 0,
            rx_seq: 0xFFFF,
            rx_buf: vec![0u8; 65_536],
            local_port: 1,
            remote_port: LOCKDOWN_PORT,
            tcp_seq: 0,
            tcp_ack: 0,
            tcp_rx_data: Vec::new(),
        }
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    /// Perform `usbmux` v2 version negotiation + `MUX_PROTO_SETUP (0x07)`.
    pub fn handshake_version(&mut self) -> Result<()> {
        let mut pkt = [0u8; 20];
        pkt[0..4].copy_from_slice(&MUX_PROTO_VERSION.to_be_bytes());
        pkt[4..8].copy_from_slice(&20u32.to_be_bytes());
        pkt[8..12].copy_from_slice(&2u32.to_be_bytes());
        pkt[12..16].copy_from_slice(&0u32.to_be_bytes());
        pkt[16..20].copy_from_slice(&0u32.to_be_bytes());
        self.transport.bulk_write(&pkt, self.timeout)?;

        for _ in 0..10 {
            let n = self.transport.bulk_read(&mut self.rx_buf, self.timeout)?;
            if n >= 16 {
                let proto = u32::from_be_bytes(self.rx_buf[0..4].try_into().unwrap());
                if proto == MUX_PROTO_VERSION {
                    self.tx_seq = 0;
                    self.rx_seq = 0xFFFF;
                    self.send_v2_packet(MUX_PROTO_SETUP, &[], &[MUX_SETUP_PAYLOAD])?;
                    return Ok(());
                }
            }
        }
        Err(UsbIosError::Transport(
            "timed out waiting for usbmux version reply on Interface 1".into(),
        ))
    }

    /// Open a TCP stream over `usbmux` to `remote_port` (`62078` for `lockdownd`).
    pub fn tcp_connect(&mut self, remote_port: u16) -> Result<()> {
        self.local_port = 1;
        self.remote_port = remote_port;
        self.tcp_seq = 0;
        self.tcp_ack = 0;
        self.tcp_rx_data.clear();

        self.send_tcp(TCP_SYN, &[])?;

        for _ in 0..20 {
            let Some((proto, payload)) = self.recv_v2_packet()? else {
                continue;
            };
            if proto != MUX_PROTO_TCP || payload.len() < 20 {
                continue;
            }
            let src_port = u16::from_be_bytes([payload[0], payload[1]]);
            let dst_port = u16::from_be_bytes([payload[2], payload[3]]);
            let seq = u32::from_be_bytes(payload[4..8].try_into().unwrap());
            let flags = payload[13];
            if src_port == self.remote_port && dst_port == self.local_port {
                if (flags & TCP_RST) != 0 {
                    return Err(UsbIosError::Transport(format!(
                        "usbmux TCP RST connecting to port {remote_port}"
                    )));
                }
                if (flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) {
                    self.tcp_seq = self.tcp_seq.wrapping_add(1);
                    self.tcp_ack = seq.wrapping_add(1);
                    self.send_tcp(TCP_ACK, &[])?;
                    return Ok(());
                }
            }
        }

        Err(UsbIosError::Transport(format!(
            "timed out waiting for usbmux TCP SYN+ACK on port {remote_port}"
        )))
    }

    /// Authenticate a full TLS `lockdownd` session (`QueryType` -> `StartSession` ->
    /// `rustls` mutual TLS with `HostCertificate`/`HostPrivateKey` -> `GetValue` queries).
    pub fn lockdown_authenticate(mut self, pair: &LockdownPairRecord) -> Result<LockdownSessionInfo> {
        let query_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\
<plist version=\"1.0\"><dict>\
<key>Label</key><string>{LOCKDOWN_LABEL}</string>\
<key>Request</key><string>QueryType</string>\
</dict></plist>"
        );
        let _ = self.plain_lockdown_exchange(&query_xml)?;

        let start_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\
<plist version=\"1.0\"><dict>\
<key>HostID</key><string>{}</string>\
<key>Label</key><string>{LOCKDOWN_LABEL}</string>\
<key>ProtocolVersion</key><string>2</string>\
<key>Request</key><string>StartSession</string>\
<key>SystemBUID</key><string>{}</string>\
</dict></plist>",
            pair.host_id, pair.system_buid
        );
        let start_resp = self.plain_lockdown_exchange(&start_xml)?;
        let session_id = extract_xml_plist_string(&start_resp, "SessionID");

        if start_resp.contains("<key>Error</key>") {
            let err = extract_xml_plist_string(&start_resp, "Error")
                .unwrap_or_else(|| "LockdownError".into());
            return Err(UsbIosError::Transport(format!(
                "lockdownd StartSession rejected: {err}"
            )));
        }

        // Upgrade TCP stream to TLS with HostCertificate + HostPrivateKey
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = CertificateDer::from(pair.host_cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pair.host_key_der.clone()));

        let tls_cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| UsbIosError::Transport(format!("rustls protocol versions failed: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(LocalUsbDeviceCertVerifier))
            .with_client_auth_cert(vec![cert], key)
            .map_err(|e| UsbIosError::Transport(format!("rustls client cert config failed: {e}")))?;

        let server_name = ServerName::try_from("localhost")
            .map_err(|e| UsbIosError::Transport(format!("invalid server name: {e}")))?
            .to_owned();
        let conn = ClientConnection::new(Arc::new(tls_cfg), server_name)
            .map_err(|e| UsbIosError::Transport(format!("rustls ClientConnection failed: {e}")))?;
        let mut tls_stream = StreamOwned::new(conn, self);

        // Query DeviceName, ProductVersion, ProductType & security state over TLS (proves trusted session!)
        let device_name = tls_lockdown_get_string(&mut tls_stream, None, "DeviceName").ok();
        let product_version = tls_lockdown_get_string(&mut tls_stream, None, "ProductVersion").ok();
        let product_type = tls_lockdown_get_string(&mut tls_stream, None, "ProductType").ok();
        let developer_mode = tls_lockdown_get_bool(
            &mut tls_stream,
            Some("com.apple.security.mac.amfi"),
            "DeveloperModeStatus",
        )
        .ok();
        let password_protected =
            tls_lockdown_get_bool(&mut tls_stream, None, "PasswordProtected").ok();
        let trusted_host_attached =
            tls_lockdown_get_bool(&mut tls_stream, None, "TrustedHostAttached").ok();

        // Notice: Do NOT send StopSession/FIN yet — leave the trusted lockdownd session
        // open on iOS (matching libwxaus FUN_100183c0 -> FUN_1001db30) so CoreMediaIO stays unlocked!
        let _ = tls_stream.flush();

        Ok(LockdownSessionInfo {
            session_id,
            device_name,
            product_version,
            product_type,
            developer_mode,
            password_protected,
            trusted_host_attached,
        })
    }

    pub fn tcp_close(&mut self) {
        let _ = self.send_tcp(TCP_FIN | TCP_ACK, &[]);
    }

    fn plain_lockdown_exchange(&mut self, xml_plist: &str) -> Result<String> {
        let body = xml_plist.as_bytes();
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body);
        self.tcp_send_all(&frame)?;

        let len_bytes = self.tcp_read_exact(4)?;
        let resp_len = u32::from_be_bytes(len_bytes[0..4].try_into().unwrap()) as usize;
        if resp_len == 0 || resp_len > 1024 * 1024 {
            return Err(UsbIosError::InvalidLength {
                len: resp_len as u32,
                reason: "invalid lockdownd plist response length",
            });
        }
        let resp_bytes = self.tcp_read_exact(resp_len)?;
        Ok(String::from_utf8_lossy(&resp_bytes).into_owned())
    }

    fn tcp_send_all(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(16_384) {
            self.send_tcp(TCP_ACK, chunk)?;
            self.tcp_seq = self.tcp_seq.wrapping_add(chunk.len() as u32);
        }
        Ok(())
    }

    fn tcp_read_exact(&mut self, need: usize) -> Result<Vec<u8>> {
        let mut idle = 0u32;
        while self.tcp_rx_data.len() < need {
            if !self.pump_tcp_once()? {
                idle += 1;
                if idle > 15 {
                    return Err(UsbIosError::Transport(
                        "timed out waiting for lockdownd TCP data".into(),
                    ));
                }
            } else {
                idle = 0;
            }
        }
        let out: Vec<u8> = self.tcp_rx_data.drain(..need).collect();
        Ok(out)
    }

    fn pump_tcp_once(&mut self) -> Result<bool> {
        let Some((proto, payload)) = self.recv_v2_packet()? else {
            return Ok(false);
        };
        if proto != MUX_PROTO_TCP || payload.len() < 20 {
            return Ok(false);
        }
        let src_port = u16::from_be_bytes([payload[0], payload[1]]);
        let dst_port = u16::from_be_bytes([payload[2], payload[3]]);
        if src_port != self.remote_port || dst_port != self.local_port {
            return Ok(false);
        }
        let seq = u32::from_be_bytes(payload[4..8].try_into().unwrap());
        let hdr_len = ((payload[12] >> 4) as usize) * 4;
        let flags = payload[13];
        if (flags & TCP_RST) != 0 {
            return Err(UsbIosError::Transport("usbmux TCP connection reset".into()));
        }
        if hdr_len <= payload.len() && payload.len() > hdr_len {
            let data = &payload[hdr_len..];
            self.tcp_rx_data.extend_from_slice(data);
            self.tcp_ack = seq.wrapping_add(data.len() as u32);
            self.send_tcp(TCP_ACK, &[])?;
            return Ok(true);
        }
        Ok(false)
    }

    fn send_v2_packet(&mut self, proto: u32, sub_hdr: &[u8], payload: &[u8]) -> Result<()> {
        let total_len = (16 + sub_hdr.len() + payload.len()) as u32;
        let mut buf = Vec::with_capacity(total_len as usize);
        buf.extend_from_slice(&proto.to_be_bytes());
        buf.extend_from_slice(&total_len.to_be_bytes());
        buf.extend_from_slice(&USBMUX_MAGIC.to_be_bytes());
        buf.extend_from_slice(&self.tx_seq.to_be_bytes());
        buf.extend_from_slice(&self.rx_seq.to_be_bytes());
        buf.extend_from_slice(sub_hdr);
        buf.extend_from_slice(payload);
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.transport.bulk_write(&buf, self.timeout)
    }

    fn send_tcp(&mut self, flags: u8, payload: &[u8]) -> Result<()> {
        let mut hdr = [0u8; 20];
        hdr[0..2].copy_from_slice(&self.local_port.to_be_bytes());
        hdr[2..4].copy_from_slice(&self.remote_port.to_be_bytes());
        hdr[4..8].copy_from_slice(&self.tcp_seq.to_be_bytes());
        hdr[8..12].copy_from_slice(&self.tcp_ack.to_be_bytes());
        hdr[12] = 0x50;
        hdr[13] = flags;
        hdr[14..16].copy_from_slice(&0x0200u16.to_be_bytes());
        self.send_v2_packet(MUX_PROTO_TCP, &hdr, payload)
    }

    fn recv_v2_packet(&mut self) -> Result<Option<(u32, Vec<u8>)>> {
        let n = self.transport.bulk_read(&mut self.rx_buf, self.timeout)?;
        if n < 16 {
            return Ok(None);
        }
        let proto = u32::from_be_bytes(self.rx_buf[0..4].try_into().unwrap());
        let total_len = u32::from_be_bytes(self.rx_buf[4..8].try_into().unwrap()) as usize;
        let magic = u32::from_be_bytes(self.rx_buf[8..12].try_into().unwrap());
        if magic == USBMUX_MAGIC {
            let dev_tx_seq = u16::from_be_bytes([self.rx_buf[12], self.rx_buf[13]]);
            self.rx_seq = dev_tx_seq;
        }
        let end = total_len.min(n);
        if proto == MUX_PROTO_CONTROL {
            return Ok(None);
        }
        Ok(Some((proto, self.rx_buf[16..end].to_vec())))
    }
}

impl<T: UsbTransport> Read for UsbMuxClient<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut idle = 0u32;
        while self.tcp_rx_data.is_empty() {
            match self.pump_tcp_once() {
                Ok(true) => break,
                Ok(false) => {
                    idle += 1;
                    if idle > 15 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "usbmux TCP read timeout",
                        ));
                    }
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
            }
        }
        let n = buf.len().min(self.tcp_rx_data.len());
        buf[..n].copy_from_slice(&self.tcp_rx_data[..n]);
        self.tcp_rx_data.drain(..n);
        Ok(n)
    }
}

impl<T: UsbTransport> Write for UsbMuxClient<T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tcp_send_all(buf)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn tls_lockdown_get_xml<S: Read + Write>(
    stream: &mut S,
    domain: Option<&str>,
    key: &str,
) -> Result<String> {
    let domain_xml = match domain {
        Some(d) => format!("<key>Domain</key><string>{d}</string>"),
        None => String::new(),
    };
    let req = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\
<plist version=\"1.0\"><dict>\
{domain_xml}\
<key>Key</key><string>{key}</string>\
<key>Label</key><string>{LOCKDOWN_LABEL}</string>\
<key>Request</key><string>GetValue</string>\
</dict></plist>"
    );
    let body = req.as_bytes();
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(body);
    stream
        .write_all(&frame)
        .map_err(|e| UsbIosError::Transport(format!("TLS write failed: {e}")))?;

    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| UsbIosError::Transport(format!("TLS read len failed: {e}")))?;
    let resp_len = u32::from_be_bytes(len_buf) as usize;
    if resp_len == 0 || resp_len > 1024 * 1024 {
        return Err(UsbIosError::InvalidLength {
            len: resp_len as u32,
            reason: "invalid TLS lockdownd response length",
        });
    }
    let mut resp_buf = vec![0u8; resp_len];
    stream
        .read_exact(&mut resp_buf)
        .map_err(|e| UsbIosError::Transport(format!("TLS read body failed: {e}")))?;
    Ok(String::from_utf8_lossy(&resp_buf).into_owned())
}

fn tls_lockdown_get_string<S: Read + Write>(
    stream: &mut S,
    domain: Option<&str>,
    key: &str,
) -> Result<String> {
    let xml = tls_lockdown_get_xml(stream, domain, key)?;
    extract_xml_plist_string(&xml, "Value")
        .ok_or_else(|| UsbIosError::MalformedData(format!("missing Value for key '{key}'")))
}

fn tls_lockdown_get_bool<S: Read + Write>(
    stream: &mut S,
    domain: Option<&str>,
    key: &str,
) -> Result<bool> {
    let xml = tls_lockdown_get_xml(stream, domain, key)?;
    let needle = "<key>Value</key>";
    let start = xml
        .find(needle)
        .ok_or_else(|| UsbIosError::MalformedData(format!("missing Value for key '{key}'")))?
        + needle.len();
    let rest = xml[start..].trim_start();
    if rest.starts_with("<true/>") {
        Ok(true)
    } else if rest.starts_with("<false/>") {
        Ok(false)
    } else {
        Err(UsbIosError::MalformedData(format!(
            "non-boolean Value for key '{key}'"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_host_id_and_system_buid_from_lockdown_xml() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>HostID</key>
    <string>AABBCCDD-1122-3344-5566-77889900AABB</string>
    <key>SystemBUID</key>
    <string>11112222-3333-4444-5555-666677778888</string>
</dict>
</plist>"#;
        assert_eq!(
            extract_xml_plist_string(sample, "HostID").as_deref(),
            Some("AABBCCDD-1122-3344-5566-77889900AABB")
        );
        assert_eq!(
            extract_xml_plist_string(sample, "SystemBUID").as_deref(),
            Some("11112222-3333-4444-5555-666677778888")
        );
    }

    #[test]
    fn decodes_pem_block_to_der() {
        let pem = "-----BEGIN CERTIFICATE-----\nAQIDBA==\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_to_der(pem), Some(vec![1, 2, 3, 4]));
    }
}
