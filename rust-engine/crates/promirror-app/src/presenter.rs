//! Draws decoded video on its own thread, so that moving a window, opening settings or saving a
//! file never delays a frame.
//!
//! The window thread owns the windows and says what each one should show. The presenter owns the
//! swap chains, the pictures and the virtual camera feeds. Neither waits for the other: requests
//! go one way through a queue and results come back the other way.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_core::pacer::Next;
use promirror_ipc::ring::{qpc_delta_ms, qpc_now};
use promirror_ipc::vcam_shm::{vcam_last_device_size_path, VcamShmWriter, VCAM_FMT_NV12};
use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::display::DisplayClock;
use promirror_media::gpu_processor::{ColorGrading, GpuNv12Processor, PreparedSurface};
use promirror_media::scheduling::{now_ns, MmcssGuard, PreciseTimer};
use promirror_media::vcam_export::GpuVcamExporter;
use promirror_vcam::guids::fit_native_size_for_vcam;
use windows::Win32::Foundation::{HWND, S_OK};
use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use crate::egui_d3d11::{save_image, VideoSurfaceTarget};
use crate::frames::{AppWakeEvent, DecodedFrame, FrameHub};
use crate::swapchain::SwapChainWrap;

const MS: i64 = 1_000_000;
/// Longest sleep, so the virtual camera's sign of life stays fresh.
const IDLE_WAIT: i64 = 500 * MS;
/// Frames further apart than this are counted as late.
const LATE_MS: f64 = 25.0;
/// Failed presents in a row after which the window's swap chain is made afresh.
const MAX_PRESENT_FAILURES: u32 = 30;
const VCAM_CONSUMER_TIMEOUT_MS: f64 = 2_000.0;
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

pub type ViewId = u32;

/// Which picture a view shows, and how.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewState {
    pub stream: Option<u32>,
    /// Quarter turns clockwise.
    pub rotation: i32,
    pub paused: bool,
}

/// A swap chain and the window it belongs to, which must outlive it.
pub struct WindowOutput {
    pub swapchain: SwapChainWrap,
    pub hwnd: HWND,
    /// Kept so that the window outlives its swap chain.
    pub _window: Arc<Window>,
}

pub enum Output {
    None,
    Window(WindowOutput),
    /// The window thread draws the picture itself, from a texture sent as [`VideoEvent::Texture`].
    Texture(Option<VideoSurfaceTarget>),
}

enum Command {
    Add { view: ViewId, processor: GpuNv12Processor },
    Remove { view: ViewId },
    State { view: ViewId, state: ViewState },
    Output { view: ViewId, output: Output },
    Resize { view: ViewId, w: u32, h: u32 },
    Redraw { view: ViewId },
    /// Forgets the last picture.
    Clear { view: ViewId },
    Color { view: ViewId, color: ColorGrading },
    Camera { view: ViewId, feed: Option<CameraFeed> },
    Screenshot { view: ViewId, path: PathBuf, png: bool },
    Stop,
}

// Commands move whole D3D objects to the presenter; see `D3d11Context`.
unsafe impl Send for Command {}

pub enum VideoEvent {
    /// The picture to show for a view that draws its own video.
    Texture { view: ViewId, srv: ID3D11ShaderResourceView },
    /// That picture changed.
    Drawn { view: ViewId },
    Screenshot { view: ViewId, result: Result<PathBuf, String> },
    /// The view's swap chain stopped working while the device is fine.
    OutputFailed { view: ViewId },
    DeviceLost,
}

unsafe impl Send for VideoEvent {}

#[derive(Debug, Default)]
pub struct ViewStats {
    pub presented: u64,
    pub late: u64,
    /// Drawn while the window was hidden, or not drawn because of an error.
    pub unshown: u64,
    pub draw_ms: f64,
    pub arrival_to_decoded_ms: f64,
    pub arrival_to_present_ms: f64,
    pub max_arrival_to_present_ms: f64,
    pub intervals_ms: Vec<f32>,
}

type Stats = Arc<Mutex<HashMap<ViewId, ViewStats>>>;

/// The window thread's side. Requests made while no thread is running are dropped.
pub struct Presenter {
    hub: Arc<FrameHub>,
    proxy: EventLoopProxy<AppWakeEvent>,
    running: RefCell<Option<Running>>,
}

struct Running {
    tx: mpsc::Sender<Command>,
    stats: Stats,
    thread: JoinHandle<()>,
}

impl Presenter {
    pub fn new(hub: Arc<FrameHub>, proxy: EventLoopProxy<AppWakeEvent>) -> Self {
        Self { hub, proxy, running: RefCell::new(None) }
    }

    /// Starts drawing on `gpu`, with no views. `generation` is the device number carried by
    /// frames decoded on it. Events come from this run only, so none can carry a texture of an
    /// earlier device.
    pub fn start(&self, gpu: Arc<D3d11Context>, generation: u64) -> mpsc::Receiver<VideoEvent> {
        self.stop();
        let (tx, rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let stats = Stats::default();
        let thread = {
            let (hub, stats, proxy) = (self.hub.clone(), stats.clone(), self.proxy.clone());
            thread::Builder::new()
                .name("pm-present".into())
                .spawn(move || {
                    let _mmcss = MmcssGuard::enter("Games");
                    PresentLoop {
                        gpu,
                        generation,
                        hub,
                        stats,
                        events,
                        proxy,
                        views: Vec::new(),
                        lost: false,
                    }
                    .run(&rx);
                })
                .expect("video present thread")
        };
        *self.running.borrow_mut() = Some(Running { tx, stats, thread });
        event_rx
    }

    /// Ends the thread and releases everything it made on its device.
    pub fn stop(&self) {
        if let Some(running) = self.running.borrow_mut().take() {
            let _ = running.tx.send(Command::Stop);
            self.hub.wake.set();
            // A broken graphics driver may never return from a call. The window thread has to go
            // on without it then.
            let deadline = Instant::now() + STOP_TIMEOUT;
            while !running.thread.is_finished() {
                if Instant::now() >= deadline {
                    tracing::error!("video present thread does not respond; leaving it behind");
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let _ = running.thread.join();
        }
    }

    fn send(&self, command: Command) {
        if let Some(running) = self.running.borrow().as_ref() {
            let _ = running.tx.send(command);
            self.hub.wake.set();
        }
    }

    pub fn add_view(&self, view: ViewId, processor: GpuNv12Processor) {
        self.send(Command::Add { view, processor });
    }

    pub fn remove_view(&self, view: ViewId) {
        self.send(Command::Remove { view });
    }

    pub fn set_state(&self, view: ViewId, state: ViewState) {
        self.send(Command::State { view, state });
    }

    pub fn set_output(&self, view: ViewId, output: Output) {
        self.send(Command::Output { view, output });
    }

    pub fn resize(&self, view: ViewId, w: u32, h: u32) {
        self.send(Command::Resize { view, w, h });
    }

    pub fn redraw(&self, view: ViewId) {
        self.send(Command::Redraw { view });
    }

    pub fn clear(&self, view: ViewId) {
        self.send(Command::Clear { view });
    }

    pub fn set_color(&self, view: ViewId, color: ColorGrading) {
        self.send(Command::Color { view, color });
    }

    pub fn set_camera(&self, view: ViewId, feed: Option<CameraFeed>) {
        self.send(Command::Camera { view, feed });
    }

    pub fn screenshot(&self, view: ViewId, path: PathBuf, png: bool) {
        self.send(Command::Screenshot { view, path, png });
    }

    pub fn take_stats(&self, view: ViewId) -> ViewStats {
        self.running
            .borrow()
            .as_ref()
            .and_then(|r| r.stats.lock().unwrap().get_mut(&view).map(std::mem::take))
            .unwrap_or_default()
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Copies a view's pictures to one of the ProMirror virtual cameras.
pub struct CameraFeed {
    writer: VcamShmWriter,
    exporter: GpuVcamExporter,
    slot: usize,
    native_size: Option<(u32, u32)>,
    buf: Vec<u8>,
}

impl CameraFeed {
    pub fn new(gpu: &D3d11Context, slot: usize, color: ColorGrading) -> Option<Self> {
        let mut exporter = GpuVcamExporter::new(gpu.device.clone(), gpu.context.clone())
            .map_err(|error| tracing::error!(%error, "virtual camera exporter unavailable"))
            .ok()?;
        exporter.set_color_grading(color);
        exporter.set_nonblocking_readback();
        let writer = VcamShmWriter::open_slot(slot)
            .map_err(|error| tracing::error!(%error, slot, "virtual camera memory unavailable"))
            .ok()?;
        Some(Self { writer, exporter, slot, native_size: None, buf: Vec::new() })
    }

    /// Advertises the phone's size without disturbing the mode a program is already using.
    pub fn set_picture_size(&mut self, w: u32, h: u32) {
        let Some((w, h)) = fit_native_size_for_vcam(w, h) else { return };
        self.writer.set_native_size(w, h);
        let changed = self.native_size.is_none_or(|(old_w, old_h)| {
            let old_ratio = old_w as f32 / old_h.max(1) as f32;
            let ratio = w as f32 / h.max(1) as f32;
            (ratio / old_ratio - 1.0).abs() > 0.02
                || old_w.abs_diff(w) > 16
                || old_h.abs_diff(h) > 16
        });
        if changed {
            let _ = std::fs::write(vcam_last_device_size_path(self.slot), format!("{w}x{h}"));
            self.native_size = Some((w, h));
        }
    }

    fn publish(&mut self, picture: &PreparedSurface, rotation: i32, full_range: bool) {
        let (w, h) = turned(picture, rotation);
        self.set_picture_size(w, h);
        let (out_w, out_h, format) =
            match self.writer.consumer_requested_mode(VCAM_CONSUMER_TIMEOUT_MS) {
                Some((w, h, format)) => (w.clamp(64, 2560), h.clamp(64, 2560), format),
                None if self.writer.is_consumer_active(VCAM_CONSUMER_TIMEOUT_MS) => {
                    let (w, h) = fit_native_size_for_vcam(w, h).unwrap_or((1920, 1080));
                    (w, h, VCAM_FMT_NV12)
                }
                None => return self.writer.heartbeat(),
            };
        let exported = self.exporter.export_prepared(
            picture, out_w, out_h, rotation, full_range, format, &mut self.buf,
        );
        if let Ok((w, h, stride)) = exported {
            self.writer.publish_frame(
                w,
                h,
                stride,
                format,
                full_range,
                qpc_now() & 0x7FFF_FFFF_FFFF_FFFF,
                &self.buf,
            );
        }
    }
}

struct View {
    id: ViewId,
    state: ViewState,
    processor: GpuNv12Processor,
    output: Output,
    clock: DisplayClock,
    picture: Option<PreparedSurface>,
    full_range: bool,
    camera: Option<CameraFeed>,
    /// The picture has to be drawn again although no new frame arrived.
    dirty: bool,
    /// The virtual camera has not been given the current picture yet.
    camera_due: bool,
    last_present: Option<i64>,
    failures: u32,
}

/// Picture size after `rotation` quarter turns.
fn turned(picture: &PreparedSurface, rotation: i32) -> (u32, u32) {
    if rotation % 2 == 0 {
        (picture.visible_width, picture.visible_height)
    } else {
        (picture.visible_height, picture.visible_width)
    }
}

struct PresentLoop {
    gpu: Arc<D3d11Context>,
    generation: u64,
    hub: Arc<FrameHub>,
    stats: Stats,
    events: mpsc::Sender<VideoEvent>,
    proxy: EventLoopProxy<AppWakeEvent>,
    views: Vec<View>,
    lost: bool,
}

impl PresentLoop {
    fn run(&mut self, commands: &mpsc::Receiver<Command>) {
        let timer = PreciseTimer::new();
        loop {
            loop {
                match commands.try_recv() {
                    Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(command) => self.apply(command),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            let deadline = self.present_due();
            for view in &mut self.views {
                if let Some(camera) = view.camera.as_mut() {
                    match &view.picture {
                        Some(picture) if std::mem::take(&mut view.camera_due) => {
                            camera.publish(picture, view.state.rotation, view.full_range);
                        }
                        _ => camera.writer.heartbeat(),
                    }
                }
            }
            timer.wait(&self.hub.wake, deadline);
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Stop => {}
            Command::Add { view, processor } => {
                self.views.push(View {
                    id: view,
                    state: ViewState::default(),
                    processor,
                    output: Output::None,
                    clock: DisplayClock::default(),
                    picture: None,
                    full_range: true,
                    camera: None,
                    dirty: false,
                    camera_due: false,
                    last_present: None,
                    failures: 0,
                });
                self.stats.lock().unwrap().insert(view, ViewStats::default());
                // One frame in flight for each window, plus the controls drawn over them.
                self.gpu.set_frames_in_flight(self.views.len() as u32 + 1);
            }
            Command::Remove { view } => {
                self.views.retain(|v| v.id != view);
                self.stats.lock().unwrap().remove(&view);
                self.gpu.set_frames_in_flight(self.views.len() as u32 + 1);
            }
            Command::State { view, state } => {
                if let Some(v) = self.view_mut(view) {
                    let turned = v.state.rotation != state.rotation;
                    v.dirty |= turned;
                    v.camera_due |= turned;
                    if v.state.stream != state.stream {
                        v.last_present = None;
                    }
                    v.state = state;
                }
            }
            Command::Output { view, output } => {
                if let Some(v) = self.view_mut(view) {
                    v.output = output;
                    v.failures = 0;
                    v.dirty = true;
                }
            }
            Command::Resize { view, w, h } => {
                if let Some(v) = self.views.iter_mut().find(|v| v.id == view) {
                    if let Output::Window(out) = &mut v.output {
                        let chain = &mut out.swapchain;
                        let before = (chain.w, chain.h);
                        chain.resize(&self.gpu, w, h);
                        v.dirty |= (chain.w, chain.h) != before;
                    }
                }
            }
            Command::Redraw { view } => {
                if let Some(v) = self.view_mut(view) {
                    v.dirty = true;
                }
            }
            Command::Clear { view } => {
                if let Some(v) = self.view_mut(view) {
                    v.picture = None;
                    v.dirty = false;
                    v.camera_due = false;
                    v.last_present = None;
                }
            }
            Command::Color { view, color } => {
                if let Some(v) = self.view_mut(view) {
                    v.processor.set_color_grading(color);
                    if let Some(camera) = v.camera.as_mut() {
                        camera.exporter.set_color_grading(color);
                    }
                    v.dirty = true;
                    v.camera_due = true;
                }
            }
            Command::Camera { view, feed } => {
                if let Some(v) = self.view_mut(view) {
                    v.camera_due = feed.is_some();
                    v.camera = feed;
                }
            }
            Command::Screenshot { view, path, png } => self.screenshot(view, path, png),
        }
    }

    fn view_mut(&mut self, id: ViewId) -> Option<&mut View> {
        self.views.iter_mut().find(|v| v.id == id)
    }

    /// Shows every frame that is due and returns when to look again.
    fn present_due(&mut self) -> i64 {
        let mut deadline = now_ns() + IDLE_WAIT;
        if self.lost {
            return deadline;
        }
        for i in 0..self.views.len() {
            let view = &mut self.views[i];
            if let (Some(stream), false) =
                (view.state.stream, matches!(view.output, Output::None))
            {
                let now = now_ns();
                let refresh = match &view.output {
                    Output::Window(out) => view.clock.refresh(out.hwnd, now),
                    _ => None,
                };
                match self.hub.poll(stream, now, refresh) {
                    Next::Present(frame) if frame.generation == self.generation => {
                        if !view.state.paused {
                            self.show(i, frame);
                        }
                        // Another frame may be waiting for its turn already.
                        deadline = now;
                    }
                    // Decoded on a GPU device that no longer exists.
                    Next::Present(_) => deadline = now,
                    Next::WaitUntil(due) => deadline = deadline.min(due),
                    Next::Idle => {}
                }
            }
            if std::mem::take(&mut self.views[i].dirty) && !self.lost {
                self.draw(i);
            }
        }
        deadline
    }

    fn show(&mut self, i: usize, frame: DecodedFrame) {
        let started = now_ns();
        let view = &mut self.views[i];
        match view.processor.prepare_surface(&frame.surface) {
            Ok(picture) => view.picture = Some(picture),
            Err(error) => {
                tracing::warn!(%error, "decoded picture unusable");
                self.check_device();
                return;
            }
        }
        view.full_range = frame.full_range;
        view.camera_due = true;
        view.dirty = false;
        let shown = self.draw(i);

        let now = now_ns();
        let view = &mut self.views[i];
        let mut stats = self.stats.lock().unwrap();
        let Some(stats) = stats.get_mut(&view.id) else { return };
        if !shown {
            stats.unshown += 1;
            return;
        }
        if let Some(last) = view.last_present.replace(now) {
            let ms = (now - last) as f64 / 1e6;
            if stats.intervals_ms.len() < 256 {
                stats.intervals_ms.push(ms as f32);
            }
            stats.late += u64::from(ms > LATE_MS);
        }
        let total = qpc_delta_ms(frame.capture_qpc, qpc_now());
        stats.presented += 1;
        stats.draw_ms += (now - started) as f64 / 1e6;
        stats.arrival_to_present_ms += total;
        stats.max_arrival_to_present_ms = stats.max_arrival_to_present_ms.max(total);
        stats.arrival_to_decoded_ms += qpc_delta_ms(frame.capture_qpc, frame.decoded_qpc);
    }

    /// Draws the view's current picture. `true` if it reached the screen.
    fn draw(&mut self, i: usize) -> bool {
        let view = &mut self.views[i];
        let Some(picture) = view.picture.as_ref() else { return false };
        let rotation = view.state.rotation;
        match &mut view.output {
            Output::None => false,
            Output::Texture(target) => {
                let (w, h) = turned(picture, rotation);
                if target.as_ref().is_none_or(|t| t.width != w || t.height != h) {
                    match VideoSurfaceTarget::new(&self.gpu.device, w, h) {
                        Ok(new) => {
                            let srv = new.srv.clone();
                            *target = Some(new);
                            let _ = self.events.send(VideoEvent::Texture { view: view.id, srv });
                        }
                        Err(error) => {
                            tracing::warn!(%error, w, h, "video texture unavailable");
                            self.check_device();
                            return false;
                        }
                    }
                }
                let Some(target) = target else { return false };
                let drawn = view
                    .processor
                    .render_prepared_to_rtv(
                        picture, &target.rtv, target.width, target.height, rotation, view.full_range,
                    )
                    .is_ok();
                if drawn {
                    let _ = self.events.send(VideoEvent::Drawn { view: view.id });
                    let _ = self.proxy.send_event(AppWakeEvent::Video);
                }
                drawn
            }
            Output::Window(out) => {
                let chain = &out.swapchain;
                let drawn = chain.rtv.as_ref().is_some_and(|rtv| {
                    view.processor
                        .render_prepared_to_rtv(
                            picture, rtv, chain.w, chain.h, rotation, view.full_range,
                        )
                        .is_ok()
                });
                let result = if drawn { chain.present() } else { windows::Win32::Foundation::E_FAIL };
                if self.gpu.is_discrete {
                    unsafe { self.gpu.context.Flush() };
                }
                if result.is_ok() {
                    // Success codes other than S_OK say that the window is hidden.
                    view.failures = 0;
                    return result == S_OK;
                }
                view.failures += 1;
                if view.failures == 1 {
                    tracing::warn!(?result, "video present failed");
                }
                if view.failures == MAX_PRESENT_FAILURES && !self.gpu.is_lost() {
                    let id = view.id;
                    self.report(VideoEvent::OutputFailed { view: id });
                }
                self.check_device();
                false
            }
        }
    }

    fn check_device(&mut self) {
        if !self.lost && self.gpu.is_lost() {
            self.lost = true;
            self.report(VideoEvent::DeviceLost);
        }
    }

    fn report(&self, event: VideoEvent) {
        let _ = self.events.send(event);
        let _ = self.proxy.send_event(AppWakeEvent::Video);
    }

    /// Renders at the video's own size and leaves the encoding to a throwaway thread.
    fn screenshot(&mut self, id: ViewId, path: PathBuf, png: bool) {
        let Some(view) = self.views.iter_mut().find(|v| v.id == id) else { return };
        let Some(picture) = view.picture.as_ref() else { return };
        let rotation = view.state.rotation;
        let (w, h) = turned(picture, rotation);
        let image = VideoSurfaceTarget::new(&self.gpu.device, w, h)
            .and_then(|target| {
                view.processor.render_prepared_to_rtv(
                    picture, &target.rtv, target.width, target.height, rotation, view.full_range,
                )?;
                Ok(target)
            })
            .map_err(|error| error.to_string())
            .and_then(|target| target.read_image(&self.gpu.device, &self.gpu.context));
        let (events, proxy) = (self.events.clone(), self.proxy.clone());
        let finish = move || {
            let result = image.and_then(|image| save_image(image, &path, png)).map(|()| path);
            let _ = events.send(VideoEvent::Screenshot { view: id, result });
            let _ = proxy.send_event(AppWakeEvent::Video);
        };
        if let Err(error) = thread::Builder::new().name("pm-screenshot".into()).spawn(finish) {
            tracing::warn!(%error, "screenshot not saved");
        }
    }
}
