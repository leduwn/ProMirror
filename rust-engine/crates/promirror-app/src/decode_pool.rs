//! Turns H.264 packets into decoded pictures: one thread per phone, so that a phone with a bad
//! connection never holds up the others.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_core::latency::DelayTrend;
use promirror_ipc::protocol::{
    KIND_H264_AU, KIND_H264_EXTRADATA, KIND_STREAM_RESET, PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME,
};
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::sps::{find_sps_in_annexb, is_annexb};
use promirror_media::mf_decoder::{DecodedSurface, MfH264Decoder};
use promirror_media::scheduling::{qpc_to_ns, MmcssGuard};
use windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager;

use crate::frames::{DecodedFrame, FrameHub, StreamHealth};

/// Packets a phone may be behind by before its picture is given up: about four seconds. AirPlay
/// sends one IDR per session, so losing a single packet freezes the picture, while decoding
/// catches up at several hundred frames a second.
const BACKLOG: usize = 240;
const DECODER_STALL: Duration = Duration::from_secs(1);
const STALLED_VIDEO_PACKETS: u32 = 24;
/// Consecutive errors after which the decoder is considered broken rather than its input.
const MAX_DECODE_ERRORS: u32 = 4;
/// Closed streams whose late packets are still ignored.
const REMEMBER_CLOSED: usize = 64;
/// A jump this large in a phone's timestamps is a restarted clock, not a slow network.
const CLOCK_JUMP_MS: f64 = 5_000.0;

struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}
unsafe impl<T> Sync for SendBox<T> {}

struct StreamPkt {
    kind: u32,
    flags: u32,
    capture_qpc: i64,
    data: Vec<u8>,
}

fn admit_video(needs_idr: &mut bool, flags: u32) -> Option<u32> {
    *needs_idr |= flags & PKT_FLAG_DISCONTINUITY != 0;
    if !*needs_idr {
        return Some(flags);
    }
    (flags & PKT_FLAG_KEYFRAME != 0).then_some(flags | PKT_FLAG_DISCONTINUITY)
}

fn stalled(no_output: Option<(Instant, u32)>, now: Instant) -> bool {
    no_output.is_some_and(|(since, packets)| {
        packets >= STALLED_VIDEO_PACKETS && now.saturating_duration_since(since) >= DECODER_STALL
    })
}

/// The GPU decoders run on. Replaced as a whole when the device is lost.
pub struct DecodeDevice {
    current: Mutex<(u64, Option<SendBox<IMFDXGIDeviceManager>>)>,
    generation: AtomicU64,
}

impl DecodeDevice {
    fn new(manager: Option<IMFDXGIDeviceManager>) -> Self {
        Self { current: Mutex::new((0, manager.map(SendBox))), generation: AtomicU64::new(0) }
    }

    fn replace(&self, manager: Option<IMFDXGIDeviceManager>) -> u64 {
        let mut current = self.current.lock().unwrap();
        *current = (current.0 + 1, manager.map(SendBox));
        self.generation.store(current.0, Ordering::Release);
        current.0
    }

    fn get(&self) -> (u64, Option<IMFDXGIDeviceManager>) {
        let current = self.current.lock().unwrap();
        (current.0, current.1.as_ref().map(|m| m.0.clone()))
    }
}

struct Worker {
    tx: mpsc::SyncSender<StreamPkt>,
    stop: Arc<AtomicBool>,
    needs_idr: bool,
    handle: JoinHandle<()>,
    arrival: ArrivalStats,
    trend: DelayTrend<30>,
    health: Arc<StreamHealth>,
}

impl Worker {
    /// Queues a packet without ever waiting. `false` means the worker is gone.
    fn push(&mut self, kind: u32, flags: u32, capture_qpc: i64, data: Vec<u8>) -> bool {
        let is_video = kind == KIND_H264_AU;
        let flags = if is_video {
            let Some(flags) = admit_video(&mut self.needs_idr, flags) else {
                self.health.freeze();
                return true;
            };
            flags
        } else {
            flags
        };
        match self.tx.try_send(StreamPkt { kind, flags, capture_qpc, data }) {
            Ok(()) => {
                if is_video && flags & PKT_FLAG_KEYFRAME != 0 {
                    self.needs_idr = false;
                }
                true
            }
            Err(mpsc::TrySendError::Full(_)) => {
                tracing::warn!("decoder is {BACKLOG} packets behind; waiting for a keyframe");
                self.needs_idr = true;
                self.health.freeze();
                true
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }
}

#[derive(Default)]
struct ArrivalStats {
    window_start: i64,
    last_capture: i64,
    long_gaps: u32,
    short_gaps: u32,
    max_gap_ms: f64,
    frames: u32,
    last_pts: Option<i64>,
    pts_steps: u32,
    pts_repeated: u32,
    pts_backwards: u32,
    pts_total_step: f64,
    pts_max_step: i64,
}

impl ArrivalStats {
    fn record(&mut self, stream_id: u32, capture: i64, pts: i64, bytes: u32) {
        if self.window_start == 0 {
            self.window_start = capture;
        }
        let pts_step = self
            .last_pts
            .replace(pts)
            .map(|last| pts.saturating_sub(last));
        match pts_step {
            Some(step) if step > 0 => {
                self.pts_steps += 1;
                self.pts_total_step += step as f64;
                self.pts_max_step = self.pts_max_step.max(step);
            }
            Some(0) => self.pts_repeated += 1,
            Some(_) => self.pts_backwards += 1,
            None => {}
        }
        if self.last_capture != 0 && capture >= self.last_capture {
            let gap = qpc_delta_ms(self.last_capture, capture);
            self.long_gaps += u32::from(gap > 25.0);
            self.short_gaps += u32::from(gap < 8.0);
            self.max_gap_ms = self.max_gap_ms.max(gap);
            if gap > 25.0 {
                tracing::debug!(
                    stream_id,
                    gap_ms = gap,
                    dispatch_ms = qpc_delta_ms(capture, qpc_now()),
                    ?pts_step,
                    bytes,
                    "video arrival gap"
                );
            }
        }
        self.last_capture = capture;
        self.frames += 1;
        let elapsed_ms = qpc_delta_ms(self.window_start, capture);
        if elapsed_ms >= 1_000.0 {
            tracing::debug!(
                stream_id,
                samples = self.frames,
                elapsed_ms,
                gaps_over_25ms = self.long_gaps,
                gaps_under_8ms = self.short_gaps,
                max_gap_ms = self.max_gap_ms,
                pts_steps = self.pts_steps,
                pts_repeated = self.pts_repeated,
                pts_backwards = self.pts_backwards,
                mean_pts_step = self.pts_total_step / f64::from(self.pts_steps.max(1)),
                max_pts_step = self.pts_max_step,
                "video arrival statistics"
            );
            *self = Self {
                window_start: capture,
                last_capture: capture,
                last_pts: Some(pts),
                ..Self::default()
            };
        }
    }
}

/// A decode thread fed directly by a receiver in this process.
pub struct DirectVideoStream {
    stream_id: u32,
    hub: Arc<FrameHub>,
    worker: Option<Worker>,
}

impl DirectVideoStream {
    /// Queues an Annex-B access unit, parameter sets, or stream reset.
    pub fn push_packet(&mut self, kind: u32, flags: u32, capture_qpc: i64, data: Vec<u8>) {
        self.push_packet_with_pts(kind, flags, capture_qpc, 0, data);
    }

    /// Queues a packet and, when `pts_us > 0`, records real network transit jitter for `net_max`.
    pub fn push_packet_with_pts(
        &mut self,
        kind: u32,
        flags: u32,
        capture_qpc: i64,
        pts_us: i64,
        data: Vec<u8>,
    ) {
        if let Some(worker) = self.worker.as_mut() {
            if kind == KIND_STREAM_RESET {
                worker.needs_idr = true;
                return;
            }
            if kind == KIND_H264_AU && pts_us > 0 {
                let arrival_ms = qpc_to_ns(capture_qpc) as f64 / 1e6;
                worker
                    .health
                    .note_delay(worker.trend.record(arrival_ms, pts_us as f64 / 1e3));
                if tracing::enabled!(tracing::Level::DEBUG) {
                    worker
                        .arrival
                        .record(self.stream_id, capture_qpc, pts_us, data.len() as u32);
                }
            }
            worker.push(kind, flags, capture_qpc, data);
        }
    }
}

impl Drop for DirectVideoStream {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop.store(true, Ordering::Release);
            drop(worker.tx);
            let _ = worker.handle.join();
        }
        self.hub.remove(self.stream_id);
    }
}

/// Lets receivers in this process open decode streams without going through shared memory.
#[derive(Clone)]
pub struct DirectDecodeSpawner {
    device: Arc<DecodeDevice>,
    hub: Arc<FrameHub>,
}

impl DirectDecodeSpawner {
    /// `steady` marks a source whose frames already arrive evenly, such as a cable.
    pub fn open_stream(&self, stream_id: u32, steady: bool) -> Option<DirectVideoStream> {
        let worker = spawn_stream_worker(stream_id, steady, self.device.clone(), self.hub.clone())?;
        Some(DirectVideoStream { stream_id, hub: self.hub.clone(), worker: Some(worker) })
    }
}

pub struct VideoDecodePool {
    stop: Arc<AtomicBool>,
    hub: Arc<FrameHub>,
    device: Arc<DecodeDevice>,
    close_tx: mpsc::Sender<u32>,
    demux_thread: Option<JoinHandle<()>>,
}

impl VideoDecodePool {
    pub fn start(
        consumer: ShmRingConsumer,
        dxgi_manager: Option<IMFDXGIDeviceManager>,
        hub: Arc<FrameHub>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let device = Arc::new(DecodeDevice::new(dxgi_manager));
        let (close_tx, close_rx) = mpsc::channel();
        let demux_thread = {
            let (stop, device, hub) = (stop.clone(), device.clone(), hub.clone());
            thread::Builder::new()
                .name("pm-video-demux".into())
                .spawn(move || demux(consumer, &stop, &device, &hub, &close_rx))
                .expect("video demux thread")
        };
        Self { stop, hub, device, close_tx, demux_thread: Some(demux_thread) }
    }

    pub fn direct_spawner(&self) -> DirectDecodeSpawner {
        DirectDecodeSpawner { device: self.device.clone(), hub: self.hub.clone() }
    }

    pub fn close_stream(&self, id: u32) {
        let _ = self.close_tx.send(id);
    }

    /// Moves every decoder to a new GPU device and returns the number its frames carry. Each
    /// stream then needs a keyframe.
    pub fn replace_device(&self, manager: Option<IMFDXGIDeviceManager>) -> u64 {
        self.device.replace(manager)
    }
}

impl Drop for VideoDecodePool {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.demux_thread.take() {
            let _ = thread.join();
        }
    }
}

/// Hands each packet from the bridge to its stream's worker. Runs until `stop`: a bridge that
/// exits is replaced by another one that writes into the same ring.
fn demux(
    consumer: ShmRingConsumer,
    stop: &AtomicBool,
    device: &Arc<DecodeDevice>,
    hub: &Arc<FrameHub>,
    close_rx: &mpsc::Receiver<u32>,
) {
    let _mmcss = MmcssGuard::enter("Games");
    let mut pkt_buf = Vec::with_capacity(512 * 1024);
    let mut workers = HashMap::<u32, Worker>::new();
    let mut closed = VecDeque::<u32>::with_capacity(REMEMBER_CLOSED);
    let mut ring_drops = 0;
    while !stop.load(Ordering::Acquire) {
        while let Ok(id) = close_rx.try_recv() {
            if closed.len() == REMEMBER_CLOSED {
                closed.pop_front();
            }
            closed.push_back(id);
            if let Some(worker) = workers.remove(&id) {
                worker.stop.store(true, Ordering::Release);
                hub.remove(id);
            }
        }
        let dropped = consumer.dropped_packets();
        if dropped != ring_drops {
            tracing::warn!(dropped, "video packets lost between the bridge and the app");
            ring_drops = dropped;
        }

        let Some(pkt) = consumer.try_pop(&mut pkt_buf) else {
            let _ = consumer.wait_for_data(8);
            continue;
        };
        let id = pkt._reserved;
        if id == 0 || closed.contains(&id) {
            continue;
        }
        if pkt.kind == KIND_STREAM_RESET {
            if let Some(worker) = workers.get_mut(&id) {
                worker.needs_idr = true;
            }
            continue;
        }
        if pkt.kind != KIND_H264_AU && pkt.kind != KIND_H264_EXTRADATA {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = workers.entry(id) {
            let Some(worker) = spawn_stream_worker(id, false, device.clone(), hub.clone()) else {
                continue;
            };
            entry.insert(worker);
        }

        let worker = workers.get_mut(&id).unwrap();
        if pkt.kind == KIND_H264_AU && pkt.pts_us > 0 {
            let arrival_ms = qpc_to_ns(pkt.capture_qpc) as f64 / 1e6;
            worker.health.note_delay(worker.trend.record(arrival_ms, pkt.pts_us as f64 / 1e3));
            if tracing::enabled!(tracing::Level::DEBUG) {
                worker.arrival.record(id, pkt.capture_qpc, pkt.pts_us, pkt.payload_len);
            }
        }
        if !worker.push(pkt.kind, pkt.flags, pkt.capture_qpc, std::mem::take(&mut pkt_buf)) {
            // The thread ended unexpectedly; the next packet starts another one.
            tracing::error!(id, "video decode thread stopped; starting it again");
            workers.remove(&id);
        }
    }
    for (_, worker) in workers {
        worker.stop.store(true, Ordering::Release);
        drop(worker.tx);
        let _ = worker.handle.join();
    }
}

fn spawn_stream_worker(
    stream_id: u32,
    steady: bool,
    device: Arc<DecodeDevice>,
    hub: Arc<FrameHub>,
) -> Option<Worker> {
    let (tx, rx) = mpsc::sync_channel::<StreamPkt>(BACKLOG);
    let stop = Arc::new(AtomicBool::new(false));
    let health = hub.open(stream_id, steady);
    let handle = {
        let (stop, health) = (stop.clone(), health.clone());
        thread::Builder::new()
            .name(format!("pm-dec-{stream_id}"))
            .spawn(move || {
                let _mmcss = MmcssGuard::enter("Games");
                StreamDecoder::new(stream_id, device, hub, health).run(&rx, &stop);
            })
            .map_err(|error| tracing::error!(stream_id, %error, "cannot spawn H.264 worker"))
            .ok()?
    };
    Some(Worker {
        tx,
        stop,
        needs_idr: true,
        handle,
        arrival: ArrivalStats::default(),
        trend: DelayTrend::new(CLOCK_JUMP_MS),
        health,
    })
}

struct StreamDecoder {
    stream_id: u32,
    device: Arc<DecodeDevice>,
    hub: Arc<FrameHub>,
    health: Arc<StreamHealth>,
    decoder: Option<MfH264Decoder>,
    /// Device the decoder was made on.
    generation: u64,
    sps_pps: Vec<u8>,
    combined: Vec<u8>,
    decoded: Vec<DecodedSurface>,
    /// Decoder timestamp and arrival time of each access unit still inside the decoder.
    capture_times: VecDeque<(i64, i64)>,
    decode_pts: i64,
    full_range: bool,
    /// True once at least one packet has been fed to `decoder`, so an initial `PKT_FLAG_DISCONTINUITY`
    /// on the very first IDR never tears down a freshly pre-warmed hardware decoder.
    decoder_used: bool,
    no_output: Option<(Instant, u32)>,
    errors: u32,
}

impl StreamDecoder {
    fn new(
        stream_id: u32,
        device: Arc<DecodeDevice>,
        hub: Arc<FrameHub>,
        health: Arc<StreamHealth>,
    ) -> Self {
        Self {
            stream_id,
            device,
            hub,
            health,
            decoder: None,
            generation: 0,
            sps_pps: Vec::new(),
            combined: Vec::new(),
            decoded: Vec::with_capacity(4),
            capture_times: VecDeque::with_capacity(32),
            decode_pts: 0,
            full_range: true,
            decoder_used: false,
            no_output: None,
            errors: 0,
        }
    }

    fn run(&mut self, rx: &mpsc::Receiver<StreamPkt>, stop: &AtomicBool) {
        while let Ok(pkt) = rx.recv() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if pkt.kind == KIND_STREAM_RESET {
                self.reset();
                continue;
            }
            if pkt.kind == KIND_H264_EXTRADATA {
                if is_annexb(&pkt.data) {
                    self.sps_pps = pkt.data;
                    // Pre-warm hardware D3D11VA decoder as soon as SPS/PPS arrives so it is
                    // already initialized before the first IDR finishes downloading over Wi-Fi.
                    if self.decoder.is_none() {
                        if let Some(info) = find_sps_in_annexb(&self.sps_pps) {
                            self.full_range = info.full_range.unwrap_or(true);
                            let (generation, manager) = self.device.get();
                            if let Ok(decoder) =
                                MfH264Decoder::new(manager.as_ref(), info.width, info.height)
                            {
                                self.decoder = Some(decoder);
                                self.generation = generation;
                                self.decoder_used = false;
                            }
                        }
                    }
                }
                continue;
            }
            self.decode(&pkt, stop);
        }
    }

    fn reset(&mut self) {
        self.decoder = None;
        self.decoder_used = false;
        self.capture_times.clear();
        self.no_output = None;
        self.errors = 0;
    }

    fn decode(&mut self, pkt: &StreamPkt, stop: &AtomicBool) {
        let stream_id = self.stream_id;
        let keyframe = pkt.flags & PKT_FLAG_KEYFRAME != 0;
        if (pkt.flags & PKT_FLAG_DISCONTINUITY != 0 && self.decoder_used)
            || self.generation != self.device.generation.load(Ordering::Acquire)
        {
            self.reset();
        }
        if stalled(self.no_output, Instant::now()) {
            self.health.freeze();
            if keyframe {
                tracing::warn!(stream_id, "video decoder stopped producing frames; rebuilding");
                self.reset();
            }
        }
        if self.decoder.is_none() && !keyframe {
            self.health.freeze();
            return;
        }
        // The bridge converts AVCC. USB Annex-B allows either start-code length.
        if !is_annexb(&pkt.data) {
            tracing::warn!(stream_id, "invalid H.264 access unit; waiting for a keyframe");
            self.reset();
            self.health.freeze();
            return;
        }

        let mut data = pkt.data.as_slice();
        let mut geometry = None;
        if keyframe {
            geometry = find_sps_in_annexb(data);
            if geometry.is_none() && !self.sps_pps.is_empty() {
                self.combined.clear();
                self.combined.extend_from_slice(&self.sps_pps);
                self.combined.extend_from_slice(data);
                data = &self.combined;
                geometry = find_sps_in_annexb(&self.sps_pps);
            }
            if let Some(info) = geometry.as_ref() {
                self.full_range = info.full_range.unwrap_or(true);
            }
        }
        if self.decoder.is_none() {
            let (generation, manager) = self.device.get();
            let (w, h) = geometry.map_or((1920, 1080), |info| (info.width, info.height));
            match MfH264Decoder::new(manager.as_ref(), w, h) {
                Ok(decoder) => {
                    self.decoder = Some(decoder);
                    self.generation = generation;
                }
                Err(error) => {
                    tracing::warn!(stream_id, %error, "H.264 decoder initialization failed");
                    self.health.freeze();
                    return;
                }
            }
        }
        let Some(decoder) = self.decoder.as_mut() else { return };
        self.decoder_used = true;

        self.decode_pts += 16_667;
        if self.capture_times.len() == 32 {
            self.capture_times.pop_front();
        }
        self.capture_times.push_back((self.decode_pts, pkt.capture_qpc));
        let started = Instant::now();
        self.decoded.clear();
        if let Err(error) = decoder.feed_annexb_and_drain(data, self.decode_pts, &mut self.decoded) {
            self.errors += 1;
            tracing::warn!(stream_id, %error, errors = self.errors, "H.264 decoding failed");
            // One damaged access unit leaves a blemish; giving the decoder up freezes the picture
            // until the next keyframe, which AirPlay does not send by itself.
            if self.errors >= MAX_DECODE_ERRORS {
                self.reset();
                self.health.freeze();
                return;
            }
        }
        if self.decoded.is_empty() {
            let (_, packets) = self.no_output.get_or_insert((started, 0));
            *packets = packets.saturating_add(1);
            return;
        }
        self.no_output = None;
        self.errors = 0;
        self.health.live();

        let decoded_qpc = qpc_now();
        let decode_ms = started.elapsed().as_secs_f64() * 1000.0;
        for surface in self.decoded.drain(..) {
            let (width, height, pts, hardware) = match &surface {
                DecodedSurface::D3d11 { visible_width, visible_height, pts_us, .. } => {
                    (*visible_width, *visible_height, *pts_us, true)
                }
                DecodedSurface::CpuNv12 { visible_width, visible_height, pts_us, .. } => {
                    (*visible_width, *visible_height, *pts_us, false)
                }
            };
            let capture_qpc = self
                .capture_times
                .iter()
                .position(|(time, _)| *time == pts)
                .and_then(|i| self.capture_times.remove(i))
                .map_or(pkt.capture_qpc, |(_, capture)| capture);
            let frame = DecodedFrame {
                stream_id,
                surface,
                width,
                height,
                full_range: self.full_range,
                hardware,
                capture_qpc,
                decoded_qpc,
                generation: self.generation,
            };
            self.hub.push(frame, stop);
        }
        self.hub.note_decode_time(stream_id, decode_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoder_is_stalled_only_after_sustained_input_without_output() {
        let start = Instant::now();
        let after = start + DECODER_STALL;
        assert!(!stalled(None, after));
        assert!(!stalled(Some((start, 1)), after));
        assert!(!stalled(Some((start, STALLED_VIDEO_PACKETS)), start));
        assert!(stalled(Some((start, STALLED_VIDEO_PACKETS)), after));
    }

    #[test]
    fn a_gap_requires_an_idr_until_one_is_enqueued() {
        let mut needs_idr = false;
        assert_eq!(admit_video(&mut needs_idr, 0), Some(0));
        assert_eq!(admit_video(&mut needs_idr, PKT_FLAG_DISCONTINUITY), None);
        assert_eq!(admit_video(&mut needs_idr, 0), None);
        assert_eq!(
            admit_video(&mut needs_idr, PKT_FLAG_KEYFRAME),
            Some(PKT_FLAG_KEYFRAME | PKT_FLAG_DISCONTINUITY)
        );
        assert!(needs_idr);
    }
}
