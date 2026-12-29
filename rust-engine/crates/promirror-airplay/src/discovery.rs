//! AirPlay (`_airplay._tcp`) & RAOP (`_raop._tcp`) DNS-SD TXT record builder and
//! dynamic 64-bit Apple Bonjour (`dnssd.dll`) RAII advertiser.

use std::ffi::{c_char, c_void, CString};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::PCSTR;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Networking::WinSock::{
    bind, setsockopt, socket, AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_UDP, SOCKADDR, SOCKADDR_IN,
    SOCK_DGRAM, SOL_SOCKET, SO_REUSEADDR,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

/// Configuration for advertising an AirPlay 1 Screen Mirroring receiver via Bonjour / DNS-SD.
#[derive(Debug, Clone)]
pub struct AirPlayTxtConfig {
    pub service_name: String,
    pub mac_address: String,
    pub ed25519_pk: [u8; 32],
    pub pi_uuid: String,
    pub features_hex: String,
}

impl AirPlayTxtConfig {
    pub fn new(
        service_name: impl Into<String>,
        mac_address: impl Into<String>,
        ed25519_pk: [u8; 32],
    ) -> Self {
        Self {
            service_name: service_name.into(),
            mac_address: mac_address.into(),
            ed25519_pk,
            pi_uuid: "2e388006-13ba-4041-9a67-25dd4a43d536".to_string(),
            features_hex: "0x5A7FFEE6,0x0".to_string(),
        }
    }

    pub fn pk_hex_lower(&self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.ed25519_pk {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    pub fn sanitized_mac_hex(&self) -> String {
        let hex: String = self
            .mac_address
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if hex.len() == 12 {
            hex
        } else {
            "001122334455".to_string()
        }
    }

    pub fn raop_instance_name(&self) -> String {
        format!("{}@{}", self.sanitized_mac_hex(), self.service_name)
    }
}

/// Serializes RFC 6763 length-prefixed DNS-SD TXT records (`[len][key=value]...`).
pub fn encode_txt_records(entries: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    for entry in entries {
        let bytes = entry.as_bytes();
        if !bytes.is_empty() && bytes.len() <= 255 {
            out.push(bytes.len() as u8);
            out.extend_from_slice(bytes);
        }
    }
    out
}

/// Builds the `_airplay._tcp` DNS-SD TXT byte blob verified against real iOS Control Center discovery.
pub fn build_airplay_txt_record(cfg: &AirPlayTxtConfig) -> Vec<u8> {
    let entries = vec![
        format!("deviceid={}", cfg.mac_address),
        format!("features={}", cfg.features_hex),
        "flags=0x4".to_string(),
        "model=AppleTV3,2C".to_string(),
        format!("pk={}", cfg.pk_hex_lower()),
        format!("pi={}", cfg.pi_uuid),
        "pw=false".to_string(),
        "srcvers=350.2".to_string(),
        "vv=2".to_string(),
    ];
    encode_txt_records(&entries)
}

/// Builds the `_raop._tcp` DNS-SD TXT byte blob for AirPlay audio discovery.
pub fn build_raop_txt_record(cfg: &AirPlayTxtConfig) -> Vec<u8> {
    let entries = vec![
        "ch=2".to_string(),
        "cn=0,1,2,3".to_string(),
        "da=true".to_string(),
        "et=0,1".to_string(),
        "md=0,1,2".to_string(),
        "pw=false".to_string(),
        "sr=44100".to_string(),
        "ss=16".to_string(),
        "tp=UDP".to_string(),
        "vn=3".to_string(),
        "vs=220.68".to_string(),
        "am=AppleTV3,2C".to_string(),
        "sf=0x4".to_string(),
        format!("ft={}", cfg.features_hex),
        format!("pk={}", cfg.pk_hex_lower()),
        "vv=2".to_string(),
    ];
    encode_txt_records(&entries)
}

type DnsServiceRef = *mut c_void;

type FnDnsServiceRegister = unsafe extern "system" fn(
    sd_ref: *mut DnsServiceRef,
    flags: u32,
    interface_index: u32,
    name: *const c_char,
    regtype: *const c_char,
    domain: *const c_char,
    host: *const c_char,
    port_be: u16,
    txt_len: u16,
    txt_record: *const c_void,
    callback: *const c_void,
    context: *mut c_void,
) -> i32;

type FnDnsServiceRefDeallocate = unsafe extern "system" fn(sd_ref: DnsServiceRef);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    DnssdNotInstalled,
    MissingDnssdExports,
    InvalidServiceName,
    RegisterFailed { service_type: &'static str, code: i32 },
}

/// RAII handle holding live Apple Bonjour (`dnssd.dll` 64-bit) registrations for
/// `_airplay._tcp` and `_raop._tcp`. Dropping automatically deregisters both services.
pub struct BonjourAdvertiser {
    module: HMODULE,
    deallocate: FnDnsServiceRefDeallocate,
    airplay_ref: DnsServiceRef,
    raop_ref: DnsServiceRef,
}

unsafe impl Send for BonjourAdvertiser {}

impl BonjourAdvertiser {
    pub fn register(
        cfg: &AirPlayTxtConfig,
        airplay_port: u16,
        raop_port: u16,
        interface_index: u32,
    ) -> Result<Self, DiscoveryError> {
        let name_c = CString::new(cfg.service_name.as_str())
            .map_err(|_| DiscoveryError::InvalidServiceName)?;
        let raop_name_c = CString::new(cfg.raop_instance_name())
            .map_err(|_| DiscoveryError::InvalidServiceName)?;
        let airplay_type_c = CString::new("_airplay._tcp").unwrap();
        let raop_type_c = CString::new("_raop._tcp").unwrap();

        let airplay_txt = build_airplay_txt_record(cfg);
        let raop_txt = build_raop_txt_record(cfg);

        unsafe {
            let module = LoadLibraryA(PCSTR(b"dnssd.dll\0".as_ptr()))
                .map_err(|_| DiscoveryError::DnssdNotInstalled)?;

            let reg_sym = GetProcAddress(module, PCSTR(b"DNSServiceRegister\0".as_ptr()));
            let dealloc_sym = GetProcAddress(module, PCSTR(b"DNSServiceRefDeallocate\0".as_ptr()));
            let (Some(reg_fn), Some(dealloc_fn)) = (reg_sym, dealloc_sym) else {
                let _ = FreeLibrary(module);
                return Err(DiscoveryError::MissingDnssdExports);
            };
            let register: FnDnsServiceRegister = std::mem::transmute(reg_fn);
            let deallocate: FnDnsServiceRefDeallocate = std::mem::transmute(dealloc_fn);

            let mut airplay_ref: DnsServiceRef = std::ptr::null_mut();
            let err1 = register(
                &mut airplay_ref,
                0,
                interface_index,
                name_c.as_ptr(),
                airplay_type_c.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                airplay_port.to_be(),
                airplay_txt.len() as u16,
                airplay_txt.as_ptr() as *const c_void,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            if err1 != 0 {
                if !airplay_ref.is_null() {
                    deallocate(airplay_ref);
                }
                let _ = FreeLibrary(module);
                return Err(DiscoveryError::RegisterFailed {
                    service_type: "_airplay._tcp",
                    code: err1,
                });
            }

            let mut raop_ref: DnsServiceRef = std::ptr::null_mut();
            let err2 = register(
                &mut raop_ref,
                0,
                interface_index,
                raop_name_c.as_ptr(),
                raop_type_c.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                raop_port.to_be(),
                raop_txt.len() as u16,
                raop_txt.as_ptr() as *const c_void,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            if err2 != 0 {
                deallocate(airplay_ref);
                if !raop_ref.is_null() {
                    deallocate(raop_ref);
                }
                let _ = FreeLibrary(module);
                return Err(DiscoveryError::RegisterFailed {
                    service_type: "_raop._tcp",
                    code: err2,
                });
            }

            Ok(Self {
                module,
                deallocate,
                airplay_ref,
                raop_ref,
            })
        }
    }
}

impl Drop for BonjourAdvertiser {
    fn drop(&mut self) {
        unsafe {
            if !self.airplay_ref.is_null() {
                (self.deallocate)(self.airplay_ref);
                self.airplay_ref = std::ptr::null_mut();
            }
            if !self.raop_ref.is_null() {
                (self.deallocate)(self.raop_ref);
                self.raop_ref = std::ptr::null_mut();
            }
            let _ = FreeLibrary(self.module);
        }
    }
}

// -----------------------------------------------------------------------------
// Pure-Rust RFC 6762 / RFC 6763 Multicast mDNS Responder (224.0.0.251:5353)
// Zero external Bonjour dependency!
// -----------------------------------------------------------------------------

const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;

fn dns_encode_name(labels: &[&str], out: &mut Vec<u8>) {
    for label in labels {
        let b = label.as_bytes();
        let len = b.len().min(63);
        out.push(len as u8);
        out.extend_from_slice(&b[..len]);
    }
    out.push(0);
}

fn dns_push_rr(
    out: &mut Vec<u8>,
    name_labels: &[&str],
    rtype: u16,
    rclass: u16,
    ttl: u32,
    rdata: &[u8],
) {
    dns_encode_name(name_labels, out);
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&rclass.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

/// Builds an unsolicited RFC 6762 mDNS response packet advertising `_airplay._tcp.local`,
/// `_raop._tcp.local`, their `SRV` + `TXT` records, and the host `A` record.
/// Pass `ttl = 0` to build a goodbye packet on shutdown.
pub fn build_mdns_announcement_packet(
    cfg: &AirPlayTxtConfig,
    host_label: &str,
    ipv4: Ipv4Addr,
    airplay_port: u16,
    raop_port: u16,
    ttl: u32,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(1024);
    // DNS Header: ID=0, Flags=0x8400 (Response | Authoritative), QDCOUNT=0, ANCOUNT=9, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&9u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    let raop_inst = cfg.raop_instance_name();
    let ap_txt = build_airplay_txt_record(cfg);
    let raop_txt = build_raop_txt_record(cfg);

    let class_in: u16 = 0x0001;
    let class_in_flush: u16 = 0x8001; // Cache-flush bit for unique records (SRV/TXT/A)

    // 1. PTR _services._dns-sd._udp.local -> _airplay._tcp.local
    let mut rdata = Vec::new();
    dns_encode_name(&["_airplay", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_services", "_dns-sd", "_udp", "local"], 12, class_in, ttl, &rdata);

    // 2. PTR _services._dns-sd._udp.local -> _raop._tcp.local
    rdata.clear();
    dns_encode_name(&["_raop", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_services", "_dns-sd", "_udp", "local"], 12, class_in, ttl, &rdata);

    // 3. PTR _airplay._tcp.local -> <name>._airplay._tcp.local
    rdata.clear();
    dns_encode_name(&[cfg.service_name.as_str(), "_airplay", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_airplay", "_tcp", "local"], 12, class_in, ttl, &rdata);

    // 4. PTR _raop._tcp.local -> <MAC>@<name>._raop._tcp.local
    rdata.clear();
    dns_encode_name(&[raop_inst.as_str(), "_raop", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_raop", "_tcp", "local"], 12, class_in, ttl, &rdata);

    // 5. SRV <name>._airplay._tcp.local -> <host>.local:airplay_port
    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
    rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
    rdata.extend_from_slice(&airplay_port.to_be_bytes());
    dns_encode_name(&[host_label, "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &[cfg.service_name.as_str(), "_airplay", "_tcp", "local"],
        33,
        class_in_flush,
        ttl,
        &rdata,
    );

    // 6. TXT <name>._airplay._tcp.local
    dns_push_rr(
        &mut pkt,
        &[cfg.service_name.as_str(), "_airplay", "_tcp", "local"],
        16,
        class_in_flush,
        ttl,
        &ap_txt,
    );

    // 7. SRV <MAC>@<name>._raop._tcp.local -> <host>.local:raop_port
    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&raop_port.to_be_bytes());
    dns_encode_name(&[host_label, "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &[raop_inst.as_str(), "_raop", "_tcp", "local"],
        33,
        class_in_flush,
        ttl,
        &rdata,
    );

    // 8. TXT <MAC>@<name>._raop._tcp.local
    dns_push_rr(
        &mut pkt,
        &[raop_inst.as_str(), "_raop", "_tcp", "local"],
        16,
        class_in_flush,
        ttl,
        &raop_txt,
    );

    // 9. A <host>.local -> ipv4
    dns_push_rr(&mut pkt, &[host_label, "local"], 1, class_in_flush, ttl, &ipv4.octets());

    pkt
}

/// Detect the primary LAN IPv4 address used for default outbound routing (sends no packets).
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:53").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

fn bind_mdns_socket(local_v4: Ipv4Addr) -> std::io::Result<UdpSocket> {
    use std::os::windows::io::FromRawSocket;
    // Ensure std::net has called WSAStartup before using WinSock directly.
    let _wsa_init = UdpSocket::bind("0.0.0.0:0")?;
    unsafe {
        let raw = socket(AF_INET.0 as i32, SOCK_DGRAM, IPPROTO_UDP.0)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let one: i32 = 1;
        let _ = setsockopt(
            raw,
            SOL_SOCKET,
            SO_REUSEADDR,
            Some(std::slice::from_raw_parts(
                (&one as *const i32).cast::<u8>(),
                std::mem::size_of::<i32>(),
            )),
        );
        let addr = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: MDNS_PORT.to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 { S_addr: 0 },
            },
            sin_zero: [0; 8],
        };
        let rc = bind(
            raw,
            (&addr as *const SOCKADDR_IN).cast::<SOCKADDR>(),
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        );
        let udp = UdpSocket::from_raw_socket(raw.0 as u64);
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let _ = udp.join_multicast_v4(&MDNS_MULTICAST_V4, &local_v4);
        let _ = udp.set_multicast_ttl_v4(255);
        let _ = udp.set_multicast_loop_v4(true);
        let _ = udp.set_read_timeout(Some(Duration::from_millis(120)));
        Ok(udp)
    }
}

/// How often to look for a new LAN address.
const NETWORK_CHECK: Duration = Duration::from_secs(2);

/// The multicast socket and announcement for one LAN address.
struct MdnsLink {
    sock: UdpSocket,
    ip: Ipv4Addr,
    announcement: Vec<u8>,
    last_announce: Option<Instant>,
    /// Quick RFC 6762 announcements left, so that iOS Control Center spots us at once.
    burst_left: u8,
}

impl MdnsLink {
    fn new(sock: UdpSocket, ip: Ipv4Addr, announcement: Vec<u8>) -> Self {
        Self { sock, ip, announcement, last_announce: None, burst_left: 3 }
    }

    fn send(&self, packet: &[u8]) {
        let _ = self.sock.send_to(packet, SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
    }

    fn announce_if_due(&mut self) {
        let wait = Duration::from_millis(if self.burst_left > 0 { 750 } else { 30_000 });
        if self.last_announce.is_none_or(|at| at.elapsed() >= wait) {
            self.send(&self.announcement);
            self.last_announce = Some(Instant::now());
            self.burst_left = self.burst_left.saturating_sub(1);
        }
    }
}

/// Pure-Rust multicast mDNS advertiser/responder (`224.0.0.251:5353`) requiring zero Bonjour DLLs.
pub struct PureRustMdnsAdvertiser {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PureRustMdnsAdvertiser {
    pub fn start(
        cfg: &AirPlayTxtConfig,
        airplay_port: u16,
        raop_port: u16,
    ) -> Result<Self, DiscoveryError> {
        let host_label = format!("promirror-{}", cfg.sanitized_mac_hex().to_ascii_lowercase());
        let packet = {
            let (cfg, host_label) = (cfg.clone(), host_label.clone());
            move |ip, ttl| {
                build_mdns_announcement_packet(&cfg, &host_label, ip, airplay_port, raop_port, ttl)
            }
        };
        let mut link = match detect_lan_ipv4() {
            Some(ip) => {
                let sock = bind_mdns_socket(ip).map_err(|_| DiscoveryError::RegisterFailed {
                    service_type: "_airplay._tcp",
                    code: -1,
                })?;
                Some(MdnsLink::new(sock, ip, packet(ip, 120)))
            }
            // Not on a network yet; the worker waits for one.
            None => None,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let worker = thread::Builder::new()
            .name("promirror-mdns".into())
            .spawn(move || {
                let mut rx = [0u8; 2048];
                let mut last_check = Instant::now();

                while !stop_bg.load(Ordering::Acquire) {
                    if last_check.elapsed() >= NETWORK_CHECK {
                        last_check = Instant::now();
                        let ip = detect_lan_ipv4();
                        if ip != link.as_ref().map(|l| l.ip) {
                            tracing::info!(?ip, "network changed; announcing AirPlay again");
                            if let Some(old) = link.take() {
                                old.send(&packet(old.ip, 0));
                            }
                            link = ip.and_then(|ip| {
                                let sock = bind_mdns_socket(ip).ok()?;
                                Some(MdnsLink::new(sock, ip, packet(ip, 120)))
                            });
                        }
                    }
                    let Some(link) = link.as_mut() else {
                        thread::sleep(Duration::from_millis(120));
                        continue;
                    };
                    link.announce_if_due();

                    if let Ok((n, _src)) = link.sock.recv_from(&mut rx) {
                        if n >= 12 {
                            // Standard DNS query has QR bit (0x8000) == 0 and QDCOUNT > 0
                            let flags = u16::from_be_bytes([rx[2], rx[3]]);
                            let qdcount = u16::from_be_bytes([rx[4], rx[5]]);
                            if (flags & 0x8000) == 0 && qdcount > 0 {
                                let payload = &rx[12..n];
                                if contains_ascii_ci(payload, b"airplay")
                                    || contains_ascii_ci(payload, b"raop")
                                    || contains_ascii_ci(payload, b"_dns-sd")
                                    || contains_ascii_ci(payload, host_label.as_bytes())
                                {
                                    link.send(&link.announcement);
                                }
                            }
                        }
                    }
                }

                // Send RFC 6762 TTL=0 goodbye packet so iPhone immediately removes stale entry.
                if let Some(link) = &link {
                    link.send(&packet(link.ip, 0));
                }
            })
            .ok();

        Ok(Self { stop, worker })
    }
}

impl Drop for PureRustMdnsAdvertiser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Unified AirPlay advertiser: uses 64-bit Apple Bonjour (`dnssd.dll`) when available,
/// automatically falling back to [`PureRustMdnsAdvertiser`] (`224.0.0.251:5353`) when Bonjour
/// is absent.
pub enum AirPlayAdvertiser {
    Bonjour(BonjourAdvertiser),
    PureRustMdns(PureRustMdnsAdvertiser),
}

impl AirPlayAdvertiser {
    pub fn register_auto(
        cfg: &AirPlayTxtConfig,
        airplay_port: u16,
        raop_port: u16,
        interface_index: u32,
        prefer_pure_rust: bool,
    ) -> Result<Self, DiscoveryError> {
        if !prefer_pure_rust {
            if let Ok(b) = BonjourAdvertiser::register(cfg, airplay_port, raop_port, interface_index)
            {
                return Ok(Self::Bonjour(b));
            }
        }
        PureRustMdnsAdvertiser::start(cfg, airplay_port, raop_port).map(Self::PureRustMdns)
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Bonjour(_) => "Bonjour (dnssd.dll x64)",
            Self::PureRustMdns(_) => "Pure-Rust mDNS (224.0.0.251:5353)",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_txt_records(raw: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < raw.len() {
            let len = raw[pos] as usize;
            pos += 1;
            assert!(pos + len <= raw.len(), "truncated TXT entry");
            out.push(std::str::from_utf8(&raw[pos..pos + len]).unwrap().to_string());
            pos += len;
        }
        out
    }

    #[test]
    fn airplay_and_raop_txt_records_match_ios_discovery_contract() {
        let cfg = AirPlayTxtConfig::new("ProMirror[PC]", "aa:bb:cc:dd:ee:ff", [0xAB; 32]);
        assert_eq!(cfg.raop_instance_name(), "AABBCCDDEEFF@ProMirror[PC]");

        let ap_entries = decode_txt_records(&build_airplay_txt_record(&cfg));
        assert!(ap_entries.contains(&"features=0x5A7FFEE6,0x0".to_string()));
        assert!(ap_entries.contains(&"model=AppleTV3,2C".to_string()));
        assert!(ap_entries.contains(&"srcvers=350.2".to_string()));
        assert!(ap_entries.iter().any(|s| s.starts_with("pk=") && s.len() == 67));

        let raop_entries = decode_txt_records(&build_raop_txt_record(&cfg));
        assert!(raop_entries.contains(&"sr=44100".to_string()));
        assert!(raop_entries.contains(&"tp=UDP".to_string()));
        assert!(raop_entries.contains(&"am=AppleTV3,2C".to_string()));
    }
}
