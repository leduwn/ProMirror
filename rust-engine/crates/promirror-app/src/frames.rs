//! Hands decoded pictures from the decode threads to the presenter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use promirror_core::pacer::{Next, Pacer, Refresh};
use promirror_media::mf_decoder::DecodedSurface;
use promirror_media::scheduling::{now_ns, WakeEvent};
use winit::event_loop::EventLoopProxy;

/// Wakes the window thread.
#[derive(Debug, Clone, Copy)]
pub enum AppWakeEvent {
    Video,
    Bridge,
}

pub struct DecodedFrame {
    pub stream_id: u32,
    pub surface: DecodedSurface,
    pub width: u32,
    pub height: u32,
    pub full_range: bool,
    pub hardware: bool,
    pub capture_qpc: i64,
    pub decoded_qpc: i64,
    /// GPU device the picture lives on.
    pub generation: u64,
}

// Decoded surfaces live on a multithread-protected device, and samples are free-threaded.
unsafe impl Send for DecodedFrame {}

/// Picture size of a stream, and whether the GPU decodes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub hardware: bool,
}

/// What the decode side knows about one stream, readable from any thread.
#[derive(Default)]
pub struct StreamHealth {
    /// When the picture froze for want of a keyframe, in [`now_ns`] time; 0 while it is live.
    frozen_since: AtomicI64,
    /// The picture is gone although the stream is fine, and the phone may not send anything
    /// until its screen changes.
    wants_keyframe: AtomicBool,
    max_delay_us: AtomicU32,
}

impl StreamHealth {
    pub fn freeze(&self) {
        let _ = self.frozen_since.compare_exchange(0, now_ns(), Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn live(&self) {
        self.frozen_since.store(0, Ordering::Relaxed);
    }

    /// Every decoded picture is gone. A stream that was already frozen gets the full time to
    /// recover again.
    fn pictures_lost(&self) {
        self.wants_keyframe.store(true, Ordering::Relaxed);
        let since = self.frozen_since.load(Ordering::Relaxed);
        if since != 0 {
            // Fails if the stream has just come alive, which is fine.
            let _ = self.frozen_since.compare_exchange(
                since,
                now_ns(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    pub fn note_delay(&self, ms: f64) {
        self.max_delay_us.fetch_max((ms.clamp(0.0, 4e6) * 1e3) as u32, Ordering::Relaxed);
    }

    pub fn frozen_since_ms(&self) -> Option<u64> {
        match self.frozen_since.load(Ordering::Relaxed) {
            0 => None,
            at => Some((at / 1_000_000) as u64),
        }
    }

    pub fn take_keyframe_wish(&self) -> bool {
        self.wants_keyframe.swap(false, Ordering::Relaxed)
    }
}

struct Stream {
    pacer: Pacer<DecodedFrame>,
    steady: bool,
    format: Option<VideoFormat>,
    health: Arc<StreamHealth>,
    decoded: u64,
    decode_ms: f64,
}

/// Totals since they were last taken.
#[derive(Debug, Default, Clone, Copy)]
pub struct StreamCounters {
    pub decoded: u64,
    pub skipped: u64,
    pub decode_ms: f64,
    /// Longest time a frame spent on its way from the phone, beyond the best recent case.
    pub max_delay_ms: f64,
}

/// Newest pictures of every stream.
pub struct FrameHub {
    streams: Mutex<HashMap<u32, Stream>>,
    /// When true, bypasses the VBlank pacer on AirPlay too for minimum tap-to-display latency.
    low_latency: AtomicBool,
    /// Set when the presenter has something to look at.
    pub wake: WakeEvent,
    formats: mpsc::Sender<(u32, VideoFormat)>,
    proxy: EventLoopProxy<AppWakeEvent>,
}

impl FrameHub {
    /// The receiver reports each stream's format when it first decodes and whenever it changes.
    pub fn new(
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> windows::core::Result<(Arc<Self>, mpsc::Receiver<(u32, VideoFormat)>)> {
        let (formats, rx) = mpsc::channel();
        let wake = WakeEvent::new()?;
        Ok((
            Arc::new(Self {
                streams: Mutex::default(),
                low_latency: AtomicBool::new(false),
                wake,
                formats,
                proxy,
            }),
            rx,
        ))
    }

    pub fn set_low_latency(&self, enabled: bool) {
        self.low_latency.store(enabled, Ordering::Release);
        // Keep the VBlank pacer active on AirPlay Wi-Fi (`steady == false`) even when
        // `LowLatencyDisplay` (`FLIP_DISCARD` Mailbox) is enabled: frames arriving in an empty
        // refresh still present with 0 ms added delay, while normal ±11 ms Wi-Fi jitter bursts
        // are paced smoothly across refreshes instead of overwriting each other.
        // USB cable streams (`steady == true`) stay immediate (0 buffer).
        for stream in self.streams.lock().unwrap().values_mut() {
            stream.pacer.immediate = stream.steady;
        }
        self.wake.set();
    }

    pub fn open(&self, stream_id: u32, steady: bool) -> Arc<StreamHealth> {
        let health = Arc::new(StreamHealth::default());
        let mut pacer = Pacer::default();
        pacer.immediate = steady;
        let stream = Stream {
            pacer,
            steady,
            format: None,
            health: health.clone(),
            decoded: 0,
            decode_ms: 0.0,
        };
        self.streams.lock().unwrap().insert(stream_id, stream);
        health
    }

    pub fn remove(&self, stream_id: u32) {
        self.streams.lock().unwrap().remove(&stream_id);
    }

    pub fn contains(&self, stream_id: u32) -> bool {
        self.streams.lock().unwrap().contains_key(&stream_id)
    }

    /// `stop` is the decode thread's own flag, set before its stream is removed.
    pub fn push(&self, frame: DecodedFrame, stop: &AtomicBool) {
        let stream_id = frame.stream_id;
        let format =
            VideoFormat { width: frame.width, height: frame.height, hardware: frame.hardware };
        let changed = {
            let mut streams = self.streams.lock().unwrap();
            if stop.load(Ordering::Acquire) {
                return;
            }
            let Some(stream) = streams.get_mut(&stream_id) else { return };
            stream.decoded += 1;
            stream.pacer.push(now_ns(), frame);
            stream.format.replace(format) != Some(format)
        };
        if changed && format.width > 0 && format.height > 0 {
            let _ = self.formats.send((stream_id, format));
            let _ = self.proxy.send_event(AppWakeEvent::Video);
        }
        self.wake.set();
    }

    pub fn note_decode_time(&self, stream_id: u32, ms: f64) {
        if let Some(stream) = self.streams.lock().unwrap().get_mut(&stream_id) {
            stream.decode_ms += ms;
        }
    }

    /// Next step for a stream's picture at `now`.
    pub fn poll(&self, stream_id: u32, now: i64, refresh: Option<Refresh>) -> Next<DecodedFrame> {
        match self.streams.lock().unwrap().get_mut(&stream_id) {
            Some(stream) => stream.pacer.poll(now, refresh),
            None => Next::Idle,
        }
    }

    /// Discards every waiting picture, for instance because its GPU device is gone.
    pub fn clear(&self) {
        for stream in self.streams.lock().unwrap().values_mut() {
            stream.pacer.clear();
        }
    }

    /// Call once a new GPU device has replaced the one all pictures were on.
    pub fn pictures_lost(&self) {
        for stream in self.streams.lock().unwrap().values() {
            stream.health.pictures_lost();
        }
    }

    pub fn health(&self, stream_id: u32) -> Option<Arc<StreamHealth>> {
        self.streams.lock().unwrap().get(&stream_id).map(|s| s.health.clone())
    }

    pub fn take_counters(&self, stream_id: u32) -> StreamCounters {
        let mut streams = self.streams.lock().unwrap();
        let Some(stream) = streams.get_mut(&stream_id) else {
            return StreamCounters::default();
        };
        StreamCounters {
            decoded: std::mem::take(&mut stream.decoded),
            skipped: stream.pacer.take_skipped(),
            decode_ms: std::mem::take(&mut stream.decode_ms),
            max_delay_ms: f64::from(stream.health.max_delay_us.swap(0, Ordering::Relaxed)) / 1e3,
        }
    }
}
