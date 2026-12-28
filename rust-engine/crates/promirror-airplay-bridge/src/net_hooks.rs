use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr, OsString};
use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    setsockopt, WSAGetLastError, WSASetLastError, AF_INET, IPPROTO_TCP, SOCKADDR_IN, SOCKET,
    SOL_SOCKET, SO_RCVBUF, SO_REUSEADDR, TCP_NODELAY,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessInformation, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetProcessPriorityBoost, ABOVE_NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION,
};

use crate::iat_hook::{
    patch_iat_if_matches, RVA_IAT_GETHOSTBYNAME, RVA_IAT_LOAD_LIBRARY_EX_W, RVA_IAT_SEND_ARP,
    RVA_IAT_SETSOCKOPT, RVA_SHAIRPLAY_IAT_SETSOCKOPT,
};

const AIRPLAY_SO_RCVBUF_BYTES: i32 = 4 * 1024 * 1024; // 4 MiB for jitter-free 2K 60fps AirPlay bursts

type FnLoadLibraryExW = unsafe extern "system" fn(PCWSTR, HANDLE, u32) -> HMODULE;
type FnGethostbyname = unsafe extern "system" fn(*const c_char) -> *mut Hostent;
type FnSendArp = unsafe extern "system" fn(u32, u32, *mut u8, *mut u32) -> u32;
type FnSetsockopt = unsafe extern "system" fn(SOCKET, c_int, c_int, *const u8, c_int) -> c_int;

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

fn active_lan_ipv4s_and_macs() -> Vec<(Ipv4Addr, [u8; 6])> {
    let mut out = Vec::new();
    let mut buf_len = 16 * 1024u32;
    let mut buf = vec![0u8; buf_len as usize];
    let ret = unsafe {
        GetAdaptersAddresses(
            AF_INET.0 as u32,
            GAA_FLAG_INCLUDE_GATEWAYS,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        )
    };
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
        let saved = WSAGetLastError();
        let rcv_buf = AIRPLAY_SO_RCVBUF_BYTES.to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv_buf));
        let nodelay = 1i32.to_ne_bytes();
        let _ = setsockopt(s, IPPROTO_TCP.0, TCP_NODELAY, Some(&nodelay));
        WSASetLastError(saved.0);
    }
    ret
}
