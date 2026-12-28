//! Pure-Rust 64-bit AirPlay Control + Mirroring Video + RAOP Audio Session Engine.
//!
//! Designed with strict RAII lifecycle: zero detached threads, bounded read timeouts,
//! per-connection isolated cryptographic state, and structured event emission ready
//! to plug directly into `promirror-app`'s D3D11VA `VideoDecodePool` & WASAPI engine.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::crypto::{
    FairPlayError, FairPlayProvider, MirrorVideoCipher, ServerIdentity, SessionCrypto,
    StrictCleanroomFairPlay,
};
use crate::discovery::{build_airplay_txt_record, AirPlayTxtConfig, BonjourAdvertiser};
use crate::mirror_framing::{
    avcc_config_to_annex_b, avcc_nalus_to_annex_b, MirrorPayloadType, MirrorStreamDemuxer,
};
use crate::plist_codec::{
    build_server_info_bplist, build_setup_response_bplist, build_txt_airplay_bplist,
    parse_setup_request, ServerInfoConfig,
};
use crate::rtp_audio::{parse_rtp_audio, AudioCodec};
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
    ClientDisconnected {
        session_id: u64,
        reason: String,
    },
}

#[derive(Clone)]
pub struct AirPlayServerConfig {
    pub service_name: String,
    pub mac_address: String,
    /// Bind address (e.g. `"0.0.0.0"` for LAN or `"127.0.0.1"` for local tests).
    pub bind_ip: String,
    /// RTSP control port (`0` selects an OS-assigned ephemeral port).
    pub control_port: u16,
    /// Register `_airplay._tcp` & `_raop._tcp` with Apple Bonjour (`dnssd.dll`).
    pub enable_bonjour: bool,
    pub identity: ServerIdentity,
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
            identity: ServerIdentity::generate(),
            expected_audio_codec: AudioCodec::Lpcm16Stereo,
        }
    }
}

/// Managed 64-bit Pure-Rust AirPlay Receiver Server.
pub struct AirPlayServer {
    local_addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    _bonjour: Option<BonjourAdvertiser>,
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

        let bonjour = if config.enable_bonjour {
            let txt_cfg = AirPlayTxtConfig::new(
                &config.service_name,
                &config.mac_address,
                config.identity.public_key_bytes(),
            );
            match BonjourAdvertiser::register(&txt_cfg, local_addr.port(), local_addr.port(), 0) {
                Ok(adv) => Some(adv),
                Err(e) => {
                    tracing::warn!(?e, "Bonjour registration skipped; TCP listener remains active");
                    None
                }
            }
        } else {
            None
        };

        let (tx, rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let next_session_id = Arc::new(AtomicU64::new(1));

        let accept_thread = thread::Builder::new()
            .name("promirror-airplay-accept".into())
            .spawn(move || {
                accept_loop(listener, config, fairplay, tx, stop_clone, next_session_id);
            })?;

        Ok((
            Self {
                local_addr,
                stop_flag,
                accept_thread: Some(accept_thread),
                _bonjour: bonjour,
            },
            rx,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        self._bonjour = None;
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
    tx: mpsc::Sender<AirPlayEvent>,
    stop_flag: Arc<AtomicBool>,
    next_session_id: Arc<AtomicU64>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    while !stop_flag.load(Ordering::Acquire) {
        // Reap finished client threads opportunistically
        workers.retain(|h| !h.is_finished());

        match listener.accept() {
            Ok((stream, peer_addr)) => {
                let sid = next_session_id.fetch_add(1, Ordering::Relaxed);
                let cfg = config.clone();
                let fp = fairplay.clone();
                let ev_tx = tx.clone();
                let stop = stop_flag.clone();
                if let Ok(h) = thread::Builder::new()
                    .name(format!("promirror-airplay-cli-{sid}"))
                    .spawn(move || {
                        handle_client_session(sid, stream, peer_addr, cfg, fp, ev_tx, stop);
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

struct ActiveMediaWorkers {
    stop: Arc<AtomicBool>,
    video_thread: Option<JoinHandle<()>>,
    audio_thread: Option<JoinHandle<()>>,
    _timing_socket: Option<UdpSocket>,
}

impl ActiveMediaWorkers {
    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.video_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
    }
}

fn handle_client_session(
    session_id: u64,
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    config: AirPlayServerConfig,
    fairplay: Arc<Mutex<dyn FairPlayProvider>>,
    tx: mpsc::Sender<AirPlayEvent>,
    server_stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let _ = tx.send(AirPlayEvent::ClientConnected {
        session_id,
        peer_addr,
    });

    let mut crypto = SessionCrypto::new(config.identity.clone());
    let mut rx_buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let mut media: Option<ActiveMediaWorkers> = None;
    let mut _state = SessionState::SignalingConnected;
    let mut disconnect_reason = "client closed connection".to_string();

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
                        &mut _state,
                    );

                    if let Err(e) = stream.write_all(&resp) {
                        disconnect_reason = format!("write error: {e}");
                        break 'session;
                    }
                    let _ = stream.flush();

                    if should_close {
                        disconnect_reason = "TEARDOWN".to_string();
                        break 'session;
                    }
                }
            }
        }
    }

    if let Some(m) = media.take() {
        m.shutdown();
    }
    let _ = tx.send(AirPlayEvent::ClientDisconnected {
        session_id,
        reason: disconnect_reason,
    });
}

#[allow(clippy::too_many_arguments)]
fn dispatch_request(
    session_id: u64,
    proto: &str,
    cseq: Option<&str>,
    method: &str,
    uri: &str,
    body: &[u8],
    config: &AirPlayServerConfig,
    crypto: &mut SessionCrypto,
    fairplay: &Arc<Mutex<dyn FairPlayProvider>>,
    tx: &mpsc::Sender<AirPlayEvent>,
    server_stop: &Arc<AtomicBool>,
    media: &mut Option<ActiveMediaWorkers>,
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
            let wants_txt_only = u.contains("txtAirPlay");
            let bplist = if wants_txt_only {
                let txt_cfg = AirPlayTxtConfig::new(
                    &config.service_name,
                    &config.mac_address,
                    config.identity.public_key_bytes(),
                );
                let txt_bytes = build_airplay_txt_record(&txt_cfg);
                build_txt_airplay_bplist(&txt_bytes).unwrap_or_default()
            } else {
                let info_cfg = ServerInfoConfig::new(
                    &config.mac_address,
                    &config.service_name,
                    config.identity.public_key_bytes(),
                );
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
                    let _ = tx.send(AirPlayEvent::Paired { session_id });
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
                    let _ = tx.send(AirPlayEvent::FairPlayBlocked {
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
                let _ = tx.send(AirPlayEvent::DeviceInfo {
                    session_id,
                    name: parsed.device_name.clone(),
                    model: parsed.model.clone(),
                    device_id: parsed.device_id.clone(),
                    os_version: parsed.os_version.clone(),
                });
            }

            // Optional AES-128-CTR decryption key derivation when client provides ekey + streamConnectionID
            let video_cipher = match (
                parsed.ekey.as_deref(),
                parsed.stream_connection_id,
                crypto.shared_secret(),
            ) {
                (Some(ekey), Some(conn_id), Some(ecdh_secret)) if ekey.len() == 72 => {
                    match fairplay.lock().ok().and_then(|mut fp| fp.decrypt_ekey(ekey).ok()) {
                        Some(aes_key) => Some(MirrorVideoCipher::new(&aes_key, ecdh_secret, conn_id)),
                        None => {
                            return (
                                build_response(proto, 501, "Not Implemented", cseq, None, &[], &[]),
                                false,
                            );
                        }
                    }
                }
                _ => None,
            };

            // Tear down any previous media workers for this session before re-binding
            if let Some(old) = media.take() {
                old.shutdown();
            }

            let bind_ip = config.bind_ip.as_str();
            let Ok(vid_listener) = TcpListener::bind(format!("{bind_ip}:0")) else {
                return (
                    build_response(proto, 500, "Internal Server Error", cseq, None, &[], &[]),
                    false,
                );
            };
            let _ = vid_listener.set_nonblocking(true);
            let video_port = vid_listener.local_addr().map(|a| a.port()).unwrap_or(0);

            let Ok(aud_sock) = UdpSocket::bind(format!("{bind_ip}:0")) else {
                return (
                    build_response(proto, 500, "Internal Server Error", cseq, None, &[], &[]),
                    false,
                );
            };
            let _ = aud_sock.set_read_timeout(Some(Duration::from_millis(80)));
            let audio_port = aud_sock.local_addr().map(|a| a.port()).unwrap_or(0);

            let timing_sock = UdpSocket::bind(format!("{bind_ip}:0")).ok();
            let timing_port = timing_sock
                .as_ref()
                .and_then(|s| s.local_addr().ok())
                .map(|a| a.port())
                .unwrap_or(0);

            let media_stop = Arc::new(AtomicBool::new(false));
            let v_stop = media_stop.clone();
            let v_srv_stop = server_stop.clone();
            let v_tx = tx.clone();
            let video_thread = thread::Builder::new()
                .name(format!("promirror-airplay-vid-{session_id}"))
                .spawn(move || {
                    mirror_video_worker(session_id, vid_listener, video_cipher, v_tx, v_stop, v_srv_stop);
                })
                .ok();

            let a_stop = media_stop.clone();
            let a_srv_stop = server_stop.clone();
            let a_tx = tx.clone();
            let codec = config.expected_audio_codec;
            let audio_thread = thread::Builder::new()
                .name(format!("promirror-airplay-aud-{session_id}"))
                .spawn(move || {
                    raop_audio_worker(session_id, aud_sock, codec, a_tx, a_stop, a_srv_stop);
                })
                .ok();

            *media = Some(ActiveMediaWorkers {
                stop: media_stop,
                video_thread,
                audio_thread,
                _timing_socket: timing_sock,
            });
            *state = SessionState::SetupComplete;

            let _ = tx.send(AirPlayEvent::StreamSetup {
                session_id,
                video_port,
                audio_port,
                timing_port,
            });

            let resp_bplist =
                build_setup_response_bplist(video_port, Some(audio_port), timing_port, 0)
                    .unwrap_or_default();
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
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
        }

        ("POST", "/feedback") | ("GET_PARAMETER", _) | ("SET_PARAMETER", _) | ("FLUSH", _) => {
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), false)
        }

        ("TEARDOWN", _) => {
            *state = SessionState::Disconnected;
            (build_response(proto, 200, "OK", cseq, None, &[], &[]), true)
        }

        _ => (build_response(proto, 200, "OK", cseq, None, &[], &[]), false),
    }
}

fn mirror_video_worker(
    session_id: u64,
    listener: TcpListener,
    mut cipher: Option<MirrorVideoCipher>,
    tx: mpsc::Sender<AirPlayEvent>,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    // Wait for iPhone to connect to the negotiated video dataPort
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

    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(80)));

    let mut demux = MirrorStreamDemuxer::new();
    let mut nalu_len_size: usize = 4;
    let mut annex_b_scratch = Vec::with_capacity(256 * 1024);
    let mut read_buf = [0u8; 64 * 1024];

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
            match demux.next_packet() {
                Ok(None) => break,
                Err(_) => return,
                Ok(Some(mut pkt)) => match pkt.header.payload_type {
                    MirrorPayloadType::CodecConfigAvcc => {
                        if let Ok((annex_b, lsz)) = avcc_config_to_annex_b(&pkt.payload) {
                            nalu_len_size = lsz;
                            let _ = tx.send(AirPlayEvent::VideoConfig {
                                session_id,
                                annex_b_sps_pps: annex_b,
                                width_source: pkt.header.width_source,
                                height_source: pkt.header.height_source,
                            });
                        }
                    }
                    MirrorPayloadType::VideoAvcc => {
                        if let Some(c) = cipher.as_mut() {
                            c.decrypt_in_place(&mut pkt.payload);
                        }
                        if avcc_nalus_to_annex_b(&pkt.payload, nalu_len_size, &mut annex_b_scratch)
                            .is_ok()
                            && !annex_b_scratch.is_empty()
                        {
                            let _ = tx.send(AirPlayEvent::VideoFrame {
                                session_id,
                                annex_b_nalus: annex_b_scratch.clone(),
                                ntp_timestamp: pkt.header.ntp_timestamp,
                            });
                        }
                    }
                    MirrorPayloadType::Heartbeat | MirrorPayloadType::StreamingReport | MirrorPayloadType::Unknown(_) => {}
                },
            }
        }
    }
}

fn raop_audio_worker(
    session_id: u64,
    sock: UdpSocket,
    expected_codec: AudioCodec,
    tx: mpsc::Sender<AirPlayEvent>,
    stop: Arc<AtomicBool>,
    server_stop: Arc<AtomicBool>,
) {
    let mut buf = [0u8; 4096];
    while !stop.load(Ordering::Acquire) && !server_stop.load(Ordering::Acquire) {
        match sock.recv(&mut buf) {
            Ok(n) if n >= 12 => {
                if let Ok(parsed) = parse_rtp_audio(&buf[..n], expected_codec) {
                    let _ = tx.send(AirPlayEvent::AudioPacket {
                        session_id,
                        sequence_number: parsed.header.sequence_number,
                        timestamp: parsed.header.timestamp,
                        codec: parsed.codec,
                        payload: parsed.payload.to_vec(),
                    });
                }
            }
            Ok(_) => {}
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
}
