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
use promirror_core::placement::EndReason;
use promirror_ipc::protocol::{KIND_H264_AU, KIND_H264_EXTRADATA, PKT_FLAG_KEYFRAME};
use promirror_ipc::ring::qpc_now;
use promirror_ipc::sps::{contains_idr_annexb, patch_annexb_sps_zero_reorder};
use winit::event_loop::EventLoopProxy;

use crate::bridge_client::BridgeEvent;
use crate::decode_pool::{DirectDecodeSpawner, DirectVideoStream};
use crate::frames::AppWakeEvent;

/// Stream ID range reserved for Pure-Rust native AirPlay streams (distinct from bridge 100000+ & USB 10000+).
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
    /// Opened when the phone sets up mirroring; it also connects just to ask who we are.
    video_stream: Option<DirectVideoStream>,
    sps_pps_annexb: Vec<u8>,
    name: String,
    model: String,
    addr: String,
}

enum AudioJob {
    Packet { stream_id: u32, codec: AudioCodec, payload: Vec<u8> },
    Volume { stream_id: u32, gain: f32 },
    End { stream_id: u32 },
}

/// Sound packets that may wait for the decoder, about 0.7 s of them.
const AUDIO_BACKLOG: usize = 64;

/// Decodes sound on a thread of its own, so that neither sound nor picture waits for the other.
fn audio_worker(jobs: mpsc::Receiver<AudioJob>, audio_ctrl: Arc<AudioControl>) {
    let mut decoders: HashMap<u32, AirPlayAudioDecoder> = HashMap::new();
    let mut gains: HashMap<u32, f32> = HashMap::new();
    while let Ok(job) = jobs.recv() {
        match job {
            AudioJob::Packet { stream_id, codec, payload } => {
                let decoder = decoders
                    .entry(stream_id)
                    .or_insert_with(|| AirPlayAudioDecoder::new(codec, 44100, 2));
                if decoder.codec() != codec {
                    *decoder = AirPlayAudioDecoder::new(codec, 44100, 2);
                }
                let Some(mut pcm) = decoder.decode(&payload) else { continue };
                let gain = gains.get(&stream_id).copied().unwrap_or(1.0);
                if gain < 1.0 {
                    for sample in pcm.pcm_i16_le.chunks_exact_mut(2) {
                        let value = f32::from(i16::from_le_bytes([sample[0], sample[1]])) * gain;
                        sample.copy_from_slice(&(value as i16).to_le_bytes());
                    }
                }
                audio_ctrl.push_direct_pcm(
                    stream_id,
                    pcm.sample_rate,
                    pcm.channels,
                    pcm.pcm_i16_le,
                );
            }
            AudioJob::Volume { stream_id, gain } => {
                gains.insert(stream_id, gain);
            }
            AudioJob::End { stream_id } => {
                decoders.remove(&stream_id);
                gains.remove(&stream_id);
            }
        }
    }
}

/// AirPlay volume in dB: -30 to 0, or -144 for muted.
fn volume_gain(db: f32) -> f32 {
    if db <= -140.0 {
        0.0
    } else {
        10.0f32.powf(db / 20.0).clamp(0.0, 1.0)
    }
}

/// Handle to the Pure-Rust 64-bit native AirPlay Wi-Fi receiver thread.
pub struct NativeAirPlayHost {
    stop: Arc<AtomicBool>,
    disconnects: mpsc::Sender<u64>,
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
        let (disconnects, disconnect_rx) = mpsc::channel();
        let stop_bg = stop.clone();

        let worker = thread::Builder::new()
            .name("pm-native-airplay".into())
            .spawn(move || {
                native_airplay_worker(
                    service_name,
                    quality,
                    prefer_pure_rust_mdns,
                    stop_bg,
                    disconnect_rx,
                    spawner,
                    audio_ctrl,
                    ev_tx,
                    proxy,
                );
            })
            .ok();

        Self {
            stop,
            disconnects,
            events: ev_rx,
            worker,
        }
    }

    /// Ends one phone's session.
    pub fn disconnect(&self, session: u64) {
        let _ = self.disconnects.send(session);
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
        let _ = proxy.send_event(AppWakeEvent::Bridge);
    }
}

#[allow(clippy::too_many_arguments)]
fn native_airplay_worker(
    service_name: String,
    quality: i32,
    prefer_pure_rust_mdns: bool,
    stop: Arc<AtomicBool>,
    disconnects: mpsc::Receiver<u64>,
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

    let (audio, audio_jobs) = mpsc::sync_channel(AUDIO_BACKLOG);
    let audio_thread = thread::Builder::new()
        .name("pm-native-airplay-audio".into())
        .spawn(move || audio_worker(audio_jobs, audio_ctrl));
    if let Err(error) = &audio_thread {
        tracing::error!(%error, "no thread for AirPlay sound");
    }

    let mut sessions: HashMap<u64, ActiveNativeSession> = HashMap::new();

    while !stop.load(Ordering::Acquire) {
        while let Ok(session) = disconnects.try_recv() {
            server.disconnect(session);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(ev) => match ev {
                AirPlayEvent::ClientConnected { session_id, peer_addr } => {
                    sessions.insert(
                        session_id,
                        ActiveNativeSession {
                            stream_id: NEXT_NATIVE_AIRPLAY_STREAM_ID.fetch_add(1, Ordering::Relaxed),
                            video_stream: None,
                            sps_pps_annexb: Vec::new(),
                            name: "iPhone".to_string(),
                            model: "iPhone".to_string(),
                            addr: peer_addr.ip().to_string(),
                        },
                    );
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
                AirPlayEvent::StreamSetup { session_id, video_port, .. } => {
                    let Some(s) = sessions.get_mut(&session_id) else { continue };
                    if video_port == 0 || s.video_stream.is_some() {
                        continue;
                    }
                    s.video_stream = spawner.open_stream(s.stream_id, false);
                    if s.video_stream.is_none() {
                        tracing::error!(session_id, "no decoder for this phone");
                        continue;
                    }
                    emit(
                        &ev_tx,
                        &proxy,
                        BridgeEvent::AirplayConnect {
                            id: session_id,
                            connected: true,
                            connect_type: 1,
                            name: s.name.clone(),
                            addr: Some(s.addr.clone()),
                            reason: EndReason::Lost,
                        },
                    );
                    emit(
                        &ev_tx,
                        &proxy,
                        BridgeEvent::StreamOpen {
                            stream_id: s.stream_id,
                            via_usb: false,
                            session: Some(session_id),
                        },
                    );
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
                        if let Some(video) = s.video_stream.as_mut() {
                            video.push_packet(KIND_H264_EXTRADATA, 0, qpc_now(), cfg_bytes);
                        }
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
                        if let Some(video) = s.video_stream.as_mut() {
                            video.push_packet(KIND_H264_AU, flags, capture_qpc, payload);
                        }
                    }
                }
                AirPlayEvent::AudioPacket {
                    session_id,
                    codec,
                    payload,
                    ..
                } => {
                    if let Some(s) = sessions.get(&session_id) {
                        // Sound that cannot be decoded in time is of no use later.
                        let _ = audio.try_send(AudioJob::Packet {
                            stream_id: s.stream_id,
                            codec,
                            payload,
                        });
                    }
                }
                AirPlayEvent::VolumeChanged { session_id, volume_db } => {
                    if let Some(s) = sessions.get(&session_id) {
                        let gain = volume_gain(volume_db);
                        let _ = audio.send(AudioJob::Volume { stream_id: s.stream_id, gain });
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
                AirPlayEvent::ClientDisconnected { session_id, by_phone, reason } => {
                    let Some(s) = sessions.remove(&session_id) else { continue };
                    let _ = audio.send(AudioJob::End { stream_id: s.stream_id });
                    if s.video_stream.is_none() {
                        continue;
                    }
                    tracing::info!(session_id, reason, "native AirPlay session ended");
                    emit(&ev_tx, &proxy, BridgeEvent::StreamClose { stream_id: s.stream_id });
                    emit(
                        &ev_tx,
                        &proxy,
                        BridgeEvent::AirplayConnect {
                            id: session_id,
                            connected: false,
                            connect_type: 1,
                            name: s.name,
                            addr: Some(s.addr),
                            reason: if by_phone { EndReason::Ended } else { EndReason::Lost },
                        },
                    );
                }
                AirPlayEvent::Paired { .. } => {}
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    sessions.clear();
    server.stop();
    drop(audio);
    if let Ok(thread) = audio_thread {
        let _ = thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn airplay_volume_becomes_gain() {
        assert_eq!(volume_gain(-144.0), 0.0);
        assert_eq!(volume_gain(0.0), 1.0);
        assert!((volume_gain(-20.0) - 0.1).abs() < 1e-6);
    }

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
