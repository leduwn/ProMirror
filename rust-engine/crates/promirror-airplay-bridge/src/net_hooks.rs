use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr, OsString};
use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::OnceLock;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    getpeername, setsockopt, WSAGetLastError, WSASetLastError, AF_INET, INVALID_SOCKET, IPPROTO_TCP, SOCKADDR,
    SOCKADDR_IN, SOCKET, SOL_SOCKET, SO_KEEPALIVE, SO_RCVBUF, SO_REUSEADDR, TCP_NODELAY,
};

#[link(name = "ws2_32")]
extern "system" {
    fn WSAIoctl(
        s: SOCKET,
        dw_io_control_code: u32,
        lpv_in_buffer: *const c_void,
        cb_in_buffer: u32,
        lpv_out_buffer: *mut c_void,
        cb_out_buffer: u32,
        lpcb_bytes_returned: *mut u32,
        lp_overlapped: *mut c_void,
        lp_completion_routine: *const c_void,
    ) -> c_int;
}
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessInformation, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetProcessPriorityBoost, ABOVE_NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION,
};

use crate::iat_hook::{
    find_iat_slot, patch_iat_if_matches, RVA_IAT_ACCEPT, RVA_IAT_GETHOSTBYNAME, RVA_IAT_LOAD_LIBRARY_EX_W,
    RVA_IAT_SEND, RVA_IAT_SEND_ARP, RVA_IAT_SETSOCKOPT, RVA_SHAIRPLAY_IAT_ACCEPT,
    RVA_SHAIRPLAY_IAT_SEND, RVA_SHAIRPLAY_IAT_SETSOCKOPT,
};

const AIRPLAY_SO_RCVBUF_BYTES: i32 = 4 * 1024 * 1024; // 4 MiB for jitter-free 2K 60fps AirPlay bursts
/// `_WSAIOW(IOC_VENDOR, 23)` — disables Windows' 40-200ms TCP Delayed ACK on unidirectional AirPlay video.
const SIO_TCP_SET_ACK_FREQUENCY: u32 = 0x9800_0017;
/// `_WSAIOW(IOC_VENDOR, 4)` — fast TCP keepalive to detect dropped Wi-Fi sessions in ~8s.
const SIO_KEEPALIVE_VALS: u32 = 0x9800_0004;
/// `_WSAIOW(IOC_VENDOR, 12)` — prevents ICMP port-unreachable from causing WSAECONNRESET on UDP sockets.
const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
const RAOP_UDP_SO_RCVBUF_BYTES: i32 = 1024 * 1024; // 1 MiB kernel UDP buffer for burst-proof AirPlay audio

#[repr(C)]
struct TcpKeepalive {
    onoff: u32,
    keepalivetime_ms: u32,
    keepaliveinterval_ms: u32,
}

type FnLoadLibraryExW = unsafe extern "system" fn(PCWSTR, HANDLE, u32) -> HMODULE;
type FnGethostbyname = unsafe extern "system" fn(*const c_char) -> *mut Hostent;
type FnSendArp = unsafe extern "system" fn(u32, u32, *mut u8, *mut u32) -> u32;
type FnSetsockopt = unsafe extern "system" fn(SOCKET, c_int, c_int, *const u8, c_int) -> c_int;
type FnAccept = unsafe extern "system" fn(SOCKET, *mut SOCKADDR, *mut c_int) -> SOCKET;
type FnRecv = unsafe extern "system" fn(SOCKET, *mut u8, c_int, c_int) -> c_int;
type FnRecvFrom =
    unsafe extern "system" fn(SOCKET, *mut u8, c_int, c_int, *mut SOCKADDR, *mut c_int) -> c_int;
type FnSend = unsafe extern "system" fn(SOCKET, *const u8, c_int, c_int) -> c_int;

#[repr(C)]
struct Hostent {
    h_name: *mut c_char,
    h_aliases: *mut *mut c_char,
    h_addrtype: i16,
    h_length: i16,
    h_addr_list: *mut *mut u8,
}

static NATIVE_DIR: OnceLock<PathBuf> = OnceLock::new();
static ORIG_LOAD_LIBRARY_EX_W: OnceLock<FnLoadLibraryExW> = OnceLock::new();
static ORIG_GETHOSTBYNAME: OnceLock<FnGethostbyname> = OnceLock::new();
static ORIG_SEND_ARP: OnceLock<FnSendArp> = OnceLock::new();
static ORIG_SETSOCKOPT: OnceLock<FnSetsockopt> = OnceLock::new();
static ORIG_ACCEPT: OnceLock<FnAccept> = OnceLock::new();
static ORIG_SEND: OnceLock<FnSend> = OnceLock::new();
static ORIG_RECV: OnceLock<FnRecv> = OnceLock::new();
static ORIG_RECVFROM: OnceLock<FnRecvFrom> = OnceLock::new();
/// Told the address of every phone that asks for a sound or picture stream.
static ON_SETUP: OnceLock<fn(Ipv4Addr)> = OnceLock::new();

/// Target square virtual display size (`W x H`) advertised in AirPlay `GET /info`.
/// Using a square box (`2560x2560`, `1920x1920`, `1280x1280`) gives iOS full native sharpness
/// in BOTH portrait AND landscape at 60 FPS (fixing `libshairplay-1.dll`'s cramped 648x1400 portrait).
static TARGET_DISPLAY_W: AtomicU16 = AtomicU16::new(2560);
static TARGET_DISPLAY_H: AtomicU16 = AtomicU16::new(2560);

pub fn set_target_quality(quality: i32) {
    let (w, h) = match quality {
        0 => (1280u16, 1280u16), // 720P @ 60 FPS (iPhone & iPad portrait/landscape)
        1 => (1920u16, 1920u16), // 1080P @ 60 FPS (iPhone 1920x888 / 888x1920, iPad 1920x1440 / 1440x1920)
        5 => (3840u16, 3840u16), // 4K / Native Retina @ 60 FPS (iPad Pro 13" 2752x2064, iPhone 16/17 PM 1320x2868)
        _ => (2560u16, 2560u16), // 2K @ 60 FPS (iPhone 2560x1184 / 1184x2560, iPad 2560x1920 / 1920x2560)
    };
    TARGET_DISPLAY_W.store(w, Ordering::Relaxed);
    TARGET_DISPLAY_H.store(h, Ordering::Relaxed);
}

pub fn preserve_timer_and_boost_priority() {
    unsafe {
        let proc = GetCurrentProcess();
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        let sz = std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
        if GetProcessInformation(
            proc,
            ProcessPowerThrottling,
            &mut state as *mut _ as *mut c_void,
            sz,
        )
        .is_ok()
        {
            state.ControlMask |= PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
            state.StateMask &= !PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
            let ok = SetProcessInformation(
                proc,
                ProcessPowerThrottling,
                &state as *const _ as *const c_void,
                sz,
            )
            .is_ok();
            tracing::info!(ok, "Windows 11 PreserveTimerResolution applied");
        }
        let _ = SetPriorityClass(proc, ABOVE_NORMAL_PRIORITY_CLASS);
        let _ = SetProcessPriorityBoost(proc, false);
        if let Ok(winmm) = LoadLibraryA(PCSTR(b"winmm.dll\0".as_ptr())) {
            if let Some(p) = GetProcAddress(winmm, PCSTR(b"timeBeginPeriod\0".as_ptr())) {
                let f: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(p);
                let _ = f(1);
            }
        }
    }
}

pub unsafe fn install_shairplay_hooks(h_shairplay: HMODULE, on_setup: fn(Ipv4Addr)) -> usize {
    let mut applied = 0usize;
    let _ = ON_SETUP.set(on_setup);
    if let Ok(ws2) = LoadLibraryA(PCSTR(b"ws2_32.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"setsockopt\0".as_ptr())) {
            let f: FnSetsockopt = std::mem::transmute(p);
            let _ = ORIG_SETSOCKOPT.set(f);
            if patch_iat_if_matches(
                h_shairplay,
                RVA_SHAIRPLAY_IAT_SETSOCKOPT,
                p as *const c_void,
                hooked_setsockopt as *const c_void,
                "libshairplay!setsockopt",
            ) {
                applied += 1;
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"accept\0".as_ptr())) {
            let f: FnAccept = std::mem::transmute(p);
            let _ = ORIG_ACCEPT.set(f);
            if patch_iat_if_matches(
                h_shairplay,
                RVA_SHAIRPLAY_IAT_ACCEPT,
                p as *const c_void,
                hooked_accept as *const c_void,
                "libshairplay!accept",
            ) {
                applied += 1;
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"send\0".as_ptr())) {
            let f: FnSend = std::mem::transmute(p);
            let _ = ORIG_SEND.set(f);
            if patch_iat_if_matches(
                h_shairplay,
                RVA_SHAIRPLAY_IAT_SEND,
                p as *const c_void,
                hooked_send as *const c_void,
                "libshairplay!send",
            ) {
                applied += 1;
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"recv\0".as_ptr())) {
            let f: FnRecv = std::mem::transmute(p);
            let _ = ORIG_RECV.set(f);
            if let Some(slot) = find_iat_slot(h_shairplay, p as *const c_void) {
                if patch_iat_if_matches(
                    h_shairplay,
                    slot,
                    p as *const c_void,
                    hooked_recv as *const c_void,
                    "libshairplay!recv",
                ) {
                    applied += 1;
                }
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"recvfrom\0".as_ptr())) {
            let f: FnRecvFrom = std::mem::transmute(p);
            let _ = ORIG_RECVFROM.set(f);
            if let Some(slot) = find_iat_slot(h_shairplay, p as *const c_void) {
                if patch_iat_if_matches(
                    h_shairplay,
                    slot,
                    p as *const c_void,
                    hooked_recvfrom as *const c_void,
                    "libshairplay!recvfrom",
                ) {
                    applied += 1;
                }
            }
        }
    }
    applied
}

pub unsafe fn install_network_hooks(
    h_airplay: HMODULE,
    h_shairplay: Option<HMODULE>,
    native_dir: PathBuf,
) -> usize {
    let _ = NATIVE_DIR.set(native_dir);
    let mut applied = 0usize;

    // 1. LoadLibraryExW
    if let Ok(k32) = GetModuleHandleA(PCSTR(b"kernel32.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(k32, PCSTR(b"LoadLibraryExW\0".as_ptr())) {
            let f: FnLoadLibraryExW = std::mem::transmute(p);
            let _ = ORIG_LOAD_LIBRARY_EX_W.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_LOAD_LIBRARY_EX_W,
                p as *const c_void,
                hooked_load_library_ex_w as *const c_void,
                "libairplay!LoadLibraryExW",
            ) {
                applied += 1;
            }
        }
    }

    // 2. gethostbyname + setsockopt
    if let Ok(ws2) = LoadLibraryA(PCSTR(b"ws2_32.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"gethostbyname\0".as_ptr())) {
            let f: FnGethostbyname = std::mem::transmute(p);
            let _ = ORIG_GETHOSTBYNAME.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_GETHOSTBYNAME,
                p as *const c_void,
                hooked_gethostbyname as *const c_void,
                "libairplay!gethostbyname",
            ) {
                applied += 1;
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"setsockopt\0".as_ptr())) {
            let f: FnSetsockopt = std::mem::transmute(p);
            let _ = ORIG_SETSOCKOPT.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_SETSOCKOPT,
                p as *const c_void,
                hooked_setsockopt as *const c_void,
                "libairplay!setsockopt",
            ) {
                applied += 1;
            }
            if let Some(h_sh) = h_shairplay {
                if patch_iat_if_matches(
                    h_sh,
                    RVA_SHAIRPLAY_IAT_SETSOCKOPT,
                    p as *const c_void,
                    hooked_setsockopt as *const c_void,
                    "libshairplay!setsockopt",
                ) {
                    applied += 1;
                }
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"accept\0".as_ptr())) {
            let f: FnAccept = std::mem::transmute(p);
            let _ = ORIG_ACCEPT.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_ACCEPT,
                p as *const c_void,
                hooked_accept as *const c_void,
                "libairplay!accept",
            ) {
                applied += 1;
            }
            if let Some(h_sh) = h_shairplay {
                if patch_iat_if_matches(
                    h_sh,
                    RVA_SHAIRPLAY_IAT_ACCEPT,
                    p as *const c_void,
                    hooked_accept as *const c_void,
                    "libshairplay!accept",
                ) {
                    applied += 1;
                }
            }
        }
        if let Some(p) = GetProcAddress(ws2, PCSTR(b"send\0".as_ptr())) {
            let f: FnSend = std::mem::transmute(p);
            let _ = ORIG_SEND.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_SEND,
                p as *const c_void,
                hooked_send as *const c_void,
                "libairplay!send",
            ) {
                applied += 1;
            }
            if let Some(h_sh) = h_shairplay {
                if patch_iat_if_matches(
                    h_sh,
                    RVA_SHAIRPLAY_IAT_SEND,
                    p as *const c_void,
                    hooked_send as *const c_void,
                    "libshairplay!send",
                ) {
                    applied += 1;
                }
            }
        }
    }

    // 3. SendARP
    if let Ok(iphlp) = LoadLibraryA(PCSTR(b"iphlpapi.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(iphlp, PCSTR(b"SendARP\0".as_ptr())) {
            let f: FnSendArp = std::mem::transmute(p);
            let _ = ORIG_SEND_ARP.set(f);
            if patch_iat_if_matches(
                h_airplay,
                RVA_IAT_SEND_ARP,
                p as *const c_void,
                hooked_send_arp as *const c_void,
                "libairplay!SendARP",
            ) {
                applied += 1;
            }
        }
    }

    applied
}

unsafe extern "system" fn hooked_load_library_ex_w(
    lp_file_name: PCWSTR,
    h_file: HANDLE,
    dw_flags: u32,
) -> HMODULE {
    let orig = match ORIG_LOAD_LIBRARY_EX_W.get() {
        Some(f) => *f,
        None => return HMODULE(std::ptr::null_mut()),
    };
    let res = orig(lp_file_name, h_file, dw_flags);
    if !res.0.is_null() || lp_file_name.is_null() {
        return res;
    }
    if let Some(dir) = NATIVE_DIR.get() {
        let slice = lp_file_name.as_wide();
        let os = OsString::from_wide(slice);
        if let Some(fname) = PathBuf::from(os).file_name() {
            let candidate = dir.join(fname);
            if candidate.exists() {
                let wide: Vec<u16> = candidate
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let res2 = orig(PCWSTR(wide.as_ptr()), h_file, dw_flags);
                if !res2.0.is_null() {
                    tracing::debug!(?candidate, "resolved relative DLL via hook");
                    return res2;
                }
            }
        }
    }
    res
}

pub(crate) fn active_lan_ipv4s_and_macs() -> Vec<(Ipv4Addr, [u8; 6])> {
    let mut out = Vec::new();
    let mut buf_len = 16 * 1024u32;
    // `u64` elements give the structures the alignment they need.
    let mut buf: Vec<u64> = Vec::new();
    let mut ret = u32::MAX;
    // The first call can fail with the size really needed; adapters may also appear in between.
    for _ in 0..3 {
        buf.resize(buf_len as usize / 8 + 1, 0);
        ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            )
        };
        if ret != windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    if ret != 0 {
        return out;
    }

    unsafe {
        let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cur.is_null() {
            let a = &*cur;
            // Ethernet (6) or IEEE 802.11 Wi-Fi (71), operational Up, has IPv4 gateway
            if a.OperStatus == IfOperStatusUp && (a.IfType == 6 || a.IfType == 71) {
                let mut has_gw = false;
                let mut gw = a.FirstGatewayAddress;
                while !gw.is_null() {
                    let sa = (*gw).Address.lpSockaddr;
                    if !sa.is_null() && (*sa).sa_family == AF_INET {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                        if !ip.is_unspecified() {
                            has_gw = true;
                            break;
                        }
                    }
                    gw = (*gw).Next;
                }
                if has_gw && a.PhysicalAddressLength == 6 {
                    let mut mac = [0u8; 6];
                    mac.copy_from_slice(&a.PhysicalAddress[..6]);
                    let mut ua = a.FirstUnicastAddress;
                    while !ua.is_null() {
                        let sa = (*ua).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                            out.push((ip, mac));
                        }
                        ua = (*ua).Next;
                    }
                }
            }
            cur = a.Next;
        }
    }
    out
}

/// Returns ALL active `(if_index, ipv4)` pairs on operational Ethernet/Wi-Fi/Hotspot adapters
/// suitable for AirPlay mDNS/Bonjour advertising (excluding loopback `127.*`, unspecified `0.0.0.0`,
/// APIPA `169.254.*`, VPN/Tailscale, WSL/Hyper-V, and Bluetooth virtual NICs).
/// Gatewayed LAN/Wi-Fi adapters come first, followed by Windows Mobile Hotspot (`192.168.137.*`).
pub(crate) fn all_advertise_nics() -> Vec<(u32, Ipv4Addr)> {
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut buf_len = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    let mut ret = u32::MAX;
    for _ in 0..3 {
        buf.resize(buf_len as usize / 8 + 1, 0);
        ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            )
        };
        if ret != windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    if ret == 0 {
        unsafe {
            let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !cur.is_null() {
                let a = &*cur;
                if a.OperStatus == IfOperStatusUp && (a.IfType == 6 || a.IfType == 71) {
                    let if_index = a.Anonymous1.Anonymous.IfIndex;
                    // Skip virtual adapters (Hyper-V/WSL/Tailscale/VMware/VirtualBox) even if IfType==6.
                    let friendly = if !a.FriendlyName.is_null() {
                        a.FriendlyName.to_string().unwrap_or_default().to_ascii_lowercase()
                    } else {
                        String::new()
                    };
                    let desc = if !a.Description.is_null() {
                        a.Description.to_string().unwrap_or_default().to_ascii_lowercase()
                    } else {
                        String::new()
                    };
                    let is_virtual = friendly.contains("wsl")
                        || friendly.contains("vethernet")
                        || friendly.contains("tailscale")
                        || friendly.contains("bluetooth")
                        || friendly.contains("zerotier")
                        || friendly.contains("wireguard")
                        || desc.contains("hyper-v")
                        || desc.contains("virtualbox")
                        || desc.contains("vmware")
                        || desc.contains("tailscale")
                        || desc.contains("bluetooth")
                        || desc.contains("wintun");
                    if is_virtual {
                        cur = a.Next;
                        continue;
                    }
                    let mut has_gw = false;
                    let mut gw = a.FirstGatewayAddress;
                    while !gw.is_null() {
                        let sa = (*gw).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                            if !ip.is_unspecified() {
                                has_gw = true;
                                break;
                            }
                        }
                        gw = (*gw).Next;
                    }
                    let mut ua = a.FirstUnicastAddress;
                    while !ua.is_null() {
                        let sa = (*ua).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                                if has_gw {
                                    primary.push((if_index, ip));
                                } else if ip.is_private() {
                                    secondary.push((if_index, ip));
                                }
                            }
                        }
                        ua = (*ua).Next;
                    }
                }
                cur = a.Next;
            }
        }
    }
    primary.extend(secondary);
    let mut dedup: Vec<(u32, Ipv4Addr)> = Vec::with_capacity(primary.len());
    for entry in primary {
        if !dedup.iter().any(|(_, ip)| *ip == entry.1) {
            dedup.push(entry);
        }
    }
    dedup
}

/// Returns ALL active IPv4 addresses on operational Ethernet/Wi-Fi/Hotspot adapters suitable
/// for AirPlay mDNS advertising.
pub(crate) fn all_advertise_ipv4s() -> Vec<Ipv4Addr> {
    all_advertise_nics().into_iter().map(|(_, ip)| ip).collect()
}

pub(crate) unsafe fn disable_udp_connreset(s: SOCKET) {
    let mut disable_reset = 0u32;
    let mut returned = 0u32;
    let _ = WSAIoctl(
        s,
        SIO_UDP_CONNRESET,
        &mut disable_reset as *mut u32 as *const c_void,
        std::mem::size_of::<u32>() as u32,
        std::ptr::null_mut(),
        0,
        &mut returned,
        std::ptr::null_mut(),
        std::ptr::null(),
    );
}

unsafe extern "system" fn hooked_gethostbyname(name: *const c_char) -> *mut Hostent {
    let orig = match ORIG_GETHOSTBYNAME.get() {
        Some(f) => *f,
        None => return std::ptr::null_mut(),
    };
    let p_host = orig(name);
    if p_host.is_null() {
        return p_host;
    }
    let h = &*p_host;
    if h.h_addrtype != AF_INET.0 as i16 || h.h_length != 4 || h.h_addr_list.is_null() {
        return p_host;
    }

    let lan_ips: HashSet<Ipv4Addr> = active_lan_ipv4s_and_macs()
        .into_iter()
        .map(|(ip, _)| ip)
        .collect();
    if lan_ips.is_empty() {
        return p_host;
    }

    let mut idx = 0usize;
    let mut best_idx = None;
    loop {
        let p_addr = *h.h_addr_list.add(idx);
        if p_addr.is_null() {
            break;
        }
        let b = std::slice::from_raw_parts(p_addr, 4);
        let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
        if lan_ips.contains(&ip) {
            best_idx = Some(idx);
            break;
        }
        idx += 1;
    }

    if let Some(best) = best_idx {
        if best > 0 {
            let p0 = *h.h_addr_list;
            let p_best = *h.h_addr_list.add(best);
            *h.h_addr_list = p_best;
            *h.h_addr_list.add(best) = p0;
            let host_str = if !name.is_null() {
                CStr::from_ptr(name).to_string_lossy().into_owned()
            } else {
                String::new()
            };
            tracing::info!(host = %host_str, best, "swapped LAN IPv4 to index 0");
        }
    }
    p_host
}

unsafe extern "system" fn hooked_send_arp(
    dest_ip: u32,
    src_ip: u32,
    p_mac_addr: *mut u8,
    p_phys_addr_len: *mut u32,
) -> u32 {
    let orig = match ORIG_SEND_ARP.get() {
        Some(f) => *f,
        None => return 1,
    };
    let cap = if p_phys_addr_len.is_null() {
        0
    } else {
        *p_phys_addr_len
    };
    let ret = orig(dest_ip, src_ip, p_mac_addr, p_phys_addr_len);
    if ret == 0 || p_mac_addr.is_null() || p_phys_addr_len.is_null() || cap < 6 {
        return ret;
    }

    let target = Ipv4Addr::from(u32::from_be(dest_ip));
    for (ip, mac) in active_lan_ipv4s_and_macs() {
        if ip == target {
            std::ptr::copy_nonoverlapping(mac.as_ptr(), p_mac_addr, 6);
            *p_phys_addr_len = 6;
            tracing::info!(%target, "injected local adapter MAC in SendARP fallback");
            return 0;
        }
    }
    ret
}

pub(crate) unsafe fn tune_airplay_socket(s: SOCKET, accepted_client: bool) {
    let saved = WSAGetLastError();
    let rcv_buf = AIRPLAY_SO_RCVBUF_BYTES.to_ne_bytes();
    let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv_buf));
    let nodelay = 1i32.to_ne_bytes();
    let _ = setsockopt(s, IPPROTO_TCP.0, TCP_NODELAY, Some(&nodelay));
    if accepted_client {
        let keepalive = 1i32.to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_KEEPALIVE, Some(&keepalive));
        let mut ka = TcpKeepalive {
            onoff: 1,
            keepalivetime_ms: 3000,
            keepaliveinterval_ms: 1000,
        };
        let mut returned = 0u32;
        let _ = WSAIoctl(
            s,
            SIO_KEEPALIVE_VALS,
            &mut ka as *mut TcpKeepalive as *const c_void,
            std::mem::size_of::<TcpKeepalive>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        // Acknowledge every AirPlay video TCP segment immediately (kills 40-200ms Delayed ACK spikes).
        let mut ack_freq = 1u32;
        let _ = WSAIoctl(
            s,
            SIO_TCP_SET_ACK_FREQUENCY,
            &mut ack_freq as *mut u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
    }
    WSASetLastError(saved.0);
}

unsafe extern "system" fn hooked_accept(
    s: SOCKET,
    addr: *mut SOCKADDR,
    addrlen: *mut c_int,
) -> SOCKET {
    let orig = match ORIG_ACCEPT.get() {
        Some(f) => *f,
        None => return INVALID_SOCKET,
    };
    let client = orig(s, addr, addrlen);
    if client != INVALID_SOCKET {
        tune_airplay_socket(client, true);
    }
    client
}

/// Exact 19-byte signature inside `libshairplay-1.dll`'s 2K/90fps `GET /info` bplist00:
/// `Vheight\x11\x05\x78` (1400) followed immediately by `Uwidth\x11\x0a\x00` (2560).
/// Both `height`/`heightPixels` and `width`/`widthPixels` reference these single deduplicated
/// 2-byte big-endian integers, so patching those 4 bytes in-place keeps byte length & Content-Length
/// 100% identical while giving crisp square 720P/1080P/2K @ 60 FPS in both portrait & landscape!
const BPLIST_DISPLAY_SIG: &[u8; 19] = b"Vheight\x11\x05\x78Uwidth\x11\x0a\x00";

unsafe extern "system" fn hooked_send(
    s: SOCKET,
    buf: *const u8,
    len: c_int,
    flags: c_int,
) -> c_int {
    let orig = match ORIG_SEND.get() {
        Some(f) => *f,
        None => return -1,
    };
    if !buf.is_null() && len >= 600 && len <= 4096 {
        let slice = std::slice::from_raw_parts(buf, len as usize);
        if let Some(pos) = slice
            .windows(BPLIST_DISPLAY_SIG.len())
            .position(|w| w == BPLIST_DISPLAY_SIG)
        {
            let tw = TARGET_DISPLAY_W.load(Ordering::Relaxed);
            let th = TARGET_DISPLAY_H.load(Ordering::Relaxed);
            let mut patched = slice.to_vec();
            patched[pos + 8] = (th >> 8) as u8;
            patched[pos + 9] = (th & 0xFF) as u8;
            patched[pos + 17] = (tw >> 8) as u8;
            patched[pos + 18] = (tw & 0xFF) as u8;
            return orig(s, patched.as_ptr(), len, flags);
        }
    }
    orig(s, buf, len, flags)
}

/// The library does not say which phone a sound stream belongs to, but opens the stream right
/// after reading that phone's SETUP request.
unsafe extern "system" fn hooked_recv(
    s: SOCKET,
    buf: *mut u8,
    len: c_int,
    flags: c_int,
) -> c_int {
    const REQUEST: &[u8] = b"SETUP ";
    let orig = match ORIG_RECV.get() {
        Some(f) => *f,
        None => return -1,
    };
    let n = orig(s, buf, len, flags);
    if n >= REQUEST.len() as c_int
        && std::slice::from_raw_parts(buf, REQUEST.len()) == REQUEST
    {
        let mut addr = SOCKADDR_IN::default();
        let mut size = std::mem::size_of::<SOCKADDR_IN>() as c_int;
        let known = getpeername(s, &mut addr as *mut SOCKADDR_IN as *mut SOCKADDR, &mut size) == 0;
        if let (true, Some(on_setup)) = (known && addr.sin_family == AF_INET, ON_SETUP.get()) {
            on_setup(Ipv4Addr::from(u32::from_be(addr.sin_addr.S_un.S_addr)));
        }
    }
    n
}

/// Elevates `libshairplay-1.dll`'s UDP RTP receiver thread (`raop_rtp_thread_udp`) to
/// `THREAD_PRIORITY_HIGHEST` + MMCSS `"Pro Audio"` (Critical) and tunes the UDP socket's
/// `SO_RCVBUF` to 1 MiB + disables `SIO_UDP_CONNRESET` so Wi-Fi audio & resend packets are
/// never dropped by the OS or starved by `raop_rtp_thread_audio` / video threads.
unsafe extern "system" fn hooked_recvfrom(
    s: SOCKET,
    buf: *mut u8,
    len: c_int,
    flags: c_int,
    from: *mut SOCKADDR,
    fromlen: *mut c_int,
) -> c_int {
    thread_local! {
        static UDP_AUDIO_THREAD_BOOSTED: Cell<bool> = const { Cell::new(false) };
        static LAST_TUNED_UDP_SOCK: Cell<usize> = const { Cell::new(0) };
    }
    if !UDP_AUDIO_THREAD_BOOSTED.with(|b| b.replace(true)) {
        crate::media_hooks::boost_media_thread_pub(false);
    }
    if LAST_TUNED_UDP_SOCK.with(|last| last.replace(s.0)) != s.0 {
        let saved = WSAGetLastError();
        let rcv_buf = RAOP_UDP_SO_RCVBUF_BYTES.to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv_buf));
        let mut disable_reset = 0u32;
        let mut returned = 0u32;
        let _ = WSAIoctl(
            s,
            SIO_UDP_CONNRESET,
            &mut disable_reset as *mut u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        WSASetLastError(saved.0);
    }
    let orig = match ORIG_RECVFROM.get() {
        Some(f) => *f,
        None => return -1,
    };
    orig(s, buf, len, flags, from, fromlen)
}

unsafe extern "system" fn hooked_setsockopt(
    s: SOCKET,
    level: c_int,
    optname: c_int,
    optval: *const u8,
    optlen: c_int,
) -> c_int {
    let orig = match ORIG_SETSOCKOPT.get() {
        Some(f) => *f,
        None => return -1,
    };
    let ret = orig(s, level, optname, optval, optlen);
    if ret == 0 && level == SOL_SOCKET && optname == SO_REUSEADDR {
        tune_airplay_socket(s, false);
    }
    ret
}
