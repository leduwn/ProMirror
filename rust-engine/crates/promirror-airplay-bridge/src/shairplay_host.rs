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

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use promirror_core::mdns::{
    build_announcement, classify_query, encode_txt_records, MdnsServiceSpec, MDNS_MULTICAST_V4,
    MDNS_PORT,
};
use promirror_core::placement::{control_closed, EndReason};
use promirror_core::recovery::force_keyframe_request;
use promirror_ipc::protocol::{PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME};
use promirror_ipc::ring::{qpc_freq, qpc_now};
use promirror_ipc::sps::{avcc_extradata_to_annexb, avcc_packet_to_annexb};
use rand_core::{OsRng, RngCore};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Networking::WinSock::{
    bind, setsockopt, socket, AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_IP, IPPROTO_UDP,
    IP_MULTICAST_IF, SOCKADDR, SOCKADDR_IN, SOCKET, SOCK_DGRAM, SOL_SOCKET, SO_REUSEADDR,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA, LoadLibraryW};

use crate::{emit_event, emit_stream_close, json_escape, media_hooks, net_hooks};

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

/// Why a mirror session was stopped from our side. Zero while it runs.
mod stop {
    /// The app closed it.
    pub const CLOSED: u8 = 1;
    /// The same phone connected again.
    pub const REPLACED: u8 = 2;
    /// The phone announced that it stopped mirroring.
    pub const ENDED: u8 = 3;
    /// The phone's control connection timed out.
    pub const LOST: u8 = 4;
}

/// A phone opens its sound within this time after connecting.
const JUST_CONNECTED: Duration = Duration::from_secs(3);
/// How long a connection that broke may still be reported as closed.
const STALE_CLOSE: Duration = Duration::from_secs(30);

struct ActiveMirrorSession {
    ip: Ipv4Addr,
    stop: Arc<AtomicU8>,
    stream: TcpStream,
    started: Instant,
    /// Performance counter value when the phone last sent something.
    last_packet: Arc<AtomicI64>,
    /// The same phone's previous session did not end properly.
    follows_broken: bool,
}

impl ActiveMirrorSession {
    fn close(&self, reason: u8) {
        let _ = self.stop.compare_exchange(0, reason, Ordering::SeqCst, Ordering::SeqCst);
        // Unblocks the session's thread, which waits in a read.
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

struct SharedState {
    mirror_port: AtomicU32,
    event_port: AtomicU32,
    external_mirror: AtomicBool,
    next_session_id: AtomicU64,
    pending_keys: Mutex<HashMap<Ipv4Addr, PendingMirrorKey>>,
    key_cv: Condvar,
    latest_key: Mutex<Option<(Ipv4Addr, PendingMirrorKey)>>,
    client_meta: Mutex<HashMap<Ipv4Addr, ClientMeta>>,
    active_sessions: Mutex<HashMap<u64, ActiveMirrorSession>>,
    /// Sessions owned directly by 64-bit `ProMirror.exe` (Zero-SHM external mirror video mode).
    external_sessions: Mutex<HashMap<u64, Ipv4Addr>>,
    /// The phone that most recently connected, and when.
    last_contact: Mutex<Option<(Ipv4Addr, Instant)>>,
    /// Phones whose session ended without them stopping it, and when.
    broken: Mutex<HashMap<Ipv4Addr, Instant>>,
    /// Reverse connections opened by phones, used to send them commands, with the phone's port.
    event_channels: Mutex<HashMap<Ipv4Addr, (u16, TcpStream)>>,
    next_cseq: AtomicU32,
}

fn note_contact(ip: Ipv4Addr) {
    if !ip.is_unspecified() {
        if let Ok(mut last) = shared_state().last_contact.lock() {
            *last = Some((ip, Instant::now()));
        }
    }
}

/// Session ids continue after `base`, like the ids in [`media_hooks::set_id_base`].
pub fn set_id_base(base: u32) {
    shared_state()
        .next_session_id
        .store(base as u64 + 1001, Ordering::Relaxed);
}

static STATE: OnceLock<Arc<SharedState>> = OnceLock::new();

fn shared_state() -> &'static Arc<SharedState> {
    STATE.get_or_init(|| {
        Arc::new(SharedState {
            mirror_port: AtomicU32::new(36000),
            event_port: AtomicU32::new(36001),
            external_mirror: AtomicBool::new(false),
            next_session_id: AtomicU64::new(1001),
            pending_keys: Mutex::new(HashMap::new()),
            key_cv: Condvar::new(),
            latest_key: Mutex::new(None),
            client_meta: Mutex::new(HashMap::new()),
            active_sessions: Mutex::new(HashMap::new()),
            external_sessions: Mutex::new(HashMap::new()),
            last_contact: Mutex::new(None),
            broken: Mutex::new(HashMap::new()),
            event_channels: Mutex::new(HashMap::new()),
            next_cseq: AtomicU32::new(1),
        })
    })
}

fn hex_16(bytes: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub fn register_external_session(id: u64, ip: Ipv4Addr) {
    if let Ok(mut map) = shared_state().external_sessions.lock() {
        map.insert(id, ip);
    }
    note_contact(ip);
}

pub fn unregister_external_session(id: u64) {
    if let Ok(mut map) = shared_state().external_sessions.lock() {
        map.remove(&id);
    }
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

type FnRaopBufferDequeue =
    unsafe extern "C" fn(*mut c_void, *mut c_int, c_int) -> *mut u8;

static ORIG_RAOP_BUFFER_DEQUEUE: OnceLock<FnRaopBufferDequeue> = OnceLock::new();

/// Expected RAOP AAC-ELD audio packet interval (~10.88 ms for 480 frames @ 44.1 kHz).
/// Only start the RTCP resend deadline once a packet is actually overdue beyond this cadence.
const AUDIO_EXPECTED_CADENCE: Duration = Duration::from_millis(12);
/// Maximum time to wait AFTER a packet is overdue for RTCP UDP retransmission before skipping
/// that 1 lost packet instead of letting `libshairplay-1.dll` stall for 32 packets (348 ms).
/// 65 ms lets real Wi-Fi jitter & RTCP resends arrive cleanly inside the WASAPI cushion without
/// prematurely discarding delayed packets.
const AUDIO_RESEND_MAX_WAIT: Duration = Duration::from_millis(65);
const AUDIO_MISSING_POLL_SLEEP: Duration = Duration::from_millis(1);

thread_local! {
    static LAST_DEQUEUE_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static DEQUEUE_MISSING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    static DEQUEUE_FORCED_CONCEAL: Cell<bool> = const { Cell::new(false) };
}

/// Replaces the `call raop_buffer_dequeue` inside `libshairplay-1.dll!raop_rtp_thread_audio`:
/// 1. Kills the 100% CPU busy-spin on `CriticalSection` when waiting for the next packet
///    (sleeping 1 ms yields cleanly to `raop_rtp_thread_udp` with minimal polling jitter).
/// 2. Starts the 24 ms RTCP retransmit window only once the next packet is genuinely overdue
///    (past the normal 10.88 ms cadence), preventing premature skips on healthy Wi-Fi while
///    still capping real packet loss at ~36 ms instead of `libshairplay`'s 348 ms freeze.
unsafe extern "C" fn hooked_raop_buffer_dequeue(
    raop_buf: *mut c_void,
    length: *mut c_int,
    no_resend: c_int,
) -> *mut u8 {
    let Some(&orig) = ORIG_RAOP_BUFFER_DEQUEUE.get() else {
        return std::ptr::null_mut();
    };
    let ptr = orig(raop_buf, length, no_resend);
    let now = Instant::now();
    if !ptr.is_null() {
        LAST_DEQUEUE_AT.with(|t| t.set(Some(now)));
        DEQUEUE_MISSING_SINCE.with(|s| s.set(None));
        DEQUEUE_FORCED_CONCEAL.with(|f| f.set(false));
        return ptr;
    }
    if no_resend != 0 {
        return std::ptr::null_mut();
    }
    let overdue = LAST_DEQUEUE_AT.with(|t| match t.get() {
        Some(last) => now.duration_since(last) >= AUDIO_EXPECTED_CADENCE,
        None => true,
    });
    if overdue {
        let started = DEQUEUE_MISSING_SINCE.with(|s| match s.get() {
            Some(t) => t,
            None => {
                s.set(Some(now));
                now
            }
        });
        if now.duration_since(started) >= AUDIO_RESEND_MAX_WAIT {
            DEQUEUE_MISSING_SINCE.with(|s| s.set(None));
            let forced = orig(raop_buf, length, 1);
            if !forced.is_null() {
                LAST_DEQUEUE_AT.with(|t| t.set(Some(now)));
                DEQUEUE_FORCED_CONCEAL.with(|f| f.set(true));
            }
            return forced;
        }
    }
    // Yield CPU + CriticalSection cleanly so `raop_rtp_thread_udp` can enqueue the missing packet.
    thread::sleep(AUDIO_MISSING_POLL_SLEEP);
    std::ptr::null_mut()
}

// --- Direct `libshairplay-1.dll` Audio Callbacks (AAC-ELD/ALAC already decoded to 16-bit PCM!) ---

struct ShairplayAudioSession {
    audio_id: u32,
    sample_rate: u32,
    channels: u32,
    gain_bits: AtomicU32,
    thread_boosted: AtomicBool,
    scaled_scratch: Mutex<Vec<u8>>,
    /// Last stereo frame emitted, used for click-free fade-out/fade-in when a lost packet is skipped.
    plc_state: Mutex<([i16; 2], bool)>,
}

unsafe extern "C" fn cb_audio_init(
    _cls: *mut c_void,
    bits: c_int,
    channels: c_int,
    samplerate: c_int,
) -> *mut c_void {
    let st = shared_state();
    let mut phones: Vec<Ipv4Addr> = st
        .active_sessions
        .lock()
        .map(|m| m.values().map(|s| s.ip).collect())
        .unwrap_or_default();
    if let Ok(ext) = st.external_sessions.lock() {
        for &ip in ext.values() {
            if !phones.contains(&ip) {
                phones.push(ip);
            }
        }
    }
    let last_contact = st.last_contact.lock().ok().and_then(|l| *l);
    let audio_id = media_hooks::alloc_audio_id(
        &phones,
        last_contact.map(|(ip, _)| ip),
        last_contact.is_some_and(|(_, at)| at.elapsed() < JUST_CONNECTED),
    );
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
        plc_state: Mutex::new(([0, 0], false)),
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
    if !media_hooks::is_audible(sess.audio_id) {
        return;
    }
    let slice = std::slice::from_raw_parts(buffer, buflen as usize);
    let concealed = DEQUEUE_FORCED_CONCEAL.with(|f| f.replace(false));
    let gain = f32::from_bits(sess.gain_bits.load(Ordering::Relaxed));
    let ch = sess.channels.max(1) as usize;

    let mut plc = sess.plc_state.lock().ok();
    let need_fade_in = plc.as_ref().is_some_and(|p| p.1);

    // Silence is sent too, so that the player's clock keeps running while the phone is muted.
    if gain >= 0.999 && !concealed && !need_fade_in {
        if let Some(ref mut p) = plc {
            if ch >= 2 && slice.len() >= 4 {
                let n = slice.len();
                p.0 = [
                    i16::from_le_bytes([slice[n - 4], slice[n - 3]]),
                    i16::from_le_bytes([slice[n - 2], slice[n - 1]]),
                ];
            }
        }
        media_hooks::push_audio_pcm(sess.audio_id, sess.sample_rate, sess.channels, slice);
    } else if let Ok(mut buf) = sess.scaled_scratch.lock() {
        buf.clear();
        buf.reserve(slice.len());
        let frame_bytes = ch * 2;
        let frames = slice.len() / frame_bytes;
        const CROSSFADE_FRAMES: usize = 48; // ~1.1 ms click-free crossfade across a skipped packet

        if concealed && ch >= 2 {
            // `orig(raop_buf, length, 1)` skipped the lost packet and returned the NEXT valid
            // decoded packet. Crossfade smoothly from `prev` into this valid packet so we preserve
            // 100% of the recovered audio with zero hard-step click and zero extra silence hole!
            let prev = plc.as_ref().map_or([0i16, 0], |p| p.0);
            let mut last = [0i16; 2];
            for f in 0..frames {
                let base = f * frame_bytes;
                let s0 = i16::from_le_bytes([slice[base], slice[base + 1]]) as f32 * gain;
                let s1 = i16::from_le_bytes([slice[base + 2], slice[base + 3]]) as f32 * gain;
                let (l, r) = if f < CROSSFADE_FRAMES {
                    let t = (f as f32 + 1.0) / (CROSSFADE_FRAMES as f32 + 1.0);
                    let pl = prev[0] as f32 * gain;
                    let pr = prev[1] as f32 * gain;
                    (
                        (pl + (s0 - pl) * t).round().clamp(-32768.0, 32767.0) as i16,
                        (pr + (s1 - pr) * t).round().clamp(-32768.0, 32767.0) as i16,
                    )
                } else {
                    (
                        s0.round().clamp(-32768.0, 32767.0) as i16,
                        s1.round().clamp(-32768.0, 32767.0) as i16,
                    )
                };
                last = [l, r];
                buf.extend_from_slice(&l.to_le_bytes());
                buf.extend_from_slice(&r.to_le_bytes());
                for c in 2..ch {
                    let off = base + c * 2;
                    let sc = ((i16::from_le_bytes([slice[off], slice[off + 1]]) as f32) * gain)
                        .round()
                        .clamp(-32768.0, 32767.0) as i16;
                    buf.extend_from_slice(&sc.to_le_bytes());
                }
            }
            if let Some(ref mut p) = plc {
                p.0 = last;
                p.1 = false;
            }
        } else {
            let mut last = [0i16; 2];
            for f in 0..frames {
                let ramp = if need_fade_in && f < CROSSFADE_FRAMES {
                    (f as f32 + 1.0) / (CROSSFADE_FRAMES as f32 + 1.0)
                } else {
                    1.0
                };
                let scale = gain * ramp;
                let base = f * frame_bytes;
                for c in 0..ch {
                    let off = base + c * 2;
                    let s = i16::from_le_bytes([slice[off], slice[off + 1]]);
                    let scaled = ((s as f32) * scale).round().clamp(-32768.0, 32767.0) as i16;
                    if c < 2 {
                        last[c] = scaled;
                    }
                    buf.extend_from_slice(&scaled.to_le_bytes());
                }
            }
            if let Some(ref mut p) = plc {
                p.0 = last;
                p.1 = false;
            }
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

unsafe extern "C" fn cb_audio_flush(_cls: *mut c_void, session: *mut c_void) {
    if !session.is_null() {
        media_hooks::push_audio_flush((*(session as *const ShairplayAudioSession)).audio_id);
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
    note_contact(ip);

    let entry = PendingMirrorKey {
        key,
        iv,
        created: Instant::now(),
    };
    let st = shared_state();
    if st.external_mirror.load(Ordering::Acquire) {
        let meta = st
            .client_meta
            .lock()
            .ok()
            .and_then(|m| m.get(&ip).cloned())
            .unwrap_or_default();
        emit_event(&format!(
            r#"{{"ev":"mirror_key","ip":"{}","key":"{}","iv":"{}","name":"{}","model":"{}","os":"{}"}}"#,
            ip,
            hex_16(&key),
            hex_16(&iv),
            json_escape(&meta.name),
            json_escape(&meta.model),
            json_escape(&meta.os_ver),
        ));
        tracing::info!(%ip, "forwarded FairPlay mirror key/iv to 64-bit host (Zero-SHM video)");
        return;
    }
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
    let mac = MAC_CSTR.load(Ordering::Acquire);
    if mac.is_null() {
        b"00:11:22:33:44:55\0".as_ptr() as *const c_char
    } else {
        mac
    }
}

/// The address announced over Bonjour. The library keeps the pointer, so a string is never freed;
/// there is a new one only when the receiver is started again.
static MAC_CSTR: AtomicPtr<c_char> = AtomicPtr::new(std::ptr::null_mut());

unsafe extern "C" fn cb_on_client_model(remote_addr: *const u8, model: *const c_char) {
    let ip = parse_remote_ipv4(remote_addr);
    note_contact(ip);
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
    note_contact(ip);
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
        control_connection_closed(ip);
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

fn control_connection_closed(ip: Ipv4Addr) {
    if shared_state().external_mirror.load(Ordering::Acquire) {
        if !ip.is_unspecified() {
            emit_event(&format!(r#"{{"ev":"mirror_stop","ip":"{ip}"}}"#));
        }
        return;
    }
    let Ok(map) = shared_state().active_sessions.lock() else { return };
    let phone = map.iter().filter(|(_, s)| s.ip == ip && !ip.is_unspecified());
    for (session_id, sess) in phone {
        let age_ms = sess.started.elapsed().as_millis() as u64;
        let silent = qpc_now() - sess.last_packet.load(Ordering::Relaxed);
        let silent_ms = (silent.max(0) as i128 * 1000 / qpc_freq() as i128) as u64;
        let meaning = control_closed(age_ms, silent_ms, sess.follows_broken);
        tracing::info!(session_id, %ip, age_ms, silent_ms, ?meaning, "libshairplay /stop2");
        match meaning {
            Some(EndReason::Lost) => sess.close(stop::LOST),
            Some(_) => sess.close(stop::ENDED),
            None => {}
        }
    }
}

fn close_sessions_for_ip(ip: Ipv4Addr, reason: u8) {
    if ip.is_unspecified() {
        return;
    }
    if let Ok(map) = shared_state().active_sessions.lock() {
        for sess in map.values().filter(|s| s.ip == ip) {
            sess.close(reason);
        }
    }
}

/// Ends the sessions a reconnecting phone left behind and waits until they have reported their
/// end, so the app sees "closed" before "opened". After a Wi-Fi drop the old connection would
/// otherwise linger until keep-alive gives up on it, holding the window and the sound.
fn replace_sessions_for_ip(ip: Ipv4Addr) {
    close_sessions_for_ip(ip, stop::REPLACED);
    for _ in 0..100 {
        let remaining = shared_state()
            .active_sessions
            .lock()
            .is_ok_and(|m| m.values().any(|s| s.ip == ip));
        if ip.is_unspecified() || !remaining {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    tracing::warn!(%ip, "previous mirror session did not end in time");
}

// --- Pure-Rust Bonjour (`dnssd.dll`) RAII Advertiser ---

type DnsServiceRef = *mut c_void;
type DnsRecordRef = *mut c_void;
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
type FnDnsServiceCreateConnection = unsafe extern "system" fn(sd_ref: *mut DnsServiceRef) -> i32;
type FnDnsServiceRegisterRecord = unsafe extern "system" fn(
    sd_ref: DnsServiceRef,
    record_ref: *mut DnsRecordRef,
    flags: u32,
    interface_index: u32,
    fullname: *const c_char,
    rrtype: u16,
    rrclass: u16,
    rdlen: u16,
    rdata: *const c_void,
    ttl: u32,
    callback: *const c_void,
    context: *mut c_void,
) -> i32;
type FnDnsServiceRefDeallocate = unsafe extern "system" fn(sd_ref: DnsServiceRef);
type FnDnsServiceRefSockFd = unsafe extern "system" fn(sd_ref: DnsServiceRef) -> c_int;

/// RFC 6762 Section 6.1: `UNIQUE` (0x20) lets `mDNSResponder` claim exclusive ownership of our
/// proxy hostname and immediately return an authoritative `NSEC` ("only type A, no AAAA") to
/// iOS IPv6 queries, eliminating the 1-2 second iOS `AAAA` timeout during AirPlay connect!
const K_DNS_SERVICE_FLAGS_UNIQUE: u32 = 0x20;
const K_DNS_SERVICE_TYPE_A: u16 = 1;
const K_DNS_SERVICE_CLASS_IN: u16 = 1;

unsafe extern "system" fn noop_record_reply(
    _sd_ref: DnsServiceRef,
    _record_ref: DnsRecordRef,
    _flags: u32,
    _error_code: i32,
    _context: *mut c_void,
) {
}

struct BonjourReg {
    module: HMODULE,
    dealloc: FnDnsServiceRefDeallocate,
    sock_fd: Option<FnDnsServiceRefSockFd>,
    record_conn: DnsServiceRef,
    service_refs: Vec<DnsServiceRef>,
}

unsafe impl Send for BonjourReg {}

fn build_service_spec(
    server_name: &str,
    mac_colon: &str,
    raop_prefix: &str,
    port: u16,
) -> MdnsServiceSpec {
    let airplay_txt = encode_txt_records(&[
        format!("deviceid={mac_colon}"),
        "features=0x5A7FFFF7,0x1E".to_string(),
        "flags=0x44".to_string(),
        "model=AppleTV3,2C".to_string(),
        format!("pk={SHAIRPLAY_ED25519_PK_HEX}"),
        format!("pi={SHAIRPLAY_PI_UUID}"),
        "srcvers=220.68".to_string(),
        "vv=2".to_string(),
    ]);
    let raop_txt = encode_txt_records(&[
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
    let mac_hex: String = mac_colon
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    MdnsServiceSpec {
        service_name: server_name.to_string(),
        raop_instance: format!("{raop_prefix}@{server_name}"),
        host_label: format!("promirror-{mac_hex}"),
        airplay_port: port,
        raop_port: port,
        airplay_txt,
        raop_txt,
    }
}

impl BonjourReg {
    fn register(spec: &MdnsServiceSpec) -> Result<Self, String> {
        let name_c = CString::new(spec.service_name.as_str()).map_err(|_| "invalid server_name")?;
        let raop_name_c =
            CString::new(spec.raop_instance.as_str()).map_err(|_| "invalid raop name")?;
        let t_airplay = CString::new("_airplay._tcp").unwrap();
        let t_raop = CString::new("_raop._tcp").unwrap();

        unsafe {
            let module = LoadLibraryA(PCSTR(b"dnssd.dll\0".as_ptr()))
                .map_err(|e| format!("LoadLibraryA(dnssd.dll) failed: {e}"))?;
            let reg_p = GetProcAddress(module, PCSTR(b"DNSServiceRegister\0".as_ptr()));
            let dealloc_p = GetProcAddress(module, PCSTR(b"DNSServiceRefDeallocate\0".as_ptr()));
            let sockfd_p = GetProcAddress(module, PCSTR(b"DNSServiceRefSockFD\0".as_ptr()));
            let conn_p = GetProcAddress(module, PCSTR(b"DNSServiceCreateConnection\0".as_ptr()));
            let regrec_p = GetProcAddress(module, PCSTR(b"DNSServiceRegisterRecord\0".as_ptr()));
            let (Some(reg_fn), Some(dealloc_fn)) = (reg_p, dealloc_p) else {
                let _ = FreeLibrary(module);
                return Err("dnssd.dll missing DNSServiceRegister/Deallocate".into());
            };
            let register: FnDnsServiceRegister = std::mem::transmute(reg_fn);
            let dealloc: FnDnsServiceRefDeallocate = std::mem::transmute(dealloc_fn);
            let sock_fd: Option<FnDnsServiceRefSockFd> =
                sockfd_p.map(|p| std::mem::transmute(p));

            // Fast-Connect IPv4-only Proxy Host registration per active physical LAN/Wi-Fi NIC:
            // When `host = NULL` and `ifIndex = 0`, Apple Bonjour advertises the PC's IPv6 AAAA
            // records + Tailscale/WSL/Bluetooth virtual NICs, causing iPhone to spend 2-3 seconds
            // timing out on unreachable IPv6/virtual addresses before falling back to IPv4.
            // Registering a dedicated IPv4-only `A` record on each active physical NIC makes iOS
            // connect on the very first SYN (~5 ms).
            let nics = net_hooks::all_advertise_nics();
            if let (Some(conn_fn), Some(regrec_fn)) = (conn_p, regrec_p) {
                if !nics.is_empty() {
                    let create_conn: FnDnsServiceCreateConnection = std::mem::transmute(conn_fn);
                    let reg_record: FnDnsServiceRegisterRecord = std::mem::transmute(regrec_fn);
                    let mut record_conn: DnsServiceRef = std::ptr::null_mut();
                    if create_conn(&mut record_conn) == 0 && !record_conn.is_null() {
                        let mut service_refs = Vec::new();
                        let mut bound_nics = Vec::new();
                        for &(if_index, ip) in &nics {
                            let host_str = if nics.len() == 1 {
                                format!("{}.local", spec.host_label)
                            } else {
                                format!("{}-{}.local", spec.host_label, if_index)
                            };
                            let Ok(host_c) = CString::new(host_str.as_str()) else {
                                continue;
                            };
                            let octets = ip.octets();
                            let mut rec_ref: DnsRecordRef = std::ptr::null_mut();
                            let er = reg_record(
                                record_conn,
                                &mut rec_ref,
                                K_DNS_SERVICE_FLAGS_UNIQUE,
                                if_index,
                                host_c.as_ptr(),
                                K_DNS_SERVICE_TYPE_A,
                                K_DNS_SERVICE_CLASS_IN,
                                4,
                                octets.as_ptr() as *const c_void,
                                120,
                                noop_record_reply as *const c_void,
                                std::ptr::null_mut(),
                            );
                            if er != 0 {
                                tracing::warn!(if_index, %ip, err = er, "DNSServiceRegisterRecord(A) failed");
                                continue;
                            }
                            let mut airplay_ref: DnsServiceRef = std::ptr::null_mut();
                            let e1 = register(
                                &mut airplay_ref,
                                0,
                                if_index,
                                name_c.as_ptr(),
                                t_airplay.as_ptr(),
                                std::ptr::null(),
                                host_c.as_ptr(),
                                spec.airplay_port.to_be(),
                                spec.airplay_txt.len() as u16,
                                spec.airplay_txt.as_ptr() as *const c_void,
                                std::ptr::null(),
                                std::ptr::null_mut(),
                            );
                            if e1 != 0 {
                                if !airplay_ref.is_null() {
                                    dealloc(airplay_ref);
                                }
                                tracing::warn!(if_index, %ip, err = e1, "DNSServiceRegister(_airplay._tcp, IPv4-proxy) failed");
                                continue;
                            }
                            let mut raop_ref: DnsServiceRef = std::ptr::null_mut();
                            let e2 = register(
                                &mut raop_ref,
                                0,
                                if_index,
                                raop_name_c.as_ptr(),
                                t_raop.as_ptr(),
                                std::ptr::null(),
                                host_c.as_ptr(),
                                spec.raop_port.to_be(),
                                spec.raop_txt.len() as u16,
                                spec.raop_txt.as_ptr() as *const c_void,
                                std::ptr::null(),
                                std::ptr::null_mut(),
                            );
                            if e2 != 0 {
                                dealloc(airplay_ref);
                                if !raop_ref.is_null() {
                                    dealloc(raop_ref);
                                }
                                tracing::warn!(if_index, %ip, err = e2, "DNSServiceRegister(_raop._tcp, IPv4-proxy) failed");
                                continue;
                            }
                            service_refs.push(airplay_ref);
                            service_refs.push(raop_ref);
                            bound_nics.push((if_index, ip));
                        }
                        if !service_refs.is_empty() {
                            tracing::info!(
                                server_name = %spec.service_name,
                                port = spec.raop_port,
                                nics = ?bound_nics,
                                backend = "Apple Bonjour (dnssd.dll IPv4-only fast-connect)",
                                "AirPlay _airplay._tcp & _raop._tcp registered"
                            );
                            return Ok(Self {
                                module,
                                dealloc,
                                sock_fd,
                                record_conn,
                                service_refs,
                            });
                        }
                        dealloc(record_conn);
                    }
                }
            }

            // Classic fallback (interfaceIndex = 0, default host) if no active physical NIC or
            // proxy record registration was rejected.
            let mut airplay_ref: DnsServiceRef = std::ptr::null_mut();
            let e1 = register(
                &mut airplay_ref,
                0,
                0,
                name_c.as_ptr(),
                t_airplay.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                spec.airplay_port.to_be(),
                spec.airplay_txt.len() as u16,
                spec.airplay_txt.as_ptr() as *const c_void,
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
                spec.raop_port.to_be(),
                spec.raop_txt.len() as u16,
                spec.raop_txt.as_ptr() as *const c_void,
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

            tracing::info!(
                server_name = %spec.service_name,
                port = spec.raop_port,
                backend = "Apple Bonjour (dnssd.dll)",
                "AirPlay _airplay._tcp & _raop._tcp registered"
            );
            Ok(Self {
                module,
                dealloc,
                sock_fd,
                record_conn: std::ptr::null_mut(),
                service_refs: vec![airplay_ref, raop_ref],
            })
        }
    }

    /// Checks whether the underlying `mDNSResponder` IPC socket is still open.
    /// Returns `false` immediately if `Bonjour Service` was stopped or restarted.
    fn is_alive(&self) -> bool {
        let Some(get_fd) = self.sock_fd else {
            return true;
        };
        let Some(&first_ref) = self.service_refs.first() else {
            return false;
        };
        unsafe {
            let fd = get_fd(first_ref);
            if fd <= 0 {
                return false;
            }
            use windows::Win32::Networking::WinSock::{
                ioctlsocket, recv, FIONREAD, MSG_PEEK, SOCKET_ERROR,
            };
            let sock = SOCKET(fd as usize);
            let mut avail: u32 = 0;
            if ioctlsocket(sock, FIONREAD, &mut avail) == SOCKET_ERROR {
                return false;
            }
            if avail > 0 {
                let mut probe = [0u8; 1];
                let n = recv(sock, &mut probe, MSG_PEEK);
                if n <= 0 {
                    return false;
                }
            }
            true
        }
    }
}

impl Drop for BonjourReg {
    fn drop(&mut self) {
        unsafe {
            for r in self.service_refs.drain(..) {
                if !r.is_null() {
                    (self.dealloc)(r);
                }
            }
            if !self.record_conn.is_null() {
                (self.dealloc)(self.record_conn);
                self.record_conn = std::ptr::null_mut();
            }
            let _ = FreeLibrary(self.module);
        }
    }
}

// --- Pure-Rust Multi-NIC RFC 6762 / RFC 6763 mDNS Responder (Zero-Bonjour Fallback!) ---

struct MdnsNicLink {
    ip: Ipv4Addr,
    sock: UdpSocket,
    announce_pkt: Vec<u8>,
    goodbye_pkt: Vec<u8>,
    burst_left: u8,
    last_announce: Option<Instant>,
}

impl MdnsNicLink {
    fn open(ip: Ipv4Addr, spec: &MdnsServiceSpec) -> std::io::Result<Self> {
        let _wsa = UdpSocket::bind("0.0.0.0:0")?;
        let udp = unsafe {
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
            net_hooks::disable_udp_connreset(raw);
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
            let udp = UdpSocket::from_raw_socket(raw.0 as _);
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let iface = IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(ip.octets()),
                },
            };
            let _ = setsockopt(
                raw,
                IPPROTO_IP.0,
                IP_MULTICAST_IF,
                Some(std::slice::from_raw_parts(
                    (&iface as *const IN_ADDR).cast::<u8>(),
                    std::mem::size_of::<IN_ADDR>(),
                )),
            );
            let _ = udp.join_multicast_v4(&MDNS_MULTICAST_V4, &ip);
            let _ = udp.set_multicast_ttl_v4(255);
            let _ = udp.set_multicast_loop_v4(false);
            let _ = udp.set_nonblocking(true);
            udp
        };
        Ok(Self {
            ip,
            sock: udp,
            announce_pkt: build_announcement(spec, ip, false),
            goodbye_pkt: build_announcement(spec, ip, true),
            burst_left: 3,
            last_announce: None,
        })
    }

    fn send_multicast(&self, pkt: &[u8]) {
        let _ = self
            .sock
            .send_to(pkt, SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
    }

    fn send_goodbye(&self) {
        self.send_multicast(&self.goodbye_pkt);
    }

    fn announce_if_due(&mut self) {
        let interval = Duration::from_millis(if self.burst_left > 0 { 600 } else { 30_000 });
        if self.last_announce.is_none_or(|t| t.elapsed() >= interval) {
            self.send_multicast(&self.announce_pkt);
            self.last_announce = Some(Instant::now());
            self.burst_left = self.burst_left.saturating_sub(1);
        }
    }
}

struct PureRustMultiNicMdns {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PureRustMultiNicMdns {
    fn start(spec: MdnsServiceSpec) -> Result<Self, String> {
        let initial_ips = net_hooks::all_advertise_ipv4s();
        let mut initial_links = Vec::new();
        for ip in &initial_ips {
            if let Ok(link) = MdnsNicLink::open(*ip, &spec) {
                initial_links.push(link);
            }
        }
        if initial_links.is_empty() && !initial_ips.is_empty() {
            return Err("failed to bind Pure-Rust mDNS UDP 5353 on any active interface".into());
        }
        let advertised: Vec<Ipv4Addr> = initial_links.iter().map(|l| l.ip).collect();
        tracing::info!(
            server_name = %spec.service_name,
            port = spec.raop_port,
            ips = ?advertised,
            backend = "Pure-Rust Multi-NIC mDNS (RFC 6762)",
            "AirPlay _airplay._tcp & _raop._tcp registered without Bonjour Service"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let worker = thread::Builder::new()
            .name("pm-mdns-fallback".into())
            .spawn(move || {
                let mut links = initial_links;
                let mut rx = [0u8; 2048];
                let mut last_nic_scan = Instant::now();

                while !stop_bg.load(Ordering::Acquire) {
                    if last_nic_scan.elapsed() >= Duration::from_secs(2) {
                        last_nic_scan = Instant::now();
                        let cur_ips = net_hooks::all_advertise_ipv4s();
                        // Drop vanished NICs cleanly with RFC 6762 goodbye
                        links.retain(|l| {
                            if cur_ips.contains(&l.ip) {
                                true
                            } else {
                                l.send_goodbye();
                                false
                            }
                        });
                        // Attach any newly connected Wi-Fi / Ethernet / Hotspot NIC
                        for ip in cur_ips {
                            if !links.iter().any(|l| l.ip == ip) {
                                if let Ok(link) = MdnsNicLink::open(ip, &spec) {
                                    tracing::info!(%ip, "Pure-Rust mDNS attached new interface");
                                    links.push(link);
                                }
                            }
                        }
                    }

                    let mut any_rx = false;
                    for link in &mut links {
                        link.announce_if_due();
                        for _ in 0..8 {
                            match link.sock.recv_from(&mut rx) {
                                Ok((n, src)) => {
                                    any_rx = true;
                                    let reply = classify_query(&rx[..n], &spec.host_label, src.port());
                                    if reply.unicast {
                                        let _ = link.sock.send_to(&link.announce_pkt, src);
                                    }
                                    if reply.multicast {
                                        link.send_multicast(&link.announce_pkt);
                                    }
                                }
                                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(_) => break,
                            }
                        }
                    }
                    if !any_rx {
                        thread::sleep(Duration::from_millis(25));
                    }
                }

                // Send 2x RFC 6762 TTL=0 goodbye bursts so iOS Control Center evicts immediately.
                for l in &links {
                    l.send_goodbye();
                }
                thread::sleep(Duration::from_millis(60));
                for l in &links {
                    l.send_goodbye();
                }
            })
            .ok();

        Ok(Self { stop, worker })
    }
}

impl Drop for PureRustMultiNicMdns {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

/// Unified Dual-Engine AirPlay Discovery:
/// 1. Prefers official Apple Bonjour (`dnssd.dll` + `Bonjour Service`) whenever installed & running.
/// 2. Automatically falls back to [`PureRustMultiNicMdns`] (RFC 6762/6763 across all active LAN,
///    Wi-Fi & Mobile Hotspot NICs with `QU` unicast + `QM` multicast responses) when Bonjour is
///    missing, stopped, or disabled (e.g., Portable ZIP on a fresh Windows PC).
enum AirPlayDiscovery {
    Bonjour(BonjourReg),
    PureRustMdns(PureRustMultiNicMdns),
}

impl AirPlayDiscovery {
    fn register_auto(
        server_name: &str,
        mac_colon: &str,
        raop_prefix: &str,
        port: u16,
    ) -> Result<Self, String> {
        let spec = build_service_spec(server_name, mac_colon, raop_prefix, port);
        let force_mdns = std::env::var("PROMIRROR_FORCE_MDNS").as_deref() == Ok("1");
        if force_mdns {
            return PureRustMultiNicMdns::start(spec).map(Self::PureRustMdns);
        }
        match BonjourReg::register(&spec) {
            Ok(b) => Ok(Self::Bonjour(b)),
            Err(bonjour_err) => {
                tracing::warn!(
                    error = %bonjour_err,
                    "Apple Bonjour Service unavailable; activating Pure-Rust Multi-NIC mDNS responder"
                );
                PureRustMultiNicMdns::start(spec)
                    .map(Self::PureRustMdns)
                    .map_err(|mdns_err| {
                        format!("Bonjour failed ({bonjour_err}) & Pure-Rust mDNS failed ({mdns_err})")
                    })
            }
        }
    }

    fn is_bonjour(&self) -> bool {
        matches!(self, Self::Bonjour(_))
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Bonjour(b) => b.is_alive(),
            Self::PureRustMdns(m) => m.worker.as_ref().is_some_and(|h| !h.is_finished()),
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
    // Taking another address's key is a last resort: with two phones connecting together it
    // would decrypt one phone's picture with the other's key.
    let fallback_at = Instant::now() + timeout / 2;
    let mut guard = st.pending_keys.lock().ok()?;
    loop {
        if let Some(k) = guard.remove(&peer_ip) {
            if k.created.elapsed() < Duration::from_secs(30) {
                if let Ok(mut lat) = st.latest_key.lock() {
                    lat.take_if(|(ip, _)| *ip == peer_ip);
                }
                return Some(k);
            }
        }
        let now = Instant::now();
        if now >= fallback_at {
            // The phone's address can differ between connections (NAT, dual stack).
            if let Ok(mut lat) = st.latest_key.lock() {
                if let Some((ip, k)) =
                    lat.take_if(|(_, k)| k.created.elapsed() < Duration::from_secs(3))
                {
                    guard.remove(&ip);
                    return Some(k);
                }
            }
        }
        if now >= deadline {
            return None;
        }
        let until = if now < fallback_at { fallback_at } else { deadline };
        let (g, _) = st.key_cv.wait_timeout(guard, until - now).ok()?;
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
    replace_sessions_for_ip(peer_ip);
    let session_id = st.next_session_id.fetch_add(1, Ordering::Relaxed);
    let stream_id = media_hooks::alloc_stream_id();
    let session_stop = Arc::new(AtomicU8::new(0));
    let last_packet = Arc::new(AtomicI64::new(qpc_now()));
    let follows_broken = st.broken.lock().is_ok_and(|mut broken| {
        broken.retain(|_, at| at.elapsed() < STALE_CLOSE);
        broken.contains_key(&peer_ip)
    });

    if let Ok(dup) = stream.try_clone() {
        if let Ok(mut map) = st.active_sessions.lock() {
            map.insert(
                session_id,
                ActiveMirrorSession {
                    ip: peer_ip,
                    stop: session_stop.clone(),
                    stream: dup,
                    started: Instant::now(),
                    last_packet: last_packet.clone(),
                    follows_broken,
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
        r#"{{"ev":"airplay_connect","id":{},"type":1,"status":2,"connected":true,"addr":"{}","name":"{}"}}"#,
        session_id,
        peer_ip,
        json_escape(&dev_name)
    ));
    emit_event(&format!(
        r#"{{"ev":"stream_open","stream_id":{stream_id},"via":"airplay","id":{session_id}}}"#
    ));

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
    // A connection that breaks is worth waiting for; one the phone closed properly is not.
    let mut lost = false;

    while !global_stop.load(Ordering::Relaxed) && session_stop.load(Ordering::Relaxed) == 0 {
        if let Err(e) = stream.read_exact(&mut hdr_buf) {
            tracing::info!(session_id, %e, "AirPlay mirror TCP header EOF/closed");
            lost = e.kind() != std::io::ErrorKind::UnexpectedEof;
            break;
        }
        let capture_qpc = qpc_now();
        last_packet.store(capture_qpc, Ordering::Relaxed);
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
                lost = true;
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
            // 2 = Heartbeat, 5 = StreamingReport. A phone that is asleep sends neither, so their
            // absence proves nothing; TCP keep-alive is what detects a phone that is gone.
            2 | 5 => {}
            other => {
                tracing::trace!(session_id, payload_type = other, payload_size, "ignored mirror packet");
            }
        }
    }

    let reason = match session_stop.load(Ordering::SeqCst) {
        stop::CLOSED => "closed",
        stop::REPLACED => "replaced",
        stop::ENDED => "ended",
        stop::LOST => "lost",
        _ if lost => "lost",
        _ => "ended",
    };
    if reason != "ended" {
        if let Ok(mut broken) = st.broken.lock() {
            broken.insert(peer_ip, Instant::now());
        }
    }
    media_hooks::push_video_reset(stream_id);
    emit_stream_close(stream_id);
    emit_event(&format!(
        r#"{{"ev":"airplay_connect","id":{},"type":1,"status":3,"connected":false,"reason":"{}","addr":"{}","name":"{}"}}"#,
        session_id,
        reason,
        peer_ip,
        json_escape(&dev_name)
    ));
    // Last, because the same phone's next session waits for this before it reports itself.
    if let Ok(mut map) = st.active_sessions.lock() {
        map.remove(&session_id);
    }
    tracing::info!(session_id, stream_id, reason, "Pure-Rust AirPlay mirror video session ended");
}

// --- Public `DirectShairplayHost` controller ---

pub struct DirectShairplayHost {
    h_shairplay: HMODULE,
    raop: *mut c_void,
    fn_raop_stop: FnRaopStop,
    fn_raop_destroy: FnRaopDestroy,
    bonjour: Option<AirPlayDiscovery>,
    advertising: Advertising,
    stop_flag: Arc<AtomicBool>,
    mirror_thread: Option<JoinHandle<()>>,
    event_thread: Option<JoinHandle<()>>,
}

/// What Bonjour was told, kept so it can be told again when the network changes.
struct Advertising {
    server_name: String,
    mac_colon: String,
    raop_prefix: String,
    port: u16,
    /// Addresses the current registration was made with; empty means it must be renewed.
    ips: Vec<Ipv4Addr>,
    /// A different set seen once. It must be seen twice before acting on it.
    changed_ips: Vec<Ipv4Addr>,
    last_check: Instant,
}

const NETWORK_CHECK_EVERY: Duration = Duration::from_secs(2);
/// The main loop never pauses this long on its own, so the PC must have been asleep.
const SLEEP_GAP: Duration = Duration::from_secs(15);

fn lan_ips() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = net_hooks::active_lan_ipv4s_and_macs()
        .into_iter()
        .map(|(ip, _)| ip)
        .collect();
    ips.sort_unstable();
    ips.dedup();
    ips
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
        external_mirror_port: Option<u16>,
    ) -> Result<Self, String> {
        let dll_path = native_dir.join("libshairplay-1.dll");
        if !dll_path.is_file() {
            return Err(format!("{} not found", dll_path.display()));
        }

        let (hwaddr, mac_colon) = select_hwaddr(server_name);
        MAC_CSTR.store(CString::new(mac_colon.as_str()).unwrap().into_raw(), Ordering::Release);

        // 1. Bind Mirroring Video TCP Server (unless 64-bit ProMirror.exe owns it for Zero-SHM!)
        //    & Event TCP Server (port 36001+)
        let st = shared_state();
        let (mirror_listener, mirror_port) = if let Some(ext_port) = external_mirror_port {
            st.external_mirror.store(true, Ordering::Release);
            (None, ext_port)
        } else {
            st.external_mirror.store(false, Ordering::Release);
            let (l, p) =
                bind_first_free(36000, 64).map_err(|e| format!("bind mirror port failed: {e}"))?;
            let _ = l.set_nonblocking(true);
            (Some(l), p)
        };
        let (event_listener, event_port) = bind_first_free(mirror_port.saturating_add(1), 64)
            .map_err(|e| format!("bind event port failed: {e}"))?;
        let _ = event_listener.set_nonblocking(true);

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
        let hooked = unsafe { net_hooks::install_shairplay_hooks(h_shairplay, note_contact) };
        let dequeue_hooked = unsafe {
            let orig_ptr =
                (h_shairplay.0 as usize + crate::iat_hook::RVA_SHAIRPLAY_FUNC_DEQUEUE) as *const c_void;
            let orig_fn: FnRaopBufferDequeue = std::mem::transmute(orig_ptr);
            let _ = ORIG_RAOP_BUFFER_DEQUEUE.set(orig_fn);
            crate::iat_hook::patch_rel32_call_if_matches(
                h_shairplay,
                crate::iat_hook::RVA_SHAIRPLAY_CALL_DEQUEUE,
                &crate::iat_hook::BYTES_SHAIRPLAY_CALL_DEQUEUE,
                hooked_raop_buffer_dequeue as *const c_void,
                "libshairplay!raop_buffer_dequeue",
            )
        };
        tracing::info!(
            hooked,
            dequeue_hooked,
            "direct libshairplay-1.dll audio & WS2_32 hooks installed"
        );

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
            audio_flush: Some(cb_audio_flush),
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

        // 3. Register AirPlay `_airplay._tcp` & `_raop._tcp` (Apple Bonjour preferred, automatic
        //    Pure-Rust Multi-NIC RFC 6762 mDNS fallback if Bonjour Service is absent or stopped!)
        let bonjour = match AirPlayDiscovery::register_auto(
            server_name,
            &mac_colon,
            raop_prefix,
            raop_port,
        ) {
            Ok(b) => Some(b),
            Err(e) => {
                tracing::error!(%e, "AirPlay discovery registration failed");
                unsafe {
                    fn_raop_stop(raop);
                    fn_raop_destroy(raop);
                }
                return Err(e);
            }
        };

        // 4. Spawn Pure-Rust TCP accept loops for Mirroring Video (only when not external) & Event (`event_port`)
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_m = stop_flag.clone();
        let mirror_thread = mirror_listener.and_then(|listener| {
            thread::Builder::new()
                .name("airplay-mirror-accept".into())
                .spawn(move || {
                    while !stop_m.load(Ordering::Relaxed) {
                        match listener.accept() {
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
                .ok()
        });

        let stop_e = stop_flag.clone();
        let event_thread = thread::Builder::new()
            .name("airplay-event-accept".into())
            .spawn(move || {
                while !stop_e.load(Ordering::Relaxed) {
                    match event_listener.accept() {
                        Ok((mut stream, peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                            // Keep-alive ends the connection of a phone that vanished.
                            unsafe {
                                net_hooks::tune_airplay_socket(
                                    SOCKET(stream.as_raw_socket() as usize),
                                    true,
                                );
                            }
                            if let (SocketAddr::V4(v4), Ok(dup)) = (peer, stream.try_clone()) {
                                if let Ok(mut map) = shared_state().event_channels.lock() {
                                    if let Some((_, old)) = map.insert(*v4.ip(), (v4.port(), dup)) {
                                        let _ = old.shutdown(Shutdown::Both);
                                    }
                                }
                            }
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
                                    if let (SocketAddr::V4(v4), Ok(mut map)) =
                                        (peer, shared_state().event_channels.lock())
                                    {
                                        if map.get(v4.ip()).is_some_and(|(port, _)| *port == v4.port()) {
                                            map.remove(v4.ip());
                                        }
                                    }
                                });
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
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
            advertising: Advertising {
                server_name: server_name.to_owned(),
                mac_colon,
                raop_prefix: raop_prefix.to_owned(),
                port: raop_port,
                ips: lan_ips(),
                changed_ips: Vec::new(),
                last_check: Instant::now(),
            },
            stop_flag,
            mirror_thread,
            event_thread,
        })
    }

    pub fn disconnect(&self, target_id: Option<u64>) {
        if let Ok(map) = shared_state().active_sessions.lock() {
            for (id, sess) in map.iter() {
                if target_id.is_none() || target_id == Some(*id) {
                    sess.close(stop::CLOSED);
                }
            }
        }
    }

    /// Address of the phone behind a session id (works for both bridge-owned and 64-bit external sessions).
    pub fn session_ip(&self, id: u64) -> Option<Ipv4Addr> {
        let st = shared_state();
        if let Some(ip) = st.active_sessions.lock().ok().and_then(|m| m.get(&id).map(|s| s.ip)) {
            return Some(ip);
        }
        st.external_sessions.lock().ok().and_then(|m| m.get(&id).copied())
    }

    /// Asks the phone behind `session_id` to send a complete picture.
    pub fn request_keyframe(&self, session_id: u64) {
        let Some(ip) = self.session_ip(session_id) else {
            return;
        };
        let st = shared_state();
        let Ok(mut channels) = st.event_channels.lock() else {
            return;
        };
        let request = force_keyframe_request(st.next_cseq.fetch_add(1, Ordering::Relaxed));
        let result = channels.get_mut(&ip).map(|(_, c)| c.write_all(&request));
        match result {
            Some(Ok(())) => tracing::info!(session_id, %ip, "keyframe requested"),
            Some(Err(e)) => {
                channels.remove(&ip);
                tracing::warn!(session_id, %ip, %e, "keyframe request not sent");
            }
            None => tracing::warn!(session_id, %ip, "no event channel for keyframe request"),
        }
    }

    /// Call regularly. Monitors Bonjour Service health, heals automatically if Bonjour stops
    /// (failing over to Pure-Rust Multi-NIC mDNS), and re-announces after network changes or sleep.
    pub fn maintain(&mut self) {
        let adv = &mut self.advertising;
        let gap = adv.last_check.elapsed();
        if gap < NETWORK_CHECK_EVERY {
            return;
        }
        adv.last_check = Instant::now();
        if gap > SLEEP_GAP {
            tracing::info!(?gap, "resumed from sleep");
            adv.ips.clear();
        }

        // Self-healing health check: if Apple Bonjour Service stopped/crashed mid-session,
        // immediately fail over to Pure-Rust Multi-NIC mDNS so AirPlay stays online!
        let dead = self.bonjour.as_ref().is_none_or(|d| !d.is_alive());
        if dead {
            tracing::warn!("AirPlay discovery backend went offline; healing automatically");
            self.bonjour = None;
            if let Ok(d) = AirPlayDiscovery::register_auto(
                &adv.server_name,
                &adv.mac_colon,
                &adv.raop_prefix,
                adv.port,
            ) {
                self.bonjour = Some(d);
            }
            adv.ips = lan_ips();
            adv.changed_ips.clear();
            return;
        }

        let now = lan_ips();
        if now.is_empty() || now == adv.ips {
            adv.changed_ips.clear();
            return;
        }
        if now != adv.changed_ips {
            adv.changed_ips = now;
            return;
        }
        tracing::info!(?now, before = ?adv.ips, "network changed; announcing AirPlay again");
        if self.bonjour.as_ref().is_some_and(AirPlayDiscovery::is_bonjour) {
            self.bonjour = None;
            match AirPlayDiscovery::register_auto(
                &adv.server_name,
                &adv.mac_colon,
                &adv.raop_prefix,
                adv.port,
            ) {
                Ok(b) => {
                    self.bonjour = Some(b);
                    adv.ips = now;
                    adv.changed_ips.clear();
                }
                Err(e) => {
                    tracing::warn!(%e, "announcing AirPlay failed; retrying");
                    adv.ips.clear();
                }
            }
        } else {
            // PureRustMultiNicMdns already tracks NIC changes internally; just sync snapshot.
            adv.ips = now;
            adv.changed_ips.clear();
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
