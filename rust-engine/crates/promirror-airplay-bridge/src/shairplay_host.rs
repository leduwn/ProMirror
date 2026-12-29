//! Pure-Rust direct host for `libshairplay-1.dll` (391 KB).
//!
//! Eliminates `libairplay.dll`, `WXMedia.dll`, `libffmpeg.dll` (29.3 MB), `d3dx9_43.dll`,
//! `libcurl.dll`, and all 17 `WXMedia` IAT hooks completely:
//! - `libshairplay-1.dll` handles RTSP `/info`, `/pair-setup`, `/pair-verify`, `/fp-setup`
//!   (FairPlay), `SETUP`, and RAOP AAC-ELD audio decoding (`audio_process` -> 16-bit PCM).
//! - Pure Rust handles Bonjour `_airplay._tcp` / `_raop._tcp` registration (`dnssd.dll`),
//!   the TCP Mirroring Video Server (port 36000+), AES-128-CTR decryption (`Ctr128BE<Aes128>`),
//!   128-byte packet demuxing, AVCC/avcC -> zero-reorder Annex-B H.264 conversion, and
//!   lock-free SHM ring transport to `ProMirror.exe` (x64).

#![cfg(target_arch = "x86")]

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::Read;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use promirror_ipc::protocol::{PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME};
use promirror_ipc::ring::qpc_now;
use promirror_ipc::sps::{avcc_extradata_to_annexb, avcc_packet_to_annexb};
use rand_core::{OsRng, RngCore};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Networking::WinSock::SOCKET;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA, LoadLibraryW};

use crate::{emit_event, emit_stream_close, emit_stream_open, json_escape, media_hooks, net_hooks};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

/// Standard open-source Airport Express RSA-1024 private key used by `shairplay` / `UxPlay`.
const SHAIRPLAY_RSA_PEM: &str = concat!(
    "-----BEGIN RSA PRIVATE KEY-----\n",
    "MIIEpQIBAAKCAQEA59dE8qLieItsH1WgjrcFRKj6eUWqi+bGLOX1HL3U3GhC/j0Qg\n",
    "90u3sG/1CUtwC5vOYvfDmFI6oSFXi5ELabWJmT2dKHzBJKa3k9ok+8t9ucRqMd6D\n",
    "ZHJ2YCCLlDRKSKv6kDqnw4UwPdpOMXziC/AMj3Z/lUVX1G7WSHCAWKf1zNS1eLvq\n",
    "r+boEjXuBOitnZ/bDzPHrTOZz0Dew0uowxf/+sG+NCK3eQJVxqcaJ/vEHKIVd2M+\n",
    "5qL71yJQ+87X6oV3eaYvt3zWZYD6z5vYTcrtij2VZ9Zmni/UAaHqn9JdsBWLUEpV\n",
    "viYnhimNVvYFZeCXg/IdTQ+x4IRdiXNv5hEewIDAQABAoIBAQDl8Axy9XfWBLmkz\n",
    "kEiqoSwF0PsmVrPzH9KsnwLGH+QZlvjWd8SWYGN7u1507HvhF5N3drJoVU3O14nD\n",
    "Y4TFQAaLlJ9VM35AApXaLyY1ERrN7u9ALKd2LUwYhM7Km539O4yUFYikE2nIPscE\n",
    "sA5ltpxOgUGCY7b7ez5NtD6nL1ZKauw7aNXmVAvmJTcuPxWmoktF3gDJKK2wxZuN\n",
    "GcJE0uFQEG4Z3BrWP7yoNuSK3dii2jmlpPHr0O/KnPQtzI3eguhe0TwUem/eYSdy\n",
    "zMyVx/YpwkzwtYL3sR5k0o9rKQLtvLzfAqdBxBurcizaaA/L0HIgAmOit1GJA2sa\n",
    "MxTVPNhAoGBAPfgv1oeZxgxmotiCcMXFEQEWflzhWYTsXrhUIuz5jFua39GLS99Z\n",
    "EErhLdrwj8rDDViRVJ5skOp9zFvlYAHs0xh92ji1E7V/ysnKBfsMrPkk5KSKPrnj\n",
    "ndMoPdevWnVkgJ5jxFuNgxkOLMuG9i53B4yMvDTCRiIPMQ++N2iLDaRAoGBAO9v/\n",
    "/mU8eVkQaoANf0ZoMjW8CN4xwWA2cSEIHkd9AfFkftuv8oyLDCG3ZAf0vrhrrtkr\n",
    "fa7ef+AUb69DNggq4mHQAYBp7L+k5DKzJrKuO0r+R0YbY9pZD1+/g9dVt91d6LQN\n",
    "epUE/yY2PP5CNoFmjedpLHMOPFdVgqDzDFxU8hLAoGBANDrr7xAJbqBjHVwIzQ4T\n",
    "o9pb4BNeqDndk5Qe7fT3+/H1njGaC0/rXE0Qb7q5ySgnsCb3DvAcJyRM9SJ7OKlG\n",
    "t0FMSdJD5KG0XPIpAVNwgpXXH5MDJg09KHeh0kXo+QA6viFBi21y340NonnEfdf5\n",
    "4PX4ZGS/Xac1UK+pLkBB+zRAoGAf0AY3H3qKS2lMEI4bzEFoHeK3G895pDaK3TFB\n",
    "VmD7fV0Zhov17fegFPMwOII8MisYm9ZfT2Z0s5Ro3s5rkt+nvLAdfC/PYPKzTLal\n",
    "pGSwomSNYJcB9HNMlmhkGzc1JnLYT4iyUyx6pcZBmCd8bD0iwY/FzcgNDaUmbX9+\n",
    "XDvRA0CgYEAkE7pIPlE71qvfJQgoA9em0gILAuE4Pu13aKiJnfft7hIjbK+5kyb3\n",
    "TysZvoyDnb3HOKvInK7vXbKuU4ISgxB2bB3HcYzQMGsz1qJ2gG0N5hvJpzwwhbhX\n",
    "qFKA4zaaSrw622wDniAK5MlIE0tIAKKP4yxNGjoD2QYjhBGuhvkWKY=\n",
    "-----END RSA PRIVATE KEY-----\0",
);

/// Exact Ed25519 public key embedded inside `libshairplay-1.dll`'s `/pair-setup` & `/pair-verify`.
const SHAIRPLAY_ED25519_PK_HEX: &str =
    "f3769a660475d27b4f6040381d784645e13e21c53e6d2da6a8c3d757086fc336";
/// Exact pairing UUID embedded inside `libshairplay-1.dll`'s `/info` bplist templates.
const SHAIRPLAY_PI_UUID: &str = "b08f5a79-db29-4384-b456-a4784d9e6055";

const MIRROR_HEADER_SIZE: usize = 128;
const MAX_MIRROR_PAYLOAD: usize = 16 * 1024 * 1024;

// --- Verified `libshairplay-1.dll` C ABI (32-bit cdecl, 0x58 = 88 bytes) ---

#[repr(C)]
struct RaopCallbacks {
    cls: *mut c_void,                                                                       // +0x00
    audio_init: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int) -> *mut c_void,      // +0x04
    audio_process: unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8, c_int),        // +0x08
    audio_destroy: unsafe extern "C" fn(*mut c_void, *mut c_void),                          // +0x0C
    audio_flush: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,                    // +0x10
    audio_set_volume: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, f32)>,          // +0x14
    audio_set_metadata: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8, c_int)>, // +0x18
    audio_set_coverart: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8, c_int)>, // +0x1C
    audio_remote_control_id: *const c_void,                                                 // +0x20
    mirror_start: Option<unsafe extern "C" fn(*const u8, *const u8, *const u8)>,            // +0x24
    get_random_bytes: Option<unsafe extern "C" fn(*mut u8, c_int)>,                         // +0x28
    set_shared_secret: Option<unsafe extern "C" fn(*const u8, c_int)>,                      // +0x2C
    get_mirror_ports: Option<unsafe extern "C" fn(*mut c_int, *mut c_int)>,                 // +0x30
    _reserved_34: *const c_void,                                                            // +0x34
    get_window_pixel: Option<unsafe extern "C" fn() -> c_int>,                              // +0x38
    get_mac_address: Option<unsafe extern "C" fn() -> *const c_char>,                       // +0x3C
    on_client_model: Option<unsafe extern "C" fn(*const u8, *const c_char)>,                // +0x40
    on_client_name: Option<unsafe extern "C" fn(*const u8, *const c_char)>,                 // +0x44
    on_client_os: Option<unsafe extern "C" fn(*const u8, *const c_char)>,                   // +0x48
    _reserved_4c: *const c_void,                                                            // +0x4C
    on_http_event: Option<
        unsafe extern "C" fn(
            *const c_char,
            *const c_char,
            *const u8,
            *const c_char,
            *const c_char,
            *const c_char,
            c_int,
            *const c_void,
            *const c_void,
            *const c_void,
            *const c_char,
            *const c_char,
            *const c_void,
        ) -> *const c_char,
    >,                                                                                      // +0x50
    free_http_reply: Option<unsafe extern "C" fn(*mut c_void)>,                             // +0x54
}

const _: () = assert!(std::mem::size_of::<RaopCallbacks>() == 0x58);

type FnRaopInit = unsafe extern "C" fn(c_int, *const RaopCallbacks, *const c_char) -> *mut c_void;
type FnRaopSetLogLevel = unsafe extern "C" fn(*mut c_void, c_int);
type FnRaopSetLogCallback =
    unsafe extern "C" fn(*mut c_void, unsafe extern "C" fn(*mut c_void, c_int, *const c_char), *mut c_void);
type FnRaopStart =
    unsafe extern "C" fn(*mut c_void, *mut u16, *const u8, c_int, *const c_char) -> c_int;
type FnRaopStop = unsafe extern "C" fn(*mut c_void);
type FnRaopDestroy = unsafe extern "C" fn(*mut c_void);

// --- Global state shared between C callbacks and Pure-Rust TCP mirror server ---

#[derive(Clone)]
struct PendingMirrorKey {
    key: [u8; 16],
    iv: [u8; 16],
    created: Instant,
}

#[derive(Clone, Default)]
struct ClientMeta {
    name: String,
    model: String,
    os_ver: String,
}

struct ActiveMirrorSession {
    ip: Ipv4Addr,
    stop: Arc<AtomicBool>,
    stream: TcpStream,
}

struct SharedState {
    mirror_port: AtomicU32,
    event_port: AtomicU32,
    next_session_id: AtomicU64,
    mac_cstr: Mutex<CString>,
    pending_keys: Mutex<HashMap<Ipv4Addr, PendingMirrorKey>>,
    key_cv: Condvar,
    latest_key: Mutex<Option<(Ipv4Addr, PendingMirrorKey)>>,
    client_meta: Mutex<HashMap<Ipv4Addr, ClientMeta>>,
    active_sessions: Mutex<HashMap<u64, ActiveMirrorSession>>,
}

static STATE: OnceLock<Arc<SharedState>> = OnceLock::new();

fn shared_state() -> &'static Arc<SharedState> {
    STATE.get_or_init(|| {
        Arc::new(SharedState {
            mirror_port: AtomicU32::new(36000),
            event_port: AtomicU32::new(36001),
            next_session_id: AtomicU64::new(1001),
            mac_cstr: Mutex::new(CString::new("00:11:22:33:44:55").unwrap()),
            pending_keys: Mutex::new(HashMap::new()),
            key_cv: Condvar::new(),
            latest_key: Mutex::new(None),
            client_meta: Mutex::new(HashMap::new()),
            active_sessions: Mutex::new(HashMap::new()),
        })
    })
}

unsafe fn parse_remote_ipv4(remote_addr: *const u8) -> Ipv4Addr {
    if remote_addr.is_null() {
        return Ipv4Addr::UNSPECIFIED;
    }
    let b = std::slice::from_raw_parts(remote_addr, 4);
    Ipv4Addr::new(b[0], b[1], b[2], b[3])
}

unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().into_owned()
}

// --- Direct `libshairplay-1.dll` Audio Callbacks (AAC-ELD/ALAC already decoded to 16-bit PCM!) ---

struct ShairplayAudioSession {
    audio_id: u32,
    sample_rate: u32,
    channels: u32,
    gain_bits: AtomicU32,
    thread_boosted: AtomicBool,
    scaled_scratch: Mutex<Vec<u8>>,
}

unsafe extern "C" fn cb_audio_init(
    _cls: *mut c_void,
    bits: c_int,
    channels: c_int,
    samplerate: c_int,
) -> *mut c_void {
    let audio_id = media_hooks::alloc_audio_id();
    let sr = if samplerate > 0 { samplerate as u32 } else { 44100 };
    let ch = if channels > 0 { channels as u32 } else { 2 };
    tracing::info!(audio_id, bits, ch, sr, "direct libshairplay audio_init");
    let sess = Box::new(ShairplayAudioSession {
        audio_id,
        sample_rate: sr,
        channels: ch,
        gain_bits: AtomicU32::new(1.0f32.to_bits()),
        thread_boosted: AtomicBool::new(false),
        scaled_scratch: Mutex::new(Vec::with_capacity(4096)),
    });
    Box::into_raw(sess) as *mut c_void
}

unsafe extern "C" fn cb_audio_process(
    _cls: *mut c_void,
    session: *mut c_void,
    buffer: *const u8,
    buflen: c_int,
) {
    if session.is_null() || buffer.is_null() || buflen <= 0 {
        return;
    }
    let sess = &*(session as *const ShairplayAudioSession);
    if !sess.thread_boosted.swap(true, Ordering::Relaxed) {
        media_hooks::boost_media_thread_pub(false);
    }
    if !media_hooks::audio_focus_allows(sess.audio_id) {
        return;
    }
    let slice = std::slice::from_raw_parts(buffer, buflen as usize);
    let gain = f32::from_bits(sess.gain_bits.load(Ordering::Relaxed));
    if gain <= 0.0001 {
        return;
    }
    if gain >= 0.999 {
        media_hooks::push_audio_pcm(sess.audio_id, sess.sample_rate, sess.channels, slice);
    } else if let Ok(mut buf) = sess.scaled_scratch.lock() {
        buf.clear();
        buf.reserve(slice.len());
        for chunk in slice.chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
            let scaled = ((s as f32) * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            buf.extend_from_slice(&scaled.to_le_bytes());
        }
        media_hooks::push_audio_pcm(sess.audio_id, sess.sample_rate, sess.channels, &buf);
    }
}

unsafe extern "C" fn cb_audio_destroy(_cls: *mut c_void, session: *mut c_void) {
    if !session.is_null() {
        let sess = Box::from_raw(session as *mut ShairplayAudioSession);
        media_hooks::release_audio_id(sess.audio_id);
        tracing::info!(audio_id = sess.audio_id, "direct libshairplay audio_destroy");
    }
}

unsafe extern "C" fn cb_audio_set_volume(_cls: *mut c_void, session: *mut c_void, volume_db: f32) {
    if session.is_null() {
        return;
    }
    let sess = &*(session as *const ShairplayAudioSession);
    // AirPlay RAOP volume is in dB (-30.0..0.0, -144.0 = muted).
    let gain = if volume_db <= -140.0 {
        0.0f32
    } else {
        10.0f32.powf(volume_db / 20.0).clamp(0.0, 1.0)
    };
    sess.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
}

unsafe extern "C" fn cb_audio_noop_meta(
    _cls: *mut c_void,
    _session: *mut c_void,
    _buf: *const u8,
    _buflen: c_int,
) {
}

// --- Direct `libshairplay-1.dll` Mirroring & Control Callbacks ---

unsafe extern "C" fn cb_mirror_start(
    aes_key_ptr: *const u8,
    aes_iv_ptr: *const u8,
    remote_addr_ptr: *const u8,
) {
    if aes_key_ptr.is_null() || aes_iv_ptr.is_null() {
        return;
    }
    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(std::slice::from_raw_parts(aes_key_ptr, 16));
    iv.copy_from_slice(std::slice::from_raw_parts(aes_iv_ptr, 16));
    let ip = parse_remote_ipv4(remote_addr_ptr);

    let entry = PendingMirrorKey {
        key,
        iv,
        created: Instant::now(),
    };
    let st = shared_state();
    if let Ok(mut map) = st.pending_keys.lock() {
        map.insert(ip, entry.clone());
    }
    if let Ok(mut lat) = st.latest_key.lock() {
        *lat = Some((ip, entry));
    }
    st.key_cv.notify_all();
    tracing::info!(%ip, "direct libshairplay mirror_start received derived AES-128-CTR key/iv");
}

unsafe extern "C" fn cb_get_random_bytes(buf: *mut u8, len: c_int) {
    if !buf.is_null() && len > 0 {
        let slice = std::slice::from_raw_parts_mut(buf, len as usize);
        OsRng.fill_bytes(slice);
    }
}

unsafe extern "C" fn cb_set_shared_secret(_secret: *const u8, _len: c_int) {}

unsafe extern "C" fn cb_get_mirror_ports(event_port_out: *mut c_int, data_port_out: *mut c_int) {
    let st = shared_state();
    if !event_port_out.is_null() {
        *event_port_out = st.event_port.load(Ordering::Relaxed) as c_int;
    }
    if !data_port_out.is_null() {
        *data_port_out = st.mirror_port.load(Ordering::Relaxed) as c_int;
    }
}

unsafe extern "C" fn cb_get_window_pixel() -> c_int {
    // Always return 4 (`Type2k`) so libshairplay-1.dll uses its 60/90 FPS high-framerate bplist
    // template; `net_hooks::hooked_send` patches the exact square resolution (720P/1080P/2K/4K).
    4
}

unsafe extern "C" fn cb_get_mac_address() -> *const c_char {
    // Static stable pointer stored in MAC_CSTR_PTR once at init.
    MAC_CSTR_PTR
        .get()
        .map(|s| s.as_ptr())
        .unwrap_or(b"00:11:22:33:44:55\0".as_ptr() as *const c_char)
}

static MAC_CSTR_PTR: OnceLock<CString> = OnceLock::new();

unsafe extern "C" fn cb_on_client_model(remote_addr: *const u8, model: *const c_char) {
    let ip = parse_remote_ipv4(remote_addr);
    let m = cstr_lossy(model);
    if !m.is_empty() {
        if let Ok(mut map) = shared_state().client_meta.lock() {
            map.entry(ip).or_default().model = m.clone();
        }
        tracing::info!(%ip, model = %m, "AirPlay client model");
    }
}

unsafe extern "C" fn cb_on_client_name(remote_addr: *const u8, name: *const c_char) {
    let ip = parse_remote_ipv4(remote_addr);
    let n = cstr_lossy(name);
    if !n.is_empty() {
        if let Ok(mut map) = shared_state().client_meta.lock() {
            map.entry(ip).or_default().name = n.clone();
        }
        tracing::info!(%ip, name = %n, "AirPlay client name");
    }
}

unsafe extern "C" fn cb_on_client_os(remote_addr: *const u8, os_ver: *const c_char) {
    let ip = parse_remote_ipv4(remote_addr);
    let o = cstr_lossy(os_ver);
    if !o.is_empty() {
        if let Ok(mut map) = shared_state().client_meta.lock() {
            map.entry(ip).or_default().os_ver = o.clone();
        }
        tracing::info!(%ip, os_ver = %o, "AirPlay client osVersion");
    }
}

unsafe extern "C" fn cb_on_http_event(
    _a1: *const c_char,
    _a2: *const c_char,
    remote_addr: *const u8,
    _a4: *const c_char,
    url: *const c_char,
    _a6: *const c_char,
    _a7: c_int,
    _a8: *const c_void,
    _a9: *const c_void,
    _a10: *const c_void,
    _a11: *const c_char,
    _a12: *const c_char,
    _a13: *const c_void,
) -> *const c_char {
    let path = cstr_lossy(url);
    if path == "/stop2" {
        let ip = parse_remote_ipv4(remote_addr);
        tracing::info!(%ip, "libshairplay /stop2 -> closing active mirror session");
        close_sessions_for_ip(ip);
    }
    std::ptr::null()
}

unsafe extern "C" fn cb_free_http_reply(_ptr: *mut c_void) {}

unsafe extern "C" fn cb_raop_log(_cls: *mut c_void, level: c_int, msg: *const c_char) {
    if !msg.is_null() && level <= 5 {
        let s = cstr_lossy(msg);
        tracing::debug!(level, shairplay = %s);
    }
}

fn close_sessions_for_ip(ip: Ipv4Addr) {
    if ip.is_unspecified() {
        return;
    }
    if let Ok(map) = shared_state().active_sessions.lock() {
        for sess in map.values() {
            if sess.ip == ip {
                sess.stop.store(true, Ordering::SeqCst);
                let _ = sess.stream.shutdown(Shutdown::Both);
            }
        }
    }
}

// --- Pure-Rust Bonjour (`dnssd.dll`) RAII Advertiser ---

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

struct BonjourReg {
    module: HMODULE,
    dealloc: FnDnsServiceRefDeallocate,
    airplay_ref: DnsServiceRef,
    raop_ref: DnsServiceRef,
}

unsafe impl Send for BonjourReg {}

fn encode_txt(entries: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    for e in entries {
        let b = e.as_bytes();
        if !b.is_empty() && b.len() <= 255 {
            out.push(b.len() as u8);
            out.extend_from_slice(b);
        }
    }
    out
}

impl BonjourReg {
    fn register(
        server_name: &str,
        mac_colon: &str,
        raop_prefix: &str,
        port: u16,
    ) -> Result<Self, String> {
        let airplay_txt = encode_txt(&[
            format!("deviceid={mac_colon}"),
            "features=0x5A7FFFF7,0x1E".to_string(),
            "flags=0x44".to_string(),
            "model=AppleTV3,2C".to_string(),
            format!("pk={SHAIRPLAY_ED25519_PK_HEX}"),
            format!("pi={SHAIRPLAY_PI_UUID}"),
            "srcvers=220.68".to_string(),
            "vv=2".to_string(),
        ]);
        let raop_txt = encode_txt(&[
            "ch=2".to_string(),
            "cn=0,1,2,3".to_string(),
            "da=true".to_string(),
            "et=0,3,5".to_string(),
            "ft=0x5A7FFFF7,0x1E".to_string(),
            "md=0,1,2".to_string(),
            "pw=false".to_string(),
            "sv=false".to_string(),
            "sr=44100".to_string(),
            "ss=16".to_string(),
            "tp=UDP".to_string(),
            "vs=220.68".to_string(),
            "vv=2".to_string(),
            "vn=65537".to_string(),
            "am=AppleTV3,2C".to_string(),
            "sf=0x44".to_string(),
            format!("pk={SHAIRPLAY_ED25519_PK_HEX}"),
        ]);

        let name_c = CString::new(server_name).map_err(|_| "invalid server_name")?;
        let raop_name_c =
            CString::new(format!("{raop_prefix}@{server_name}")).map_err(|_| "invalid raop name")?;
        let t_airplay = CString::new("_airplay._tcp").unwrap();
        let t_raop = CString::new("_raop._tcp").unwrap();

        unsafe {
            let module = LoadLibraryA(PCSTR(b"dnssd.dll\0".as_ptr()))
                .map_err(|e| format!("LoadLibraryA(dnssd.dll) failed: {e}"))?;
            let reg_p = GetProcAddress(module, PCSTR(b"DNSServiceRegister\0".as_ptr()));
            let dealloc_p = GetProcAddress(module, PCSTR(b"DNSServiceRefDeallocate\0".as_ptr()));
            let (Some(reg_fn), Some(dealloc_fn)) = (reg_p, dealloc_p) else {
                let _ = FreeLibrary(module);
                return Err("dnssd.dll missing DNSServiceRegister/Deallocate".into());
            };
            let register: FnDnsServiceRegister = std::mem::transmute(reg_fn);
            let dealloc: FnDnsServiceRefDeallocate = std::mem::transmute(dealloc_fn);

            let mut airplay_ref: DnsServiceRef = std::ptr::null_mut();
            let e1 = register(
                &mut airplay_ref,
                0,
                0,
                name_c.as_ptr(),
                t_airplay.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                port.to_be(),
                airplay_txt.len() as u16,
                airplay_txt.as_ptr() as *const c_void,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            if e1 != 0 {
                if !airplay_ref.is_null() {
                    dealloc(airplay_ref);
                }
                let _ = FreeLibrary(module);
                return Err(format!("DNSServiceRegister(_airplay._tcp) failed: {e1}"));
            }

            let mut raop_ref: DnsServiceRef = std::ptr::null_mut();
            let e2 = register(
                &mut raop_ref,
                0,
                0,
                raop_name_c.as_ptr(),
                t_raop.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                port.to_be(),
                raop_txt.len() as u16,
                raop_txt.as_ptr() as *const c_void,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            if e2 != 0 {
                dealloc(airplay_ref);
                if !raop_ref.is_null() {
                    dealloc(raop_ref);
                }
                let _ = FreeLibrary(module);
                return Err(format!("DNSServiceRegister(_raop._tcp) failed: {e2}"));
            }

            tracing::info!(server_name, mac_colon, port, "Bonjour _airplay._tcp & _raop._tcp registered");
            Ok(Self {
                module,
                dealloc,
                airplay_ref,
                raop_ref,
            })
        }
    }
}

impl Drop for BonjourReg {
    fn drop(&mut self) {
        unsafe {
            if !self.raop_ref.is_null() {
                (self.dealloc)(self.raop_ref);
                self.raop_ref = std::ptr::null_mut();
            }
            if !self.airplay_ref.is_null() {
                (self.dealloc)(self.airplay_ref);
                self.airplay_ref = std::ptr::null_mut();
            }
            let _ = FreeLibrary(self.module);
        }
    }
}

// --- Pure-Rust AirPlay Mirroring Video TCP Server (port 36000+) & Event Server (port 36001+) ---

fn bind_first_free(start_port: u16, max_tries: u16) -> std::io::Result<(TcpListener, u16)> {
    let mut last_err = None;
    for offset in 0..max_tries {
        let p = start_port.saturating_add(offset);
        match TcpListener::bind(("0.0.0.0", p)) {
            Ok(l) => return Ok((l, p)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free port")))
}

fn wait_for_mirror_key(peer_ip: Ipv4Addr, timeout: Duration) -> Option<PendingMirrorKey> {
    let st = shared_state();
    let deadline = Instant::now() + timeout;
    let mut guard = st.pending_keys.lock().ok()?;
    loop {
        if let Some(k) = guard.remove(&peer_ip) {
            if k.created.elapsed() < Duration::from_secs(30) {
                return Some(k);
            }
        }
        // Fallback: if NAT / dual-stack mapped address differs slightly, accept a very recent (<3s) key
        if let Ok(mut lat) = st.latest_key.lock() {
            if let Some((_, k)) = lat.as_ref() {
                if k.created.elapsed() < Duration::from_secs(3) {
                    return lat.take().map(|(_, k)| k);
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let (g, _) = st.key_cv.wait_timeout(guard, deadline - now).ok()?;
        guard = g;
    }
}

fn parse_ios_major(os_ver: &str) -> i32 {
    os_ver
        .split('.')
        .next()
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0)
}

fn run_mirror_client_session(mut stream: TcpStream, peer: SocketAddr, global_stop: Arc<AtomicBool>) {
    let peer_ip = match peer {
        SocketAddr::V4(v4) => *v4.ip(),
        SocketAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
    };

    unsafe {
        net_hooks::tune_airplay_socket(SOCKET(stream.as_raw_socket() as usize), true);
        media_hooks::boost_media_thread_pub(true);
    }

    let Some(key_info) = wait_for_mirror_key(peer_ip, Duration::from_millis(1500)) else {
        tracing::warn!(%peer, "mirror TCP client connected without FairPlay key within 1.5s");
        return;
    };

    let st = shared_state();
    let session_id = st.next_session_id.fetch_add(1, Ordering::Relaxed);
    let stream_id = media_hooks::alloc_stream_id();
    let session_stop = Arc::new(AtomicBool::new(false));

    if let Ok(dup) = stream.try_clone() {
        if let Ok(mut map) = st.active_sessions.lock() {
            map.insert(
                session_id,
                ActiveMirrorSession {
                    ip: peer_ip,
                    stop: session_stop.clone(),
                    stream: dup,
                },
            );
        }
    }

    let meta = st
        .client_meta
        .lock()
        .ok()
        .and_then(|m| m.get(&peer_ip).cloned())
        .unwrap_or_default();
    let dev_name = if meta.name.is_empty() {
        format!("iPhone ({peer_ip})")
    } else {
        meta.name.clone()
    };
    let is_ipad = if meta.model.to_ascii_lowercase().contains("ipad") {
        1
    } else {
        0
    };
    let ios_ver = parse_ios_major(&meta.os_ver);

    emit_event(&format!(
        r#"{{"ev":"airplay_connect","id":{},"type":1,"status":2,"connected":true,"name":"{}"}}"#,
        session_id,
        json_escape(&dev_name)
    ));
    emit_stream_open(stream_id, "airplay");

    tracing::info!(
        session_id,
        stream_id,
        %peer_ip,
        name = %dev_name,
        model = %meta.model,
        os = %meta.os_ver,
        "Pure-Rust AirPlay mirror video session started"
    );

    let mut cipher = Aes128Ctr::new(&key_info.key.into(), &key_info.iv.into());
    let mut hdr_buf = [0u8; MIRROR_HEADER_SIZE];
    let mut payload_buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut annexb_scratch: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut sps_pps_annexb: Vec<u8> = Vec::new();
    let mut need_sps_pps = true;
    let mut discontinuity = false;
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut logged_first = false;

    while !global_stop.load(Ordering::Relaxed) && !session_stop.load(Ordering::Relaxed) {
        if let Err(e) = stream.read_exact(&mut hdr_buf) {
            tracing::info!(session_id, %e, "AirPlay mirror TCP header EOF/closed");
            break;
        }
        let capture_qpc = qpc_now();
        let payload_size = u32::from_le_bytes([hdr_buf[0], hdr_buf[1], hdr_buf[2], hdr_buf[3]]) as usize;
        let payload_type = u16::from_le_bytes([hdr_buf[4], hdr_buf[5]]);
        let ntp = u64::from_le_bytes([
            hdr_buf[8], hdr_buf[9], hdr_buf[10], hdr_buf[11], hdr_buf[12], hdr_buf[13], hdr_buf[14],
            hdr_buf[15],
        ]);
        let pts_us = (((ntp >> 32).wrapping_mul(1_000_000))
            .wrapping_add(((ntp & 0xFFFF_FFFF).wrapping_mul(1_000_000)) >> 32)) as i64;

        if payload_size > MAX_MIRROR_PAYLOAD {
            tracing::warn!(session_id, payload_size, payload_type, "invalid mirror payload size");
            break;
        }
        payload_buf.resize(payload_size, 0);
        if payload_size > 0 {
            if let Err(e) = stream.read_exact(&mut payload_buf) {
                tracing::info!(session_id, %e, "AirPlay mirror TCP payload EOF/closed");
                break;
            }
        }

        match payload_type {
            // 1 = AVCDecoderConfigurationRecord (unencrypted avcC SPS+PPS)
            1 => {
                if let Some((annexb, sps_opt)) = avcc_extradata_to_annexb(&payload_buf) {
                    if let Some(info) = sps_opt {
                        width = info.width;
                        height = info.height;
                    }
                    let changed = sps_pps_annexb != annexb;
                    let had_prev = !sps_pps_annexb.is_empty();
                    sps_pps_annexb = annexb.clone();
                    need_sps_pps = true;
                    if changed {
                        if had_prev {
                            discontinuity = true;
                            media_hooks::push_video_reset(stream_id);
                        }
                        media_hooks::push_video_extradata(stream_id, width, height, pts_us, &annexb);
                        emit_event(&format!(
                            r#"{{"ev":"airplay_window","id":{},"status":1,"w":{},"h":{},"ipad":{},"ios_ver":{},"model":"{}"}}"#,
                            session_id,
                            width,
                            height,
                            is_ipad,
                            ios_ver,
                            json_escape(&meta.model)
                        ));
                        tracing::info!(
                            session_id,
                            stream_id,
                            width,
                            height,
                            avcc_len = payload_size,
                            "Pure-Rust AirPlay avcC SPS/PPS applied (zero-reorder)"
                        );
                    }
                }
            }
            // 0 or 0x1000 (4096) = Encrypted AVCC video frame (continuous AES-128-CTR stream).
            // Modern iOS (iOS 15-27) sets bit 0x1000 on mirroring video packets!
            0 | 0x1000 => {
                if payload_size == 0 {
                    continue;
                }
                cipher.apply_keystream(&mut payload_buf);
                let (is_idr, inline_sps) = avcc_packet_to_annexb(&payload_buf, &mut annexb_scratch);
                if annexb_scratch.is_empty() {
                    discontinuity = true;
                    need_sps_pps = true;
                    continue;
                }
                if let Some(info) = inline_sps {
                    width = info.width;
                    height = info.height;
                }
                let mut flags = 0u32;
                if is_idr {
                    flags |= PKT_FLAG_KEYFRAME;
                }
                if discontinuity {
                    flags |= PKT_FLAG_DISCONTINUITY;
                }
                let need_prefix =
                    !sps_pps_annexb.is_empty() && inline_sps.is_none() && (is_idr || need_sps_pps);
                let prefix = if need_prefix {
                    sps_pps_annexb.as_slice()
                } else {
                    &[]
                };
                need_sps_pps = false;

                if !logged_first {
                    logged_first = true;
                    tracing::info!(
                        session_id,
                        stream_id,
                        width,
                        height,
                        len = prefix.len() + annexb_scratch.len(),
                        is_idr,
                        "first Pure-Rust AirPlay H.264 frame decrypted & pushed to SHM"
                    );
                }

                if media_hooks::push_video_au(
                    stream_id,
                    width,
                    height,
                    flags,
                    pts_us,
                    capture_qpc,
                    prefix,
                    &annexb_scratch,
                ) {
                    if is_idr {
                        discontinuity = false;
                    }
                } else {
                    discontinuity = true;
                    need_sps_pps = true;
                }
            }
            // 2 = Heartbeat, 5 = StreamingReport -> ignore cleanly
            2 | 5 => {}
            other => {
                tracing::trace!(session_id, payload_type = other, payload_size, "ignored mirror packet");
            }
        }
    }

    if let Ok(mut map) = st.active_sessions.lock() {
        map.remove(&session_id);
    }
    media_hooks::push_video_reset(stream_id);
    emit_stream_close(stream_id);
    emit_event(&format!(
        r#"{{"ev":"airplay_connect","id":{},"type":1,"status":3,"connected":false,"name":"{}"}}"#,
        session_id,
        json_escape(&dev_name)
    ));
    tracing::info!(session_id, stream_id, "Pure-Rust AirPlay mirror video session ended");
}

// --- Public `DirectShairplayHost` controller ---

pub struct DirectShairplayHost {
    h_shairplay: HMODULE,
    raop: *mut c_void,
    fn_raop_stop: FnRaopStop,
    fn_raop_destroy: FnRaopDestroy,
    bonjour: Option<BonjourReg>,
    stop_flag: Arc<AtomicBool>,
    mirror_thread: Option<JoinHandle<()>>,
    event_thread: Option<JoinHandle<()>>,
}

fn select_hwaddr(server_name: &str) -> ([u8; 6], String) {
    if let Some((_, mac)) = net_hooks::active_lan_ipv4s_and_macs().into_iter().next() {
        let s = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
        return (mac, s);
    }
    // Deterministic fallback MAC derived from PC name + server_name
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in format!("{host}:{server_name}").as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut mac = [
        ((h >> 40) & 0xFF) as u8,
        ((h >> 32) & 0xFF) as u8,
        ((h >> 24) & 0xFF) as u8,
        ((h >> 16) & 0xFF) as u8,
        ((h >> 8) & 0xFF) as u8,
        (h & 0xFF) as u8,
    ];
    mac[0] = (mac[0] & 0xFE) | 0x02; // locally administered unicast
    let s = format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    (mac, s)
}

fn load_sym<T>(module: HMODULE, name: &[u8]) -> Option<T> {
    unsafe { GetProcAddress(module, PCSTR(name.as_ptr())).map(|p| std::mem::transmute_copy(&p)) }
}

impl DirectShairplayHost {
    pub fn start(
        native_dir: &Path,
        server_name: &str,
        start_port: u16,
        raop_prefix: &str,
    ) -> Result<Self, String> {
        let dll_path = native_dir.join("libshairplay-1.dll");
        if !dll_path.is_file() {
            return Err(format!("{} not found", dll_path.display()));
        }

        let (hwaddr, mac_colon) = select_hwaddr(server_name);
        let mac_c = CString::new(mac_colon.as_str()).unwrap();
        let _ = MAC_CSTR_PTR.set(mac_c.clone());
        if let Ok(mut g) = shared_state().mac_cstr.lock() {
            *g = mac_c;
        }

        // 1. Bind Pure-Rust Mirroring Video TCP Server (port 36000+) & Event TCP Server (port 36001+)
        let (mirror_listener, mirror_port) =
            bind_first_free(36000, 64).map_err(|e| format!("bind mirror port failed: {e}"))?;
        let (event_listener, event_port) = bind_first_free(mirror_port + 1, 64)
            .map_err(|e| format!("bind event port failed: {e}"))?;
        let _ = mirror_listener.set_nonblocking(true);
        let _ = event_listener.set_nonblocking(true);

        let st = shared_state();
        st.mirror_port.store(mirror_port as u32, Ordering::Release);
        st.event_port.store(event_port as u32, Ordering::Release);

        // 2. Load `libshairplay-1.dll` directly (ZERO libairplay.dll / WXMedia.dll / libffmpeg.dll!)
        let dll_w: Vec<u16> = dll_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let h_shairplay = unsafe {
            LoadLibraryW(PCWSTR(dll_w.as_ptr()))
                .map_err(|e| format!("LoadLibraryW(libshairplay-1.dll) failed: {e}"))?
        };
        let hooked = unsafe { net_hooks::install_shairplay_hooks(h_shairplay) };
        tracing::info!(hooked, "direct libshairplay-1.dll WS2_32 IAT hooks installed");

        let fn_raop_init: FnRaopInit =
            load_sym(h_shairplay, b"raop_init\0").ok_or("missing raop_init")?;
        let fn_raop_set_log_level: Option<FnRaopSetLogLevel> =
            load_sym(h_shairplay, b"raop_set_log_level\0");
        let fn_raop_set_log_cb: Option<FnRaopSetLogCallback> =
            load_sym(h_shairplay, b"raop_set_log_callback\0");
        let fn_raop_start: FnRaopStart =
            load_sym(h_shairplay, b"raop_start\0").ok_or("missing raop_start")?;
        let fn_raop_stop: FnRaopStop =
            load_sym(h_shairplay, b"raop_stop\0").ok_or("missing raop_stop")?;
        let fn_raop_destroy: FnRaopDestroy =
            load_sym(h_shairplay, b"raop_destroy\0").ok_or("missing raop_destroy")?;

        let callbacks = RaopCallbacks {
            cls: std::ptr::null_mut(),
            audio_init: cb_audio_init,
            audio_process: cb_audio_process,
            audio_destroy: cb_audio_destroy,
            audio_flush: None,
            audio_set_volume: Some(cb_audio_set_volume),
            audio_set_metadata: Some(cb_audio_noop_meta),
            audio_set_coverart: Some(cb_audio_noop_meta),
            audio_remote_control_id: std::ptr::null(),
            mirror_start: Some(cb_mirror_start),
            get_random_bytes: Some(cb_get_random_bytes),
            set_shared_secret: Some(cb_set_shared_secret),
            get_mirror_ports: Some(cb_get_mirror_ports),
            _reserved_34: std::ptr::null(),
            get_window_pixel: Some(cb_get_window_pixel),
            get_mac_address: Some(cb_get_mac_address),
            on_client_model: Some(cb_on_client_model),
            on_client_name: Some(cb_on_client_name),
            on_client_os: Some(cb_on_client_os),
            _reserved_4c: std::ptr::null(),
            on_http_event: Some(cb_on_http_event),
            free_http_reply: Some(cb_free_http_reply),
        };

        let raop = unsafe {
            fn_raop_init(
                10,
                &callbacks as *const RaopCallbacks,
                SHAIRPLAY_RSA_PEM.as_ptr() as *const c_char,
            )
        };
        if raop.is_null() {
            return Err("raop_init returned NULL".into());
        }
        unsafe {
            if let Some(f) = fn_raop_set_log_level {
                f(raop, 6);
            }
            if let Some(f) = fn_raop_set_log_cb {
                f(raop, cb_raop_log, std::ptr::null_mut());
            }
        }

        let mut raop_port = start_port;
        let mut started = false;
        for attempt in 0..32u16 {
            let mut p = start_port.saturating_add(attempt);
            let r = unsafe {
                fn_raop_start(
                    raop,
                    &mut p as *mut u16,
                    hwaddr.as_ptr(),
                    hwaddr.len() as c_int,
                    std::ptr::null(),
                )
            };
            if r >= 0 {
                raop_port = p;
                started = true;
                break;
            }
        }
        if !started {
            unsafe {
                fn_raop_destroy(raop);
            }
            return Err(format!("raop_start failed around port {start_port}"));
        }

        // 3. Register deterministic Bonjour `_airplay._tcp` & `_raop._tcp`
        let bonjour = match BonjourReg::register(server_name, &mac_colon, raop_prefix, raop_port) {
            Ok(b) => Some(b),
            Err(e) => {
                tracing::error!(%e, "Bonjour registration failed");
                unsafe {
                    fn_raop_stop(raop);
                    fn_raop_destroy(raop);
                }
                return Err(e);
            }
        };

        // 4. Spawn Pure-Rust TCP accept loops for Mirroring Video (`mirror_port`) & Event (`event_port`)
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_m = stop_flag.clone();
        let mirror_thread = thread::Builder::new()
            .name("airplay-mirror-accept".into())
            .spawn(move || {
                while !stop_m.load(Ordering::Relaxed) {
                    match mirror_listener.accept() {
                        Ok((stream, peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let s_stop = stop_m.clone();
                            let _ = thread::Builder::new()
                                .name(format!("mirror-rx-{peer}"))
                                .spawn(move || run_mirror_client_session(stream, peer, s_stop));
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            })
            .ok();

        let stop_e = stop_flag.clone();
        let event_thread = thread::Builder::new()
            .name("airplay-event-accept".into())
            .spawn(move || {
                while !stop_e.load(Ordering::Relaxed) {
                    match event_listener.accept() {
                        Ok((mut stream, _peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let s_stop = stop_e.clone();
                            let _ = thread::Builder::new()
                                .name("airplay-event-conn".into())
                                .spawn(move || {
                                    let mut buf = [0u8; 2048];
                                    while !s_stop.load(Ordering::Relaxed) {
                                        match stream.read(&mut buf) {
                                            Ok(0) => break,
                                            Ok(_) => {}
                                            Err(ref e)
                                                if e.kind() == std::io::ErrorKind::WouldBlock
                                                    || e.kind() == std::io::ErrorKind::TimedOut => {}
                                            Err(_) => break,
                                        }
                                    }
                                });
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(30));
                        }
                    }
                }
            })
            .ok();

        tracing::info!(
            server_name,
            raop_port,
            mirror_port,
            event_port,
            mac = %mac_colon,
            "DirectShairplayHost started (0 libairplay.dll / 0 WXMedia.dll / 0 libffmpeg.dll)"
        );

        Ok(Self {
            h_shairplay,
            raop,
            fn_raop_stop,
            fn_raop_destroy,
            bonjour,
            stop_flag,
            mirror_thread,
            event_thread,
        })
    }

    pub fn disconnect(&self, target_id: Option<u64>) {
        if let Ok(map) = shared_state().active_sessions.lock() {
            for (id, sess) in map.iter() {
                if target_id.is_none() || target_id == Some(*id) {
                    sess.stop.store(true, Ordering::SeqCst);
                    let _ = sess.stream.shutdown(Shutdown::Both);
                }
            }
        }
    }

    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.disconnect(None);
        // Drop Bonjour registrations FIRST so mDNS goodbye is sent immediately.
        self.bonjour.take();
        if !self.raop.is_null() {
            unsafe {
                (self.fn_raop_stop)(self.raop);
                (self.fn_raop_destroy)(self.raop);
            }
            self.raop = std::ptr::null_mut();
        }
        if let Some(t) = self.mirror_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.event_thread.take() {
            let _ = t.join();
        }
        let _ = self.h_shairplay;
    }
}

impl Drop for DirectShairplayHost {
    fn drop(&mut self) {
        self.stop_inner();
    }
}
