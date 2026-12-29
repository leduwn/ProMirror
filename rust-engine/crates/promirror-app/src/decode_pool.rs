use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_ipc::protocol::{
    KIND_H264_AU, KIND_H264_EXTRADATA, KIND_STREAM_RESET, PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME,
};
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::sps::{find_sps_in_annexb, is_annexb};
use promirror_media::mf_decoder::{DecodedSurface, MfH264Decoder};
use promirror_media::scheduling::MmcssGuard;
use windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager;
use winit::event_loop::EventLoopProxy;

const STALE_FRAME: Duration = Duration::from_millis(30);
/// AirPlay Wi-Fi frames arrive with normal jitter (7-25ms); only separate true TCP-coalesced
/// bursts (< 6ms apart) instead of holding every normal frame and adding standing latency.
const AIRPLAY_MIN_SPACING: Duration = Duration::from_millis(6);
const AIRPLAY_MAX_HOLD: Duration = Duration::from_millis(6);
/// USB CMIO frames arrive smoothly paced from iOS hardware; release immediately for <1ms E2E.
const USB_MIN_SPACING: Duration = Duration::ZERO;
const USB_MAX_HOLD: Duration = Duration::ZERO;
const DECODER_STALL: Duration = Duration::from_secs(1);
const STALLED_VIDEO_PACKETS: u32 = 24;

// The decoder and renderer use the MTA and a multithread-protected D3D11 device.
struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}
unsafe impl<T> Sync for SendBox<T> {}

#[derive(Debug, Clone, Copy)]
pub enum AppWakeEvent {
    VideoReady,
    BridgeEvent,
}

pub struct DecodedFrameEvent {
    pub stream_id: u32,
    pub surface: DecodedSurface,
    pub visible_w: u32,
    pub visible_h: u32,
    pub full_range: bool,
    pub hw_active: bool,
    pub capture_qpc: i64,
    pub decoded_qpc: i64,
}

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

fn stalled_at_idr(keyframe: bool, no_output: Option<(Instant, u32)>, now: Instant) -> bool {
    keyframe
        && no_output.is_some_and(|(since, packets)| {
            packets >= STALLED_VIDEO_PACKETS
                && now.saturating_duration_since(since) >= DECODER_STALL
        })
}

struct Worker {
    tx: mpsc::SyncSender<StreamPkt>,
    stop: Arc<AtomicBool>,
    needs_idr: bool,
    handle: JoinHandle<()>,
    arrival: ArrivalStats,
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

struct FrameQueue<T> {
    frames: VecDeque<(Instant, T)>,
    last_release: Option<Instant>,
    received: u64,
    dropped: u64,
    decode_ms: f64,
}

impl<T> Default for FrameQueue<T> {
    fn default() -> Self {
        Self {
            frames: VecDeque::with_capacity(2),
            last_release: None,
            received: 0,
            dropped: 0,
            decode_ms: 0.0,
        }
    }
}

impl<T> FrameQueue<T> {
    fn push(&mut self, frame: T, decode_ms: f64, decoded_at: Instant) -> bool {
        let was_empty = self.frames.is_empty();
        if self.frames.len() == 2 {
            self.frames.pop_front();
            self.dropped += 1;
        }
        self.frames.push_back((decoded_at, frame));
        self.received += 1;
        self.decode_ms += decode_ms;
        was_empty
    }

    fn deadline(&self, via_usb: bool) -> Option<Instant> {
        let (decoded_at, _) = self.frames.front()?;
        let (spacing, cap) = if via_usb {
            if USB_MIN_SPACING.is_zero() || USB_MAX_HOLD.is_zero() {
                return None;
            }
            (USB_MIN_SPACING, USB_MAX_HOLD)
        } else {
            (AIRPLAY_MIN_SPACING, AIRPLAY_MAX_HOLD)
        };
        self.last_release
            .map(|last| (last + spacing).min(*decoded_at + cap))
    }

    fn take(&mut self, now: Instant, via_usb: bool) -> (Option<T>, Option<Instant>) {
        if let Some(due) = self.deadline(via_usb).filter(|due| *due > now) {
            return (None, Some(due));
        }
        let Some((decoded_at, first)) = self.frames.pop_front() else {
            return (None, None);
        };
        self.last_release = Some(now);
        if now.duration_since(decoded_at) >= STALE_FRAME {
            if let Some((_, newest)) = self.frames.pop_back() {
                self.dropped += 1 + self.frames.len() as u64;
                self.frames.clear();
                return (Some(newest), None);
            }
        }
        (Some(first), self.deadline(via_usb))
    }
}

type FrameMailbox = Arc<Mutex<HashMap<u32, FrameQueue<SendBox<DecodedFrameEvent>>>>>;

pub struct ReadyFrame {
    pub frame: DecodedFrameEvent,
    pub received: u64,
    pub dropped: u64,
    pub decode_ms: f64,
}

pub struct DirectVideoStream {
    stream_id: u32,
    frames: FrameMailbox,
    worker: Option<Worker>,
}

impl DirectVideoStream {
    /// Push an Annex-B H.264 access unit or extradata packet directly into this stream's
    /// dedicated D3D11VA hardware decoder worker (zero SHM / IPC hop).
    pub fn push_packet(&mut self, kind: u32, flags: u32, capture_qpc: i64, data: Vec<u8>) {
        let Some(worker) = self.worker.as_mut() else {
            return;
        };
        let is_video = kind == KIND_H264_AU;
        let effective_flags = if is_video {
            let Some(f) = admit_video(&mut worker.needs_idr, flags) else {
                return;
            };
            f
        } else {
            flags
        };
        match worker.tx.try_send(StreamPkt {
            kind,
            flags: effective_flags,
            capture_qpc,
            data,
        }) {
            Ok(()) if is_video && effective_flags & PKT_FLAG_KEYFRAME != 0 => {
                worker.needs_idr = false;
            }
            Ok(()) => {}
            Err(_) => {
                worker.needs_idr = true;
            }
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
        if let Ok(mut guard) = self.frames.lock() {
            guard.remove(&self.stream_id);
        }
    }
}

/// Thread-safe handle allowing native 64-bit receivers (e.g. `promirror-usb-ios`) to open
/// zero-IPC hardware decode streams directly inside [`VideoDecodePool`].
#[derive(Clone)]
pub struct DirectDecodeSpawner {
    dxgi: Option<Arc<SendBox<IMFDXGIDeviceManager>>>,
    frames: FrameMailbox,
    proxy: EventLoopProxy<AppWakeEvent>,
}

impl DirectDecodeSpawner {
    pub fn open_stream(&self, stream_id: u32) -> Option<DirectVideoStream> {
        let worker = spawn_stream_worker(
            stream_id,
            self.dxgi.as_ref().map(|m| SendBox(m.0.clone())),
            self.frames.clone(),
            self.proxy.clone(),
        )?;
        Some(DirectVideoStream {
            stream_id,
            frames: self.frames.clone(),
            worker: Some(worker),
        })
    }
}

pub struct VideoDecodePool {
    stop: Arc<AtomicBool>,
    frames: FrameMailbox,
    dxgi_shared: Option<Arc<SendBox<IMFDXGIDeviceManager>>>,
    proxy: EventLoopProxy<AppWakeEvent>,
    close_tx: mpsc::Sender<u32>,
    demux_thread: Option<JoinHandle<()>>,
}

impl VideoDecodePool {
    pub fn start(
        consumer: ShmRingConsumer,
        dxgi_manager: Option<IMFDXGIDeviceManager>,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let frames: FrameMailbox = Arc::new(Mutex::new(HashMap::new()));
        let (close_tx, close_rx) = mpsc::channel();
        let stop_bg = stop.clone();
        let frames_bg = frames.clone();
        let dxgi_shared = dxgi_manager.map(|m| Arc::new(SendBox(m)));
        let dxgi_send = dxgi_shared.as_ref().map(|m| SendBox(m.0.clone()));
        let proxy_bg = proxy.clone();
        let demux_thread = thread::Builder::new()
            .name("pm-video-demux".into())
            .spawn(move || {
                let _mmcss = MmcssGuard::enter("Games");
                let mut pkt_buf = Vec::with_capacity(512 * 1024);
                let mut workers = HashMap::<u32, Worker>::new();
                let mut closed = HashSet::new();
                let mut ring_drops = 0;
                while !stop_bg.load(Ordering::Acquire) {
                    while let Ok(id) = close_rx.try_recv() {
                        closed.insert(id);
                        if let Some(worker) = workers.remove(&id) {
                            worker.stop.store(true, Ordering::Release);
                        }
                        frames_bg.lock().unwrap().remove(&id);
                    }
                    let dropped = consumer.dropped_packets();
                    if dropped != ring_drops {
                        tracing::debug!(dropped, "video IPC packets dropped");
                        ring_drops = dropped;
                    }

                    let Some(pkt) = consumer.try_pop(&mut pkt_buf) else {
                        if consumer.is_shutdown() {
                            break;
                        }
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
                        let Some(worker) = spawn_stream_worker(
                            id,
                            dxgi_send.as_ref().map(|m| SendBox(m.0.clone())),
                            frames_bg.clone(),
                            proxy_bg.clone(),
                        ) else {
                            continue;
                        };
                        entry.insert(worker);
                    }

                    let worker = workers.get_mut(&id).unwrap();
                    let is_video = pkt.kind == KIND_H264_AU;
                    let flags = if is_video {
                        if tracing::enabled!(tracing::Level::DEBUG) {
                            worker
                                .arrival
                                .record(id, pkt.capture_qpc, pkt.pts_us, pkt.payload_len);
                        }
                        let Some(flags) = admit_video(&mut worker.needs_idr, pkt.flags) else {
                            continue;
                        };
                        flags
                    } else {
                        pkt.flags
                    };
                    let mut outgoing = Some(StreamPkt {
                        kind: pkt.kind,
                        flags,
                        capture_qpc: pkt.capture_qpc,
                        data: std::mem::take(&mut pkt_buf),
                    });
                    // AirPlay uses infinite-GOP H.264 (no periodic IDR until rotation).
                    // Never drop a P-frame during cold D3D11VA init (~100ms) or Wi-Fi bursts:
                    // wait briefly for the 0.8ms/frame hardware decoder to drain instead of
                    // setting `needs_idr = true` and freezing the video stream for 30+ seconds.
                    for _ in 0..100 {
                        let Some(packet_to_send) = outgoing.take() else {
                            break;
                        };
                        match worker.tx.try_send(packet_to_send) {
                            Ok(()) => {
                                if is_video && flags & PKT_FLAG_KEYFRAME != 0 {
                                    worker.needs_idr = false;
                                }
                                break;
                            }
                            Err(mpsc::TrySendError::Full(packet)) => {
                                outgoing = Some(packet);
                                if stop_bg.load(Ordering::Acquire) {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                            Err(mpsc::TrySendError::Disconnected(packet)) => {
                                outgoing = Some(packet);
                                break;
                            }
                        }
                    }
                    if let Some(unsent) = outgoing {
                        pkt_buf = unsent.data;
                        if !worker.needs_idr {
                            tracing::warn!(id, "decode queue saturated >200ms; recovering at next IDR");
                        }
                        worker.needs_idr = true;
                    }
                }
                for (_, worker) in workers {
                    worker.stop.store(true, Ordering::Release);
                    drop(worker.tx);
                    let _ = worker.handle.join();
                }
            })
            .expect("video demux thread");
        Self {
            stop,
            frames,
            dxgi_shared,
            proxy,
            close_tx,
            demux_thread: Some(demux_thread),
        }
    }

    pub fn direct_spawner(&self) -> DirectDecodeSpawner {
        DirectDecodeSpawner {
            dxgi: self.dxgi_shared.clone(),
            frames: self.frames.clone(),
            proxy: self.proxy.clone(),
        }
    }

    pub fn close_stream(&self, id: u32) {
        let _ = self.close_tx.send(id);
    }

    pub fn take_ready(
        &self,
        streams: &HashMap<u32, bool>,
        now: Instant,
    ) -> (Vec<ReadyFrame>, Option<Instant>) {
        let mut ready = Vec::new();
        let mut deadline: Option<Instant> = None;
        for (id, queue) in self.frames.lock().unwrap().iter_mut() {
            let Some(&via_usb) = streams.get(id) else {
                continue;
            };
            let (frame, next) = queue.take(now, via_usb);
            if let Some(next) = next {
                deadline = Some(deadline.map_or(next, |current| current.min(next)));
            }
            if let Some(SendBox(frame)) = frame {
                ready.push(ReadyFrame {
                    frame,
                    received: std::mem::take(&mut queue.received),
                    dropped: std::mem::take(&mut queue.dropped),
                    decode_ms: std::mem::take(&mut queue.decode_ms),
                });
            }
        }
        (ready, deadline)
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

fn spawn_stream_worker(
    stream_id: u32,
    dxgi_mgr: Option<SendBox<IMFDXGIDeviceManager>>,
    frames: FrameMailbox,
    proxy: EventLoopProxy<AppWakeEvent>,
) -> Option<Worker> {
    // 32-frame capacity (~530ms @ 60fps) absorbs cold D3D11VA init (~120ms) and Wi-Fi bursts
    // without dropping a single P-frame on infinite-GOP AirPlay streams.
    let (tx, rx) = mpsc::sync_channel::<StreamPkt>(32);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let handle = thread::Builder::new()
        .name(format!("pm-dec-{stream_id}"))
        .spawn(move || {
            let _mmcss = MmcssGuard::enter("Games");
            let mut decoder: Option<MfH264Decoder> = None;
            let mut sps_pps = Vec::new();
            let mut combined = Vec::new();
            let mut decoded = Vec::with_capacity(4);
            let mut capture_times = VecDeque::with_capacity(32);
            let mut decode_pts = 0;
            let mut full_range = true;
            let mut no_output = None::<(Instant, u32)>;

            while let Ok(pkt) = rx.recv() {
                if stop_bg.load(Ordering::Acquire) { break }
                if pkt.kind == KIND_H264_EXTRADATA {
                    if is_annexb(&pkt.data) { sps_pps = pkt.data }
                    continue;
                }
                if pkt.flags & PKT_FLAG_DISCONTINUITY != 0 {
                    decoder = None;
                    capture_times.clear();
                    no_output = None;
                }
                let keyframe = pkt.flags & PKT_FLAG_KEYFRAME != 0;
                if stalled_at_idr(keyframe, no_output, Instant::now()) {
                    tracing::warn!(stream_id, "video decoder stopped producing frames; rebuilding at IDR");
                    decoder = None;
                    capture_times.clear();
                    no_output = None;
                }
                if decoder.is_none() && !keyframe {
                    continue;
                }
                // The bridge converts AVCC. USB Annex-B allows either start-code length.
                if !is_annexb(&pkt.data) {
                    decoder = None;
                    capture_times.clear();
                    no_output = None;
                    tracing::debug!(stream_id, "invalid H.264 access unit; waiting for IDR");
                    continue;
                }

                let mut data = pkt.data.as_slice();
                let mut geometry = None;
                if keyframe {
                    geometry = find_sps_in_annexb(data);
                    if geometry.is_none() && !sps_pps.is_empty() {
                        combined.clear();
                        combined.extend_from_slice(&sps_pps);
                        combined.extend_from_slice(data);
                        data = &combined;
                        geometry = find_sps_in_annexb(&sps_pps);
                    }
                    if let Some(info) = geometry.as_ref() {
                        full_range = info.full_range.unwrap_or(true);
                    }
                }
                if decoder.is_none() {
                    let mgr = dxgi_mgr.as_ref().map(|m| &m.0);
                    let (w, h) = geometry.map_or((1920, 1080), |info| (info.width, info.height));
                    match MfH264Decoder::new(mgr, w, h) {
                        Ok(new_decoder) => decoder = Some(new_decoder),
                        Err(error) => {
                            tracing::warn!(stream_id, %error, "H.264 decoder initialization failed");
                            continue;
                        }
                    }
                }
                decode_pts += 16_667;
                if capture_times.len() == 32 { capture_times.pop_front(); }
                capture_times.push_back((decode_pts, pkt.capture_qpc));
                let started = Instant::now();
                decoded.clear();
                if let Err(error) = decoder.as_mut().unwrap().feed_annexb_and_drain(data, decode_pts, &mut decoded) {
                    tracing::warn!(stream_id, %error, "H.264 decoding failed; waiting for IDR");
                    decoder = None;
                    capture_times.clear();
                    decoded.clear();
                    no_output = None;
                    continue;
                }
                let decoded_at = Instant::now();
                if decoded.is_empty() {
                    let (_, packets) = no_output.get_or_insert((started, 0));
                    *packets = packets.saturating_add(1);
                    continue;
                }
                no_output = None;
                let decoded_qpc = qpc_now();
                let decode_ms = decoded_at.duration_since(started).as_secs_f64() * 1000.0 / decoded.len() as f64;
                let mut mailbox = frames.lock().unwrap();
                if stop_bg.load(Ordering::Acquire) { break }
                let mut wake = false;
                for surface in decoded.drain(..) {
                    let (visible_w, visible_h, pts, hw_active) = match &surface {
                        DecodedSurface::D3d11 { visible_width, visible_height, pts_us, .. } =>
                            (*visible_width, *visible_height, *pts_us, true),
                        DecodedSurface::CpuNv12 { visible_width, visible_height, pts_us, .. } =>
                            (*visible_width, *visible_height, *pts_us, false),
                    };
                    let capture_qpc = capture_times.iter().position(|(time, _)| *time == pts)
                        .and_then(|idx| capture_times.remove(idx))
                        .map_or(pkt.capture_qpc, |(_, capture)| capture);
                    wake |= mailbox.entry(stream_id).or_default().push(SendBox(DecodedFrameEvent {
                        stream_id, surface, visible_w, visible_h, full_range, hw_active, capture_qpc, decoded_qpc,
                    }), decode_ms, decoded_at);
                }
                drop(mailbox);
                if wake { let _ = proxy.send_event(AppWakeEvent::VideoReady); }
            }
        })
        .map_err(|error| tracing::error!(stream_id, %error, "cannot spawn H.264 worker"))
        .ok()?;
    Some(Worker {
        tx,
        stop,
        needs_idr: true,
        handle,
        arrival: ArrivalStats::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_decode_recovers_on_idr_with_sustained_input() {
        let start = Instant::now();
        let after = start + DECODER_STALL;
        assert!(!stalled_at_idr(true, None, after));
        assert!(!stalled_at_idr(true, Some((start, 1)), after));
        assert!(!stalled_at_idr(
            false,
            Some((start, STALLED_VIDEO_PACKETS)),
            after
        ));
        assert!(!stalled_at_idr(
            true,
            Some((start, STALLED_VIDEO_PACKETS)),
            start
        ));
        assert!(stalled_at_idr(
            true,
            Some((start, STALLED_VIDEO_PACKETS)),
            after
        ));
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

    #[test]
    fn airplay_spreads_a_burst_without_delaying_the_first_frame() {
        let now = Instant::now();
        let mut q = FrameQueue::default();
        assert!(q.push(1, 0.0, now));
        assert!(!q.push(2, 0.0, now));
        assert!(!q.push(3, 0.0, now));
        assert_eq!(
            q.take(now, false),
            (Some(2), Some(now + AIRPLAY_MIN_SPACING))
        );
        assert_eq!(q.take(now + AIRPLAY_MIN_SPACING, false), (Some(3), None));
        assert_eq!(q.received, 3);
        assert_eq!(q.dropped, 1);
    }

    #[test]
    fn airplay_skips_stale_backlog_after_a_stall() {
        let now = Instant::now();
        let mut q = FrameQueue::default();
        q.push(1, 0.0, now);
        q.push(2, 0.0, now + Duration::from_millis(16));
        assert_eq!(q.take(now + STALE_FRAME, false), (Some(2), None));
        assert_eq!(q.dropped, 1);
    }

    #[test]
    fn steady_input_has_no_added_delay_on_either_transport() {
        let now = Instant::now();
        for usb in [false, true] {
            let mut q = FrameQueue::default();
            q.push(1, 0.0, now);
            assert_eq!(q.take(now, usb), (Some(1), None));
            let next = now + Duration::from_nanos(16_666_667);
            q.push(2, 0.0, next);
            assert_eq!(q.take(next, usb), (Some(2), None));
            assert_eq!(q.dropped, 0);
        }
    }

    #[test]
    fn usb_releases_immediately_without_artificial_hold() {
        let now = Instant::now();
        let mut q = FrameQueue::default();
        q.push(1, 0.0, now);
        q.push(2, 0.0, now);
        assert_eq!(q.take(now, true), (Some(1), None));
        assert_eq!(q.take(now, true), (Some(2), None));
        assert_eq!(q.dropped, 0);
    }
}
