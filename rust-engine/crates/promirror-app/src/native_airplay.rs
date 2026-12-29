//! Pure-Rust 64-bit native AirPlay Wi-Fi receiver hosted directly inside `promirror-app`.
//!
//! Feeds decoded H.264 Annex-B frames directly into [`DirectDecodeSpawner`] (D3D11VA zero-copy)
//! and decoded PCM stereo audio directly into [`AudioControl`] (WASAPI), bypassing the 32-bit
//! `promirror-bridge-x86.exe` process completely when activated (`PROMIRROR_NATIVE_AIRPLAY=1`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use promirror_airplay::audio_decoder::AirPlayAudioDecoder;
use promirror_airplay::plist_codec::DisplayProfile;
use promirror_airplay::rtp_audio::AudioCodec;
use promirror_airplay::session::{AirPlayEvent, AirPlayServer, AirPlayServerConfig};
use promirror_audio::wasapi::AudioControl;
use promirror_ipc::protocol::{KIND_H264_AU, KIND_H264_EXTRADATA, PKT_FLAG_KEYFRAME};
use promirror_ipc::ring::qpc_now;
use promirror_ipc::sps::{contains_idr_annexb, patch_annexb_sps_zero_reorder};
use winit::event_loop::EventLoopProxy;

use crate::bridge_client::BridgeEvent;
use crate::decode_pool::{AppWakeEvent, DirectDecodeSpawner, DirectVideoStream};

/// Stream ID range reserved for Pure-Rust native AirPlay streams (distinct from bridge 1..9999 & USB 10000+).
static NEXT_NATIVE_AIRPLAY_STREAM_ID: AtomicU32 = AtomicU32::new(20_000);

/// Deterministic locally-administered MAC derived from PC hostname + AirPlay service name.
/// Guarantees iOS updates its existing AirPlay receiver entry in-place across restarts.
pub fn deterministic_airplay_mac(service_name: &str) -> String {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let seed = format!("ProMirror-NativeAirPlay-v2:{host}:{service_name}");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in seed.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let b0 = ((h as u8) & 0xFE) | 0x02; // unicast, locally administered
    let b1 = (h >> 8) as u8;
    let b2 = (h >> 16) as u8;
    let b3 = (h >> 24) as u8;
    let b4 = (h >> 32) as u8;
    let b5 = (h >> 40) as u8;
    format!("{b0:02X}:{b1:02X}:{b2:02X}:{b3:02X}:{b4:02X}:{b5:02X}")
}

fn display_profile_for_quality(quality: i32) -> DisplayProfile {
    match quality {
        0 => DisplayProfile::hd_720p_60(),
        1 => DisplayProfile::hd_1080p_60(),
        5 => DisplayProfile::uhd_4k_60(),
        _ => DisplayProfile::qhd_2k_60(),
    }
}

struct ActiveNativeSession {
    stream_id: u32,
    video_stream: DirectVideoStream,
    sps_pps_annexb: Vec<u8>,
    audio_decoder: Option<AirPlayAudioDecoder>,
    name: String,
    model: String,
}

/// Handle to the Pure-Rust 64-bit native AirPlay Wi-Fi receiver thread.
pub struct NativeAirPlayHost {
    stop: Arc<AtomicBool>,
    pub events: mpsc::Receiver<BridgeEvent>,
    worker: Option<JoinHandle<()>>,
}

impl NativeAirPlayHost {
    pub fn start(
        service_name: String,
        quality: i32,
        prefer_pure_rust_mdns: bool,
        spawner: DirectDecodeSpawner,
        audio_ctrl: Arc<AudioControl>,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (ev_tx, ev_rx) = mpsc::channel();
        let stop_bg = stop.clone();

        let worker = thread::Builder::new()
            .name("pm-native-airplay".into())
            .spawn(move || {
                native_airplay_worker(
                    service_name,
                    quality,
                    prefer_pure_rust_mdns,
                    stop_bg,
                    spawner,
                    audio_ctrl,
                    ev_tx,
                    proxy,
                );
            })
            .ok();

        Self {
            stop,
            events: ev_rx,
            worker,
        }
    }
}

impl Drop for NativeAirPlayHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn emit(tx: &mpsc::Sender<BridgeEvent>, proxy: &EventLoopProxy<AppWakeEvent>, ev: BridgeEvent) {
    if tx.send(ev).is_ok() {
        let _ = proxy.send_event(AppWakeEvent::BridgeEvent);
    }
}

#[allow(clippy::too_many_arguments)]
fn native_airplay_worker(
    service_name: String,
    quality: i32,
    prefer_pure_rust_mdns: bool,
    stop: Arc<AtomicBool>,
    spawner: DirectDecodeSpawner,
    audio_ctrl: Arc<AudioControl>,
    ev_tx: mpsc::Sender<BridgeEvent>,
    proxy: EventLoopProxy<AppWakeEvent>,
) {
    let mac = deterministic_airplay_mac(&service_name);
    let mut cfg = AirPlayServerConfig::new(service_name.clone(), mac);
    cfg.control_port = 46666;
    cfg.enable_bonjour = true;
    cfg.prefer_pure_rust_mdns = prefer_pure_rust_mdns;
    cfg.display = display_profile_for_quality(quality);
    cfg.expected_audio_codec = AudioCodec::AacEld;

    let (mut server, rx) = match AirPlayServer::start(cfg) {
        Ok(pair) => pair,
        Err(e) => {
            tracing::error!(?e, "NativeAirPlayHost failed to start AirPlayServer");
            emit(
                &ev_tx,
                &proxy,
                BridgeEvent::AirplayStatus {
                    ok: false,
                    code: -1,
                    name: service_name,
                },
            );
            return;
        }
    };

    tracing::info!(
        addr = %server.local_addr(),
        mdns = ?server.advertiser_backend(),
        "Pure-Rust 64-bit NativeAirPlayHost listening"
    );
    emit(
        &ev_tx,
        &proxy,
        BridgeEvent::AirplayStatus {
            ok: true,
            code: 0,
            name: service_name,
        },
    );

    let mut sessions: HashMap<u64, ActiveNativeSession> = HashMap::new();

    while !stop.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(ev) => match ev {
                AirPlayEvent::ClientConnected { session_id, .. } => {
                    let stream_id = NEXT_NATIVE_AIRPLAY_STREAM_ID.fetch_add(1, Ordering::Relaxed);
                    if let Some(video_stream) = spawner.open_stream(stream_id) {
                        sessions.insert(
                            session_id,
                            ActiveNativeSession {
                                stream_id,
                                video_stream,
                                sps_pps_annexb: Vec::new(),
                                audio_decoder: None,
                                name: "iPhone".to_string(),
                                model: "iPhone".to_string(),
                            },
                        );
                    }
                }
                AirPlayEvent::DeviceInfo {
                    session_id,
                    name,
                    model,
                    ..
                } => {
                    if let Some(s) = sessions.get_mut(&session_id) {
                        if let Some(n) = name {
                            s.name = n;
                        }
                        if let Some(m) = model {
                            s.model = m;
                        }
                    }
                }
                AirPlayEvent::StreamSetup { session_id, .. } => {
                    if let Some(s) = sessions.get(&session_id) {
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::AirplayConnect {
                                id: session_id,
                                connected: true,
                                connect_type: 1,
                                name: s.name.clone(),
                            },
                        );
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::StreamOpen {
                                stream_id: s.stream_id,
                                via_usb: false,
                            },
                        );
                    }
                }
                AirPlayEvent::VideoConfig {
                    session_id,
                    annex_b_sps_pps,
                    width_source,
                    height_source,
                } => {
                    if let Some(s) = sessions.get_mut(&session_id) {
                        let (patched, sps_info, _) =
                            patch_annexb_sps_zero_reorder(&annex_b_sps_pps);
                        let cfg_bytes = if !patched.is_empty() {
                            patched
                        } else {
                            annex_b_sps_pps
                        };
                        s.sps_pps_annexb = cfg_bytes.clone();
                        let (w, h) = sps_info
                            .map(|info| (info.width, info.height))
                            .unwrap_or((width_source.max(1.0) as u32, height_source.max(1.0) as u32));
                        let ipad = if s.model.starts_with("iPad") { 1 } else { 0 };
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::AirplayWindow {
                                id: session_id,
                                w,
                                h,
                                ipad,
                                model: s.model.clone(),
                            },
                        );
                        s.video_stream.push_packet(
                            KIND_H264_EXTRADATA,
                            0,
                            qpc_now(),
                            cfg_bytes,
                        );
                    }
                }
                AirPlayEvent::VideoFrame {
                    session_id,
                    annex_b_nalus,
                    ..
                } => {
                    if let Some(s) = sessions.get_mut(&session_id) {
                        let capture_qpc = qpc_now();
                        let is_idr = contains_idr_annexb(&annex_b_nalus);
                        let flags = if is_idr { PKT_FLAG_KEYFRAME } else { 0 };
                        let payload = if is_idr && !s.sps_pps_annexb.is_empty() {
                            let mut combined =
                                Vec::with_capacity(s.sps_pps_annexb.len() + annex_b_nalus.len());
                            combined.extend_from_slice(&s.sps_pps_annexb);
                            combined.extend_from_slice(&annex_b_nalus);
                            combined
                        } else {
                            annex_b_nalus
                        };
                        s.video_stream
                            .push_packet(KIND_H264_AU, flags, capture_qpc, payload);
                    }
                }
                AirPlayEvent::AudioPacket {
                    session_id,
                    codec,
                    payload,
                    ..
                } => {
                    if let Some(s) = sessions.get_mut(&session_id) {
                        let need_new = s
                            .audio_decoder
                            .as_ref()
                            .map(|d| d.codec() != codec)
                            .unwrap_or(true);
                        if need_new {
                            s.audio_decoder = Some(AirPlayAudioDecoder::new(codec, 44100, 2));
                        }
                        if let Some(dec) = s.audio_decoder.as_mut() {
                            if let Some(pcm) = dec.decode(&payload) {
                                audio_ctrl.push_direct_pcm(
                                    pcm.sample_rate,
                                    pcm.channels,
                                    pcm.pcm_i16_le,
                                );
                            }
                        }
                    }
                }
                AirPlayEvent::FairPlayBlocked {
                    session_id,
                    major_version,
                    phase,
                    ..
                } => {
                    tracing::warn!(
                        session_id,
                        major_version,
                        phase,
                        "NativeAirPlayHost received FairPlay SAP request (FairPlayProvider plugin required)"
                    );
                }
                AirPlayEvent::ClientDisconnected { session_id, .. } => {
                    if let Some(s) = sessions.remove(&session_id) {
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::StreamClose {
                                stream_id: s.stream_id,
                            },
                        );
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::AirplayConnect {
                                id: session_id,
                                connected: false,
                                connect_type: 1,
                                name: s.name,
                            },
                        );
                    }
                }
                AirPlayEvent::Paired { .. } | AirPlayEvent::VolumeChanged { .. } => {}
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    sessions.clear();
    server.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_mac_is_stable_and_valid_locally_administered() {
        let m1 = deterministic_airplay_mac("ProMirror[DUWN]");
        let m2 = deterministic_airplay_mac("ProMirror[DUWN]");
        assert_eq!(m1, m2);
        let parts: Vec<&str> = m1.split(':').collect();
        assert_eq!(parts.len(), 6);
        let first = u8::from_str_radix(parts[0], 16).unwrap();
        assert_eq!(first & 0x03, 0x02); // unicast + locally administered
    }
}
