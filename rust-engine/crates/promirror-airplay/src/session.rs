//! Pure-Rust 64-bit AirPlay Control + Mirroring Video + RAOP Audio + NTP Timing Session Engine.
//!
//! Designed with strict RAII lifecycle: zero detached threads, bounded read timeouts,
//! per-connection isolated cryptographic state, 3-stage iOS `SETUP` support (Phase 1 keys +
//! event/timing ports, Phase 2 video stream 110, Phase 3 audio stream 96 with AES-128-CBC),
//! and structured event emission ready to plug directly into `promirror-app`'s D3D11VA & WASAPI.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::crypto::{
    FairPlayError, FairPlayProvider, MirrorVideoCipher, RaopAudioCipher, ServerIdentity,
    SessionCrypto, StrictCleanroomFairPlay,
};
use crate::discovery::{build_airplay_txt_record, AirPlayAdvertiser, AirPlayTxtConfig};
use crate::mirror_framing::{
    avcc_config_to_annex_b, avcc_nalus_to_annex_b, MirrorPayloadType, MirrorStreamDemuxer,
};
use crate::plist_codec::{
    build_server_info_bplist, build_setup_audio_response_bplist, build_setup_phase1_response_bplist,
    build_setup_response_bplist, build_setup_video_response_bplist, build_txt_airplay_bplist,
    info_request_wants_txt_only, parse_setup_request, parse_teardown_stream_types, DisplayProfile,
    ServerInfoConfig,
};
use crate::rtp_audio::{
    build_ntp_timing_request, build_ntp_timing_response, build_rtcp_retransmit_request, now_ntp_timestamp,
    parse_rtcp_retransmit_response, parse_rtp_audio, parse_set_parameter_volume, AudioCodec,
    OrderedAudioPacket, RtpReorderBuffer,
};
use crate::rtsp::{build_response, try_parse_request, ParseStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Stopped,
    Listening,
    SignalingConnected,
    Paired,
    SetupComplete,
    Streaming,
    Disconnected,
}

#[derive(Debug, Clone)]
pub enum AirPlayEvent {
    ClientConnected {
        session_id: u64,
        peer_addr: SocketAddr,
    },
    DeviceInfo {
        session_id: u64,
        name: Option<String>,
        model: Option<String>,
        device_id: Option<String>,
        os_version: Option<String>,
    },
    Paired {
        session_id: u64,
    },
    FairPlayBlocked {
        session_id: u64,
        major_version: u8,
        minor_version: u8,
        phase: u8,
        mode: Option<u8>,
    },
    StreamSetup {
        session_id: u64,
        video_port: u16,
        audio_port: u16,
        timing_port: u16,
    },
    VideoConfig {
        session_id: u64,
        annex_b_sps_pps: Vec<u8>,
        width_source: f32,
        height_source: f32,
    },
    VideoFrame {
        session_id: u64,
        annex_b_nalus: Vec<u8>,
        ntp_timestamp: u64,
    },
    AudioPacket {
        session_id: u64,
        sequence_number: u16,
        timestamp: u32,
        codec: AudioCodec,
        payload: Vec<u8>,
    },
    VolumeChanged {
        session_id: u64,
        volume_db: f32,
    },
    ClientDisconnected {
        session_id: u64,
        /// The phone said it was done, rather than just disappearing.
        by_phone: bool,
        reason: String,
    },
}

/// Events a slow reader may leave waiting. Beyond that the sockets hold the data back, which
/// makes the phone slow down.
const EVENT_BACKLOG: usize = 256;
const TIMING_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct EventSender {
    tx: mpsc::SyncSender<AirPlayEvent>,
    server_stop: Arc<AtomicBool>,
}

impl EventSender {
    /// Waits for room, unless the server is being stopped or nobody is reading any more.
    fn send(&self, event: AirPlayEvent) {
        let mut event = event;
        while let Err(mpsc::TrySendError::Full(unsent)) = self.tx.try_send(event) {
            if self.server_stop.load(Ordering::Acquire) {
                return;
            }
            event = unsent;
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Control connections of the running sessions.
type Connections = Arc<Mutex<HashMap<u64, TcpStream>>>;

#[derive(Clone)]
pub struct AirPlayServerConfig {
    pub service_name: String,
    pub mac_address: String,
    /// Bind address (e.g. `"0.0.0.0"` for LAN or `"127.0.0.1"` for local tests).
    pub bind_ip: String,
    /// RTSP control port (`0` selects an OS-assigned ephemeral port).
    pub control_port: u16,
    /// Advertise `_airplay._tcp` & `_raop._tcp` (Bonjour `dnssd.dll` with Pure-Rust mDNS fallback).
    pub enable_bonjour: bool,
    /// Prefer Pure-Rust multicast mDNS (`224.0.0.251:5353`) even if Bonjour is installed.
    pub prefer_pure_rust_mdns: bool,
    pub identity: ServerIdentity,
    pub display: DisplayProfile,
    pub expected_audio_codec: AudioCodec,
}

impl AirPlayServerConfig {
    pub fn new(service_name: impl Into<String>, mac_address: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            mac_address: mac_address.into(),
            bind_ip: "0.0.0.0".to_string(),
            control_port: 46666,
            enable_bonjour: true,
            prefer_pure_rust_mdns: false,
            identity: ServerIdentity::generate(),
            display: DisplayProfile::qhd_2k_60(),
            expected_audio_codec: AudioCodec::Lpcm16Stereo,
        }
    }
}

/// Managed 64-bit Pure-Rust AirPlay Receiver Server.
pub struct AirPlayServer {
    local_addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    advertiser: Option<AirPlayAdvertiser>,
    connections: Connections,
}

impl AirPlayServer {
    /// Starts the server with the default `StrictCleanroomFairPlay` boundary provider.
    pub fn start(
        config: AirPlayServerConfig,
    ) -> std::io::Result<(Self, mpsc::Receiver<AirPlayEvent>)> {
        Self::start_with_fairplay(config, Arc::new(Mutex::new(StrictCleanroomFairPlay)))
    }

    /// Starts the server with a caller-supplied `FairPlayProvider` (enables full pipeline
    /// testing with isolated mock providers or licensed hardware/SAP adapters).
    pub fn start_with_fairplay(
        config: AirPlayServerConfig,
        fairplay: Arc<Mutex<dyn FairPlayProvider>>,
    ) -> std::io::Result<(Self, mpsc::Receiver<AirPlayEvent>)> {
        let bind_addr = format!("{}:{}", config.bind_ip, config.control_port);
        let listener = TcpListener::bind(&bind_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;

        let advertiser = if config.enable_bonjour {
            let txt_cfg = AirPlayTxtConfig::new(
                &config.service_name,
                &config.mac_address,
                config.identity.public_key_bytes(),
            );
            match AirPlayAdvertiser::register_auto(
                &txt_cfg,
                local_addr.port(),
                local_addr.port(),
                0,
                config.prefer_pure_rust_mdns,
            ) {
                Ok(adv) => {
                    tracing::info!(backend = adv.backend_name(), port = local_addr.port(), "AirPlay mDNS advertised");
                    Some(adv)
                }
                Err(e) => {
                    tracing::warn!(?e, "mDNS registration skipped; TCP listener remains active");
                    None
                }
            }
        } else {
            None
        };

        let (tx, rx) = mpsc::sync_channel(EVENT_BACKLOG);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let tx = EventSender { tx, server_stop: stop_flag.clone() };
        let stop_clone = stop_flag.clone();
        let connections = Connections::default();
        let accepted = connections.clone();
        let next_session_id = Arc::new(AtomicU64::new(1));

        let accept_thread = thread::Builder::new()
            .name("promirror-airplay-accept".into())
            .spawn(move || {
                accept_loop(listener, config, fairplay, tx, stop_clone, next_session_id, accepted);
            })?;

        Ok((
            Self {
                local_addr,
                stop_flag,
                accept_thread: Some(accept_thread),
                advertiser,
                connections,
            },
            rx,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn advertiser_backend(&self) -> Option<&'static str> {
        self.advertiser.as_ref().map(AirPlayAdvertiser::backend_name)
    }

    /// Hangs up on one phone. Its `ClientDisconnected` event follows.
    pub fn disconnect(&self, session_id: u64) {
        if let Some(stream) = self.connections.lock().unwrap().get(&session_id) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        self.advertiser = None;
    }
}

impl Drop for AirPlayServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: TcpListener,
    config: AirPlayServerConfig,
    fairplay: Arc<Mutex<dyn FairPlayProvider>>,
    tx: EventSender,
    stop_flag: Arc<AtomicBool>,
    next_session_id: Arc<AtomicU64>,
    connections: Connections,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    while !stop_flag.load(Ordering::Acquire) {
        workers.retain(|h| !h.is_finished());

        match listener.accept() {
            Ok((stream, peer_addr)) => {
                let sid = next_session_id.fetch_add(1, Ordering::Relaxed);
                let cfg = config.clone();
                let fp = fairplay.clone();
                let ev_tx = tx.clone();
                let stop = stop_flag.clone();
                // Accepted sockets inherit the listener's non-blocking mode.
                let _ = stream.set_nonblocking(false);
                let open = connections.clone();
                if let Ok(handle) = stream.try_clone() {
                    open.lock().unwrap().insert(sid, handle);
                }
                if let Ok(h) = thread::Builder::new()
                    .name(format!("promirror-airplay-cli-{sid}"))
                    .spawn(move || {
                        handle_client_session(sid, stream, peer_addr, cfg, fp, ev_tx, stop);
                        open.lock().unwrap().remove(&sid);
                    })
                {
                    workers.push(h);
                }
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                tracing::warn!(?e, "AirPlay accept error");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    for h in workers {
        let _ = h.join();
    }
}

struct SubWorker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SubWorker {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for SubWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Per-connection media & crypto state shared across multi-stage iOS `SETUP` requests.
#[derive(Default)]
struct SessionMediaState {
    /// Decrypted 16-byte FairPlay session key (`ekey` unwrapped during `SETUP #1`).
    session_aes_key: Option<[u8; 16]>,
    /// 16-byte AES-CBC IV (`eiv` provided during `SETUP #1`).
    session_eiv: Option<[u8; 16]>,

    event_port: u16,
    timing_port: u16,
    video_port: u16,
    audio_port: u16,
    audio_control_port: u16,

    event_worker: Option<SubWorker>,
    timing_worker: Option<SubWorker>,
    video_worker: Option<SubWorker>,
    audio_worker: Option<SubWorker>,
    /// Set by `FLUSH`: the audio sequence starts over.
    audio_flush: Arc<AtomicBool>,
}

impl SessionMediaState {
    fn ensure_event_and_timing(
        &mut self,
        session_id: u64,
        bind_ip: &str,
        phone_timing: Option<SocketAddr>,
        server_stop: &Arc<AtomicBool>,
    ) -> std::io::Result<(u16, u16)> {
        if self.event_worker.is_none() {
            let ev_listener = TcpListener::bind(format!("{bind_ip}:0"))?;
            ev_listener.set_nonblocking(true)?;
            self.event_port = ev_listener.local_addr()?.port();
            let stop = Arc::new(AtomicBool::new(false));
            let s_bg = stop.clone();
            let srv_stop = server_stop.clone();
            let h = thread::Builder::new()
                .name(format!("promirror-airplay-ev-{session_id}"))
                .spawn(move || event_channel_worker(ev_listener, s_bg, srv_stop))
                .ok();
            self.event_worker = Some(SubWorker { stop, handle: h });
        }

        if self.timing_worker.is_none() {
            let timing_sock = UdpSocket::bind(format!("{bind_ip}:0"))?;
            timing_sock.set_read_timeout(Some(Duration::from_millis(80)))?;
            self.timing_port = timing_sock.local_addr()?.port();
            let stop = Arc::new(AtomicBool::new(false));
            let s_bg = stop.clone();
            let srv_stop = server_stop.clone();
            let h = thread::Builder::new()
                .name(format!("promirror-airplay-ntp-{session_id}"))
                .spawn(move || ntp_timing_worker(timing_sock, phone_timing, s_bg, srv_stop))
                .ok();
            self.timing_worker = Some(SubWorker { stop, handle: h });
        }

        Ok((self.event_port, self.timing_port))
    }

    fn start_video_stream(
        &mut self,
        session_id: u64,
        bind_ip: &str,
        cipher: Option<MirrorVideoCipher>,
        tx: &EventSender,
        server_stop: &Arc<AtomicBool>,
    ) -> std::io::Result<u16> {
        self.stop_video_stream();
        let vid_listener = TcpListener::bind(format!("{bind_ip}:0"))?;
        vid_listener.set_nonblocking(true)?;
        let port = vid_listener.local_addr()?.port();
        self.video_port = port;

        let stop = Arc::new(AtomicBool::new(false));
        let s_bg = stop.clone();
        let srv_stop = server_stop.clone();
        let v_tx = tx.clone();
        let h = thread::Builder::new()
            .name(format!("promirror-airplay-vid-{session_id}"))
            .spawn(move || mirror_video_worker(session_id, vid_listener, cipher, v_tx, s_bg, srv_stop))
            .ok();
        self.video_worker = Some(SubWorker { stop, handle: h });
        Ok(port)
    }

    fn stop_video_stream(&mut self) {
        if let Some(mut w) = self.video_worker.take() {
            w.shutdown();
        }
        self.video_port = 0;
    }

    fn start_audio_stream(
        &mut self,
        session_id: u64,
        bind_ip: &str,
        codec: AudioCodec,
        client_control_port: Option<u16>,
        cipher: Option<RaopAudioCipher>,
        tx: &EventSender,
        server_stop: &Arc<AtomicBool>,
    ) -> std::io::Result<(u16, u16)> {
        self.stop_audio_stream();
        let aud_sock = UdpSocket::bind(format!("{bind_ip}:0"))?;
        aud_sock.set_read_timeout(Some(Duration::from_millis(20)))?;
        let data_port = aud_sock.local_addr()?.port();

        let ctrl_sock = UdpSocket::bind(format!("{bind_ip}:0")).ok();
        if let Some(cs) = ctrl_sock.as_ref() {
            let _ = cs.set_nonblocking(true);
        }
        let ctrl_port = ctrl_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or_else(|| data_port.saturating_add(1));

        self.audio_port = data_port;
        self.audio_control_port = ctrl_port;

        let stop = Arc::new(AtomicBool::new(false));
        let s_bg = stop.clone();
        let srv_stop = server_stop.clone();
        let a_tx = tx.clone();
        let flush = self.audio_flush.clone();
        let h = thread::Builder::new()
            .name(format!("promirror-airplay-aud-{session_id}"))
            .spawn(move || {
                raop_audio_worker(
                    session_id,
                    aud_sock,
                    ctrl_sock,
                    client_control_port,
                    codec,
                    cipher,
                    flush,
                    a_tx,
                    s_bg,
                    srv_stop,
                )
            })
            .ok();
        self.audio_worker = Some(SubWorker { stop, handle: h });
        Ok((data_port, ctrl_port))
    }

    fn stop_audio_stream(&mut self) {
        if let Some(mut w) = self.audio_worker.take() {
            w.shutdown();
        }
        self.audio_port = 0;
        self.audio_control_port = 0;
    }

    fn shutdown_all(&mut self) {
        self.stop_video_stream();
        self.stop_audio_stream();
        if let Some(mut w) = self.event_worker.take() {
            w.shutdown();
        }
        if let Some(mut w) = self.timing_worker.take() {
            w.shutdown();
        }
    }
}

fn handle_client_session(
    session_id: u64,
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    config: AirPlayServerConfig,
    fairplay: Arc<Mutex<dyn FairPlayProvider>>,
    tx: EventSender,
    server_stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nodelay(true);
    // Keep-alives end the session of a phone that has left the network.
    #[cfg(windows)]
    tune_low_latency_tcp(&stream);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    tx.send(AirPlayEvent::ClientConnected {
        session_id,
        peer_addr,
    });

    let mut crypto = SessionCrypto::new(config.identity.clone());
    let mut rx_buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let mut media = SessionMediaState::default();
    let mut state = SessionState::SignalingConnected;
    let mut disconnect_reason = "client closed connection".to_string();
    let mut by_phone = false;

    'session: while !server_stop.load(Ordering::Acquire) {
        match stream.read(&mut tmp) {
            Ok(0) => break 'session,
            Ok(n) => rx_buf.extend_from_slice(&tmp[..n]),
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => {
                disconnect_reason = format!("read error: {e}");
                break 'session;
            }
        }

        loop {
            match try_parse_request(&rx_buf) {
                Ok(ParseStatus::Incomplete) => break,
                Err(e) => {
                    disconnect_reason = format!("malformed RTSP request: {e:?}");
                    let resp = build_response("RTSP/1.0", 400, "Bad Request", None, None, &[], &[]);
                    let _ = stream.write_all(&resp);
                    break 'session;
                }
                Ok(ParseStatus::Complete { req, consumed }) => {
                    rx_buf.drain(..consumed);
                    let proto = if req.version.starts_with("HTTP/") {
                        "HTTP/1.1"
                    } else {
                        "RTSP/1.0"
                    };
                    let cseq = req.cseq();

                    let (resp, should_close) = dispatch_request(
                        session_id,
                        peer_addr,
                        proto,
                        cseq,
                        &req.method,
                        &req.uri,
                        &req.body,
                        &config,
                        &mut crypto,
                        &fairplay,
                        &tx,
                        &server_stop,
                        &mut media,
                        &mut state,
                    );

                    if let Err(e) = stream.write_all(&resp) {
                        disconnect_reason = format!("write error: {e}");
                        break 'session;
                    }
                    let _ = stream.flush();

                    if should_close {
                        disconnect_reason = "TEARDOWN".to_string();
                        by_phone = true;
                        break 'session;
                    }
                }
            }
        }
    }

    media.shutdown_all();
    tx.send(AirPlayEvent::ClientDisconnected {
        session_id,
        by_phone,
        reason: disconnect_reason,
    });
}

#[allow(clippy::too_many_arguments)]
fn dispatch_request(
    session_id: u64,
    peer_addr: SocketAddr,
    proto: &str,
    cseq: Option<&str>,
    method: &str,
    uri: &str,
    body: &[u8],
    config: &AirPlayServerConfig,
    crypto: &mut SessionCrypto,
    fairplay: &Arc<Mutex<dyn FairPlayProvider>>,
    tx: &EventSender,
    server_stop: &Arc<AtomicBool>,
    media: &mut SessionMediaState,
    state: &mut SessionState,
) -> (Vec<u8>, bool) {
    match (method, uri) {
        ("OPTIONS", _) => (
            build_response(
                proto,
                200,
                "OK",
                cseq,
                None,
                &[(
                    "Public",
                    "ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER, POST, GET",
                )],
                &[],
            ),
            false,
        ),

        ("GET", u) if u.starts_with("/info") => {
            let wants_txt_only = info_request_wants_txt_only(u, body);
            let bplist = if wants_txt_only {
                let txt_cfg = AirPlayTxtConfig::new(
                    &config.service_name,
                    &config.mac_address,
                    config.identity.public_key_bytes(),
                );
                let txt_bytes = build_airplay_txt_record(&txt_cfg);
                build_txt_airplay_bplist(&txt_bytes).unwrap_or_default()
            } else {
                let mut info_cfg = ServerInfoConfig::new(
                    &config.mac_address,
                    &config.service_name,
                    config.identity.public_key_bytes(),
                );
                info_cfg.display = config.display;
                build_server_info_bplist(&info_cfg).unwrap_or_default()
            };
            (
                build_response(
                    proto,
                    200,
                    "OK",
                    cseq,
                    Some("application/x-apple-binary-plist"),
                    &[],
                    &bplist,
                ),
                false,
            )
        }

        ("POST", "/pair-setup") => match crypto.handle_pair_setup(body) {
            Ok(pk) => (
                build_response(
                    proto,
                    200,
                    "OK",
                    cseq,
                    Some("application/octet-stream"),
                    &[],
                    &pk,
                ),
                false,
            ),
            Err(_) => (
                build_response(proto, 400, "Bad Request", cseq, None, &[], &[]),
                false,
            ),
        },

        ("POST", "/pair-verify") => match crypto.handle_pair_verify(body) {
            Ok(resp_body) => {
                if crypto.is_paired() {
                    *state = SessionState::Paired;
                    tx.send(AirPlayEvent::Paired { session_id });
                }
                let ct = if resp_body.is_empty() {
                    None
                } else {
                    Some("application/octet-stream")
                };
                (build_response(proto, 200, "OK", cseq, ct, &[], &resp_body), false)
            }
            Err(_) => (
                build_response(proto, 401, "Unauthorized", cseq, None, &[], &[]),
                false,
            ),
        },

        ("POST", "/fp-setup") => {
            let res = fairplay
                .lock()
                .map(|mut fp| fp.handle_fp_setup(body))
                .unwrap_or(Err(FairPlayError::MalformedPayload("fairplay mutex poisoned")));
            match res {
                Ok(fp_resp) => (
                    build_response(
                        proto,
                        200,
                        "OK",
                        cseq,
                        Some("application/octet-stream"),
                        &[],
                        &fp_resp,
                    ),
                    false,
                ),
                Err(FairPlayError::BlockedProtectedAuthentication { header }) => {
                    tx.send(AirPlayEvent::FairPlayBlocked {
                        session_id,
                        major_version: header.major_version,
                        minor_version: header.minor_version,
                        phase: header.phase,
                        mode: header.mode,
                    });
                    (
                        build_response(proto, 501, "Not Implemented", cseq, None, &[], &[]),
                        false,
                    )
                }
                Err(FairPlayError::MalformedPayload(_)) => (
                    build_response(proto, 400, "Bad Request", cseq, None, &[], &[]),
                    false,
                ),
            }
        }

        ("SETUP", _) => {
            let parsed = parse_setup_request(body).unwrap_or_default();
            if parsed.device_name.is_some()
                || parsed.model.is_some()
                || parsed.device_id.is_some()
            {
                tx.send(AirPlayEvent::DeviceInfo {
                    session_id,
                    name: parsed.device_name.clone(),
                    model: parsed.model.clone(),
                    device_id: parsed.device_id.clone(),
                    os_version: parsed.os_version.clone(),
                });
            }

            // Persist session ekey/eiv across multi-stage SETUP calls
            if let Some(eiv) = parsed.eiv {
                media.session_eiv = Some(eiv);
            }
            if let Some(ekey) = parsed.ekey.as_deref() {
                if ekey.len() == 72 {
                    match fairplay.lock().ok().and_then(|mut fp| fp.decrypt_ekey(ekey).ok()) {
                        Some(aes_key) => media.session_aes_key = Some(aes_key),
                        None => {
                            return (
                                build_response(proto, 501, "Not Implemented", cseq, None, &[], &[]),
                                false,
                            );
                        }
                    }
                }
            }

            let bind_ip = config.bind_ip.as_str();
            let phone_timing = parsed.timing_port.map(|port| SocketAddr::new(peer_addr.ip(), port));
            let Ok((event_port, timing_port)) =
                media.ensure_event_and_timing(session_id, bind_ip, phone_timing, server_stop)
            else {
                return (
                    build_response(proto, 500, "Internal Server Error", cseq, None, &[], &[]),
                    false,
                );
            };

            // Stage 1 SETUP (no `streams` yet): return `eventPort` + `timingPort`
            if parsed.streams.is_empty() {
                let resp_bplist =
                    build_setup_phase1_response_bplist(event_port, timing_port).unwrap_or_default();
                return (
                    build_response(
                        proto,
                        200,
                        "OK",
                        cseq,
                        Some("application/x-apple-binary-plist"),
                        &[],
                        &resp_bplist,
                    ),
                    false,
                );
            }

            let want_video = parsed.streams.iter().find(|s| s.stream_type == 110);
            let want_audio = parsed.streams.iter().find(|s| s.stream_type == 96);

            let mut started_video_port = None;
            let mut started_audio_ports = None;

            if let Some(vs) = want_video {
                let video_cipher = match (
                    media.session_aes_key.as_ref(),
                    vs.stream_connection_id.or(parsed.stream_connection_id),
                    crypto.shared_secret(),
                ) {
                    (Some(aes_key), Some(conn_id), Some(ecdh_secret)) => {
                        Some(MirrorVideoCipher::new(aes_key, ecdh_secret, conn_id))
                    }
                    _ => None,
                };
                match media.start_video_stream(session_id, bind_ip, video_cipher, tx, server_stop) {
                    Ok(p) => started_video_port = Some(p),
                    Err(_) => {
                        return (
                            build_response(proto, 500, "Internal Server Error", cseq, None, &[], &[]),
                            false,
                        );
                    }
                }
            }

            if let Some(aud) = want_audio {
                let codec = aud
                    .compression_type
                    .map(AudioCodec::from_setup_ct)
                    .filter(|c| *c != AudioCodec::Unknown)
                    .unwrap_or(config.expected_audio_codec);
                let audio_cipher = match (
                    media.session_aes_key.as_ref(),
                    crypto.shared_secret(),
                    media.session_eiv,
                ) {
                    (Some(aes_key), Some(ecdh_secret), Some(eiv)) => {
                        Some(RaopAudioCipher::new(aes_key, ecdh_secret, eiv))
                    }
                    _ => None,
                };
                match media.start_audio_stream(
                    session_id,
                    bind_ip,
                    codec,
                    aud.control_port,
                    audio_cipher,
                    tx,
                    server_stop,
                ) {
                    Ok(ports) => started_audio_ports = Some(ports),
                    Err(_) => {
                        return (
                            build_response(proto, 500, "Internal Server Error", cseq, None, &[], &[]),
                            false,
                        );
                    }
                }
            }

            *state = SessionState::SetupComplete;
            tx.send(AirPlayEvent::StreamSetup {
                session_id,
                video_port: media.video_port,
                audio_port: media.audio_port,
                timing_port: media.timing_port,
            });

            let resp_bplist = match (started_video_port, started_audio_ports) {
                (Some(vp), Some(audio_ports)) => {
                    build_setup_response_bplist(vp, Some(audio_ports), timing_port, event_port)
                        .unwrap_or_default()
                }
                (Some(vp), None) => {
                    build_setup_video_response_bplist(vp, event_port, timing_port)
                        .unwrap_or_default()
                }
                (None, Some((ap, cp))) => {
                    build_setup_audio_response_bplist(ap, cp).unwrap_or_default()
                }
                (None, None) => {
                    build_setup_phase1_response_bplist(event_port, timing_port).unwrap_or_default()
                }
            };

            (
                build_response(
                    proto,
                    200,
                    "OK",
                    cseq,
                    Some("application/x-apple-binary-plist"),
                    &[],
                    &resp_bplist,
                ),
                false,
            )
        }

        ("RECORD", _) => {
            *state = SessionState::Streaming;
            (
                build_response(
                    proto,
                    200,
                    "OK",
                    cseq,
                    None,
                    &[("Audio-Latency", "0")],
                    &[],
                ),
                false,
            )
        }

        ("SET_PARAMETER", _) => {
            if let Some(vol) = parse_set_parameter_volume(body) {
                tx.send(AirPlayEvent::VolumeChanged {
                    session_id,
                    volume_db: vol,
                });
            }
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
        }

        ("FLUSH", _) => {
            media.audio_flush.store(true, Ordering::Release);
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
        }

        ("POST", "/feedback") | ("GET_PARAMETER", _) => {
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
        }

        ("TEARDOWN", _) => {
            let stream_types = parse_teardown_stream_types(body);
            if stream_types.is_empty() {
                media.shutdown_all();
                *state = SessionState::Disconnected;
                (build_response(proto, 200, "OK", cseq, None, &[], &[]), true)
            } else {
                for st in stream_types {
                    if st == 110 {
                        media.stop_video_stream();
                    } else if st == 96 {
                        media.stop_audio_stream();
                    }
                }
                (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
            }
        }

        _ => (build_response(proto, 200, "OK", cseq, None, &[], &[]), false),
    }
}

/// Accepts & drains iOS AirPlay reverse `eventPort` TCP channel so keep-alives stay healthy.
fn event_channel_worker(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    let mut sock = loop {
        if stop.load(Ordering::Acquire) || server_stop.load(Ordering::Acquire) {
            return;
        }
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => return,
        }
    };
    // On Windows an accepted socket inherits the listener's non-blocking mode.
    let _ = sock.set_nonblocking(false);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Acquire) && !server_stop.load(Ordering::Acquire) {
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
}

/// Keeps the phone's clock exchange going: asks its timing port for the time, as an AirPlay
/// receiver does, and answers requests (`0x80 0xD2` -> `0x80 0xD3`) that come our way. Frames
/// are shown as they arrive, so the phone's replies need no evaluation.
fn ntp_timing_worker(
    sock: UdpSocket,
    phone: Option<SocketAddr>,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    let mut buf = [0u8; 128];
    let mut last_request: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) && !server_stop.load(Ordering::Acquire) {
        if let Some(phone) = phone {
            if last_request.is_none_or(|at| at.elapsed() >= TIMING_INTERVAL) {
                last_request = Some(Instant::now());
                let _ = sock.send_to(&build_ntp_timing_request(now_ntp_timestamp()), phone);
            }
        }
        match sock.recv_from(&mut buf) {
            Ok((n, peer)) if n >= 32 => {
                let recv_ntp = now_ntp_timestamp();
                if let Some(resp) =
                    build_ntp_timing_response(&buf[..n], recv_ntp, now_ntp_timestamp())
                {
                    let _ = sock.send_to(&resp, peer);
                }
            }
            Ok(_) => {}
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            // Windows reports a phone whose port is closed for a moment as an error here.
            Err(_) => thread::sleep(Duration::from_millis(80)),
        }
    }
}

#[cfg(windows)]
fn tune_low_latency_tcp(stream: &TcpStream) {
    use std::ffi::{c_int, c_void};
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{
        setsockopt, IPPROTO_TCP, SOCKET, SOL_SOCKET, SO_KEEPALIVE, SO_RCVBUF, TCP_NODELAY,
    };

    const SIO_KEEPALIVE_VALS: u32 = 0x9800_0004;
    const SIO_TCP_SET_ACK_FREQUENCY: u32 = 0x9800_0017;

    #[repr(C)]
    struct TcpKeepalive {
        onoff: u32,
        keepalivetime_ms: u32,
        keepaliveinterval_ms: u32,
    }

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

    let s = SOCKET(stream.as_raw_socket() as usize);
    unsafe {
        let rcv_buf = (4i32 * 1024 * 1024).to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv_buf));
        let nodelay = 1i32.to_ne_bytes();
        let _ = setsockopt(s, IPPROTO_TCP.0, TCP_NODELAY, Some(&nodelay));
        let keepalive = 1i32.to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_KEEPALIVE, Some(&keepalive));
        let mut ka = TcpKeepalive {
            onoff: 1,
            keepalivetime_ms: 3000,
            keepaliveinterval_ms: 1000,
        };
        let mut ret = 0u32;
        let _ = WSAIoctl(
            s,
            SIO_KEEPALIVE_VALS,
            &mut ka as *mut TcpKeepalive as *const c_void,
            std::mem::size_of::<TcpKeepalive>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        let mut ack_freq = 1u32;
        let _ = WSAIoctl(
            s,
            SIO_TCP_SET_ACK_FREQUENCY,
            &mut ack_freq as *mut u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
    }
}

#[cfg(windows)]
fn tune_udp_rcvbuf(sock: &UdpSocket, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};
    let s = SOCKET(sock.as_raw_socket() as usize);
    unsafe {
        let rcv = bytes.to_ne_bytes();
        let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&rcv));
    }
}

#[cfg(windows)]
fn boost_worker_thread(video: bool) {
    use std::ffi::c_void;
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    };
    unsafe {
        let prio = if video {
            THREAD_PRIORITY_HIGHEST
        } else {
            THREAD_PRIORITY_ABOVE_NORMAL
        };
        let _ = SetThreadPriority(GetCurrentThread(), prio);
        if let Ok(avrt) = LoadLibraryA(PCSTR(b"avrt.dll\0".as_ptr())) {
            if let Some(p) =
                GetProcAddress(avrt, PCSTR(b"AvSetMmThreadCharacteristicsA\0".as_ptr()))
            {
                let f: unsafe extern "system" fn(*const u8, *mut u32) -> *mut c_void =
                    std::mem::transmute(p);
                let mut idx = 0u32;
                let task = if video {
                    b"Games\0".as_ptr()
                } else {
                    b"Pro Audio\0".as_ptr()
                };
                let _ = f(task, &mut idx);
            }
        }
    }
}

fn mirror_video_worker(
    session_id: u64,
    listener: TcpListener,
    mut cipher: Option<MirrorVideoCipher>,
    tx: EventSender,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    #[cfg(windows)]
    boost_worker_thread(true);

    let mut sock = loop {
        if stop.load(Ordering::Acquire) || server_stop.load(Ordering::Acquire) {
            return;
        }
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return,
        }
    };

    let _ = sock.set_nonblocking(false);
    let _ = sock.set_nodelay(true);
    #[cfg(windows)]
    tune_low_latency_tcp(&sock);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(80)));

    let mut demux = MirrorStreamDemuxer::new();
    let mut nalu_len_size: usize = 4;
    let mut annex_b_scratch = Vec::with_capacity(256 * 1024);
    let mut read_buf = vec![0u8; 256 * 1024];

    while !stop.load(Ordering::Acquire) && !server_stop.load(Ordering::Acquire) {
        match sock.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => demux.push_bytes(&read_buf[..n]),
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }

        loop {
            match demux.next_packet_mut() {
                Ok(None) => break,
                Err(_) => return,
                Ok(Some((header, payload))) => match header.payload_type {
                    MirrorPayloadType::CodecConfigAvcc => {
                        if let Ok((annex_b, lsz)) = avcc_config_to_annex_b(payload) {
                            nalu_len_size = lsz;
                            tx.send(AirPlayEvent::VideoConfig {
                                session_id,
                                annex_b_sps_pps: annex_b,
                                width_source: header.width_source,
                                height_source: header.height_source,
                            });
                        }
                    }
                    MirrorPayloadType::VideoAvcc => {
                        if let Some(c) = cipher.as_mut() {
                            c.decrypt_in_place(payload);
                        }
                        if avcc_nalus_to_annex_b(payload, nalu_len_size, &mut annex_b_scratch)
                            .is_ok()
                            && !annex_b_scratch.is_empty()
                        {
                            tx.send(AirPlayEvent::VideoFrame {
                                session_id,
                                annex_b_nalus: annex_b_scratch.clone(),
                                ntp_timestamp: header.ntp_timestamp,
                            });
                        }
                    }
                    MirrorPayloadType::Heartbeat
                    | MirrorPayloadType::StreamingReport
                    | MirrorPayloadType::Unknown(_) => {}
                },
            }
        }
        demux.compact_if_empty();
    }
}

fn raop_audio_worker(
    session_id: u64,
    sock: UdpSocket,
    ctrl_sock: Option<UdpSocket>,
    client_control_port: Option<u16>,
    expected_codec: AudioCodec,
    cipher: Option<RaopAudioCipher>,
    flush: Arc<AtomicBool>,
    tx: EventSender,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    #[cfg(windows)]
    {
        boost_worker_thread(false);
        tune_udp_rcvbuf(&sock, 1024 * 1024);
    }

    let mut reorder = RtpReorderBuffer::new(6);
    let mut peer_ctrl_addr: Option<SocketAddr> = None;
    let mut buf = [0u8; 4096];
    let mut ctrl_buf = [0u8; 4096];

    let ingest_rtp = |raw: &[u8],
                      reorder: &mut RtpReorderBuffer,
                      ctrl_sock: &Option<UdpSocket>,
                      peer_ctrl: Option<SocketAddr>| {
        if let Ok(parsed) = parse_rtp_audio(raw, expected_codec) {
            let mut payload = parsed.payload.to_vec();
            if let Some(c) = cipher.as_ref() {
                c.decrypt_packet_in_place(&mut payload);
            }
            let (ready, missing) = reorder.push(OrderedAudioPacket {
                sequence_number: parsed.header.sequence_number,
                timestamp: parsed.header.timestamp,
                codec: parsed.codec,
                payload,
            });
            if let (Some((first_seq, count)), Some(cs), Some(dest)) = (missing, ctrl_sock, peer_ctrl)
            {
                let req = build_rtcp_retransmit_request(first_seq, count);
                let _ = cs.send_to(&req, dest);
            }
            for pkt in ready {
                tx.send(AirPlayEvent::AudioPacket {
                    session_id,
                    sequence_number: pkt.sequence_number,
                    timestamp: pkt.timestamp,
                    codec: pkt.codec,
                    payload: pkt.payload,
                });
            }
        }
    };

    while !stop.load(Ordering::Acquire) && !server_stop.load(Ordering::Acquire) {
        if flush.swap(false, Ordering::AcqRel) {
            reorder.reset();
        }
        // First drain any retransmitted RTP packets arriving on the RAOP control port (`0x80 0xD6`).
        if let Some(cs) = ctrl_sock.as_ref() {
            while let Ok((cn, cpeer)) = cs.recv_from(&mut ctrl_buf) {
                if peer_ctrl_addr.is_none() {
                    peer_ctrl_addr = Some(cpeer);
                }
                if let Some(inner_rtp) = parse_rtcp_retransmit_response(&ctrl_buf[..cn]) {
                    ingest_rtp(inner_rtp, &mut reorder, &ctrl_sock, peer_ctrl_addr);
                }
            }
        }

        match sock.recv_from(&mut buf) {
            Ok((n, peer)) if n >= 12 => {
                if peer_ctrl_addr.is_none() {
                    if let Some(cp) = client_control_port {
                        peer_ctrl_addr = Some(SocketAddr::new(peer.ip(), cp));
                    }
                }
                ingest_rtp(&buf[..n], &mut reorder, &ctrl_sock, peer_ctrl_addr);
            }
            Ok(_) => {}
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
}
