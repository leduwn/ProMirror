//! AirPlay (`_airplay._tcp`) & RAOP (`_raop._tcp`) DNS-SD TXT record builder and
//! dynamic 64-bit Apple Bonjour (`dnssd.dll`) RAII advertiser.

use std::ffi::{c_char, c_void, CString};

use windows::core::PCSTR;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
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
