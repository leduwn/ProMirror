#![windows_subsystem = "windows"]

// Prefer discrete GPU (NVIDIA/AMD) on hybrid laptops; iGPU-only machines use Intel/AMD iGPU cleanly.
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;

#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

mod airplay_video;
mod assets;
mod bridge_client;
mod config;
mod decode_pool;
mod diagnostics;
mod egui_d3d11;
mod frames;
mod native_airplay;
mod native_usb;
mod presenter;
mod swapchain;
mod ui;
mod updater;

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};
use promirror_audio::wasapi::{AudioControl, WasapiAudioEngine, BRIDGE_SOURCE};
use promirror_core::backoff::RestartBackoff;
use promirror_core::placement::{place_stream, wait_for_return_ms, EndReason, Origin, Placement, WindowUse};
use promirror_core::recovery::{RecoveryAction, RecoveryWatchdog};
use promirror_core::rotating_log::LogSink;
use promirror_ipc::control::SharedControlBlock;
use promirror_ipc::protocol::*;
use promirror_ipc::ring::ShmRingConsumer;
use promirror_ipc::vcam_shm::VCAM_MAX_CAMERAS;
use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::gpu_processor::GpuNv12Processor;
use promirror_media::scheduling::{keep_awake, now_ns, preserve_timer_and_boost_process};
use promirror_vcam::VirtualCameraSession;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, IsIconic, SetWindowLongPtrW, SetWindowPos, SystemParametersInfoW,
    GWLP_HWNDPARENT, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SPI_GETWORKAREA,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Fullscreen, Icon, Window, WindowAttributes, WindowId, WindowLevel};

use crate::assets::UiAssets;
use crate::airplay_video::{decode_hex_16, AirPlayMirrorHost};
use crate::bridge_client::{
    register_vcam_4slots_admin, run_wxusb_driver_installer, BridgeClient, BridgeEvent,
    BridgeOptions,
};
use crate::config::AppConfig;
use crate::decode_pool::VideoDecodePool;
use crate::egui_d3d11::{EguiD3d11Renderer, VIDEO_TEXTURE_ID};
use crate::frames::{AppWakeEvent, FrameHub, StreamCounters, VideoFormat};
use crate::native_airplay::NativeAirPlayHost;
use crate::native_usb::NativeUsbHost;
use crate::presenter::{
    CameraFeed, Output, Presenter, VideoEvent, ViewId, ViewState, ViewStats, WindowOutput,
};
use crate::swapchain::SwapChainWrap;
use crate::ui::{
    bezel_inner_ratios, compute_mirror_layout, configure_light_theme, ipad_bezel_padding,
    render_ui, AppState, DeviceBezel, ScreenPage, UiActions, UsbGuideStage, CARD_SHADOW_PAD,
    TOOLBAR_LANDSCAPE_OPEN_H, TOOLBAR_PORTRAIT_CLOSED_W, TOOLBAR_PORTRAIT_OPEN_W, TOP_PILL_BAND_H,
};
use crate::updater::{
    launch_installer_elevated, open_url_in_browser, spawn_download_installer, spawn_update_check,
    DownloadProgress, ReleaseInfo, UpdateCheckResult, CURRENT_VERSION,
};

const MAX_DEVICE_WINDOWS: usize = 4;
const DEFAULT_HOME_W: f64 = 408.0 + (CARD_SHADOW_PAD as f64) * 2.0;
const DEFAULT_HOME_H: f64 = 592.0 + (CARD_SHADOW_PAD as f64) * 2.0;
const HOUSEKEEPING: Duration = Duration::from_millis(25);
/// How long a rotating phone may take to open its next stream.
const STREAM_SWAP: Duration = Duration::from_millis(450);
/// Ids handed out by one bridge process. Native receivers use the ids below the first range.
const BRIDGE_ID_RANGE: u32 = 100_000;
/// Attempts to get the hardware GPU back before settling for software rendering.
const GPU_REBUILD_ATTEMPTS: u32 = 30;
/// Blemishes do not justify asking a phone for keyframes more often than this.
/// How often to look for a GPU while making do without one.
const GPU_PROBE_INTERVAL: Duration = Duration::from_secs(60);
/// Bridge id ranges are reused after this many starts, long before they reach `u32::MAX`.
const BRIDGE_GENERATIONS: u32 = 40_000;

/// Dedicated borderless opaque Output window sitting directly underneath the Preview bezel
/// (1:1 faithful to original C# `AppleMirrorContentForm`).
/// Uses classic `CreateSwapChainForHwnd` (`DXGI_SWAP_EFFECT_DISCARD`, opaque) so OBS Studio
/// (both BitBlt & WGC) and TikTok LIVE Studio Window Capture capture 100% clean pure gameplay
/// with ZERO bezel, ZERO toolbar, ZERO top pill, and ZERO settings overlay!
struct OutputWindowWrap {
    window: Arc<Window>,
    last_bounds: (i32, i32, i32, i32),
    last_left_click: Option<Instant>,
}

/// One floating device/UI window. This thread draws the controls; the presenter draws the video.
struct MirrorWindowSlot {
    window: Arc<Window>,
    /// `None` while the GPU device is being replaced.
    swapchain: Option<SwapChainWrap>,
    /// Dedicated 100% clean livestream Output window owned beneath this Preview bezel window.
    output: Option<OutputWindowWrap>,
    egui_ctx: egui::Context,
    egui_renderer: EguiD3d11Renderer,
    assets: UiAssets,
    state: AppState,

    presenter: Rc<Presenter>,
    view: ViewId,
    /// What the presenter was last told to show.
    sent_state: ViewState,

    stream_id: Option<u32>,
    airplay_id: Option<u64>,
    /// The phone's address, by which a returning phone is recognised.
    phone_addr: Option<String>,
    /// When to give up on a phone whose video stopped.
    gone_deadline: Option<Instant>,
    /// The session was ended by us, to get a frozen picture moving again.
    recovering: bool,
    watchdog: RecoveryWatchdog,

    // Dedicated Virtual Camera for THIS window (slot 0..3 -> "ProMirror Video" .. "ProMirror Video 4")!
    vcam_slot: usize,
    vcam_session: Option<VirtualCameraSession>,

    needs_redraw: bool,
    raw_events: Vec<Event>,
    pointer_pos: Pos2,
    modifiers: Modifiers,
    last_stat_tick: Instant,
    last_audio_pkts: u64,
}

impl Drop for MirrorWindowSlot {
    fn drop(&mut self) {
        self.presenter.remove_view(self.view);
    }
}

/// Everything a window draws its controls with. Bound to one GPU device.
struct UiGraphics {
    swapchain: SwapChainWrap,
    renderer: EguiD3d11Renderer,
    ctx: egui::Context,
    assets: UiAssets,
}

impl UiGraphics {
    fn new(d3d: &D3d11Context, window: &Window) -> windows::core::Result<Self> {
        let size = window.inner_size();
        let swapchain = SwapChainWrap::new(d3d, window_hwnd(window), size.width, size.height)?;
        let renderer = EguiD3d11Renderer::new(d3d.device.clone(), d3d.context.clone())?;
        // A fresh context sends all of its textures again.
        let ctx = egui::Context::default();
        configure_light_theme(&ctx);
        let assets = UiAssets::load(&ctx);
        Ok(Self { swapchain, renderer, ctx, assets })
    }
}

impl MirrorWindowSlot {
    fn create(
        event_loop: &ActiveEventLoop,
        d3d: &D3d11Context,
        presenter: Rc<Presenter>,
        view: ViewId,
        cfg: AppConfig,
        title: &str,
        initial_logical: (f64, f64),
        vcam_slot: usize,
    ) -> windows::core::Result<Self> {
        let app_icon = load_app_window_icon();
        let mut attrs = WindowAttributes::default()
            .with_title(title)
            .with_decorations(false)
            .with_transparent(true)
            .with_no_redirection_bitmap(true)
            .with_resizable(true)
            .with_inner_size(LogicalSize::new(initial_logical.0, initial_logical.1))
            .with_window_level(if cfg.topmost {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        if let Some(ic) = app_icon.clone() {
            attrs = attrs.with_window_icon(Some(ic.clone())).with_taskbar_icon(Some(ic));
        }

        let window = Arc::new(event_loop.create_window(attrs).expect("create window"));
        let graphics = UiGraphics::new(d3d, &window)?;
        let processor = new_processor(d3d, &cfg)?;
        let transparent_ok = graphics.swapchain.is_transparent();
        let mut state = AppState::new(cfg, d3d.adapter_name.clone(), false, transparent_ok);
        state.vcam_slot = vcam_slot.min(VCAM_MAX_CAMERAS - 1);
        presenter.add_view(view, processor);

        Ok(Self {
            window,
            swapchain: Some(graphics.swapchain),
            output: None,
            egui_ctx: graphics.ctx,
            egui_renderer: graphics.renderer,
            assets: graphics.assets,
            state,
            presenter,
            view,
            sent_state: ViewState::default(),
            stream_id: None,
            airplay_id: None,
            phone_addr: None,
            gone_deadline: None,
            recovering: false,
            watchdog: RecoveryWatchdog::default(),
            vcam_slot: vcam_slot.min(VCAM_MAX_CAMERAS - 1),
            vcam_session: None,
            needs_redraw: true,
            raw_events: Vec::with_capacity(32),
            pointer_pos: Pos2::ZERO,
            modifiers: Modifiers::NONE,
            last_stat_tick: Instant::now(),
            last_audio_pkts: 0,
        })
    }

    /// Releases what belongs to a lost GPU device. The windows stay where they are.
    fn drop_graphics(&mut self) {
        self.destroy_output_window();
        self.swapchain = None;
    }

    /// Makes everything again on a new device, after [`Self::drop_graphics`].
    fn restore_graphics(
        &mut self,
        event_loop: &ActiveEventLoop,
        d3d: &D3d11Context,
    ) -> windows::core::Result<()> {
        let graphics = UiGraphics::new(d3d, &self.window)?;
        let processor = new_processor(d3d, &self.state.config)?;
        self.state.transparent_window = graphics.swapchain.is_transparent();
        self.swapchain = Some(graphics.swapchain);
        self.egui_ctx = graphics.ctx;
        self.egui_renderer = graphics.renderer;
        self.assets = graphics.assets;
        self.presenter.add_view(self.view, processor);
        self.sent_state = ViewState::default();
        if self.state.mirroring {
            self.ensure_output_window(event_loop, d3d);
        }
        if self.vcam_session.is_some() {
            self.start_camera_feed(d3d);
        }
        self.sync_view();
        self.redraw();
        Ok(())
    }

    /// Tells the presenter which picture this window shows, if that changed.
    fn sync_view(&mut self) {
        let state = ViewState {
            stream: self.stream_id,
            rotation: self.state.total_rotation(),
            paused: self.state.paused,
        };
        if state != self.sent_state {
            self.presenter.set_state(self.view, state);
            self.sent_state = state;
        }
    }

    fn redraw(&mut self) {
        self.needs_redraw = true;
        self.window.request_redraw();
    }

    /// Keeps the last picture on screen while the phone may still come back.
    fn wait_for_phone(&mut self, wait_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        self.gone_deadline = Some(deadline);
        self.state.toast_text =
            Some(("Mất kết nối, đang chờ iPhone kết nối lại...".into(), deadline));
        self.redraw();
    }

    fn window_use(&self) -> WindowUse<'_> {
        WindowUse {
            mirroring: self.state.mirroring,
            stream: self.stream_id,
            usb: self.state.via_usb,
            session: self.airplay_id,
            addr: self.phone_addr.as_deref(),
        }
    }

    fn id(&self) -> WindowId {
        self.window.id()
    }

    fn output_id(&self) -> Option<WindowId> {
        self.output.as_ref().map(|o| o.window.id())
    }

    fn output_title(&self) -> String {
        let base = if self.vcam_slot == 0 {
            "ProMirror Output".to_string()
        } else {
            format!("ProMirror Output #{}", self.vcam_slot + 1)
        };
        if !self.state.device_name.is_empty() {
            if self.state.via_usb {
                format!("{base} - {} (USB)", self.state.device_name)
            } else {
                format!("{base} - {}", self.state.device_name)
            }
        } else {
            base
        }
    }

    /// Creates the dedicated clean borderless opaque Output window underneath this Preview bezel
    /// window, matching original ProMirror (`AppleMirrorForm.Owner = ContentForm`) 1:1.
    fn ensure_output_window(&mut self, event_loop: &ActiveEventLoop, d3d: &D3d11Context) {
        if !self.swapchain.as_ref().is_some_and(SwapChainWrap::is_transparent) {
            self.draw_video_here();
            return;
        }
        if let Some(out) = self.output.as_ref() {
            out.window.set_title(&self.output_title());
            self.state.using_output_window = true;
            return;
        }

        let title = self.output_title();
        let app_icon = load_app_window_icon();
        // Start directly at the exact native-aspect even physical size so OBS / TikTok LIVE Studio
        // lock onto exact native proportions on frame 1!
        let (init_w, init_h) = {
            let sz = self.window.inner_size();
            let ppp = self.window.scale_factor() as f32;
            let (nv_w, nv_h) = self.state.effective_video_size();
            if sz.width >= 64 && sz.height >= 64 {
                let screen = Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(sz.width as f32 / ppp, sz.height as f32 / ppp),
                );
                let (_pr, vr, _tb) = compute_mirror_layout(screen, &self.state);
                let stretch = self.state.fullscreen && self.state.config.fullscreen_stretch;
                let (_x, _y, w, h) = exact_native_even_bounds(0, 0, vr, ppp, nv_w, nv_h, stretch);
                (w as u32, h as u32)
            } else if nv_w >= 64 && nv_h >= 64 {
                (nv_w & !1, nv_h & !1)
            } else {
                (720u32, 1280u32)
            }
        };
        let mut attrs = WindowAttributes::default()
            .with_title(&title)
            .with_decorations(false)
            .with_transparent(false)
            .with_resizable(false)
            .with_visible(false)
            .with_inner_size(PhysicalSize::new(init_w, init_h))
            .with_window_level(if self.state.config.topmost {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        if let Some(ic) = app_icon {
            attrs = attrs.with_window_icon(Some(ic.clone())).with_taskbar_icon(Some(ic));
        }

        let Ok(out_win) = event_loop.create_window(attrs) else {
            self.draw_video_here();
            return;
        };
        let out_win = Arc::new(out_win);
        let out_hwnd = window_hwnd(&out_win);
        let osz = out_win.inner_size();
        let Ok(out_sc) = SwapChainWrap::for_window(
            d3d,
            out_hwnd,
            osz.width.max(64),
            osz.height.max(64),
            self.state.config.low_latency_display,
        ) else {
            self.draw_video_here();
            return;
        };

        // Match original C# AppleMirrorForm.cs:
        // 1) Outer Preview bezel has empty title + WS_EX_TOOLWINDOW -> invisible to OBS/TikTok Window
        //    Capture dropdown AND no duplicate taskbar icon!
        // 2) Outer Preview bezel is owned by Output window (GWLP_HWNDPARENT = out_hwnd) ->
        //    Windows guarantees Preview ALWAYS floats directly above Output and minimizes/restores together!
        let outer_hwnd = window_hwnd(&self.window);
        self.window.set_title("");
        set_toolwindow_style(outer_hwnd, true);
        set_window_owner(outer_hwnd, out_hwnd);

        self.presenter.set_output(
            self.view,
            Output::Window(WindowOutput {
                swapchain: out_sc,
                hwnd: out_hwnd,
                _window: out_win.clone(),
            }),
        );
        self.output = Some(OutputWindowWrap {
            window: out_win,
            last_bounds: (0, 0, 0, 0),
            last_left_click: None,
        });
        self.state.using_output_window = true;
        self.egui_renderer.set_user_texture(VIDEO_TEXTURE_ID, None);
        self.sync_output_bounds();
        self.redraw();
    }

    /// Without a separate Output window the video is part of this one.
    fn draw_video_here(&mut self) {
        self.state.using_output_window = false;
        self.presenter.set_output(self.view, Output::Texture(None));
    }

    fn destroy_output_window(&mut self) {
        if let Some(out) = self.output.take() {
            // The present thread holds on to the window until it has let go of the swap chain.
            out.window.set_visible(false);
            let outer_hwnd = window_hwnd(&self.window);
            set_window_owner(outer_hwnd, HWND(std::ptr::null_mut()));
            set_toolwindow_style(outer_hwnd, false);
        }
        self.presenter.set_output(self.view, Output::None);
        self.state.using_output_window = false;
        self.state.output_px_size = (0, 0);
    }

    /// Synchronizes the dedicated Output window's exact physical screen bounds with the Preview
    /// bezel's `video_rect` cutout, locking Output strictly to exact native aspect ratio & EVEN
    /// physical pixels (0 black bars, 0 1px YUV420 blur across moves, resizes, DPI & rotation!).
    fn sync_output_bounds(&mut self) {
        let Some(out) = self.output.as_mut() else {
            return;
        };
        let outer_hwnd = window_hwnd(&self.window);
        let out_hwnd = window_hwnd(&out.window);
        if is_window_minimized(outer_hwnd) || is_window_minimized(out_hwnd) {
            return;
        }
        let sz = self.window.inner_size();
        if sz.width < 16 || sz.height < 16 {
            return;
        }
        let ppp = self.window.scale_factor() as f32;
        let screen = Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(sz.width as f32 / ppp, sz.height as f32 / ppp),
        );
        let (_phone_rect, video_rect, _tb) = compute_mirror_layout(screen, &self.state);
        let (ox, oy) = client_origin_screen(outer_hwnd);
        let (nv_w, nv_h) = self.state.effective_video_size();
        let stretch = self.state.fullscreen && self.state.config.fullscreen_stretch;
        let bounds = exact_native_even_bounds(ox, oy, video_rect, ppp, nv_w, nv_h, stretch);
        let (x, y, w, h) = bounds;
        self.state.output_px_size = (w as u32, h as u32);

        let size_changed = out.last_bounds.2 != w || out.last_bounds.3 != h;
        if out.last_bounds != bounds {
            out.last_bounds = bounds;
            set_window_bounds_exact(out_hwnd, x, y, w, h);
            if size_changed {
                ensure_outer_above_output(outer_hwnd, out_hwnd, self.state.config.topmost);
                // The presenter draws the current picture again at the new size.
                self.presenter.resize(self.view, w as u32, h as u32);
            }
        }
    }

    fn release_media(&mut self) {
        self.destroy_output_window();
        self.presenter.clear(self.view);
        self.egui_renderer.set_user_texture(VIDEO_TEXTURE_ID, None);
        self.assets.release_bezel();
        self.stream_id = None;
        self.airplay_id = None;
        self.phone_addr = None;
        self.gone_deadline = None;
        self.recovering = false;
        self.sync_view();
        self.stop_vcam();
    }

    fn start_vcam(&mut self, d3d: &D3d11Context) -> bool {
        self.state.vcam_slot = self.vcam_slot;
        if self.vcam_session.is_none() {
            let feeding = self.start_camera_feed(d3d);
            self.vcam_session = VirtualCameraSession::start_slot(self.vcam_slot)
                .map_err(|error| tracing::warn!(%error, slot = self.vcam_slot, "virtual camera"))
                .ok()
                .filter(|_| feeding);
            if self.vcam_session.is_none() {
                self.presenter.set_camera(self.view, None);
            }
        }
        self.state.vcam_active = self.vcam_session.is_some();
        self.state.vcam_active
    }

    fn start_camera_feed(&mut self, d3d: &D3d11Context) -> bool {
        let color = self.state.config.color_grading();
        let Some(mut feed) = CameraFeed::new(d3d, self.vcam_slot, color) else { return false };
        let (w, h) = self.state.effective_video_size();
        feed.set_picture_size(w, h);
        self.presenter.set_camera(self.view, Some(feed));
        true
    }

    fn stop_vcam(&mut self) {
        self.presenter.set_camera(self.view, None);
        self.vcam_session = None;
        self.state.vcam_active = false;
    }

    fn compute_mirror_logical_size(&self, max_w_budget: f64, max_h_budget: f64) -> Option<(f64, f64)> {
        let (vw, vh) = self.state.effective_video_size();
        if vw == 0 || vh == 0 {
            return None;
        }
        let landscape = vw > vh;
        let ar = (vw as f64) / (vh as f64);
        let scale = self.window.scale_factor().max(1.0);
        let ipad_bezel = !self.state.config.borderless_video && self.state.bezel == DeviceBezel::IPad;

        let tb_extra_w = if !landscape && !self.state.simple_mode {
            if self.state.toolbar_open {
                TOOLBAR_PORTRAIT_OPEN_W as f64
            } else {
                TOOLBAR_PORTRAIT_CLOSED_W as f64
            }
        } else {
            0.0
        };
        let tb_extra_h = if !landscape {
            if ipad_bezel { 0.0 } else { TOP_PILL_BAND_H as f64 }
        } else if !self.state.simple_mode && self.state.toolbar_open {
            TOOLBAR_LANDSCAPE_OPEN_H as f64
        } else if ipad_bezel {
            if self.state.simple_mode { 0.0 } else { 22.0 }
        } else {
            TOP_PILL_BAND_H as f64
        };

        let avail_phone_w = (max_w_budget - tb_extra_w).max(220.0);
        let avail_phone_h = (max_h_budget - tb_extra_h).max(220.0);

        // Cap video size at its true native physical resolution (never needlessly upscale on 4K
        // displays) while filling the work-area budget cleanly (matching ApowerMirror `CalcSizeForShow`)
        // so OBS / TikTok LIVE Studio capture the Output window at maximum crisp native-aspect pixels!
        let native_h_logical = (vh as f64) / scale;
        let (pw, ph) = if ipad_bezel {
            let (pl, pt, pr, pb) = ipad_bezel_padding(landscape);
            let pad_w = (pl + pr) as f64;
            let pad_h = (pt + pb) as f64;
            let max_vid_w = (avail_phone_w - pad_w).max(160.0);
            let max_vid_h = (avail_phone_h - pad_h).max(160.0);
            let target_vid_h = max_vid_h
                .min(native_h_logical.max(520.0))
                .max(360.0);
            let mut vh_out = target_vid_h.min(max_vid_h);
            let mut vw_out = vh_out * ar;
            if vw_out > max_vid_w {
                vw_out = max_vid_w;
                vh_out = vw_out / ar;
            }
            (vw_out + pad_w, vh_out + pad_h)
        } else {
            let (inner_rx, inner_ry) = if self.state.config.borderless_video {
                (1.0f64, 1.0f64)
            } else {
                let (l, t, r, b) = bezel_inner_ratios(self.state.bezel, landscape);
                ((1.0 - l - r) as f64, (1.0 - t - b) as f64)
            };
            let native_ph = native_h_logical / inner_ry;
            let mut ph = avail_phone_h.min(native_ph.max(520.0));
            let mut pw = (ph * inner_ry * ar) / inner_rx;
            if pw > avail_phone_w {
                let s = avail_phone_w / pw;
                pw = avail_phone_w;
                ph *= s;
            }
            if ph > avail_phone_h {
                let s = avail_phone_h / ph;
                ph = avail_phone_h;
                pw *= s;
            }
            (pw, ph)
        };

        Some(((pw + tb_extra_w).max(280.0), (ph + tb_extra_h).max(280.0)))
    }
}

fn new_processor(d3d: &D3d11Context, cfg: &AppConfig) -> windows::core::Result<GpuNv12Processor> {
    let mut processor = GpuNv12Processor::new(d3d.device.clone(), d3d.context.clone())?;
    processor.set_color_grading(cfg.color_grading());
    Ok(processor)
}

/// A phone connected over AirPlay.
struct AirplayPhone {
    name: String,
    model: String,
    ipad: i32,
    addr: Option<String>,
}

struct PendingUsbMeta {
    name: String,
    model: String,
    ipad: i32,
}

/// A video stream some receiver has open.
struct StreamInfo {
    origin: Origin,
    rotation: i32,
}

struct ProMirrorApp {
    session: String,
    proxy: EventLoopProxy<AppWakeEvent>,
    shared_config: AppConfig,
    slots: Vec<MirrorWindowSlot>,

    // Shared GPU + Parallel Decode Pool, and the thread that puts pictures on screen
    d3d: Option<Arc<D3d11Context>>,
    decode_pool: Option<VideoDecodePool>,
    hub: Arc<FrameHub>,
    presenter: Rc<Presenter>,
    next_view: ViewId,
    format_events: mpsc::Receiver<(u32, VideoFormat)>,
    video_events: Option<mpsc::Receiver<VideoEvent>>,
    /// Set while the GPU device has to be replaced.
    graphics_due: Option<Instant>,
    graphics_attempts: u32,
    /// This PC has a GPU, even if software rendering stands in for it at the moment.
    has_gpu: bool,
    gpu_probe: Option<JoinHandle<bool>>,
    last_gpu_probe: Instant,

    // Shared IPC + Audio + 32-bit iOS AirPlay Bridge + Pure-Rust 64-bit Native USB & AirPlay Hosts
    _ctrl_shm: Option<SharedControlBlock>,
    audio_ctrl: Arc<AudioControl>,
    audio_engine: Option<WasapiAudioEngine>,
    bridge: Option<BridgeClient>,
    bridge_started: Instant,
    bridge_generation: u32,
    /// View of the window whose phone was last chosen to be heard.
    heard_view: Option<ViewId>,
    /// When to start the bridge, if it should be running and is not.
    bridge_due: Option<Instant>,
    bridge_backoff: RestartBackoff,
    /// The previous bridge process on its way out.
    bridge_closing: Option<JoinHandle<()>>,
    airplay_video: Option<AirPlayMirrorHost>,
    native_usb: Option<NativeUsbHost>,
    native_airplay: Option<NativeAirPlayHost>,

    // Who is connected (NO ghost black windows created before first real decoded frame!)
    phones: BTreeMap<u64, AirplayPhone>,
    pending_usb: Option<PendingUsbMeta>,
    streams: HashMap<u32, StreamInfo>,
    formats: HashMap<u32, VideoFormat>,

    // Driver / VCam registration background receivers
    driver_install_rx: Option<std::sync::mpsc::Receiver<Result<u32, String>>>,
    vcam_register_rx: Option<std::sync::mpsc::Receiver<Result<u32, String>>>,
    auto_driver_attempted: bool,
    driver_poll_until: Option<Instant>,
    last_driver_poll: Instant,

    // GitHub Releases Auto-Update background state
    update_check_rx: Option<mpsc::Receiver<(bool, UpdateCheckResult)>>,
    update_download: Option<(ReleaseInfo, Arc<DownloadProgress>)>,
    startup_update_checked: bool,
    startup_update_due: Instant,

    metrics: LogSink,
    awake: bool,
    start_time: Instant,
    last_housekeeping: Instant,
    last_gpu_check: Instant,
}

impl ProMirrorApp {
    fn new(proxy: EventLoopProxy<AppWakeEvent>) -> Self {
        let session = format!("pm_v2_{}", std::process::id());
        let shared_config = AppConfig::load();
        let audio_ctrl = AudioControl::new();
        let (hub, format_events) = FrameHub::new(proxy.clone()).expect("video wake event");
        let presenter = Presenter::new(hub.clone(), proxy.clone());
        let now = Instant::now();
        Self {
            session,
            proxy,
            shared_config,
            slots: Vec::with_capacity(MAX_DEVICE_WINDOWS),
            d3d: None,
            decode_pool: None,
            hub,
            presenter: Rc::new(presenter),
            next_view: 0,
            format_events,
            video_events: None,
            graphics_due: None,
            graphics_attempts: 0,
            has_gpu: false,
            gpu_probe: None,
            last_gpu_probe: now,
            _ctrl_shm: None,
            audio_ctrl,
            audio_engine: None,
            bridge: None,
            bridge_started: now,
            bridge_generation: 0,
            heard_view: None,
            bridge_due: None,
            bridge_backoff: RestartBackoff::default(),
            bridge_closing: None,
            airplay_video: None,
            native_usb: None,
            native_airplay: None,
            phones: BTreeMap::new(),
            pending_usb: None,
            streams: HashMap::new(),
            formats: HashMap::new(),
            driver_install_rx: None,
            vcam_register_rx: None,
            auto_driver_attempted: false,
            driver_poll_until: None,
            last_driver_poll: now,
            update_check_rx: None,
            update_download: None,
            startup_update_checked: false,
            startup_update_due: now + Duration::from_secs(2),
            metrics: diagnostics::metrics_log(),
            awake: false,
            start_time: now,
            last_housekeeping: now,
            last_gpu_check: now,
        }
    }

    fn create_slot(
        &mut self,
        event_loop: &ActiveEventLoop,
        title: &str,
        size: (f64, f64),
        vcam_slot: usize,
    ) -> windows::core::Result<MirrorWindowSlot> {
        let d3d = self.d3d.clone().ok_or_else(windows::core::Error::empty)?;
        self.next_view += 1;
        MirrorWindowSlot::create(
            event_loop,
            &d3d,
            self.presenter.clone(),
            self.next_view,
            self.shared_config.clone(),
            title,
            size,
            vcam_slot,
        )
    }

    fn init_runtime(&mut self, event_loop: &ActiveEventLoop) {
        let cfg = self.shared_config.clone();
        let d3d = Arc::new(D3d11Context::new().expect("D3D11Context init"));
        self.d3d = Some(d3d.clone());
        self.video_events = Some(self.presenter.start(d3d.clone(), 0));
        self.has_gpu = d3d.is_hardware;

        // Primary Window (Slot 0) starts on Home; hides Home automatically when Device #1 mirrors!
        let mut primary = self
            .create_slot(event_loop, "ProMirror", (DEFAULT_HOME_W, DEFAULT_HOME_H), 0)
            .expect("primary window");
        center_window_in_work_area(&primary.window);

        let ctrl_shm = SharedControlBlock::create_or_open(&self.session).expect("control SHM");
        let v_shm = video_shm_name(&self.session);
        let v_evt = video_event_name(&self.session);
        let video_consumer =
            ShmRingConsumer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
                .expect("video ring");

        // Start dedicated multi-threaded per-stream H.264 decode pool (ZERO UI thread blocking!)
        self.hub.set_low_latency(cfg.low_latency_display);
        let decode_pool = VideoDecodePool::start(
            video_consumer,
            d3d.mf_dxgi_manager.clone(),
            self.hub.clone(),
        );

        // Start WASAPI Audio Engine
        self.audio_ctrl.set_muted(cfg.audio_muted);
        self.audio_ctrl.set_volume(cfg.audio_volume);
        let dev_query = if cfg.audio_device.is_empty() {
            None
        } else {
            Some(cfg.audio_device.clone())
        };
        let audio_engine = WasapiAudioEngine::start(&self.session, dev_query, self.audio_ctrl.clone());

        let use_native_usb = std::env::var("PROMIRROR_LEGACY_USB").as_deref() != Ok("1");
        let native_usb = if use_native_usb {
            primary.state.usb_service_ok = true;
            Some(NativeUsbHost::start(
                decode_pool.direct_spawner(),
                self.audio_ctrl.clone(),
                self.proxy.clone(),
            ))
        } else {
            None
        };

        let want_vcam = cfg.vcam_enabled;
        self.slots.push(primary);
        self.decode_pool = Some(decode_pool);
        self._ctrl_shm = Some(ctrl_shm);
        self.audio_engine = Some(audio_engine);
        self.native_usb = native_usb;

        if native_airplay_requested() {
            self.restart_native_airplay(cfg.airplay_resolution);
        }
        if self.bridge_services().is_some() {
            self.start_bridge();
        } else if let Some(primary) = self.slots.first_mut() {
            primary.state.bridge_ready = true;
        }
        if want_vcam {
            self.set_vcam_enabled(true);
        }
    }

    /// AirPlay and USB services the 32-bit bridge has to provide, or `None` if it is not needed
    /// because the native receivers cover everything that is switched on.
    fn bridge_services(&self) -> Option<(bool, bool)> {
        let airplay = self.shared_config.airplay_enabled && !native_airplay_requested();
        let usb = self.native_usb.is_none();
        (airplay || usb).then_some((airplay, usb))
    }

    fn start_bridge(&mut self) {
        self.bridge_due = None;
        let Some((airplay, usb)) = self.bridge_services() else { return };
        self.bridge_generation = self.bridge_generation % BRIDGE_GENERATIONS + 1;
        self.bridge_started = Instant::now();
        let id_base = self.bridge_generation * BRIDGE_ID_RANGE;

        // Host AirPlay mirroring video TCP (36000+) directly in 64-bit ProMirror.exe for Zero-SHM
        // + 64-bit AES-NI decryption (unless PROMIRROR_BRIDGE_VIDEO=1 requests legacy bridge video).
        let want_direct_video =
            airplay && std::env::var("PROMIRROR_BRIDGE_VIDEO").as_deref() != Ok("1");
        if want_direct_video {
            if let Some(av) = self.airplay_video.as_ref() {
                av.set_id_base(id_base);
            } else if let Some(pool) = self.decode_pool.as_ref() {
                match AirPlayMirrorHost::start(id_base, pool.direct_spawner(), self.proxy.clone()) {
                    Ok(av) => self.airplay_video = Some(av),
                    Err(e) => tracing::warn!(%e, "falling back to bridge-side AirPlay video"),
                }
            }
        }

        let spawned = BridgeClient::spawn(
            &BridgeOptions {
                session: &self.session,
                airplay_name: &self.shared_config.airplay_name,
                quality: self.shared_config.airplay_resolution,
                airplay,
                usb,
                external_mirror_port: if want_direct_video {
                    self.airplay_video.as_ref().map(|av| av.port())
                } else {
                    None
                },
                id_base,
            },
            self.proxy.clone(),
        );
        match spawned {
            Ok(bridge) => self.bridge = Some(bridge),
            Err(error) => {
                tracing::error!(error, "bridge did not start");
                if self.bridge_backoff.failures() == 0 {
                    if let Some(primary) = self.slots.first_mut() {
                        primary.state.set_toast("Không khởi động được promirror-bridge-x86.exe");
                        primary.redraw();
                    }
                }
                self.bridge_due =
                    Some(Instant::now() + self.bridge_backoff.next_delay(Duration::ZERO));
            }
        }
    }

    /// Runs the native AirPlay receiver with the current settings, or stops it if AirPlay is off.
    fn restart_native_airplay(&mut self, resolution: i32) {
        if self.native_airplay.take().is_some() {
            self.forget_airplay(false);
        }
        let Some(pool) = self.decode_pool.as_ref() else { return };
        if self.shared_config.airplay_enabled {
            self.native_airplay = Some(NativeAirPlayHost::start(
                self.shared_config.airplay_name.clone(),
                resolution,
                std::env::var("PROMIRROR_PURE_MDNS").as_deref() == Ok("1"),
                pool.direct_spawner(),
                self.audio_ctrl.clone(),
                self.proxy.clone(),
            ));
        }
    }

    /// Ends the bridge without waiting for it. It gets a moment to say goodbye on the network.
    fn stop_bridge(&mut self) {
        self.bridge_due = None;
        if let Some(av) = self.airplay_video.as_ref() {
            av.disconnect(None);
        }
        if let Some(bridge) = self.bridge.take() {
            self.bridge_closing = std::thread::Builder::new()
                .name("pm-bridge-close".into())
                .spawn(move || drop(bridge))
                .ok();
            self.forget_airplay(true);
        }
    }

    /// Closes the streams and sessions of a receiver that is gone: the bridge, which may also
    /// have served USB, or the native AirPlay receiver. Their windows wait for the phones to come
    /// back to the next one.
    fn forget_airplay(&mut self, bridge: bool) {
        let served = |id: u64| (id >= u64::from(BRIDGE_ID_RANGE)) == bridge;
        self.phones.retain(|id, _| !served(*id));
        let gone: Vec<u32> = self
            .streams
            .iter()
            .filter(|(id, info)| served(u64::from(**id)) && (bridge || !info.origin.usb))
            .map(|(id, _)| *id)
            .collect();
        for slot in self.slots.iter_mut().filter(|slot| slot.state.mirroring) {
            let lost_stream = slot.stream_id.is_some_and(|id| gone.contains(&id));
            if lost_stream || slot.airplay_id.is_some_and(served) {
                slot.stream_id = None;
                slot.airplay_id = None;
                slot.wait_for_phone(wait_for_return_ms(EndReason::Lost, false));
            }
        }
        for id in gone {
            self.close_stream(id);
        }
    }

    fn close_stream(&mut self, id: u32) {
        self.streams.remove(&id);
        self.formats.remove(&id);
        if let Some(pool) = &self.decode_pool {
            pool.close_stream(id);
        }
    }

    /// Starts the bridge when its time has come and the previous one has left.
    fn supervise_bridge(&mut self) {
        if self.bridge_closing.as_ref().is_some_and(JoinHandle::is_finished) {
            self.bridge_closing = None;
        }
        if self.bridge_closing.is_none()
            && self.bridge.is_none()
            && self.bridge_due.is_some_and(|due| Instant::now() >= due)
        {
            self.start_bridge();
        }
    }

    fn uptime_ms(&self) -> u64 {
        self.start_time.elapsed().as_millis() as u64
    }

    fn allocate_free_vcam_slot(&self) -> usize {
        for cand in 0..VCAM_MAX_CAMERAS {
            if !self.slots.iter().any(|s| s.state.mirroring && s.vcam_slot == cand) {
                return cand;
            }
        }
        self.slots.len().min(VCAM_MAX_CAMERAS - 1)
    }

    fn sync_global_flags(&mut self) {
        let active_cnt = self.slots.iter().filter(|s| s.state.mirroring).count();
        for s in &mut self.slots {
            s.state.active_device_count = active_cnt;
            s.state.vcam_slot = s.vcam_slot;
            s.state.vcam_active = s.vcam_session.is_some();
        }
    }

    fn sync_shared_config_to_slots(&mut self) {
        let cfg = self.shared_config.clone();
        let cg = cfg.color_grading();
        self.audio_ctrl.set_muted(cfg.audio_muted);
        self.audio_ctrl.set_volume(cfg.audio_volume);
        for slot in &mut self.slots {
            slot.presenter.set_color(slot.view, cg);
            slot.state.config = cfg.clone();
            slot.needs_redraw = true;
            let lvl = if cfg.topmost {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            };
            if let Some(out) = slot.output.as_ref() {
                out.window.set_window_level(lvl);
            }
            slot.window.set_window_level(lvl);
            slot.sync_output_bounds();
            if let Some(out) = slot.output.as_ref() {
                ensure_outer_above_output(
                    window_hwnd(&slot.window),
                    window_hwnd(&out.window),
                    cfg.topmost,
                );
            }
            slot.window.request_redraw();
        }
        cfg.save();
    }

    fn set_vcam_enabled(&mut self, enabled: bool) {
        let any_mirroring = self.slots.iter().any(|s| s.state.mirroring);
        let mut any_failed = false;

        if enabled {
            if let Some(d3d) = self.d3d.as_ref() {
                for (i, slot) in self.slots.iter_mut().enumerate() {
                    if slot.state.mirroring || (!any_mirroring && i == 0) {
                        if !slot.start_vcam(d3d) {
                            any_failed = true;
                        }
                    } else {
                        slot.stop_vcam();
                    }
                }
            }
            if any_failed {
                if let Some(slot) = self.slots.first_mut() {
                    slot.state
                        .set_toast("Camera ảo chưa đăng ký đủ 4 luồng — mở Cài đặt → bấm Đăng ký 4 Camera ảo!");
                }
            }
        } else {
            for slot in &mut self.slots {
                slot.stop_vcam();
            }
        }
        self.sync_global_flags();
    }

    /// Shows every stream that has decoded a picture, and follows changes of its size.
    fn place_streams(&mut self, event_loop: &ActiveEventLoop) {
        if self.graphics_due.is_some() {
            return;
        }
        while let Ok((id, format)) = self.format_events.try_recv() {
            // The stream may have been closed while the message was on its way.
            if self.hub.contains(id) {
                self.formats.insert(id, format);
            }
        }
        // A picture can be decoded before the receiver has announced its stream.
        let known: Vec<(u32, VideoFormat)> = self
            .formats
            .iter()
            .filter(|(id, _)| self.streams.contains_key(id))
            .map(|(id, format)| (*id, *format))
            .collect();
        let mut need_layout = false;
        for (id, format) in known {
            let Some((idx, relayout)) = self.window_for_stream(event_loop, id, format) else {
                continue;
            };
            need_layout |= relayout;
            let state = &mut self.slots[idx].state;
            state.hw_decode = format.hardware;
            if (state.video_w, state.video_h) != (format.width, format.height) {
                state.video_w = format.width;
                state.video_h = format.height;
                let ipad = i32::from(state.bezel == DeviceBezel::IPad);
                state.bezel = classify_bezel(ipad, format.width, format.height);
                need_layout = true;
            }
        }
        if need_layout {
            self.sync_global_flags();
            self.auto_layout_windows();
        }
    }

    /// Finds or opens the window for a stream. Also returns whether windows need arranging.
    fn window_for_stream(
        &mut self,
        event_loop: &ActiveEventLoop,
        stream_id: u32,
        format: VideoFormat,
    ) -> Option<(usize, bool)> {
        let info = self.streams.get(&stream_id)?;
        let (origin, rotation) = (info.origin.clone(), info.rotation);

        // Seamless AirPlay -> USB handover: when the user plugs in the SAME iPhone via cable
        // while it is mirroring (or waiting) over AirPlay, immediately close the AirPlay session
        // and switch that exact window + Virtual Camera slot over to USB with zero wait.
        if origin.usb {
            if let Some(usb_name) = self.pending_usb.as_ref().map(|u| u.name.as_str()) {
                if let Some(air_idx) = self.slots.iter().position(|s| {
                    s.state.mirroring
                        && !s.state.via_usb
                        && same_device_name(&s.state.device_name, usb_name)
                }) {
                    let old_stream = self.slots[air_idx].stream_id.take();
                    let old_aid = self.slots[air_idx].airplay_id.take();
                    if let Some(old) = old_stream {
                        self.close_stream(old);
                    }
                    if let Some(aid) = old_aid {
                        self.phones.remove(&aid);
                        if let Some(av) = self.airplay_video.as_ref() {
                            av.disconnect(Some(aid));
                        }
                        if let Some(native) = self.native_airplay.as_ref() {
                            native.disconnect(aid);
                        }
                        if let Some(bridge) = self.bridge.as_ref() {
                            bridge.disconnect_id(aid);
                        }
                    }
                    let (name, model, ipad) = self
                        .pending_usb
                        .take()
                        .map(|usb| (usb.name, usb.model, usb.ipad))
                        .unwrap_or_default();
                    let slot = &mut self.slots[air_idx];
                    slot.stream_id = Some(stream_id);
                    slot.phone_addr = None;
                    let waited_until = slot.gone_deadline.take();
                    slot.state
                        .toast_text
                        .take_if(|(_, until)| Some(*until) == waited_until);
                    slot.recovering = false;
                    slot.state.via_usb = true;
                    slot.state.mirroring = true;
                    slot.state.page = ScreenPage::Mirroring;
                    slot.state.mirror_settings_sub = None;
                    slot.state.paused = false;
                    slot.state.stream_rotation = rotation;
                    slot.state.video_w = format.width;
                    slot.state.video_h = format.height;
                    slot.state.bezel = classify_bezel(ipad, format.width, format.height);
                    if !name.is_empty() {
                        slot.state.device_name = name.clone();
                        slot.window.set_title(&format!("ProMirror - {name} (USB)"));
                        if let Some(out) = slot.output.as_ref() {
                            out.window.set_title(&slot.output_title());
                        }
                    }
                    if !model.is_empty() {
                        slot.state.device_model = model;
                    }
                    slot.state.set_toast("Đã chuyển sang kết nối USB");
                    slot.sync_view();
                    slot.redraw();
                    tracing::info!(
                        stream_id,
                        rotation,
                        window = air_idx,
                        ?format,
                        "handed over same iPhone seamlessly from AirPlay to USB"
                    );
                    self.refocus_audio(air_idx);
                    return Some((air_idx, true));
                }
            }
        }

        let windows: Vec<WindowUse> = self.slots.iter().map(MirrorWindowSlot::window_use).collect();
        let placement = place_stream(&windows, stream_id, &origin);
        let idx = match placement {
            Placement::Bound(i) => return Some((i, false)),
            Placement::Resume(i) => {
                if let Some(old) = self.slots[i].stream_id {
                    self.close_stream(old);
                }
                let slot = &mut self.slots[i];
                slot.stream_id = Some(stream_id);
                // The older receiver does not say whose stream it is; it is still the same phone.
                slot.airplay_id = origin.session.or(slot.airplay_id);
                slot.phone_addr = origin.addr.or(slot.phone_addr.take());
                slot.recovering = false;
                let waited_until = slot.gone_deadline.take();
                // Take down the notice that we are waiting for this phone, and only that one.
                slot.state.toast_text.take_if(|(_, until)| Some(*until) == waited_until);
                let turned = slot.state.stream_rotation != rotation;
                slot.state.stream_rotation = rotation;
                slot.sync_view();
                slot.redraw();
                tracing::info!(stream_id, rotation, window = i, "phone's next stream shown");
                self.refocus_audio(i);
                return Some((i, turned));
            }
            // Reuse the Primary Window while it shows Home or the USB guide.
            Placement::Idle(i) => {
                let camera = self.allocate_free_vcam_slot();
                self.slots[i].vcam_slot = camera;
                self.slots[i].state.vcam_slot = camera;
                i
            }
            Placement::New => {
                if self.slots.len() >= MAX_DEVICE_WINDOWS {
                    return None;
                }
                let camera = self.allocate_free_vcam_slot();
                let title = format!("ProMirror #{}", self.slots.len() + 1);
                let size =
                    if format.width > format.height { (820.0, 480.0) } else { (440.0, 820.0) };
                let mut slot = match self.create_slot(event_loop, &title, size, camera) {
                    Ok(slot) => slot,
                    Err(error) => {
                        tracing::error!(%error, "no window for another phone");
                        // Not tried again until the phone sends a different picture size.
                        self.formats.remove(&stream_id);
                        return None;
                    }
                };
                if let Some(first) = self.slots.first() {
                    slot.state.bridge_ready = first.state.bridge_ready;
                    slot.state.airplay_ok = first.state.airplay_ok;
                    slot.state.usb_service_ok = first.state.usb_service_ok;
                }
                self.slots.push(slot);
                self.slots.len() - 1
            }
        };

        // A receiver that does not say whose stream it is: take the phone nobody shows yet.
        let session = origin.session.or_else(|| {
            let shown = |id| self.slots.iter().any(|s| s.airplay_id == Some(id));
            self.phones.keys().copied().find(|id| !origin.usb && !shown(*id))
        });
        let (name, model, ipad) = if origin.usb {
            self.pending_usb.take().map(|usb| (usb.name, usb.model, usb.ipad))
        } else {
            session
                .and_then(|id| self.phones.get(&id))
                .map(|phone| (phone.name.clone(), phone.model.clone(), phone.ipad))
        }
        .unwrap_or_default();

        let slot = &mut self.slots[idx];
        slot.stream_id = Some(stream_id);
        slot.airplay_id = session;
        slot.phone_addr = origin.addr;
        slot.gone_deadline = None;
        slot.recovering = false;
        slot.state.via_usb = origin.usb;
        slot.state.mirroring = true;
        slot.state.page = ScreenPage::Mirroring;
        slot.state.mirror_settings_sub = None;
        slot.state.user_rotation = 0;
        slot.state.paused = false;
        slot.state.stream_rotation = rotation;
        slot.state.video_w = format.width;
        slot.state.video_h = format.height;
        slot.state.bezel = classify_bezel(ipad, format.width, format.height);
        if !name.is_empty() {
            let suffix = if origin.usb { " (USB)" } else { "" };
            slot.window.set_title(&format!("ProMirror - {name}{suffix}"));
            slot.state.device_name = name;
        }
        if !model.is_empty() {
            slot.state.device_model = model;
        }
        slot.sync_view();
        tracing::info!(stream_id, rotation, usb = origin.usb, ?format, window = idx, "stream shown");

        // Spawn dedicated 100% clean borderless Output window beneath the Preview bezel!
        if let Some(d3d) = self.d3d.as_ref() {
            let slot = &mut self.slots[idx];
            slot.ensure_output_window(event_loop, d3d);
            // If Virtual Camera is ON, immediately bind this device to its OWN dedicated Camera #1..#4!
            if self.shared_config.vcam_enabled {
                slot.start_vcam(d3d);
            }
        }

        let only_one = self.slots.iter().filter(|s| s.state.mirroring).count() == 1;
        if self.slots[idx].state.config.auto_fullscreen && only_one {
            let slot = &mut self.slots[idx];
            slot.state.fullscreen = true;
            slot.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            slot.sync_output_bounds();
        }
        self.refocus_audio(idx);
        Some((idx, true))
    }

    /// Makes the phone in window `idx` the one that is heard.
    fn focus_audio(&mut self, idx: usize) {
        let slot = &self.slots[idx];
        self.heard_view = Some(slot.view);
        let Some(stream) = slot.stream_id else { return };
        if stream < BRIDGE_ID_RANGE {
            self.audio_ctrl.set_focus(stream);
            return;
        }
        self.audio_ctrl.set_focus(BRIDGE_SOURCE);
        if let (Some(session), Some(bridge)) = (slot.airplay_id, self.bridge.as_ref()) {
            bridge.set_audio_focus(session);
        }
    }

    /// Repeats the choice after the stream in window `idx` changed, if that window was chosen or
    /// the user is in it. The receiver knows nothing about the phone's earlier stream.
    fn refocus_audio(&mut self, idx: usize) {
        let slot = &self.slots[idx];
        if self.heard_view == Some(slot.view)
            || slot.window.has_focus()
            || slot.output.as_ref().is_some_and(|o| o.window.has_focus()) {
            self.focus_audio(idx);
        }
    }

    fn poll_bridge_events(&mut self) {
        let mut pending = Vec::new();
        if let Some(bridge) = self.bridge.as_ref() {
            while let Ok(ev) = bridge.events.try_recv() {
                pending.push(ev);
            }
        }
        if let Some(av) = self.airplay_video.as_ref() {
            while let Ok(ev) = av.events.try_recv() {
                pending.push(ev);
            }
        }
        if let Some(usb) = self.native_usb.as_ref() {
            while let Ok(ev) = usb.events.try_recv() {
                pending.push(ev);
            }
        }
        if let Some(ap) = self.native_airplay.as_ref() {
            while let Ok(ev) = ap.events.try_recv() {
                pending.push(ev);
            }
        }

        let now_ms = self.uptime_ms();
        let mut need_layout = false;
        let mut trigger_auto_driver = false;
        let mut primary_dirty = false;

        // 1. Poll background ProMirror-Driver.exe completion
        if let Some(rx) = self.driver_install_rx.as_ref() {
            if let Ok(res) = rx.try_recv() {
                self.driver_install_rx = None;
                primary_dirty = true;
                match res {
                    Ok(code) => {
                        if let Some(slot) = self.slots.first_mut() {
                            if code == 0 {
                                slot.state.usb_state_code = 0;
                                slot.state.usb_stage = UsbGuideStage::InstallSuccess {
                                    finished_ms: now_ms,
                                };
                                slot.state.set_toast("Cài đặt driver USB thành công!");
                            } else {
                                slot.state.usb_stage = UsbGuideStage::InstallFailed(format!(
                                    "ProMirror-Driver kết thúc với mã lỗi {code}"
                                ));
                            }
                        }
                        if code == 0 {
                            self.driver_poll_until = Some(Instant::now() + Duration::from_secs(25));
                            self.last_driver_poll = Instant::now() - Duration::from_secs(2);
                        }
                    }
                    Err(e) => {
                        if let Some(slot) = self.slots.first_mut() {
                            slot.state.usb_stage = UsbGuideStage::InstallFailed(e);
                        }
                    }
                }
            }
        }

        // 1b. Poll background 4-Slot Virtual Camera COM registration
        if let Some(rx) = self.vcam_register_rx.as_ref() {
            if let Ok(res) = rx.try_recv() {
                self.vcam_register_rx = None;
                primary_dirty = true;
                match res {
                    Ok(0) => {
                        if let Some(slot) = self.slots.first_mut() {
                            slot.state
                                .set_toast("Đã đăng ký thành công 4 Camera ảo (ProMirror Video 1..4)!");
                        }
                        if self.shared_config.vcam_enabled {
                            self.set_vcam_enabled(true);
                        }
                    }
                    Ok(code) => {
                        if let Some(slot) = self.slots.first_mut() {
                            slot.state
                                .set_toast(format!("Đăng ký Camera ảo kết thúc với mã lỗi {code}"));
                        }
                    }
                    Err(e) => {
                        if let Some(slot) = self.slots.first_mut() {
                            slot.state.set_toast(e);
                        }
                    }
                }
            }
        }

        // 1c. GitHub Releases Auto-Update background trigger & polling
        if !self.startup_update_checked && Instant::now() >= self.startup_update_due {
            self.startup_update_checked = true;
            if self.shared_config.auto_check_update {
                self.start_update_check(false);
            }
        }
        if let Some(rx) = self.update_check_rx.as_ref() {
            if let Ok((manual, res)) = rx.try_recv() {
                self.update_check_rx = None;
                primary_dirty = true;
                if let Some(slot) = self.slots.first_mut() {
                    slot.state.update_checking = false;
                    match res {
                        UpdateCheckResult::UpToDate(ver) => {
                            slot.state.update_status_text = Some(format!(
                                "Bạn đang dùng phiên bản mới nhất (v{CURRENT_VERSION})."
                            ));
                            if manual {
                                slot.state.set_toast(format!(
                                    "ProMirror v{ver} là phiên bản mới nhất!"
                                ));
                            }
                        }
                        UpdateCheckResult::Available(info) => {
                            let skipped = !manual
                                && !self.shared_config.skipped_update_version.is_empty()
                                && self.shared_config.skipped_update_version == info.version;
                            slot.state.update_status_text = Some(format!(
                                "Đã có bản mới v{} (hiện tại v{CURRENT_VERSION}).",
                                info.version
                            ));
                            if !skipped {
                                tracing::info!(
                                    current = CURRENT_VERSION,
                                    latest = %info.version,
                                    "newer ProMirror GitHub Release available; prompting user"
                                );
                                slot.state.update_error = None;
                                slot.state.update_prompt = Some(info);
                            }
                        }
                        UpdateCheckResult::Error(err) => {
                            tracing::debug!(error = %err, "update check failed");
                            if manual {
                                slot.state.update_status_text =
                                    Some(format!("Không kiểm tra được: {err}"));
                                slot.state.set_toast("Không thể kết nối GitHub để kiểm tra cập nhật");
                            }
                        }
                    }
                }
            }
        }

        // 2. USB State Machine Timers (InstallSuccess auto-advance, Loading 15s watchdog, Trust auto-advance)
        if let Some(primary) = self.slots.first_mut() {
            if !primary.state.mirroring && primary.state.page == ScreenPage::UsbGuide {
                match primary.state.usb_stage.clone() {
                    UsbGuideStage::InstallingDriver { .. } => {
                        primary_dirty = true;
                    }
                    UsbGuideStage::InstallSuccess { finished_ms } => {
                        if now_ms.saturating_sub(finished_ms) >= 1800 {
                            primary.state.usb_stage = if primary.state.usb_trusted {
                                UsbGuideStage::Connecting {
                                    percent: 30,
                                    started_ms: now_ms,
                                }
                            } else {
                                UsbGuideStage::NeedTrust { show_help_tips: false }
                            };
                            primary_dirty = true;
                        }
                    }
                    UsbGuideStage::Connecting { started_ms, .. } => {
                        if now_ms.saturating_sub(started_ms) >= 15_000 {
                            primary.state.usb_stage = UsbGuideStage::ConnectFailed(
                                "Quá thời gian chờ tín hiệu USB (15 giây). Hãy rút cáp cắm lại hoặc bấm Thử kết nối lại USB."
                                    .into(),
                            );
                            primary_dirty = true;
                        }
                    }
                    UsbGuideStage::NeedTrust { .. } => {
                        if primary.state.usb_trusted {
                            primary.state.usb_stage = UsbGuideStage::Connecting {
                                percent: 45,
                                started_ms: now_ms,
                            };
                            primary_dirty = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        // Poll libwxaus getDriverState / getDevTrustState every 1s during driver install or Trust wait
        let need_trust_poll = self
            .slots
            .first()
            .map(|s| {
                !s.state.mirroring
                    && matches!(
                        s.state.usb_stage,
                        UsbGuideStage::NeedTrust { .. } | UsbGuideStage::InstallSuccess { .. }
                    )
            })
            .unwrap_or(false);
        let poll_active = need_trust_poll
            || self
                .driver_poll_until
                .map(|u| Instant::now() < u)
                .unwrap_or(false);
        if poll_active && self.last_driver_poll.elapsed() >= Duration::from_secs(1) {
            self.last_driver_poll = Instant::now();
            if let Some(usb) = self.native_usb.as_ref() {
                usb.check_driver();
            } else if let Some(b) = self.bridge.as_ref() {
                b.check_usb_driver();
            }
        }

        // 3. Process bridge JSON events (NEVER spawn blank ghost windows here!)
        for ev in pending {
            match ev {
                BridgeEvent::Exited => {
                    let uptime = self.bridge_started.elapsed();
                    let delay = self.bridge_backoff.next_delay(uptime);
                    tracing::error!(?uptime, ?delay, "bridge stopped unexpectedly; restarting");
                    self.stop_bridge();
                    self.bridge_due = Some(Instant::now() + delay);
                    let native_usb_ok = self.native_usb.is_some();
                    for slot in &mut self.slots {
                        slot.state.bridge_ready = false;
                        slot.state.airplay_ok = false;
                        slot.state.usb_service_ok = native_usb_ok;
                        if !slot.state.mirroring {
                            slot.state.set_toast("Dịch vụ AirPlay bị dừng, đang tự khởi động lại...");
                        }
                        slot.needs_redraw = true;
                    }
                }
                BridgeEvent::Ready { airplay, usb } => {
                    let native_usb_ok = self.native_usb.is_some();
                    for s in &mut self.slots {
                        s.state.bridge_ready = true;
                        s.state.airplay_ok = airplay;
                        s.state.usb_service_ok = usb || native_usb_ok;
                        s.needs_redraw = true;
                    }
                }
                BridgeEvent::AirplayStatus { ok, code, name } => {
                    if !name.is_empty() {
                        self.shared_config.airplay_name = name.clone();
                    }
                    for s in &mut self.slots {
                        s.state.airplay_ok = ok;
                        s.state.airplay_err_code = code;
                        if !name.is_empty() {
                            s.state.config.airplay_name = name.clone();
                        }
                        s.needs_redraw = true;
                    }
                }
                BridgeEvent::AirplayConnect {
                    id,
                    connected,
                    connect_type,
                    name,
                    addr,
                    reason,
                } => {
                    if !connected {
                        // Handle disconnect on BOTH mirror channel (type 1) and control channel (type 0)!
                        self.phones.remove(&id);
                        if let Some(idx) =
                            self.slots.iter().position(|s| s.airplay_id == Some(id))
                        {
                            let slot = &mut self.slots[idx];
                            let wait = wait_for_return_ms(reason, slot.recovering);
                            tracing::info!(id, ?reason, wait, "phone disconnected");
                            if wait > 0 {
                                slot.airplay_id = None;
                                slot.wait_for_phone(wait);
                            } else {
                                self.disconnect_slot_index(idx, false);
                                need_layout = true;
                            }
                        }
                    } else if connect_type == 1 {
                        // Remembered only; a window opens when the first real picture arrives!
                        self.phones.entry(id).or_insert(AirplayPhone {
                            name,
                            model: String::new(),
                            ipad: 0,
                            addr,
                        });
                    }
                }
                BridgeEvent::AirplayWindow {
                    id,
                    w,
                    h,
                    ipad,
                    model,
                } => {
                    if let Some(phone) = self.phones.get_mut(&id) {
                        if !model.is_empty() {
                            phone.model = model.clone();
                        }
                        phone.ipad = ipad;
                    }
                    if let Some(slot) = self.slots.iter_mut().find(|s| s.airplay_id == Some(id)) {
                        if !model.is_empty() {
                            slot.state.device_model = model;
                        }
                        // The window takes its new shape when the first picture of that size
                        // has been decoded, in one step with the picture.
                        slot.state.bezel = classify_bezel(ipad, w, h);
                        slot.needs_redraw = true;
                    }
                }
                BridgeEvent::StreamOpen { stream_id, via_usb, session } => {
                    let addr = session
                        .and_then(|id| self.phones.get(&id))
                        .and_then(|phone| phone.addr.clone());
                    let origin = Origin { usb: via_usb, session, addr };
                    self.streams.insert(stream_id, StreamInfo { origin, rotation: 0 });
                }
                BridgeEvent::StreamClose { stream_id } => {
                    self.close_stream(stream_id);
                    if let Some(idx) = self.slots.iter().position(|s| s.stream_id == Some(stream_id))
                    {
                        let slot = &mut self.slots[idx];
                        if slot.recovering {
                            slot.stream_id = None;
                            slot.wait_for_phone(wait_for_return_ms(EndReason::Closed, true));
                        } else if slot.airplay_id.is_none() && !slot.state.via_usb {
                            self.disconnect_slot_index(idx, false);
                            need_layout = true;
                        } else {
                            // A turning phone opens its next stream at once.
                            slot.stream_id = None;
                            slot.gone_deadline = Some(Instant::now() + STREAM_SWAP);
                        }
                    }
                }
                BridgeEvent::StreamRot { stream_id, rot } => {
                    if let Some(info) = self.streams.get_mut(&stream_id) {
                        let r = rot.rem_euclid(4);
                        info.rotation = r;
                        let slot = self.slots.iter_mut().find(|slot| slot.stream_id == Some(stream_id));
                        tracing::debug!(stream_id, rotation = r, bound = slot.is_some(), "stream rotation received");
                        if let Some(slot) = slot {
                            if slot.state.stream_rotation != r {
                                slot.state.stream_rotation = r;
                                slot.needs_redraw = true;
                                need_layout = true;
                            }
                        }
                    }
                }
                BridgeEvent::UsbDriverInfo { driver_ok, trusted } => {
                    if let Some(primary) = self.slots.first_mut() {
                        primary.state.usb_driver_ok = driver_ok;
                        primary.state.usb_trusted = trusted;
                        primary_dirty = true;
                    }
                }
                BridgeEvent::UsbState { code } => {
                    primary_dirty = true;
                    match code {
                        -3 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    if !self.auto_driver_attempted
                                        && !matches!(
                                            primary.state.usb_stage,
                                            UsbGuideStage::InstallingDriver { .. }
                                        )
                                    {
                                        self.auto_driver_attempted = true;
                                        trigger_auto_driver = true;
                                    } else if !matches!(
                                        primary.state.usb_stage,
                                        UsbGuideStage::InstallingDriver { .. }
                                    ) {
                                        primary.state.usb_stage = UsbGuideStage::NeedDriver;
                                    }
                                }
                            }
                        }
                        25 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    primary.state.usb_stage = UsbGuideStage::DriverConflict;
                                }
                            }
                        }
                        21 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                primary.state.usb_trusted = false;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    primary.state.usb_stage =
                                        UsbGuideStage::NeedTrust { show_help_tips: false };
                                }
                            }
                        }
                        1..=9 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    let started = match primary.state.usb_stage {
                                        UsbGuideStage::Connecting { started_ms, .. } => started_ms,
                                        _ => now_ms,
                                    };
                                    primary.state.usb_stage = UsbGuideStage::Connecting {
                                        percent: (code * 10) as u8,
                                        started_ms: started,
                                    };
                                }
                            }
                        }
                        -2 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    primary.state.usb_stage = UsbGuideStage::ConnectFailed(
                                        "Cổng kết nối USB đang bị phần mềm khác chiếm dụng. Hãy đóng iTunes/3uTools hoặc bấm Thử kết nối lại USB."
                                            .into(),
                                    );
                                }
                            }
                        }
                        10 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = 10;
                            }
                        }
                        26 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    primary.state.usb_stage = UsbGuideStage::ConnectFailed(
                                        "Màn hình iPhone đang khóa. Hãy mở khóa iPhone rồi bấm Thử kết nối lại USB."
                                            .into(),
                                    );
                                }
                            }
                        }
                        27 | 28 => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = code;
                                if !primary.state.mirroring {
                                    primary.state.page = ScreenPage::UsbGuide;
                                    primary.state.usb_stage = UsbGuideStage::ConnectFailed(
                                        "iPhone đã nhận cáp USB nhưng dịch vụ chiếu màn hình trên iPhone đang tạm treo. Hãy mở khóa màn hình, rút cáp cắm lại (nếu vẫn không lên, khởi động lại iPhone là nhận ngay — không cần bật Chế độ nhà phát triển)."
                                            .into(),
                                    );
                                }
                            }
                        }
                        24 => {
                            self.pending_usb = None;
                            if let Some(idx) =
                                self.slots.iter().position(|s| s.state.mirroring && s.state.via_usb)
                            {
                                // Unless the cable service was only restarted to fix the picture.
                                if !self.slots[idx].recovering {
                                    self.disconnect_slot_index(idx, false);
                                    need_layout = true;
                                }
                            } else if let Some(primary) = self.slots.first_mut() {
                                primary.state.usb_state_code = 0;
                                primary.state.usb_stage = UsbGuideStage::WaitingCable;
                            }
                        }
                        _ => {}
                    }
                }
                BridgeEvent::UsbWindow {
                    w,
                    h,
                    ipad,
                    model,
                    name,
                } => {
                    // Proactively close any AirPlay session belonging to this exact same iPhone
                    // as soon as USB Lockdown identifies it, so iOS switches cleanly to cable.
                    if let Some(air_idx) = self.slots.iter().position(|s| {
                        s.state.mirroring
                            && !s.state.via_usb
                            && same_device_name(&s.state.device_name, &name)
                    }) {
                        if let Some(aid) = self.slots[air_idx].airplay_id {
                            if let Some(av) = self.airplay_video.as_ref() {
                                av.disconnect(Some(aid));
                            }
                            if let Some(native) = self.native_airplay.as_ref() {
                                native.disconnect(aid);
                            }
                            if let Some(bridge) = self.bridge.as_ref() {
                                bridge.disconnect_id(aid);
                            }
                        }
                    }

                    if let Some(slot) = self
                        .slots
                        .iter_mut()
                        .find(|s| s.state.mirroring && s.state.via_usb)
                    {
                        if !name.is_empty() {
                            slot.state.device_name = name.clone();
                            let out_title = slot.output_title();
                            if let Some(out) = slot.output.as_ref() {
                                out.window.set_title(&out_title);
                            } else {
                                slot.window.set_title(&format!("ProMirror - {name} (USB)"));
                            }
                        }
                        if !model.is_empty() {
                            slot.state.device_model = model;
                        }
                        slot.state.bezel = classify_bezel(ipad, w, h);
                        slot.needs_redraw = true;
                        need_layout = true;
                        // If a duplicate AirPlay slot for the same phone is still open, close it.
                        if let Some(dup_idx) = self.slots.iter().position(|s| {
                            s.state.mirroring
                                && !s.state.via_usb
                                && same_device_name(&s.state.device_name, &name)
                        }) {
                            self.disconnect_slot_index(dup_idx, false);
                        }
                    } else {
                        self.pending_usb = Some(PendingUsbMeta { name, model, ipad });
                    }
                }
                BridgeEvent::MirrorKey {
                    ip,
                    key_hex,
                    iv_hex,
                    name,
                    model,
                    os_ver,
                } => {
                    if let (Some(av), Ok(ip_v4), Some(key), Some(iv)) = (
                        self.airplay_video.as_ref(),
                        ip.parse::<std::net::Ipv4Addr>(),
                        decode_hex_16(&key_hex),
                        decode_hex_16(&iv_hex),
                    ) {
                        av.on_mirror_key(ip_v4, key, iv, name, model, os_ver);
                    }
                }
                BridgeEvent::MirrorStop { ip } => {
                    let mut closed_active = false;
                    if let (Some(av), Ok(ip_v4)) = (
                        self.airplay_video.as_ref(),
                        ip.parse::<std::net::Ipv4Addr>(),
                    ) {
                        closed_active = av.on_mirror_stop(ip_v4);
                    }
                    // If the TCP socket already closed with an error milliseconds before RTSP
                    // /stop2 arrived, cancel any waiting reconnect slot for this iPhone immediately.
                    if !closed_active && !ip.is_empty() {
                        if let Some(idx) = self.slots.iter().position(|s| {
                            s.state.mirroring
                                && !s.state.via_usb
                                && s.stream_id.is_none()
                                && s.gone_deadline.is_some()
                                && !s.recovering
                                && s.phone_addr.as_deref() == Some(ip.as_str())
                        }) {
                            tracing::info!(%ip, idx, "cancelling waiting AirPlay slot on /stop2");
                            self.disconnect_slot_index(idx, false);
                            need_layout = true;
                        }
                    }
                }
                BridgeEvent::ExtSessionBind { id, ip } => {
                    if let Some(bridge) = self.bridge.as_ref() {
                        bridge.bind_ext_session(id, &ip);
                    }
                }
                BridgeEvent::ExtSessionUnbind { id } => {
                    if let Some(bridge) = self.bridge.as_ref() {
                        bridge.unbind_ext_session(id);
                    }
                }
            }
        }

        if primary_dirty {
            if let Some(primary) = self.slots.first_mut() {
                primary.needs_redraw = true;
            }
        }
        if trigger_auto_driver {
            self.start_usb_driver_install();
        }
        self.sync_global_flags();
        if need_layout {
            self.auto_layout_windows();
        }
    }

    fn poll_video_events(&mut self, event_loop: &ActiveEventLoop) {
        let Some(events) = self.video_events.as_ref() else { return };
        for event in events.try_iter() {
            let view = match &event {
                VideoEvent::DeviceLost => {
                    tracing::error!("GPU device lost; making a new one");
                    self.graphics_due.get_or_insert_with(Instant::now);
                    continue;
                }
                VideoEvent::Texture { view, .. }
                | VideoEvent::Drawn { view }
                | VideoEvent::Screenshot { view, .. }
                | VideoEvent::OutputFailed { view } => *view,
            };
            let Some(slot) = self.slots.iter_mut().find(|slot| slot.view == view) else { continue };
            match event {
                VideoEvent::Texture { srv, .. } => {
                    slot.egui_renderer.set_user_texture(VIDEO_TEXTURE_ID, Some(srv));
                }
                VideoEvent::Screenshot { result, .. } => slot.state.set_toast(match result {
                    Ok(path) => format!(
                        "Đã lưu ảnh: {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    Err(error) => format!("Lỗi chụp ảnh: {error}"),
                }),
                VideoEvent::OutputFailed { .. } => {
                    if let (Some(d3d), true) = (self.d3d.as_ref(), slot.state.mirroring) {
                        tracing::warn!(view, "video window stopped working; opening it again");
                        slot.destroy_output_window();
                        slot.ensure_output_window(event_loop, d3d);
                    }
                }
                VideoEvent::Drawn { .. } | VideoEvent::DeviceLost => {}
            }
            slot.redraw();
        }
    }

    /// Replaces the GPU device after a driver reset, update or removal, and everything made on
    /// it. The phones stay connected.
    fn rebuild_graphics(&mut self, event_loop: &ActiveEventLoop) {
        // Swap chains of the lost device have to be gone before their windows get new ones.
        self.presenter.stop();
        self.hub.clear();
        for slot in &mut self.slots {
            slot.drop_graphics();
        }
        self.graphics_attempts += 1;
        let settle = self.graphics_attempts > GPU_REBUILD_ATTEMPTS;
        let made = D3d11Context::new()
            .ok()
            // While a driver is being installed only the software renderer is on offer.
            .filter(|d3d| !d3d.is_lost() && (d3d.is_hardware || !self.has_gpu || settle));
        let restored = made.is_some_and(|d3d| {
            let d3d = Arc::new(d3d);
            let manager = d3d.mf_dxgi_manager.clone();
            let generation = self.decode_pool.as_ref().map_or(0, |p| p.replace_device(manager));
            self.video_events = Some(self.presenter.start(d3d.clone(), generation));
            let mut ok = true;
            for slot in &mut self.slots {
                if let Err(error) = slot.restore_graphics(event_loop, &d3d) {
                    tracing::warn!(%error, "window not restored on the new GPU device");
                    ok = false;
                }
            }
            self.has_gpu |= d3d.is_hardware;
            self.d3d = Some(d3d);
            ok
        });
        if restored {
            self.hub.pictures_lost();
            tracing::info!(attempts = self.graphics_attempts, "graphics restored");
            self.graphics_due = None;
            self.graphics_attempts = 0;
        } else {
            self.graphics_due = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    /// Gets frozen pictures moving again: asks the phone for a keyframe, then for a new session.
    fn recover_frozen_video(&mut self) {
        let now_ms = (now_ns() / 1_000_000) as u64;
        for slot in &mut self.slots {
            let Some(stream) = slot.stream_id else { continue };
            let Some(health) = self.hub.health(stream) else { continue };
            let frozen_since = health.frozen_since_ms();
            let mut action = slot.watchdog.poll(now_ms, frozen_since);
            if health.take_keyframe_wish() && frozen_since.is_none() {
                action = Some(RecoveryAction::RequestKeyframe);
            }
            let session = slot.airplay_id.filter(|_| stream >= BRIDGE_ID_RANGE);
            match action {
                None => {}
                Some(RecoveryAction::RequestKeyframe) => {
                    if let (Some(session), Some(bridge)) = (session, self.bridge.as_ref()) {
                        tracing::warn!(session, "asking the phone for a keyframe");
                        bridge.request_keyframe(session);
                    }
                }
                Some(RecoveryAction::Reconnect) => {
                    tracing::warn!(stream, "picture frozen; ending the session so it can restart");
                    match (slot.state.via_usb, &self.native_usb, &self.native_airplay) {
                        (true, Some(usb), _) => usb.restart(),
                        (true, None, _) => {
                            if let Some(bridge) = &self.bridge {
                                bridge.restart_usb();
                            }
                        }
                        (false, _, Some(native)) if stream < BRIDGE_ID_RANGE => {
                            if let Some(id) = slot.airplay_id {
                                native.disconnect(id);
                            }
                        }
                        _ => match (session, self.bridge.as_ref()) {
                            (Some(session), Some(bridge)) => {
                                if let Some(av) = self.airplay_video.as_ref() {
                                    av.disconnect(Some(session));
                                }
                                bridge.disconnect_id(session);
                            }
                            _ => continue,
                        },
                    }
                    slot.recovering = true;
                    slot.state.set_toast("Hình bị đứng, đang kết nối lại...");
                    slot.redraw();
                }
            }
        }
    }

    fn update_telemetry_and_timers(&mut self) {
        // Close windows whose phone stopped sending video and did not come back in time
        let now = Instant::now();
        let expired: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.state.mirroring && slot.stream_id.is_none())
            .filter(|(_, slot)| slot.gone_deadline.is_some_and(|deadline| now >= deadline))
            .map(|(i, _)| i)
            .collect();
        if !expired.is_empty() {
            for idx in expired.into_iter().rev() {
                self.disconnect_slot_index(idx, false);
            }
            self.auto_layout_windows();
        }

        let mirroring = self.slots.iter().any(|s| s.state.mirroring);
        if mirroring != self.awake {
            self.awake = mirroring;
            keep_awake(mirroring);
        }

        let engine = self.d3d.as_ref().map_or("D3D11VA", |d| d.hw_engine_name());
        for slot in &mut self.slots {
            let elapsed = slot.last_stat_tick.elapsed();
            if elapsed < Duration::from_secs(1) {
                continue;
            }
            slot.last_stat_tick = Instant::now();
            let stats = self.presenter.take_stats(slot.view);
            let input = slot.stream_id.map(|id| self.hub.take_counters(id)).unwrap_or_default();
            if slot.state.mirroring {
                let line = metrics_line(slot, &stats, &input, elapsed, engine, &self.audio_ctrl);
                self.metrics.line(&line);
            }
            if slot.state.toast_text.is_some()
                || matches!(slot.state.page, ScreenPage::Settings(_))
                || slot.state.mirror_settings_sub.is_some()
            {
                slot.needs_redraw = true;
            }
        }
    }

    fn disconnect_slot_index(&mut self, idx: usize, notify_bridge: bool) {
        if idx >= self.slots.len() {
            return;
        }
        let aid = self.slots[idx].airplay_id;
        let was_usb = self.slots[idx].state.via_usb;
        if let Some(id) = self.slots[idx].stream_id {
            self.close_stream(id);
        }
        if notify_bridge {
            if was_usb {
                if let Some(usb) = self.native_usb.as_ref() {
                    usb.disconnect();
                } else if let Some(b) = self.bridge.as_ref() {
                    b.restart_usb();
                }
            } else if let (Some(native), Some(id)) = (self.native_airplay.as_ref(), aid) {
                native.disconnect(id);
            } else if let (Some(b), Some(id)) = (self.bridge.as_ref(), aid) {
                if let Some(av) = self.airplay_video.as_ref() {
                    av.disconnect(Some(id));
                }
                b.disconnect_id(id);
            }
        }

        if self.slots.len() > 1 {
            let mut removed = self.slots.remove(idx);
            removed.release_media();
            removed.window.set_fullscreen(None);
        } else {
            let slot = &mut self.slots[0];
            slot.release_media();
            slot.state.mirroring = false;
            slot.state.via_usb = false;
            slot.state.usb_state_code = 0;
            slot.state.usb_stage = UsbGuideStage::WaitingCable;
            slot.state.video_w = 0;
            slot.state.video_h = 0;
            slot.state.stream_rotation = 0;
            slot.state.user_rotation = 0;
            slot.state.fullscreen = false;
            slot.state.mirror_settings_sub = None;
            slot.state.wb_strokes.clear();
            slot.state.page = ScreenPage::Home;
            slot.needs_redraw = true;
            slot.window.set_title("ProMirror");
            slot.window.set_fullscreen(None);
            let _ = slot
                .window
                .request_inner_size(LogicalSize::new(DEFAULT_HOME_W, DEFAULT_HOME_H));
            center_window_in_work_area(&slot.window);
            slot.window.request_redraw();
        }
        self.sync_global_flags();
    }

    fn auto_layout_windows(&mut self) {
        let mirroring_indices: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state.mirroring && !s.state.fullscreen)
            .map(|(i, _)| i)
            .collect();
        if mirroring_indices.is_empty() {
            return;
        }

        let wa = get_work_area();
        let wa_w = (wa.right - wa.left) as f64;
        let wa_h = (wa.bottom - wa.top) as f64;
        let count = mirroring_indices.len();
        let gap_px = 14.0;

        let mut planned: Vec<(usize, f64, f64, f64)> = Vec::with_capacity(count);
        for &idx in &mirroring_indices {
            let slot = &self.slots[idx];
            let scale = slot.window.scale_factor();
            // Match ApowerMirror `CalcSizeForShow` (`WorkingArea.Width * 19/20`, full work-area height)
            // without double-shrinking inside `compute_mirror_logical_size`.
            let per_w_budget =
                ((wa_w - gap_px * ((count - 1) as f64)) * 0.96) / (count as f64) / scale;
            let per_h_budget = (wa_h * 0.97) / scale;
            if let Some((lw, lh)) = slot.compute_mirror_logical_size(per_w_budget, per_h_budget) {
                planned.push((idx, lw, lh, scale));
            }
        }
        if planned.is_empty() {
            return;
        }

        let total_px_w: f64 = planned.iter().map(|(_, lw, _, sc)| lw * sc).sum::<f64>()
            + gap_px * ((planned.len().saturating_sub(1)) as f64);
        let mut cur_x = (wa.left as f64) + ((wa_w - total_px_w) * 0.5).max(0.0);

        for (idx, lw, lh, sc) in planned {
            let slot = &mut self.slots[idx];
            let _ = slot
                .window
                .request_inner_size(LogicalSize::new(lw.round() as u32, lh.round() as u32));
            let px_h = lh * sc;
            let y = (wa.top as f64) + ((wa_h - px_h) * 0.5).max(0.0);
            slot.window
                .set_outer_position(PhysicalPosition::new(cur_x.round() as i32, y.round() as i32));
            slot.sync_output_bounds();
            slot.redraw();
            cur_x += lw * sc + gap_px;
        }
    }

    fn render_slot(&mut self, window_id: WindowId, event_loop: &ActiveEventLoop) {
        let Some(idx) = self.slots.iter().position(|s| s.id() == window_id) else {
            return;
        };
        let Some(d3d) = self.d3d.as_ref() else {
            return;
        };
        let now_s = self.start_time.elapsed().as_secs_f64();
        let now_ms = self.uptime_ms();

        let actions = {
            let slot = &mut self.slots[idx];
            slot.needs_redraw = false;
            let sz = slot.window.inner_size();
            if sz.width == 0 || sz.height == 0 {
                return;
            }
            slot.state.uptime_ms = now_ms;
            let Some(swapchain) = slot.swapchain.as_mut() else {
                return;
            };
            swapchain.resize(d3d, sz.width, sz.height);
            let ppp = slot.window.scale_factor() as f32;

            let raw_input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(sz.width as f32 / ppp, sz.height as f32 / ppp),
                )),
                time: Some(now_s),
                modifiers: slot.modifiers,
                events: std::mem::take(&mut slot.raw_events),
                ..Default::default()
            };

            let mut actions = UiActions::default();
            let full_output = slot.egui_ctx.run(raw_input, |ctx| {
                actions = render_ui(ctx, &mut slot.state, &mut slot.assets);
            });

            let _ = slot.egui_renderer.update_textures(&full_output.textures_delta);
            let primitives = slot.egui_ctx.tessellate(full_output.shapes, ppp);

            if let Some(rtv) = swapchain.rtv.as_ref() {
                let clear = if swapchain.is_transparent()
                    && (!slot.state.fullscreen || slot.state.using_output_window)
                {
                    [0.0, 0.0, 0.0, 0.0]
                } else if matches!(slot.state.page, ScreenPage::Mirroring) {
                    [0.0, 0.0, 0.0, 1.0]
                } else {
                    [0.98, 0.98, 0.98, 1.0]
                };
                let _ = slot.egui_renderer.paint(
                    rtv,
                    swapchain.w,
                    swapchain.h,
                    ppp,
                    &primitives,
                    clear,
                );
                let result = swapchain.present();
                if d3d.is_discrete {
                    unsafe { d3d.context.Flush() };
                }
                if result.is_err() && d3d.is_lost() {
                    self.graphics_due.get_or_insert_with(Instant::now);
                }
            }
            // Keep Output window perfectly aligned with any Preview UI toggle (toolbar/simple/fullscreen)
            slot.sync_output_bounds();
            slot.sync_view();
            actions
        };

        self.handle_actions(window_id, actions, event_loop);
    }

    fn handle_actions(&mut self, window_id: WindowId, actions: UiActions, event_loop: &ActiveEventLoop) {
        let Some(idx) = self.slots.iter().position(|s| s.id() == window_id) else {
            return;
        };

        if actions.drag_window {
            let _ = self.slots[idx].window.drag_window();
        }
        if actions.minimize {
            if let Some(out) = self.slots[idx].output.as_ref() {
                // Minimizing the owner Output window automatically hides its owned Preview bezel too!
                out.window.set_minimized(true);
            } else {
                self.slots[idx].window.set_minimized(true);
            }
        }
        if let Some(topmost) = actions.topmost_changed {
            self.shared_config.topmost = topmost;
            self.sync_shared_config_to_slots();
        }
        if actions.toggle_fullscreen {
            let entering_fs = {
                let slot = &mut self.slots[idx];
                slot.state.fullscreen = !slot.state.fullscreen;
                slot.window.set_fullscreen(if slot.state.fullscreen {
                    Some(Fullscreen::Borderless(None))
                } else {
                    None
                });
                slot.needs_redraw = true;
                slot.window.request_redraw();
                slot.state.fullscreen
            };
            if entering_fs {
                self.slots[idx].sync_output_bounds();
            } else {
                self.auto_layout_windows();
            }
        }
        if actions.rotate_cw {
            let slot = &mut self.slots[idx];
            // Icon arrow points counter-clockwise (left): shader rotation 1 = 90° CW, 3 = 90° CCW.
            slot.state.user_rotation = (slot.state.user_rotation + 3).rem_euclid(4);
            slot.sync_view();
            slot.needs_redraw = true;
            self.auto_layout_windows();
        }
        if actions.take_screenshot {
            self.take_gpu_screenshot(idx);
        }
        if actions.open_output_folder {
            let _ = std::fs::create_dir_all(&self.shared_config.output_dir);
            let _ = std::process::Command::new("explorer.exe")
                .arg(&self.shared_config.output_dir)
                .spawn();
        }
        if actions.config_changed {
            let display_changed = self.shared_config.low_latency_display
                != self.slots[idx].state.config.low_latency_display;
            self.shared_config = self.slots[idx].state.config.clone();
            self.sync_shared_config_to_slots();
            if display_changed {
                self.hub.set_low_latency(self.shared_config.low_latency_display);
            }
            if let Some(d3d) = self.d3d.as_ref().filter(|_| display_changed) {
                // A window cannot change the way it is drawn, so it is replaced.
                for slot in self.slots.iter_mut().filter(|slot| slot.output.is_some()) {
                    slot.destroy_output_window();
                    slot.ensure_output_window(event_loop, d3d);
                }
            }
        }
        if let Some(vcam_on) = actions.vcam_toggled {
            self.shared_config.vcam_enabled = vcam_on;
            self.set_vcam_enabled(vcam_on);
            self.sync_shared_config_to_slots();
        }
        if actions.register_vcam_admin {
            if self.vcam_register_rx.is_none() {
                if let Some(slot) = self.slots.first_mut() {
                    slot.state
                        .set_toast("Đang đăng ký 4 Camera ảo (vui lòng bấm Yes trên hộp thoại Admin)...");
                }
                let (tx, rx) = std::sync::mpsc::channel();
                self.vcam_register_rx = Some(rx);
                let _ = std::thread::Builder::new()
                    .name("pm-register-vcam".into())
                    .spawn(move || {
                        let _ = tx.send(register_vcam_4slots_admin());
                    });
            }
        }
        if let Some(q) = actions.quality_changed {
            let label = match q {
                0 => "720P (60 FPS)",
                1 => "1080P (60 FPS)",
                5 => "4K / Gốc (60 FPS)",
                _ => "2K (60 FPS)",
            };
            if let Some(b) = self.bridge.as_ref() {
                b.set_quality(q);
            } else if self.native_airplay.is_some() {
                // Restart Pure-Rust AirPlay with the new DisplayProfile
                self.restart_native_airplay(q);
            }
            if let Some(slot) = self.slots.first_mut() {
                let msg = if slot.state.mirroring && !slot.state.via_usb {
                    format!("Đã đổi AirPlay sang {label} — tắt/bật lại Phản chiếu để áp dụng")
                } else {
                    format!("Đã đặt độ phân giải AirPlay: {label}")
                };
                slot.state.set_toast(msg);
            }
        }
        if actions.airplay_restart_requested {
            if self.native_airplay.is_some() || native_airplay_requested() {
                self.restart_native_airplay(self.shared_config.airplay_resolution);
                if self.native_airplay.is_none() {
                    if let Some(primary) = self.slots.first_mut() {
                        primary.state.airplay_ok = false;
                    }
                }
            } else if self.native_usb.is_some() {
                // Pure-Rust USB owns wired connections, so the 32-bit bridge ONLY hosts AirPlay.
                // Respawning the bridge process guarantees libairplay.dll's Bonjour sockets are
                // 100% closed and flushed (libairplay's in-process StopAirplay leaks old mDNS
                // handles and causes duplicate ProMirror entries on iPhone).
                self.stop_bridge();
                self.bridge_backoff.reset();
                if self.shared_config.airplay_enabled {
                    self.bridge_due = Some(Instant::now());
                } else if let Some(primary) = self.slots.first_mut() {
                    primary.state.airplay_ok = false;
                }
            } else if let Some(b) = self.bridge.as_ref() {
                b.restart_airplay(&self.shared_config.airplay_name);
            }
        }
        if actions.install_usb_driver {
            self.start_usb_driver_install();
        }
        if actions.check_usb_trust_now {
            if let Some(usb) = self.native_usb.as_ref() {
                usb.check_driver();
            } else if let Some(b) = self.bridge.as_ref() {
                b.check_usb_driver();
            }
        }
        if actions.restart_usb_service {
            if let Some(usb) = self.native_usb.as_ref() {
                usb.restart();
            } else if let Some(b) = self.bridge.as_ref() {
                b.restart_usb();
            }
            if let Some(primary) = self.slots.first_mut() {
                primary.state.usb_state_code = 0;
                primary.state.usb_stage = UsbGuideStage::WaitingCable;
                primary.state.set_toast("Đang khởi động lại dịch vụ USB iPhone...");
                primary.needs_redraw = true;
                primary.window.request_redraw();
            }
        }
        if actions.check_update_manual {
            self.start_update_check(true);
        }
        if let Some(info) = actions.start_update_download {
            self.start_update_download(info);
        }
        if let Some(ver) = actions.skip_update_version {
            self.shared_config.skipped_update_version = ver.clone();
            self.sync_shared_config_to_slots();
            if let Some(primary) = self.slots.first_mut() {
                primary
                    .state
                    .set_toast(format!("Đã bỏ qua thông báo cho bản v{ver}"));
            }
        }
        if let Some(url) = actions.open_update_url {
            open_url_in_browser(&url);
        }
        if let Some(new_dev) = actions.audio_device_changed {
            if let Some(old) = self.audio_engine.take() {
                old.stop();
            }
            self.audio_ctrl.stop.store(false, Ordering::Release);
            let q = if new_dev.is_empty() { None } else { Some(new_dev) };
            self.audio_engine = Some(WasapiAudioEngine::start(
                &self.session,
                q,
                self.audio_ctrl.clone(),
            ));
        }
        if actions.resize_for_mirror {
            self.auto_layout_windows();
        }
        if actions.close_or_disconnect {
            if self.slots[idx].state.mirroring {
                self.disconnect_slot_index(idx, true);
                self.auto_layout_windows();
            } else if self.slots.len() > 1 {
                self.slots.remove(idx);
                self.sync_global_flags();
            } else {
                self.shared_config.save();
                event_loop.exit();
            }
        }
    }

    fn start_usb_driver_install(&mut self) {
        if self.driver_install_rx.is_some() {
            return;
        }
        let now_ms = self.uptime_ms();
        if let Some(primary) = self.slots.first_mut() {
            primary.state.usb_stage = UsbGuideStage::InstallingDriver { started_ms: now_ms };
            if !primary.state.mirroring {
                primary.state.page = ScreenPage::UsbGuide;
            }
            primary.needs_redraw = true;
            primary.window.request_redraw();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.driver_install_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("promirror-driver-install".into())
            .spawn(move || {
                let res = run_wxusb_driver_installer();
                let _ = tx.send(res);
            });
    }

    fn take_gpu_screenshot(&mut self, idx: usize) {
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let png = slot.state.config.screenshot_png;
        let ext = if png { "png" } else { "jpg" };
        let path: PathBuf = slot
            .state
            .config
            .output_dir
            .join(format!("ProMirror_{ts}.{ext}"));
        self.presenter.screenshot(slot.view, path, png);
    }

    /// Takes in what the other threads and processes report, and does the regular upkeep.
    fn poll_events(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_bridge_events();
        self.poll_update_download(event_loop);
        self.place_streams(event_loop);
        self.poll_video_events(event_loop);
        for slot in &mut self.slots {
            slot.sync_view();
        }
        if self.last_housekeeping.elapsed() >= HOUSEKEEPING {
            self.last_housekeeping = Instant::now();
            self.housekeeping(event_loop);
        }
    }

    fn start_update_check(&mut self, manual: bool) {
        if self.update_check_rx.is_some() || self.update_download.is_some() {
            return;
        }
        if let Some(primary) = self.slots.first_mut() {
            primary.state.update_checking = true;
            if manual {
                primary.state.update_status_text = Some("Đang kiểm tra GitHub Releases...".into());
            }
            primary.redraw();
        }
        let (tx, rx) = mpsc::channel();
        self.update_check_rx = Some(rx);
        spawn_update_check(manual, tx, self.proxy.clone());
    }

    fn start_update_download(&mut self, info: ReleaseInfo) {
        if self.update_download.is_some() {
            return;
        }
        let progress = DownloadProgress::new(info.setup_size);
        if let Some(primary) = self.slots.first_mut() {
            primary.state.update_downloading = Some((0, info.setup_size));
            primary.state.update_error = None;
            primary.redraw();
        }
        spawn_download_installer(info.clone(), progress.clone(), self.proxy.clone());
        self.update_download = Some((info, progress));
    }

    fn poll_update_download(&mut self, event_loop: &ActiveEventLoop) {
        let Some((info, progress)) = self.update_download.as_ref() else {
            return;
        };
        let done_bytes = progress.downloaded.load(Ordering::Relaxed);
        let total_bytes = progress.total.load(Ordering::Relaxed);
        if let Some(primary) = self.slots.first_mut() {
            if primary.state.update_downloading != Some((done_bytes, total_bytes)) {
                primary.state.update_downloading = Some((done_bytes, total_bytes));
                primary.redraw();
            }
        }
        let finished = progress.result.lock().ok().and_then(|mut r| r.take());
        let Some(outcome) = finished else {
            return;
        };
        let release_title = info.title.clone();
        self.update_download = None;
        match outcome {
            Ok(exe_path) => {
                tracing::info!(path = %exe_path.display(), "update installer downloaded; launching");
                match launch_installer_elevated(&exe_path) {
                    Ok(()) => {
                        self.shared_config.save();
                        event_loop.exit();
                    }
                    Err(err) => {
                        if let Some(primary) = self.slots.first_mut() {
                            primary.state.update_downloading = None;
                            primary.state.update_error = Some(err);
                            primary.redraw();
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(release = %release_title, error = %err, "update download failed");
                if let Some(primary) = self.slots.first_mut() {
                    primary.state.update_downloading = None;
                    primary.state.update_error = Some(err);
                    primary.redraw();
                }
            }
        }
    }

    fn housekeeping(&mut self, event_loop: &ActiveEventLoop) {
        self.supervise_bridge();
        // A new session would be wasted while there is no GPU to decode its keyframe.
        if self.graphics_due.is_none() {
            self.recover_frozen_video();
        }
        self.update_telemetry_and_timers();
        if self.last_gpu_check.elapsed() >= Duration::from_secs(1) {
            self.last_gpu_check = Instant::now();
            if self.d3d.as_ref().is_some_and(|d3d| d3d.is_lost()) {
                self.graphics_due.get_or_insert_with(Instant::now);
            }
        }
        self.look_for_gpu();
        if self.graphics_due.is_some_and(|due| Instant::now() >= due) {
            self.rebuild_graphics(event_loop);
        }
    }

    /// After having settled for software rendering, goes back to the GPU once it works again.
    fn look_for_gpu(&mut self) {
        let on_gpu = self.d3d.as_ref().is_none_or(|d3d| d3d.is_hardware);
        if on_gpu || !self.has_gpu || self.graphics_due.is_some() {
            return;
        }
        if let Some(probe) = self.gpu_probe.take_if(|probe| probe.is_finished()) {
            if probe.join().unwrap_or(false) {
                tracing::info!("the GPU is back");
                self.graphics_due = Some(Instant::now());
            }
        } else if self.gpu_probe.is_none() && self.last_gpu_probe.elapsed() >= GPU_PROBE_INTERVAL {
            self.last_gpu_probe = Instant::now();
            self.gpu_probe = std::thread::Builder::new()
                .name("pm-gpu-probe".into())
                .spawn(|| D3d11Context::new().is_ok_and(|d3d| d3d.is_hardware))
                .ok();
        }
    }
}

fn native_airplay_requested() -> bool {
    std::env::var("PROMIRROR_NATIVE_AIRPLAY").as_deref() == Ok("1")
}

/// One line of `live_metrics.log`. Delays are in ms. `c2d` runs from arrival to decoded, `e2e`
/// from arrival to presented, and `net_max` is the longest a frame was held up before arriving.
fn metrics_line(
    slot: &mut MirrorWindowSlot,
    stats: &ViewStats,
    input: &StreamCounters,
    elapsed: Duration,
    engine: &str,
    audio: &AudioControl,
) -> String {
    let seconds = elapsed.as_secs_f64();
    let presented = stats.presented.max(1) as f64;
    let e2e = stats.arrival_to_present_ms / presented;
    let c2d = stats.arrival_to_decoded_ms / presented;
    let mut intervals = stats.intervals_ms.clone();
    intervals.sort_by(f32::total_cmp);
    let at = |share: f64| {
        let last = intervals.len().saturating_sub(1);
        intervals.get((intervals.len() as f64 * share) as usize).or(intervals.get(last)).copied()
    };
    let (dt_min, dt_p99, dt_max) =
        (at(0.0).unwrap_or(0.0), at(0.99).unwrap_or(0.0), at(1.0).unwrap_or(0.0));

    let sound = &audio.telemetry;
    let packets = sound.packets_received.load(Ordering::Relaxed);
    let new_packets = packets.saturating_sub(std::mem::replace(&mut slot.last_audio_pkts, packets));
    let state = &slot.state;
    format!(
        "ts={} dev=\"{}\" via={} res={}x{} rot={} hw={} rx_fps={:.1} out_fps={:.1} low1p={:.1} dt_min={dt_min:.2} dt_p99={dt_p99:.2} dt_max={dt_max:.2} dec_ms={:.2} gpu_ms={:.2} c2d_ms={c2d:.2} d2s_ms={:.2} e2e_avg={e2e:.2} e2e_max={:.2} net_max={:.1} drop={} hidden={} late25={} aud_hz={} aud_pkts={new_packets} aud_buf={:.1}ms aud_lat={:.1}ms und={} ovr={}",
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        state.device_name,
        if state.via_usb { "usb" } else { "airplay" },
        state.video_w,
        state.video_h,
        state.total_rotation(),
        if state.hw_decode { engine } else { "SW" },
        input.decoded as f64 / seconds,
        stats.presented as f64 / seconds,
        if dt_p99 > 0.1 { 1000.0 / dt_p99 } else { 0.0 },
        input.decode_ms / input.decoded.max(1) as f64,
        stats.draw_ms / presented,
        e2e - c2d,
        stats.max_arrival_to_present_ms,
        input.max_delay_ms,
        input.skipped,
        stats.unshown,
        stats.late,
        sound.in_sample_rate.load(Ordering::Relaxed),
        f64::from(sound.buffer_ms_x10.load(Ordering::Relaxed)) / 10.0,
        f64::from(sound.latency_ms_x10.load(Ordering::Relaxed)) / 10.0,
        sound.underruns.load(Ordering::Relaxed),
        sound.overruns.load(Ordering::Relaxed),
    )
}

impl ApplicationHandler<AppWakeEvent> for ProMirrorApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.slots.is_empty() {
            self.init_runtime(event_loop);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: AppWakeEvent) {
        self.poll_events(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.last_housekeeping.elapsed() >= HOUSEKEEPING {
            self.poll_events(event_loop);
        }
        for slot in &self.slots {
            if slot.needs_redraw {
                slot.window.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.last_housekeeping + HOUSEKEEPING));
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // Handle events arriving on a dedicated Output window (clean livestream capture HWND)
        if let Some(idx) = self.slots.iter().position(|s| s.output_id() == Some(window_id)) {
            let outer_id = self.slots[idx].id();
            match event {
                WindowEvent::Focused(true) => {
                    self.focus_audio(idx);
                    if let Some(out) = self.slots[idx].output.as_ref() {
                        ensure_outer_above_output(
                            window_hwnd(&self.slots[idx].window),
                            window_hwnd(&out.window),
                            self.slots[idx].state.config.topmost,
                        );
                    }
                }
                WindowEvent::CloseRequested => {
                    if self.slots[idx].state.mirroring && self.slots.len() > 1 {
                        self.disconnect_slot_index(idx, true);
                        self.auto_layout_windows();
                    } else {
                        self.shared_config.save();
                        event_loop.exit();
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    if !self.slots[idx].state.whiteboard_on {
                        let is_double = if let Some(out) = self.slots[idx].output.as_mut() {
                            let now = Instant::now();
                            let dbl = out
                                .last_left_click
                                .map(|t| now.duration_since(t) <= Duration::from_millis(350))
                                .unwrap_or(false);
                            out.last_left_click = if dbl { None } else { Some(now) };
                            dbl
                        } else {
                            false
                        };
                        if is_double {
                            let mut a = UiActions::default();
                            a.toggle_fullscreen = true;
                            self.handle_actions(outer_id, a, event_loop);
                        } else if !self.slots[idx].state.fullscreen {
                            let _ = self.slots[idx].window.drag_window();
                        }
                    }
                }
                WindowEvent::ModifiersChanged(m) => {
                    let s = m.state();
                    self.slots[idx].modifiers = Modifiers {
                        alt: s.alt_key(),
                        ctrl: s.control_key(),
                        shift: s.shift_key(),
                        mac_cmd: false,
                        command: s.control_key(),
                    };
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    if event.state == ElementState::Pressed {
                        let mods = self.slots[idx].modifiers;
                        if let PhysicalKey::Code(code) = event.physical_key {
                            match code {
                                KeyCode::F11 => {
                                    let mut a = UiActions::default();
                                    a.toggle_fullscreen = true;
                                    self.handle_actions(outer_id, a, event_loop);
                                }
                                KeyCode::Escape => {
                                    if self.slots[idx].state.fullscreen {
                                        let mut a = UiActions::default();
                                        a.toggle_fullscreen = true;
                                        self.handle_actions(outer_id, a, event_loop);
                                    }
                                }
                                KeyCode::KeyS if mods.ctrl => self.take_gpu_screenshot(idx),
                                KeyCode::KeyR if mods.ctrl => {
                                    let mut a = UiActions::default();
                                    a.rotate_cw = true;
                                    self.handle_actions(outer_id, a, event_loop);
                                }
                                KeyCode::KeyW if mods.ctrl => {
                                    let st = &mut self.slots[idx].state;
                                    st.whiteboard_on = !st.whiteboard_on;
                                    self.slots[idx].needs_redraw = true;
                                    self.slots[idx].window.request_redraw();
                                }
                                KeyCode::KeyM if mods.ctrl => {
                                    self.shared_config.audio_muted = !self.shared_config.audio_muted;
                                    self.sync_shared_config_to_slots();
                                }
                                _ => {}
                            }
                        }
                    }
                }
                WindowEvent::Resized(size) if size.width >= 64 && size.height >= 64 => {
                    self.presenter.resize(self.slots[idx].view, size.width, size.height);
                }
                WindowEvent::RedrawRequested => self.presenter.redraw(self.slots[idx].view),
                _ => {}
            }
            return;
        }

        let Some(idx) = self.slots.iter().position(|s| s.id() == window_id) else {
            return;
        };
        let ppp = self.slots[idx].window.scale_factor() as f32;

        match event {
            WindowEvent::Focused(true) => self.focus_audio(idx),
            WindowEvent::CloseRequested => {
                if self.slots[idx].state.mirroring && self.slots.len() > 1 {
                    self.disconnect_slot_index(idx, true);
                    self.auto_layout_windows();
                } else {
                    self.shared_config.save();
                    event_loop.exit();
                }
            }
            WindowEvent::Moved(_) => self.slots[idx].sync_output_bounds(),
            WindowEvent::Resized(new_sz) => {
                let slot = &mut self.slots[idx];
                if let (Some(d3d), Some(swapchain)) = (self.d3d.as_ref(), slot.swapchain.as_mut()) {
                    swapchain.resize(d3d, new_sz.width, new_sz.height);
                }
                slot.sync_output_bounds();
                slot.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let slot = &mut self.slots[idx];
                slot.pointer_pos = Pos2::new(position.x as f32 / ppp, position.y as f32 / ppp);
                slot.raw_events.push(Event::PointerMoved(slot.pointer_pos));
                slot.needs_redraw = true;
                slot.window.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                let slot = &mut self.slots[idx];
                slot.raw_events.push(Event::PointerGone);
                slot.needs_redraw = true;
                slot.window.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let btn = match button {
                    MouseButton::Left => Some(PointerButton::Primary),
                    MouseButton::Right => Some(PointerButton::Secondary),
                    MouseButton::Middle => Some(PointerButton::Middle),
                    _ => None,
                };
                if let Some(b) = btn {
                    let slot = &mut self.slots[idx];
                    slot.raw_events.push(Event::PointerButton {
                        pos: slot.pointer_pos,
                        button: b,
                        pressed: state == ElementState::Pressed,
                        modifiers: slot.modifiers,
                    });
                    slot.needs_redraw = true;
                    slot.window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let d = match delta {
                    MouseScrollDelta::LineDelta(x, y) => Vec2::new(x * 32.0, y * 32.0),
                    MouseScrollDelta::PixelDelta(p) => Vec2::new(p.x as f32 / ppp, p.y as f32 / ppp),
                };
                let slot = &mut self.slots[idx];
                slot.raw_events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: d,
                    modifiers: slot.modifiers,
                });
                slot.needs_redraw = true;
                slot.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.slots[idx].modifiers = Modifiers {
                    alt: s.alt_key(),
                    ctrl: s.control_key(),
                    shift: s.shift_key(),
                    mac_cmd: false,
                    command: s.control_key(),
                };
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                let mods = self.slots[idx].modifiers;
                if pressed {
                    if let PhysicalKey::Code(code) = event.physical_key {
                        match code {
                            KeyCode::F11 => {
                                let mut a = UiActions::default();
                                a.toggle_fullscreen = true;
                                self.handle_actions(window_id, a, event_loop);
                            }
                            KeyCode::Escape => {
                                let fs = self.slots[idx].state.fullscreen;
                                if fs {
                                    let mut a = UiActions::default();
                                    a.toggle_fullscreen = true;
                                    self.handle_actions(window_id, a, event_loop);
                                } else if self.slots[idx].state.mirror_settings_sub.is_some() {
                                    self.slots[idx].state.mirror_settings_sub = None;
                                } else if matches!(self.slots[idx].state.page, ScreenPage::Settings(_)) {
                                    self.slots[idx].state.open_settings();
                                }
                            }
                            KeyCode::KeyS if mods.ctrl => {
                                self.take_gpu_screenshot(idx);
                            }
                            KeyCode::KeyR if mods.ctrl => {
                                let mut a = UiActions::default();
                                a.rotate_cw = true;
                                self.handle_actions(window_id, a, event_loop);
                            }
                            KeyCode::KeyW if mods.ctrl => {
                                let st = &mut self.slots[idx].state;
                                st.whiteboard_on = !st.whiteboard_on;
                            }
                            KeyCode::KeyM if mods.ctrl => {
                                self.shared_config.audio_muted = !self.shared_config.audio_muted;
                                self.sync_shared_config_to_slots();
                            }
                            _ => {}
                        }
                    }
                    if let Some(txt) = event.text {
                        let s = txt.as_str();
                        if !s.is_empty() && !s.chars().all(|c| c.is_control()) {
                            self.slots[idx].raw_events.push(Event::Text(s.to_string()));
                        }
                    }
                }
                if let Some(k) = map_winit_key(event.physical_key) {
                    let slot = &mut self.slots[idx];
                    slot.raw_events.push(Event::Key {
                        key: k,
                        physical_key: None,
                        pressed,
                        repeat: event.repeat,
                        modifiers: slot.modifiers,
                    });
                }
                if let Some(slot) = self.slots.get_mut(idx) {
                    slot.needs_redraw = true;
                    slot.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_slot(window_id, event_loop);
            }
            _ => {}
        }
    }
}

fn load_app_window_icon() -> Option<Icon> {
    let img = image::load_from_memory(include_bytes!("../assets/logo.png"))
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

fn classify_bezel(ipad_flag: i32, w: u32, h: u32) -> DeviceBezel {
    if ipad_flag == 1 {
        return DeviceBezel::IPad;
    }
    if ipad_flag == 2 {
        return DeviceBezel::IPhoneX;
    }
    if w > 0 && h > 0 {
        let aspect = (w.max(h) as f32) / (w.min(h) as f32);
        // Modern Face ID iPhones (19.5:9 / 20:9, e.g. iPhone X..17 Pro Max): ~2.16
        if aspect >= 1.95 {
            return DeviceBezel::IPhoneX;
        }
        // All iPads: 4:3 (1.333), iPad Pro 11"/Air (1.432), iPad Mini 6/7 (1.523), Stage Manager (~1.56)
        // Classic 16:9 iPhones (SE / 8 / 8 Plus) sit at 1.778.
        if aspect < 1.62 {
            return DeviceBezel::IPad;
        }
    }
    DeviceBezel::Classic
}

fn window_hwnd(window: &Window) -> HWND {
    match window.window_handle().unwrap().as_raw() {
        RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut c_void),
        _ => HWND(std::ptr::null_mut()),
    }
}

fn set_window_owner(child: HWND, owner: HWND) {
    unsafe {
        let _ = SetWindowLongPtrW(child, GWLP_HWNDPARENT, owner.0 as isize);
    }
}

fn set_toolwindow_style(hwnd: HWND, enable: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex = if enable {
            (ex | (WS_EX_TOOLWINDOW.0 as isize)) & !(WS_EX_APPWINDOW.0 as isize)
        } else {
            (ex & !(WS_EX_TOOLWINDOW.0 as isize)) | (WS_EX_APPWINDOW.0 as isize)
        };
        if new_ex != ex {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn set_window_bounds_exact(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND(std::ptr::null_mut()),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
        );
    }
}

fn ensure_outer_above_output(outer: HWND, output: HWND, topmost: bool) {
    unsafe {
        let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let _ = SetWindowPos(
            output,
            z,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = SetWindowPos(
            outer,
            if topmost { HWND_TOPMOST } else { HWND_TOP },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn client_origin_screen(hwnd: HWND) -> (i32, i32) {
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }
    (pt.x, pt.y)
}

fn is_window_minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

fn get_work_area() -> RECT {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    rc
}

fn center_window_in_work_area(window: &Window) {
    let wa = get_work_area();
    let sz = window.outer_size();
    let x = wa.left + ((wa.right - wa.left) - sz.width as i32) / 2;
    let y = wa.top + ((wa.bottom - wa.top) - sz.height as i32) / 2;
    window.set_outer_position(PhysicalPosition::new(x.max(wa.left), y.max(wa.top)));
}

fn map_winit_key(pk: PhysicalKey) -> Option<Key> {
    match pk {
        PhysicalKey::Code(KeyCode::Backspace) => Some(Key::Backspace),
        PhysicalKey::Code(KeyCode::Delete) => Some(Key::Delete),
        PhysicalKey::Code(KeyCode::Enter) => Some(Key::Enter),
        PhysicalKey::Code(KeyCode::Tab) => Some(Key::Tab),
        PhysicalKey::Code(KeyCode::ArrowLeft) => Some(Key::ArrowLeft),
        PhysicalKey::Code(KeyCode::ArrowRight) => Some(Key::ArrowRight),
        PhysicalKey::Code(KeyCode::ArrowUp) => Some(Key::ArrowUp),
        PhysicalKey::Code(KeyCode::ArrowDown) => Some(Key::ArrowDown),
        PhysicalKey::Code(KeyCode::Home) => Some(Key::Home),
        PhysicalKey::Code(KeyCode::End) => Some(Key::End),
        PhysicalKey::Code(KeyCode::Escape) => Some(Key::Escape),
        _ => None,
    }
}

fn exact_native_even_bounds(
    origin_x: i32,
    origin_y: i32,
    video_rect: Rect,
    ppp: f32,
    native_vw: u32,
    native_vh: u32,
    stretch: bool,
) -> (i32, i32, i32, i32) {
    let box_x = origin_x + (video_rect.left() * ppp).round() as i32;
    let box_y = origin_y + (video_rect.top() * ppp).round() as i32;
    let box_w = (video_rect.width() * ppp).round().max(64.0) as i32;
    let box_h = (video_rect.height() * ppp).round().max(64.0) as i32;
    let max_w = (box_w & !1).max(64);
    let max_h = (box_h & !1).max(64);

    if stretch || native_vw == 0 || native_vh == 0 {
        let cx = box_x + (box_w - max_w) / 2;
        let cy = box_y + (box_h - max_h) / 2;
        return (cx, cy, max_w, max_h);
    }

    let ar = (native_vw as f64) / (native_vh as f64);
    let (fit_w, fit_h) = if (max_w as f64) / (max_h as f64) > ar {
        ((max_h as f64) * ar, max_h as f64)
    } else {
        (max_w as f64, (max_w as f64) / ar)
    };
    let base_w = ((fit_w / 2.0).floor() as i32 * 2).clamp(64, max_w);
    let base_h = ((fit_h / 2.0).floor() as i32 * 2).clamp(64, max_h);

    let mut best_w = base_w;
    let mut best_h = base_h;
    let mut best_err = (((best_w as f64) / (best_h as f64)) / ar - 1.0).abs();

    if best_err > 0.0005 {
        for dh in [0, -2, -4, -6] {
            let h = (base_h + dh).clamp(64, max_h) & !1;
            let w = (((h as f64) * ar / 2.0).round() as i32 * 2).clamp(64, max_w);
            let err = (((w as f64) / (h as f64)) / ar - 1.0).abs();
            if err + 0.0002 < best_err {
                best_err = err;
                best_w = w;
                best_h = h;
            }
        }
        for dw in [0, -2, -4, -6] {
            let w = (base_w + dw).clamp(64, max_w) & !1;
            let h = (((w as f64) / ar / 2.0).round() as i32 * 2).clamp(64, max_h);
            let err = (((w as f64) / (h as f64)) / ar - 1.0).abs();
            if err + 0.0002 < best_err {
                best_err = err;
                best_w = w;
                best_h = h;
            }
        }
    }

    let x = box_x + (box_w - best_w) / 2;
    let y = box_y + (box_h - best_h) / 2;
    (x, y, best_w, best_h)
}

fn same_device_name(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    !a.is_empty() && !b.is_empty() && a.to_lowercase() == b.to_lowercase()
}

fn main() {
    preserve_timer_and_boost_process();
    diagnostics::init_logging();

    let event_loop = EventLoop::<AppWakeEvent>::with_user_event()
        .build()
        .expect("EventLoop build");
    let proxy = event_loop.create_proxy();
    let mut app = ProMirrorApp::new(proxy);
    let _ = event_loop.run_app(&mut app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_same_device_name_unicode_and_rejects_empty() {
        assert!(same_device_name("Nhân Viên Z13", "Nhân Viên Z13"));
        assert!(same_device_name(" Nhân Viên Z13 ", "nhân viên z13"));
        assert!(!same_device_name("Nhân Viên Z13", "iPhone 15 Pro"));
        assert!(!same_device_name("", ""));
        assert!(!same_device_name("   ", "Nhân Viên Z13"));
    }

    #[test]
    fn classifies_all_iphone_and_ipad_screen_ratios_accurately() {
        // Modern Face ID iPhones (portrait & landscape, 2K & 1080p)
        assert_eq!(classify_bezel(0, 1184, 2560), DeviceBezel::IPhoneX);
        assert_eq!(classify_bezel(0, 2560, 1184), DeviceBezel::IPhoneX);
        assert_eq!(classify_bezel(0, 888, 1920), DeviceBezel::IPhoneX);
        // Classic 16:9 iPhone SE / 8 / 8 Plus
        assert_eq!(classify_bezel(0, 1080, 1920), DeviceBezel::Classic);
        assert_eq!(classify_bezel(0, 1920, 1080), DeviceBezel::Classic);
        // iPad Pro 12.9"/13" (4:3), iPad Pro 11"/Air (1.43:1), iPad Mini 6/7 (1.52:1)
        assert_eq!(classify_bezel(0, 1920, 2560), DeviceBezel::IPad);
        assert_eq!(classify_bezel(0, 2560, 1920), DeviceBezel::IPad);
        assert_eq!(classify_bezel(0, 1788, 2560), DeviceBezel::IPad);
        assert_eq!(classify_bezel(0, 1680, 2560), DeviceBezel::IPad);
        assert_eq!(classify_bezel(0, 2266, 1488), DeviceBezel::IPad);
    }

    #[test]
    fn exact_native_even_bounds_locks_output_ratio_and_even_pixels() {
        for (nw, nh, vr_w, vr_h, ppp) in [
            (1170u32, 2532u32, 450.3_f32, 974.6_f32, 1.0_f32),
            (2560, 1184, 1424.0, 659.2, 1.25),
            (1536, 2048, 560.0, 747.2, 1.25),
            (2266, 1488, 920.0, 604.5, 1.5),
        ] {
            let vr = Rect::from_min_size(Pos2::new(20.0, 30.0), Vec2::new(vr_w, vr_h));
            let (_x, _y, w, h) = exact_native_even_bounds(100, 100, vr, ppp, nw, nh, false);
            assert_eq!(w % 2, 0, "Output width must be even");
            assert_eq!(h % 2, 0, "Output height must be even");
            let native_ar = (nw as f64) / (nh as f64);
            let out_ar = (w as f64) / (h as f64);
            let rel_err = (out_ar / native_ar - 1.0).abs();
            assert!(
                rel_err < 0.002,
                "Output {w}x{h} drifted {:.4}% from native {nw}x{nh}",
                rel_err * 100.0
            );
        }
    }
}
