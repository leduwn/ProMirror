//! Zero-SHM 64-bit Pure-Rust AirPlay Mirroring Video TCP receiver hosted directly inside
//! `ProMirror.exe`.
//!
//! The lightweight 32-bit `promirror-bridge-x86.exe` handles only RTSP control + FairPlay
//! handshake + RAOP audio and forwards the derived 16-byte AES-128-CTR `(key, iv)` via
//! `BridgeEvent::MirrorKey`. This module accepts the iPhone's mirroring TCP stream (port 36000+)
//! directly inside the 64-bit process, decrypts in-place using 64-bit hardware AES-NI, converts
//! AVCC/avcC to zero-reorder Annex-B, and feeds [`DirectDecodeSpawner`] (D3D11VA / NVDEC) with
//! zero Shared-Memory copy and zero cross-process wakeup latency.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::io::Read;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_airplay::crypto::MirrorVideoCipher;
use promirror_core::placement::{control_closed, EndReason};
use promirror_ipc::protocol::{
    KIND_H264_AU, KIND_H264_EXTRADATA, KIND_STREAM_RESET, PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME,
};
use promirror_ipc::ring::{qpc_freq, qpc_now};
use promirror_ipc::sps::{avcc_extradata_to_annexb, avcc_packet_to_annexb};
use promirror_media::scheduling::MmcssGuard;
use windows::Win32::Networking::WinSock::{
    setsockopt, WSAGetLastError, WSASetLastError, IPPROTO_TCP, SOCKET, SOL_SOCKET, SO_KEEPALIVE,
    SO_RCVBUF, TCP_NODELAY,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use winit::event_loop::EventLoopProxy;

use crate::bridge_client::BridgeEvent;
use crate::decode_pool::{DirectDecodeSpawner, DirectVideoStream};
use crate::frames::AppWakeEvent;

const MIRROR_HEADER_SIZE: usize = 128;
const MAX_MIRROR_PAYLOAD: usize = 16 * 1024 * 1024;
const AIRPLAY_SO_RCVBUF_BYTES: i32 = 4 * 1024 * 1024;
const SIO_KEEPALIVE_VALS: u32 = 0x9800_0004;
const STALE_CLOSE: Duration = Duration::from_secs(30);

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

#[repr(C)]
struct TcpKeepalive {
    onoff: u32,
    keepalivetime_ms: u32,
    keepaliveinterval_ms: u32,
}

unsafe fn tune_mirror_socket(s: SOCKET) {
    let saved = WSAGetLastError();
    let rcv_buf = AIRPLAY_SO_RCVBUF_BYTES.to_ne_bytes();
    let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv_buf));
    let nodelay = 1i32.to_ne_bytes();
    let _ = setsockopt(s, IPPROTO_TCP.0, TCP_NODELAY, Some(&nodelay));
    let keepalive = 1i32.to_ne_bytes();
    let _ = setsockopt(s, SOL_SOCKET, SO_KEEPALIVE, Some(&keepalive));
    // Relaxed keepalive (15s idle + 2s probe) survives momentary Wi-Fi congestion and static
    // iPhone screens without prematurely triggering WSAETIMEDOUT (10060).
    // Deliberately keep Windows default TCPAckFrequency (=2) instead of 1: on 40-65 Mbps 2K
    // AirPlay streams, ACKing every single segment floods half-duplex 5 GHz Wi-Fi with ~4,000
    // tiny uplink ACK frames/sec, causing Wi-Fi collisions, 400 ms spikes, and link drops.
    let mut ka = TcpKeepalive {
        onoff: 1,
        keepalivetime_ms: 15_000,
        keepaliveinterval_ms: 2_000,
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
    WSASetLastError(saved.0);
}

mod stop_code {
    pub const CLOSED: u8 = 1;
    pub const REPLACED: u8 = 2;
    pub const ENDED: u8 = 3;
    pub const LOST: u8 = 4;
}

#[derive(Clone)]
struct PendingMirrorKey {
    key: [u8; 16],
    iv: [u8; 16],
    name: String,
    model: String,
    os_ver: String,
    created: Instant,
}

struct ActiveSession {
    ip: Ipv4Addr,
    stop: Arc<AtomicU8>,
    stream: TcpStream,
    started: Instant,
    last_packet: Arc<AtomicI64>,
    follows_broken: bool,
}

impl ActiveSession {
    fn close(&self, reason: u8) {
        let _ = self
            .stop
            .compare_exchange(0, reason, Ordering::SeqCst, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

struct SharedMirrorState {
    next_session_id: AtomicU64,
    next_stream_id: AtomicU32,
    pending_keys: Mutex<HashMap<Ipv4Addr, PendingMirrorKey>>,
    latest_key: Mutex<Option<(Ipv4Addr, PendingMirrorKey)>>,
    key_cv: Condvar,
    active_sessions: Mutex<HashMap<u64, ActiveSession>>,
    broken: Mutex<HashMap<Ipv4Addr, Instant>>,
}

impl SharedMirrorState {
    fn new(id_base: u32) -> Self {
        Self {
            next_session_id: AtomicU64::new(id_base as u64 + 1001),
            next_stream_id: AtomicU32::new(id_base + 1),
            pending_keys: Mutex::new(HashMap::new()),
            latest_key: Mutex::new(None),
            key_cv: Condvar::new(),
            active_sessions: Mutex::new(HashMap::new()),
            broken: Mutex::new(HashMap::new()),
        }
    }
}

pub struct AirPlayMirrorHost {
    port: u16,
    state: Arc<SharedMirrorState>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    pub events: mpsc::Receiver<BridgeEvent>,
}

fn bind_first_free(start_port: u16, max_tries: u16) -> std::io::Result<(TcpListener, u16)> {
    let mut last_err = None;
    for offset in 0..max_tries {
        let p = start_port.saturating_add(offset);
        match TcpListener::bind(("0.0.0.0", p)) {
            Ok(l) => return Ok((l, p)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free AirPlay mirror port")
    }))
}

pub fn decode_hex_16(hex: &str) -> Option<[u8; 16]> {
    let b = hex.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = (b[i * 2] as char).to_digit(16)? as u8;
        let lo = (b[i * 2 + 1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

impl AirPlayMirrorHost {
    pub fn start(
        id_base: u32,
        spawner: DirectDecodeSpawner,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Result<Self, String> {
        let (listener, port) = bind_first_free(36000, 64)
            .map_err(|e| format!("Failed to bind 64-bit AirPlay mirror port: {e}"))?;
        let _ = listener.set_nonblocking(true);

        let state = Arc::new(SharedMirrorState::new(id_base));
        let stop = Arc::new(AtomicBool::new(false));
        let (ev_tx, ev_rx) = mpsc::channel();

        let st_bg = state.clone();
        let stop_bg = stop.clone();
        let accept_thread = thread::Builder::new()
            .name("pm-airplay-video-accept".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let st_c = st_bg.clone();
                            let stop_c = stop_bg.clone();
                            let sp_c = spawner.clone();
                            let tx_c = ev_tx.clone();
                            let px_c = proxy.clone();
                            let _ = thread::Builder::new()
                                .name(format!("pm-airplay-rx-{peer}"))
                                .spawn(move || {
                                    run_client_session(stream, peer, st_c, stop_c, sp_c, tx_c, px_c)
                                });
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            })
            .ok();

        tracing::info!(
            port,
            "AirPlayMirrorHost listening in 64-bit ProMirror.exe (Zero-SHM video + AES-NI)"
        );

        Ok(Self {
            port,
            state,
            stop,
            accept_thread,
            events: ev_rx,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn set_id_base(&self, base: u32) {
        self.state
            .next_session_id
            .store(base as u64 + 1001, Ordering::Relaxed);
        self.state.next_stream_id.store(base + 1, Ordering::Relaxed);
    }

    pub fn on_mirror_key(
        &self,
        ip: Ipv4Addr,
        key: [u8; 16],
        iv: [u8; 16],
        name: String,
        model: String,
        os_ver: String,
    ) {
        let entry = PendingMirrorKey {
            key,
            iv,
            name,
            model,
            os_ver,
            created: Instant::now(),
        };
        if let Ok(mut map) = self.state.pending_keys.lock() {
            map.insert(ip, entry.clone());
        }
        if let Ok(mut lat) = self.state.latest_key.lock() {
            *lat = Some((ip, entry));
        }
        self.state.key_cv.notify_all();
    }

    pub fn on_mirror_stop(&self, ip: Ipv4Addr) -> bool {
        if ip.is_unspecified() {
            return false;
        }
        let Ok(map) = self.state.active_sessions.lock() else {
            return false;
        };
        let mut matched = false;
        for (session_id, sess) in map.iter().filter(|(_, s)| s.ip == ip) {
            matched = true;
            let age_ms = sess.started.elapsed().as_millis() as u64;
            let silent = qpc_now() - sess.last_packet.load(Ordering::Relaxed);
            let silent_ms = (silent.max(0) as i128 * 1000 / qpc_freq() as i128) as u64;
            let meaning = control_closed(age_ms, silent_ms, sess.follows_broken);
            tracing::info!(session_id, %ip, age_ms, silent_ms, ?meaning, "64-bit mirror /stop2");
            match meaning {
                Some(EndReason::Lost) => sess.close(stop_code::LOST),
                Some(_) => sess.close(stop_code::ENDED),
                None => {}
            }
        }
        matched
    }

    pub fn disconnect(&self, target_id: Option<u64>) {
        if let Ok(map) = self.state.active_sessions.lock() {
            for (id, sess) in map.iter() {
                if target_id.is_none() || target_id == Some(*id) {
                    sess.close(stop_code::CLOSED);
                }
            }
        }
    }
}

impl Drop for AirPlayMirrorHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.disconnect(None);
        self.state.key_cv.notify_all();
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
    }
}

fn wait_for_key(
    st: &SharedMirrorState,
    peer_ip: Ipv4Addr,
    timeout: Duration,
) -> Option<PendingMirrorKey> {
    let deadline = Instant::now() + timeout;
    let mut guard = st.pending_keys.lock().ok()?;
    loop {
        if let Some(k) = guard.remove(&peer_ip) {
            if k.created.elapsed() < Duration::from_secs(30) {
                return Some(k);
            }
        }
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

enum HeaderRead {
    Ok,
    /// Peer closed the TCP stream cleanly (FIN) on a packet boundary — iPhone stopped mirroring.
    CleanEof,
    /// Socket error or mid-header truncation — network drop or broken peer.
    Lost(std::io::Error),
}

fn read_mirror_header(reader: &mut impl Read, buf: &mut [u8; MIRROR_HEADER_SIZE]) -> HeaderRead {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return HeaderRead::CleanEof;
                }
                return HeaderRead::Lost(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!("truncated mirror header ({filled}/{} bytes)", buf.len()),
                ));
            }
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return HeaderRead::Lost(e),
        }
    }
    HeaderRead::Ok
}

fn classify_session_end(code: u8, lost: bool) -> EndReason {
    match code {
        stop_code::CLOSED => EndReason::Closed,
        stop_code::REPLACED => EndReason::Replaced,
        stop_code::ENDED => EndReason::Ended,
        stop_code::LOST => EndReason::Lost,
        _ if lost => EndReason::Lost,
        _ => EndReason::Ended,
    }
}

fn send_ev(tx: &mpsc::Sender<BridgeEvent>, proxy: &EventLoopProxy<AppWakeEvent>, ev: BridgeEvent) {
    if tx.send(ev).is_ok() {
        let _ = proxy.send_event(AppWakeEvent::Bridge);
    }
}

fn run_client_session(
    mut stream: TcpStream,
    peer: SocketAddr,
    st: Arc<SharedMirrorState>,
    global_stop: Arc<AtomicBool>,
    spawner: DirectDecodeSpawner,
    ev_tx: mpsc::Sender<BridgeEvent>,
    proxy: EventLoopProxy<AppWakeEvent>,
) {
    let peer_ip = match peer {
        SocketAddr::V4(v4) => *v4.ip(),
        SocketAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
    };

    let _mmcss = MmcssGuard::enter("Games");
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        tune_mirror_socket(SOCKET(stream.as_raw_socket() as usize));
    }

    let Some(key_info) = wait_for_key(&st, peer_ip, Duration::from_millis(1500)) else {
        tracing::warn!(%peer, "64-bit mirror TCP connected without FairPlay key within 1.5s");
        return;
    };

    let session_id = st.next_session_id.fetch_add(1, Ordering::Relaxed);
    let stream_id = st.next_stream_id.fetch_add(1, Ordering::Relaxed);
    let session_stop = Arc::new(AtomicU8::new(0));
    let last_packet = Arc::new(AtomicI64::new(qpc_now()));

    let follows_broken = st
        .broken
        .lock()
        .ok()
        .and_then(|mut b| b.remove(&peer_ip))
        .is_some_and(|at| at.elapsed() < STALE_CLOSE);

    // Replace any existing active session from the same phone cleanly.
    if let Ok(mut map) = st.active_sessions.lock() {
        for sess in map.values().filter(|s| s.ip == peer_ip && !peer_ip.is_unspecified()) {
            sess.close(stop_code::REPLACED);
        }
        if let Ok(dup) = stream.try_clone() {
            map.insert(
                session_id,
                ActiveSession {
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

    let Some(mut video_stream): Option<DirectVideoStream> = spawner.open_stream(stream_id, false)
    else {
        tracing::error!(session_id, stream_id, "failed to open DirectVideoStream");
        if let Ok(mut map) = st.active_sessions.lock() {
            map.remove(&session_id);
        }
        return;
    };

    let dev_name = if key_info.name.is_empty() {
        format!("iPhone ({peer_ip})")
    } else {
        key_info.name.clone()
    };
    let is_ipad = i32::from(key_info.model.to_ascii_lowercase().contains("ipad"));

    // Inform bridge so `request_keyframe` and `audio_focus` resolve this session_id -> peer_ip.
    send_ev(
        &ev_tx,
        &proxy,
        BridgeEvent::ExtSessionBind {
            id: session_id,
            ip: peer_ip.to_string(),
        },
    );
    send_ev(
        &ev_tx,
        &proxy,
        BridgeEvent::AirplayConnect {
            id: session_id,
            connected: true,
            connect_type: 1,
            name: dev_name.clone(),
            addr: Some(peer_ip.to_string()),
            reason: EndReason::Ended,
        },
    );
    send_ev(
        &ev_tx,
        &proxy,
        BridgeEvent::StreamOpen {
            stream_id,
            via_usb: false,
            session: Some(session_id),
        },
    );

    tracing::info!(
        session_id,
        stream_id,
        %peer_ip,
        name = %dev_name,
        model = %key_info.model,
        os = %key_info.os_ver,
        "64-bit Zero-SHM AirPlay mirror video session started"
    );

    let mut cipher = MirrorVideoCipher::from_raw_key_iv(key_info.key, key_info.iv);
    let mut hdr_buf = [0u8; MIRROR_HEADER_SIZE];
    let mut payload_buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut annexb_scratch: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut sps_pps_annexb: Vec<u8> = Vec::new();
    let mut need_sps_pps = true;
    let mut discontinuity = false;
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut logged_first = false;
    // A connection that breaks is worth waiting for; a clean TCP FIN from the phone is not.
    let mut lost = false;

    while !global_stop.load(Ordering::Relaxed) && session_stop.load(Ordering::Relaxed) == 0 {
        match read_mirror_header(&mut stream, &mut hdr_buf) {
            HeaderRead::Ok => {}
            HeaderRead::CleanEof => {
                tracing::info!(session_id, "64-bit AirPlay mirror TCP closed cleanly by peer (FIN)");
                break;
            }
            HeaderRead::Lost(e) => {
                tracing::info!(session_id, %e, "64-bit AirPlay mirror TCP header error/lost");
                lost = true;
                break;
            }
        }
        let payload_size =
            u32::from_le_bytes([hdr_buf[0], hdr_buf[1], hdr_buf[2], hdr_buf[3]]) as usize;
        let payload_type = u16::from_le_bytes([hdr_buf[4], hdr_buf[5]]);
        let ntp = u64::from_le_bytes([
            hdr_buf[8], hdr_buf[9], hdr_buf[10], hdr_buf[11], hdr_buf[12], hdr_buf[13], hdr_buf[14],
            hdr_buf[15],
        ]);
        let pts_us = (((ntp >> 32).wrapping_mul(1_000_000))
            .wrapping_add(((ntp & 0xFFFF_FFFF).wrapping_mul(1_000_000)) >> 32))
            as i64;

        if payload_size > MAX_MIRROR_PAYLOAD {
            tracing::warn!(session_id, payload_size, payload_type, "invalid mirror payload size");
            lost = true;
            break;
        }
        payload_buf.resize(payload_size, 0);
        if payload_size > 0 {
            if let Err(e) = stream.read_exact(&mut payload_buf) {
                tracing::info!(session_id, %e, "64-bit AirPlay mirror TCP payload EOF/closed");
                lost = true;
                break;
            }
        }
        // Stamp capture_qpc AFTER the full TCP payload has arrived so `c2d_ms` measures local
        // decrypt + decode latency while Wi-Fi TCP stalls are accurately reported in `net_max`.
        let capture_qpc = qpc_now();
        last_packet.store(capture_qpc, Ordering::Relaxed);

        match payload_type {
            // 1 = Unencrypted AVCDecoderConfigurationRecord (SPS+PPS)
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
                            video_stream.push_packet(KIND_STREAM_RESET, 0, capture_qpc, Vec::new());
                        }
                        video_stream.push_packet(KIND_H264_EXTRADATA, 0, capture_qpc, annexb);
                        send_ev(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::AirplayWindow {
                                id: session_id,
                                w: width,
                                h: height,
                                ipad: is_ipad,
                                model: key_info.model.clone(),
                            },
                        );
                        tracing::info!(
                            session_id,
                            stream_id,
                            width,
                            height,
                            "64-bit AirPlay avcC SPS/PPS applied (zero-reorder)"
                        );
                    }
                }
            }
            // 0 or 0x1000 (4096) = Encrypted AVCC video frame (continuous AES-128-CTR stream)
            0 | 0x1000 => {
                if payload_size == 0 {
                    continue;
                }
                cipher.decrypt_in_place(&mut payload_buf);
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
                need_sps_pps = false;

                let pkt_bytes = if need_prefix {
                    let mut out = Vec::with_capacity(sps_pps_annexb.len() + annexb_scratch.len());
                    out.extend_from_slice(&sps_pps_annexb);
                    out.extend_from_slice(&annexb_scratch);
                    out
                } else {
                    annexb_scratch.clone()
                };

                if !logged_first {
                    logged_first = true;
                    tracing::info!(
                        session_id,
                        stream_id,
                        width,
                        height,
                        len = pkt_bytes.len(),
                        is_idr,
                        "first 64-bit Zero-SHM AirPlay H.264 frame sent directly to D3D11VA"
                    );
                }

                video_stream.push_packet_with_pts(KIND_H264_AU, flags, capture_qpc, pts_us, pkt_bytes);
                if is_idr {
                    discontinuity = false;
                }
            }
            2 | 5 => {}
            _ => {}
        }
    }

    if let Ok(mut map) = st.active_sessions.lock() {
        map.remove(&session_id);
    }

    let code = session_stop.load(Ordering::Acquire);
    let reason = classify_session_end(code, lost);
    if reason == EndReason::Lost && !peer_ip.is_unspecified() {
        if let Ok(mut b) = st.broken.lock() {
            b.insert(peer_ip, Instant::now());
        }
    }

    drop(video_stream);
    send_ev(&ev_tx, &proxy, BridgeEvent::ExtSessionUnbind { id: session_id });
    send_ev(&ev_tx, &proxy, BridgeEvent::StreamClose { stream_id });
    send_ev(
        &ev_tx,
        &proxy,
        BridgeEvent::AirplayConnect {
            id: session_id,
            connected: false,
            connect_type: 1,
            name: dev_name,
            addr: Some(peer_ip.to_string()),
            reason,
        },
    );
    tracing::info!(session_id, stream_id, ?reason, "64-bit Zero-SHM AirPlay mirror session ended");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_valid_32_hex_keys_and_rejects_bad_lengths() {
        let key = decode_hex_16("00112233445566778899aabbccddeeff").unwrap();
        assert_eq!(
            key,
            [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc,
                0xdd, 0xee, 0xff
            ]
        );
        assert!(decode_hex_16("1234").is_none());
        assert!(decode_hex_16("zz112233445566778899aabbccddeeff").is_none());
    }

    #[test]
    fn clean_tcp_fin_at_header_boundary_ends_without_waiting() {
        let mut hdr = [0u8; MIRROR_HEADER_SIZE];
        let mut empty: &[u8] = &[];
        assert!(matches!(read_mirror_header(&mut empty, &mut hdr), HeaderRead::CleanEof));
        let reason = classify_session_end(0, false);
        assert_eq!(reason, EndReason::Ended);
        assert_eq!(promirror_core::placement::wait_for_return_ms(reason, false), 0);
    }

    #[test]
    fn truncated_header_or_socket_error_marks_session_lost() {
        let mut hdr = [0u8; MIRROR_HEADER_SIZE];
        let mut partial: &[u8] = &[1u8; 24];
        assert!(matches!(read_mirror_header(&mut partial, &mut hdr), HeaderRead::Lost(_)));
        let reason = classify_session_end(0, true);
        assert_eq!(reason, EndReason::Lost);
        assert!(promirror_core::placement::wait_for_return_ms(reason, false) > 0);
    }

    #[test]
    fn explicit_stop_codes_override_socket_state() {
        assert_eq!(classify_session_end(stop_code::ENDED, true), EndReason::Ended);
        assert_eq!(classify_session_end(stop_code::CLOSED, true), EndReason::Closed);
        assert_eq!(classify_session_end(stop_code::REPLACED, true), EndReason::Replaced);
        assert_eq!(classify_session_end(stop_code::LOST, false), EndReason::Lost);
    }

    #[test]
    fn valid_header_reads_completely() {
        let expected = [0x5Au8; MIRROR_HEADER_SIZE];
        let mut slice = expected.as_slice();
        let mut hdr = [0u8; MIRROR_HEADER_SIZE];
        assert!(matches!(read_mirror_header(&mut slice, &mut hdr), HeaderRead::Ok));
        assert_eq!(hdr, expected);
    }
}
