//! Dedicated multi-threaded H.264 demuxer + per-stream parallel decode pool.
//!
//! Architecture:
//! - 1 lightweight `video-demux` thread blocks on `ShmRingConsumer::wait_for_data(10)` (0% CPU spin,
//!   < 0.2ms wakeup latency) and dispatches packets strictly by `stream_id = pkt._reserved`.
//! - Each active `stream_id` runs its OWN `stream-dec-{id}` worker thread (MMCSS `"Games"`, own
//!   `MfH264Decoder` sharing the MTA `IMFDXGIDeviceManager`).
//! - Thus Phone #1, #2, #3, #4 decode H.264 IN PARALLEL with ZERO blocking of the `winit` UI thread
//!   and ZERO cross-stream stutter!

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use promirror_ipc::protocol::{KIND_H264_AU, KIND_H264_EXTRADATA, KIND_STREAM_RESET, PKT_FLAG_KEYFRAME};
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::sps::{
    avcc_extradata_to_annexb, avcc_packet_to_annexb, is_annexb, patch_annexb_sps_zero_reorder,
};
use promirror_media::mf_decoder::{DecodedSurface, MfH264Decoder};
use promirror_media::scheduling::MmcssGuard;
use windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager;
use winit::event_loop::EventLoopProxy;

/// Sound MTA COM wrapper (`COINIT_MULTITHREADED` + `ID3D11Multithread::SetMultithreadProtected(true)`).
pub struct SendBox<T>(pub T);
unsafe impl<T> Send for SendBox<T> {}

#[derive(Debug, Clone, Copy)]
pub enum AppWakeEvent {
    VideoReady,
}

pub struct DecodedFrameEvent {
    pub stream_id: u32,
    pub surface: SendBox<DecodedSurface>,
    pub visible_w: u32,
    pub visible_h: u32,
    pub full_range: bool,
    pub hw_active: bool,
    pub dec_ms: f64,
    pub capture_qpc: i64,
}

struct StreamPkt {
    kind: u32,
    flags: u32,
    capture_qpc: i64,
    data: Vec<u8>,
}

pub struct VideoDecodePool {
    stop: Arc<AtomicBool>,
    pub frames_rx: mpsc::Receiver<DecodedFrameEvent>,
    demux_thread: Option<JoinHandle<()>>,
}

impl VideoDecodePool {
    pub fn start(
        consumer: ShmRingConsumer,
        dxgi_manager: Option<IMFDXGIDeviceManager>,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (frames_tx, frames_rx) = mpsc::channel::<DecodedFrameEvent>();
        let stop_bg = stop.clone();
        let dxgi_send = dxgi_manager.map(SendBox);

        let demux_thread = thread::Builder::new()
            .name("pm-video-demux".into())
            .spawn(move || {
                let _mmcss = MmcssGuard::enter("Games");
                let mut pkt_buf: Vec<u8> = Vec::with_capacity(512 * 1024);
                let mut workers: HashMap<u32, mpsc::SyncSender<StreamPkt>> = HashMap::new();

                while !stop_bg.load(Ordering::Acquire) {
                    let mut popped_any = false;
                    while let Some(pkt) = consumer.try_pop(&mut pkt_buf) {
                        popped_any = true;
                        let sid = if pkt._reserved != 0 { pkt._reserved } else { 1 };

                        if pkt.kind == KIND_STREAM_RESET && pkt.payload_len == 0 {
                            if let Some(tx) = workers.get(&sid) {
                                let _ = tx.try_send(StreamPkt {
                                    kind: KIND_STREAM_RESET,
                                    flags: 0,
                                    capture_qpc: pkt.capture_qpc,
                                    data: Vec::new(),
                                });
                            }
                            continue;
                        }

                        if pkt.kind != KIND_H264_AU && pkt.kind != KIND_H264_EXTRADATA {
                            continue;
                        }

                        let tx = workers.entry(sid).or_insert_with(|| {
                            spawn_stream_worker(
                                sid,
                                dxgi_send.as_ref().map(|m| SendBox(m.0.clone())),
                                frames_tx.clone(),
                                proxy.clone(),
                                stop_bg.clone(),
                            )
                        });

                        let msg = StreamPkt {
                            kind: pkt.kind,
                            flags: pkt.flags,
                            capture_qpc: pkt.capture_qpc,
                            data: pkt_buf.clone(),
                        };

                        // Keep bounded queue per stream (capacity 48) so one stalled stream can
                        // never block the demuxer from feeding the other phones!
                        if tx.try_send(msg).is_err() {
                            tracing::debug!(sid, "per-stream decode queue full, dropping packet");
                        }
                    }

                    if !popped_any {
                        if consumer.is_shutdown() {
                            break;
                        }
                        let _ = consumer.wait_for_data(8);
                    }
                }
                // Drop worker senders so all per-stream decode threads exit cleanly.
                workers.clear();
            })
            .ok();

        Self {
            stop,
            frames_rx,
            demux_thread,
        }
    }
}

impl Drop for VideoDecodePool {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.demux_thread.take() {
            let _ = h.join();
        }
    }
}

fn spawn_stream_worker(
    stream_id: u32,
    dxgi_mgr: Option<SendBox<IMFDXGIDeviceManager>>,
    frames_tx: mpsc::Sender<DecodedFrameEvent>,
    proxy: EventLoopProxy<AppWakeEvent>,
    stop: Arc<AtomicBool>,
) -> mpsc::SyncSender<StreamPkt> {
    let (tx, rx) = mpsc::sync_channel::<StreamPkt>(48);
    let _ = thread::Builder::new()
        .name(format!("pm-dec-{stream_id}"))
        .spawn(move || {
            let _mmcss = MmcssGuard::enter("Games");
            let mut decoder: Option<MfH264Decoder> = None;
            let mut cached_sps_pps: Vec<u8> = Vec::with_capacity(256);
            let mut annexb_scratch: Vec<u8> = Vec::with_capacity(256 * 1024);
            let mut au_combined: Vec<u8> = Vec::with_capacity(256 * 1024);
            let mut decoded_batch: Vec<DecodedSurface> = Vec::with_capacity(4);
            let mut in_flight_qpc: VecDeque<(i64, i64)> = VecDeque::with_capacity(32);
            let mut full_range = true;
            let mut monotonic_idx: i64 = 0;

            while !stop.load(Ordering::Acquire) {
                let first = match rx.recv() {
                    Ok(p) => p,
                    Err(_) => break,
                };

                // Process `first`, and if a burst of stale packets accumulated on this stream,
                // drain through them quickly while emitting only the newest decoded surface!
                let mut latest_to_emit: Option<DecodedFrameEvent> = None;
                let mut cur_opt = Some(first);
                let mut burst = 0u32;

                while let Some(pkt) = cur_opt.take() {
                    burst += 1;
                    match pkt.kind {
                        KIND_H264_EXTRADATA => {
                            if let Some((ab, sps)) = avcc_extradata_to_annexb(&pkt.data) {
                                if let Some(info) = sps {
                                    full_range = info.full_range.unwrap_or(true);
                                }
                                cached_sps_pps = ab;
                            } else if is_annexb(&pkt.data) {
                                let (patched, info_opt, _) = patch_annexb_sps_zero_reorder(&pkt.data);
                                if let Some(info) = info_opt {
                                    full_range = info.full_range.unwrap_or(true);
                                }
                                cached_sps_pps = if !patched.is_empty() { patched } else { pkt.data };
                            }
                        }
                        KIND_STREAM_RESET => {
                            if let Some(dec) = decoder.as_mut() {
                                dec.flush();
                            }
                            in_flight_qpc.clear();
                        }
                        KIND_H264_AU => {
                            if decoder.is_none() {
                                let mgr_ref = dxgi_mgr.as_ref().map(|m| &m.0);
                                match MfH264Decoder::new(mgr_ref, 1920, 1080) {
                                    Ok(d) => decoder = Some(d),
                                    Err(e) => {
                                        tracing::error!(stream_id, err = %e, "worker MfH264Decoder init failed");
                                        continue;
                                    }
                                }
                            }
                            let Some(dec) = decoder.as_mut() else {
                                continue;
                            };

                            let raw_au: &[u8] = if pkt.data.len() >= 4
                                && pkt.data[0] == 0
                                && pkt.data[1] == 0
                                && pkt.data[2] == 0
                                && pkt.data[3] == 1
                            {
                                &pkt.data
                            } else {
                                let (_, sps) = avcc_packet_to_annexb(&pkt.data, &mut annexb_scratch);
                                if let Some(info) = sps {
                                    full_range = info.full_range.unwrap_or(true);
                                }
                                &annexb_scratch
                            };

                            let is_kf = (pkt.flags & PKT_FLAG_KEYFRAME) != 0;
                            let data: &[u8] = if is_kf
                                && !cached_sps_pps.is_empty()
                                && promirror_ipc::sps::find_sps_in_annexb(raw_au).is_none()
                            {
                                au_combined.clear();
                                au_combined.extend_from_slice(&cached_sps_pps);
                                au_combined.extend_from_slice(raw_au);
                                &au_combined
                            } else {
                                raw_au
                            };

                            let t0 = Instant::now();
                            decoded_batch.clear();
                            monotonic_idx += 1;
                            let pts_us = monotonic_idx * 16_667;
                            if in_flight_qpc.len() >= 32 {
                                in_flight_qpc.pop_front();
                            }
                            in_flight_qpc.push_back((pts_us, pkt.capture_qpc));

                            if dec.feed_annexb_and_drain(data, pts_us, &mut decoded_batch).is_ok() {
                                let dec_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                let hw_active = dec.is_hw_active();
                                for surf in decoded_batch.drain(..) {
                                    let (vw, vh, s_pts) = match &surf {
                                        DecodedSurface::D3d11 {
                                            visible_width,
                                            visible_height,
                                            pts_us,
                                            ..
                                        }
                                        | DecodedSurface::CpuNv12 {
                                            visible_width,
                                            visible_height,
                                            pts_us,
                                            ..
                                        } => (*visible_width, *visible_height, *pts_us),
                                    };
                                    let mut cap = pkt.capture_qpc;
                                    while let Some(&(qp, qc)) = in_flight_qpc.front() {
                                        in_flight_qpc.pop_front();
                                        cap = qc;
                                        if qp >= s_pts {
                                            break;
                                        }
                                    }
                                    latest_to_emit = Some(DecodedFrameEvent {
                                        stream_id,
                                        surface: SendBox(surf),
                                        visible_w: vw,
                                        visible_h: vh,
                                        full_range,
                                        hw_active,
                                        dec_ms,
                                        capture_qpc: cap,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }

                    // If packets are fresh (< 35ms old) and we already decoded a frame, emit immediately!
                    // Only coalesce multiple packets when catching up on stale backlog (> 35ms old).
                    let age_ms = qpc_delta_ms(pkt.capture_qpc, qpc_now());
                    if latest_to_emit.is_some() && (age_ms < 35.0 || burst >= 4) {
                        break;
                    }
                    cur_opt = rx.try_recv().ok();
                }

                if let Some(ev) = latest_to_emit {
                    if frames_tx.send(ev).is_err() {
                        break;
                    }
                    let _ = proxy.send_event(AppWakeEvent::VideoReady);
                }
            }
        });
    tx
}
