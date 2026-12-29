#![windows_subsystem = "windows"]

// Prefer discrete GPU (NVIDIA/AMD) on hybrid laptops; iGPU-only machines use Intel/AMD iGPU cleanly.
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;

#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

mod assets;
mod bridge_client;
mod config;
mod decode_pool;
mod egui_d3d11;
mod native_airplay;
mod native_usb;
mod ui;

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};
use promirror_audio::wasapi::{AudioControl, WasapiAudioEngine};
use promirror_ipc::control::SharedControlBlock;
use promirror_ipc::protocol::*;
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::vcam_shm::{
    vcam_last_device_size_path, VcamShmWriter, VCAM_FMT_NV12, VCAM_MAX_CAMERAS,
};
use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::gpu_processor::{GpuNv12Processor, PreparedSurface};
use promirror_media::scheduling::{preserve_timer_and_boost_process, MmcssGuard};
use promirror_media::vcam_export::GpuVcamExporter;
use promirror_vcam::guids::fit_native_size_for_vcam;
use promirror_vcam::VirtualCameraSession;
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGISwapChain1, IDXGISwapChain2, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, IsIconic, SetWindowLongPtrW, SetWindowPos, SystemParametersInfoW,
    GWLP_HWNDPARENT, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SPI_GETWORKAREA,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Fullscreen, Icon, Window, WindowAttributes, WindowId, WindowLevel};

use crate::assets::UiAssets;
use crate::bridge_client::{
    register_vcam_4slots_admin, run_wxusb_driver_installer, BridgeClient, BridgeEvent,
};
use crate::config::AppConfig;
use crate::decode_pool::{AppWakeEvent, VideoDecodePool};
use crate::egui_d3d11::{EguiD3d11Renderer, VideoSurfaceTarget, VIDEO_TEXTURE_ID};
use crate::native_airplay::NativeAirPlayHost;
use crate::native_usb::NativeUsbHost;
use crate::ui::{
    bezel_inner_ratios, compute_mirror_layout, configure_light_theme, render_ui, AppState,
    DeviceBezel, ScreenPage, UiActions, UsbGuideStage, CARD_SHADOW_PAD, TOOLBAR_LANDSCAPE_OPEN_H,
    TOOLBAR_PORTRAIT_CLOSED_W, TOOLBAR_PORTRAIT_OPEN_W, TOP_PILL_BAND_H,
};

const MAX_DEVICE_WINDOWS: usize = 4;
const DEFAULT_HOME_W: f64 = 408.0 + (CARD_SHADOW_PAD as f64) * 2.0;
const DEFAULT_HOME_H: f64 = 592.0 + (CARD_SHADOW_PAD as f64) * 2.0;

struct DCompState {
    _device: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

struct SwapChainWrap {
    sc: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    dcomp: Option<DCompState>,
    sc_flags: u32,
    w: u32,
    h: u32,
}

impl SwapChainWrap {
    fn new(ctx: &D3d11Context, hwnd: HWND, w: u32, h: u32) -> windows::core::Result<Self> {
        let w = w.max(64);
        let h = h.max(64);
        if let Ok(dc_wrap) = Self::try_create_dcomp(ctx, hwnd, w, h) {
            return Ok(dc_wrap);
        }
        Self::create_hwnd_fallback(ctx, hwnd, w, h)
    }

    fn try_create_dcomp(
        ctx: &D3d11Context,
        hwnd: HWND,
        w: u32,
        h: u32,
    ) -> windows::core::Result<Self> {
        unsafe {
            let dxgi_dev: IDXGIDevice = ctx.device.cast()?;
            let dcomp_dev: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)?;
            let target: IDCompositionTarget = dcomp_dev.CreateTargetForHwnd(hwnd, true)?;
            let visual: IDCompositionVisual = dcomp_dev.CreateVisual()?;

            let waitable_flag = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
            let mut sc_flags = waitable_flag;
            let mut desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: sc_flags,
            };
            let sc = match ctx
                .factory
                .CreateSwapChainForComposition(&ctx.device, &desc, None)
            {
                Ok(sc) => {
                    if let Ok(sc2) = sc.cast::<IDXGISwapChain2>() {
                        let _ = sc2.SetMaximumFrameLatency(1);
                    }
                    sc
                }
                Err(_) => {
                    sc_flags = 0;
                    desc.Flags = 0;
                    ctx.factory
                        .CreateSwapChainForComposition(&ctx.device, &desc, None)?
                }
            };
            let back: ID3D11Texture2D = sc.GetBuffer(0)?;
            let mut rtv = None;
            ctx.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;

            visual.SetContent(&sc)?;
            target.SetRoot(&visual)?;
            dcomp_dev.Commit()?;

            Ok(Self {
                sc,
                rtv,
                dcomp: Some(DCompState {
                    _device: dcomp_dev,
                    _target: target,
                    _visual: visual,
                }),
                sc_flags,
                w,
                h,
            })
        }
    }

    fn create_hwnd_fallback(
        ctx: &D3d11Context,
        hwnd: HWND,
        w: u32,
        h: u32,
    ) -> windows::core::Result<Self> {
        unsafe {
            let candidates = [
                (DXGI_SWAP_EFFECT_DISCARD, 2u32),
                (DXGI_SWAP_EFFECT_FLIP_DISCARD, 3u32),
            ];
            let mut last_err = None;
            for (effect, buf_count) in candidates {
                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: w,
                    Height: h,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: buf_count,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: effect,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    Flags: 0,
                };
                match ctx
                    .factory
                    .CreateSwapChainForHwnd(&ctx.device, hwnd, &desc, None, None)
                {
                    Ok(sc) => {
                        let back: ID3D11Texture2D = sc.GetBuffer(0)?;
                        let mut rtv = None;
                        ctx.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                        return Ok(Self {
                            sc,
                            rtv,
                            dcomp: None,
                            sc_flags: 0,
                            w,
                            h,
                        });
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            Err(last_err.unwrap())
        }
    }

    fn is_transparent(&self) -> bool {
        self.dcomp.is_some()
    }

    fn resize(&mut self, ctx: &D3d11Context, w: u32, h: u32) {
        let w = w.max(64);
        let h = h.max(64);
        let size_changed = w != self.w || h != self.h;
        if !size_changed && self.rtv.is_some() {
            return;
        }
        unsafe {
            if size_changed {
                self.rtv = None;
                ctx.context.OMSetRenderTargets(None, None);
                match self.sc.ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(self.sc_flags as i32)) {
                    Ok(()) => {
                        self.w = w;
                        self.h = h;
                    }
                    Err(error) => tracing::debug!(%error, width = w, height = h, "video swap chain resize failed"),
                }
            }
            // A failed ResizeBuffers can leave the old back buffer usable. Reacquire its view
            // so a resize back to the previous dimensions can still present video.
            let target = self.sc.GetBuffer::<ID3D11Texture2D>(0).and_then(|back| {
                ctx.device.CreateRenderTargetView(&back, None, Some(&mut self.rtv))
            });
            if let Err(error) = target {
                tracing::debug!(%error, "video swap chain render target unavailable");
            }
        }
    }
}

/// Dedicated borderless opaque Output window sitting directly underneath the Preview bezel
/// (1:1 faithful to original C# `AppleMirrorContentForm`).
/// Uses classic `CreateSwapChainForHwnd` (`DXGI_SWAP_EFFECT_DISCARD`, opaque) so OBS Studio
/// (both BitBlt & WGC) and TikTok LIVE Studio Window Capture capture 100% clean pure gameplay
/// with ZERO bezel, ZERO toolbar, ZERO top pill, and ZERO settings overlay!
struct OutputWindowWrap {
    window: Arc<Window>,
    swapchain: SwapChainWrap,
    last_bounds: (i32, i32, i32, i32),
    last_left_click: Option<Instant>,
}

/// One floating device/UI window. H.264 decoding runs on its OWN dedicated worker thread in
/// `VideoDecodePool` so this window only renders & presents on demand when a new GPU frame
/// or user input arrives (exact 60 Hz per phone, ZERO spin-loop stutter!).
struct MirrorWindowSlot {
    window: Arc<Window>,
    swapchain: SwapChainWrap,
    /// Dedicated 100% clean livestream Output window owned beneath this Preview bezel window.
    output: Option<OutputWindowWrap>,
    egui_ctx: egui::Context,
    egui_renderer: EguiD3d11Renderer,
    processor: GpuNv12Processor,
    assets: UiAssets,
    state: AppState,

    stream_id: Option<u32>,
    airplay_id: Option<u64>,
    stream_closed_at: Option<Instant>,

    // Dedicated Virtual Camera for THIS window (slot 0..3 -> "ProMirror Video" .. "ProMirror Video 4")!
    vcam_slot: usize,
    vcam_exporter: Option<GpuVcamExporter>,
    vcam_writer: Option<VcamShmWriter>,
    vcam_session: Option<VirtualCameraSession>,
    vcam_native_size: Option<(u32, u32)>,
    vcam_buf: Vec<u8>,

    video_target: Option<VideoSurfaceTarget>,
    last_prepared: Option<PreparedSurface>,
    last_rendered_rot: i32,
    full_range: bool,
    last_video_dirty: bool,
    needs_redraw: bool,

    raw_events: Vec<Event>,
    pointer_pos: Pos2,
    modifiers: Modifiers,
    last_stat_tick: Instant,
    rx_frames: u64,
    out_frames: u64,
    dropped_frames: u64,
    late_presents: u64,
    last_present_at: Option<Instant>,
    pending_present_qpc: Option<(i64, i64)>,
    dec_ms_sum: f64,
    gpu_ms_sum: f64,
    e2e_ms_sum: f64,
    e2e_max_ms: f64,
    capture_to_decode_ms_sum: f64,
    present_dts_ms: Vec<f32>,
    last_audio_pkts: u64,
}

impl MirrorWindowSlot {
    fn create(
        event_loop: &ActiveEventLoop,
        d3d: &D3d11Context,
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
        let hwnd = window_hwnd(&window);
        let sz = window.inner_size();

        let swapchain = SwapChainWrap::new(d3d, hwnd, sz.width, sz.height)?;
        let transparent_ok = swapchain.is_transparent();
        let egui_renderer = EguiD3d11Renderer::new(d3d.device.clone(), d3d.context.clone())?;
        let mut processor = GpuNv12Processor::new(d3d.device.clone(), d3d.context.clone())?;
        processor.set_color_grading(cfg.color_grading());
        let egui_ctx = egui::Context::default();
        configure_light_theme(&egui_ctx);
        let assets = UiAssets::load(&egui_ctx);
        let mut state = AppState::new(cfg, d3d.adapter_name.clone(), false, transparent_ok);
        state.vcam_slot = vcam_slot.min(VCAM_MAX_CAMERAS - 1);

        Ok(Self {
            window,
            swapchain,
            output: None,
            egui_ctx,
            egui_renderer,
            processor,
            assets,
            state,
            stream_id: None,
            airplay_id: None,
            stream_closed_at: None,
            vcam_slot: vcam_slot.min(VCAM_MAX_CAMERAS - 1),
            vcam_exporter: None,
            vcam_writer: None,
            vcam_session: None,
            vcam_native_size: None,
            vcam_buf: Vec::new(),
            video_target: None,
            last_prepared: None,
            last_rendered_rot: -1,
            full_range: true,
            last_video_dirty: false,
            needs_redraw: true,
            raw_events: Vec::with_capacity(32),
            pointer_pos: Pos2::ZERO,
            modifiers: Modifiers::NONE,
            last_stat_tick: Instant::now(),
            rx_frames: 0,
            out_frames: 0,
            dropped_frames: 0,
            late_presents: 0,
            last_present_at: None,
            pending_present_qpc: None,
            dec_ms_sum: 0.0,
            gpu_ms_sum: 0.0,
            e2e_ms_sum: 0.0,
            e2e_max_ms: 0.0,
            capture_to_decode_ms_sum: 0.0,
            present_dts_ms: Vec::with_capacity(128),
            last_audio_pkts: 0,
        })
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
        if !self.swapchain.is_transparent() {
            self.state.using_output_window = false;
            return;
        }
        if let Some(out) = self.output.as_ref() {
            out.window.set_title(&self.output_title());
            self.state.using_output_window = true;
            return;
        }

        let title = self.output_title();
        let app_icon = load_app_window_icon();
        let mut attrs = WindowAttributes::default()
            .with_title(&title)
            .with_decorations(false)
            .with_transparent(false)
            .with_resizable(false)
            .with_visible(false)
            .with_inner_size(LogicalSize::new(360.0, 640.0))
            .with_window_level(if self.state.config.topmost {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        if let Some(ic) = app_icon {
            attrs = attrs.with_window_icon(Some(ic.clone())).with_taskbar_icon(Some(ic));
        }

        let Ok(out_win) = event_loop.create_window(attrs) else {
            self.state.using_output_window = false;
            return;
        };
        let out_win = Arc::new(out_win);
        let out_hwnd = window_hwnd(&out_win);
        let osz = out_win.inner_size();
        let Ok(out_sc) = SwapChainWrap::create_hwnd_fallback(
            d3d,
            out_hwnd,
            osz.width.max(64),
            osz.height.max(64),
        ) else {
            self.state.using_output_window = false;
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

        self.output = Some(OutputWindowWrap {
            window: out_win,
            swapchain: out_sc,
            last_bounds: (0, 0, 0, 0),
            last_left_click: None,
        });
        self.state.using_output_window = true;
        // Free intermediate VideoSurfaceTarget VRAM since video now renders directly to Output SwapChain!
        self.video_target = None;
        self.egui_renderer.set_user_texture(VIDEO_TEXTURE_ID, None);
        self.sync_output_bounds(d3d);
        self.needs_redraw = true;
        self.window.request_redraw();
    }

    fn destroy_output_window(&mut self) {
        if self.output.is_some() {
            let outer_hwnd = window_hwnd(&self.window);
            set_window_owner(outer_hwnd, HWND(std::ptr::null_mut()));
            set_toolwindow_style(outer_hwnd, false);
            self.output = None;
        }
        self.state.using_output_window = false;
    }

    /// Synchronizes the dedicated Output window's exact physical screen bounds with the Preview
    /// bezel's `video_rect` cutout (0px drift across moves, resizes, DPI, rotation, and fullscreen!).
    fn sync_output_bounds(&mut self, d3d: &D3d11Context) {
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

        let x = ox + (video_rect.left() * ppp).round() as i32;
        let y = oy + (video_rect.top() * ppp).round() as i32;
        let w = (video_rect.width() * ppp).round().max(64.0) as i32;
        let h = (video_rect.height() * ppp).round().max(64.0) as i32;
        let bounds = (x, y, w, h);

        let size_changed = out.last_bounds.2 != w || out.last_bounds.3 != h;
        if out.last_bounds != bounds {
            out.last_bounds = bounds;
            set_window_bounds_exact(out_hwnd, x, y, w, h);
            if size_changed {
                ensure_outer_above_output(outer_hwnd, out_hwnd, self.state.config.topmost);
                out.swapchain.resize(d3d, w as u32, h as u32);
                // Re-present latest decoded frame immediately after resize so ZERO black flash occurs!
                if let (Some(prepared), Some(rtv)) =
                    (self.last_prepared.as_ref(), out.swapchain.rtv.as_ref())
                {
                    let cur_rot = self.state.total_rotation();
                    let _ = self.processor.render_prepared_to_rtv(
                        prepared,
                        rtv,
                        out.swapchain.w,
                        out.swapchain.h,
                        cur_rot,
                        self.full_range,
                    );
                    unsafe {
                        let _ = out.swapchain.sc.Present(0, DXGI_PRESENT(0));
                    }
                }
            }
        }
    }

    /// Renders the latest GPU-graded frame directly onto the dedicated Output window SwapChain
    /// at full 60/120 FPS with ZERO egui overhead!
    fn present_to_output(&mut self, d3d: &D3d11Context) -> bool {
        let Some(out) = self.output.as_mut() else {
            return false;
        };
        let Some(prepared) = self.last_prepared.as_ref() else {
            return false;
        };
        let osz = out.window.inner_size();
        if osz.width >= 64 && osz.height >= 64 {
            out.swapchain.resize(d3d, osz.width, osz.height);
        }
        if let Some(rtv) = out.swapchain.rtv.as_ref() {
            let cur_rot = self.state.total_rotation();
            if self.processor.render_prepared_to_rtv(
                prepared,
                rtv,
                out.swapchain.w,
                out.swapchain.h,
                cur_rot,
                self.full_range,
            ).is_err() {
                return false;
            }
            let result = unsafe {
                let hr = out.swapchain.sc.Present(0, DXGI_PRESENT(0));
                if d3d.is_discrete {
                    d3d.context.Flush();
                }
                hr
            };
            if result == windows::Win32::Foundation::S_OK {
                self.record_video_present();
                return true;
            }
            tracing::debug!(?result, "video Present did not submit a frame");
        }
        false
    }

    fn record_video_present(&mut self) {
        let Some((capture_qpc, decoded_qpc)) = self.pending_present_qpc.take() else { return };
        let now = Instant::now();
        if let Some(last) = self.last_present_at {
            let dt = now.duration_since(last);
            let dt_ms = dt.as_secs_f64() as f32 * 1000.0;
            if self.present_dts_ms.len() < 256 {
                self.present_dts_ms.push(dt_ms);
            }
            if dt > Duration::from_millis(25) {
                self.late_presents += 1;
            }
        }
        self.last_present_at = Some(now);
        self.out_frames += 1;
        let e2e = qpc_delta_ms(capture_qpc, qpc_now());
        self.e2e_ms_sum += e2e;
        if e2e > self.e2e_max_ms {
            self.e2e_max_ms = e2e;
        }
        self.capture_to_decode_ms_sum += qpc_delta_ms(capture_qpc, decoded_qpc);
    }

    /// Advertise the current native size without disrupting a camera consumer's negotiated mode.
    fn sync_vcam_native_resolution(&mut self, nw: u32, nh: u32) {
        if let Some(writer) = self.vcam_writer.as_ref() {
            writer.set_native_size(nw, nh);
        }
        let size_changed = match self.vcam_native_size {
            None => true,
            Some((rw, rh)) => {
                let old_ar = (rw as f32) / (rh.max(1) as f32);
                let new_ar = (nw as f32) / (nh.max(1) as f32);
                ((new_ar / old_ar) - 1.0).abs() > 0.02
                    || rw.abs_diff(nw) > 16
                    || rh.abs_diff(nh) > 16
            }
        };
        if size_changed {
            let _ = std::fs::write(
                vcam_last_device_size_path(self.vcam_slot),
                format!("{nw}x{nh}"),
            );
            self.vcam_native_size = Some((nw, nh));
        }
    }

    fn release_media(&mut self) {
        self.destroy_output_window();
        self.last_prepared = None;
        self.pending_present_qpc = None;
        self.last_present_at = None;
        self.video_target = None;
        self.egui_renderer.set_user_texture(VIDEO_TEXTURE_ID, None);
        self.assets.release_bezel();
        self.last_rendered_rot = -1;
        self.stream_id = None;
        self.airplay_id = None;
        self.stream_closed_at = None;
        self.stop_vcam();
    }

    fn start_vcam(&mut self, d3d: &D3d11Context, cg: promirror_media::gpu_processor::ColorGrading) -> bool {
        self.state.vcam_slot = self.vcam_slot;
        if self.vcam_exporter.is_none() {
            if let Ok(mut exp) = GpuVcamExporter::new(d3d.device.clone(), d3d.context.clone()) {
                exp.set_color_grading(cg);
                exp.set_nonblocking_readback();
                self.vcam_exporter = Some(exp);
            }
        } else if let Some(exp) = self.vcam_exporter.as_mut() {
            exp.set_color_grading(cg);
        }
        if self.vcam_session.is_none() {
            let writer = VcamShmWriter::open_slot(self.vcam_slot).ok();
            if let Some(w) = writer.as_ref() {
                let (ew, eh) = self.state.effective_video_size();
                if let Some((fw, fh)) = fit_native_size_for_vcam(ew, eh) {
                    w.set_native_size(fw, fh);
                    let _ = std::fs::write(
                        vcam_last_device_size_path(self.vcam_slot),
                        format!("{fw}x{fh}"),
                    );
                    self.vcam_native_size = Some((fw, fh));
                }
            }
            match VirtualCameraSession::start_slot(self.vcam_slot) {
                Ok(s) => {
                    self.vcam_session = Some(s);
                    self.vcam_writer = writer;
                    self.state.vcam_active = true;
                    return true;
                }
                Err(_) => {
                    self.state.vcam_active = false;
                    return false;
                }
            }
        }
        self.state.vcam_active = true;
        true
    }

    fn stop_vcam(&mut self) {
        self.vcam_writer = None;
        self.vcam_session = None;
        self.vcam_exporter = None;
        self.vcam_native_size = None;
        self.vcam_buf.clear();
        self.vcam_buf.shrink_to_fit();
        self.state.vcam_active = false;
    }

    fn compute_mirror_logical_size(&self, max_w_budget: f64, max_h_budget: f64) -> Option<(f64, f64)> {
        let (vw, vh) = self.state.effective_video_size();
        if vw == 0 || vh == 0 {
            return None;
        }
        let landscape = vw > vh;
        let ar = (vw as f64) / (vh as f64);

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
            TOP_PILL_BAND_H as f64
        } else if !self.state.simple_mode && self.state.toolbar_open {
            TOOLBAR_LANDSCAPE_OPEN_H as f64
        } else {
            TOP_PILL_BAND_H as f64
        };

        let (inner_rx, inner_ry) = if self.state.config.borderless_video {
            (1.0f64, 1.0f64)
        } else {
            let (l, t, r, b) = bezel_inner_ratios(self.state.bezel, landscape);
            ((1.0 - l - r) as f64, (1.0 - t - b) as f64)
        };

        let avail_phone_w = (max_w_budget - tb_extra_w).max(220.0);
        let avail_phone_h = (max_h_budget - tb_extra_h).max(220.0);

        let mut ph = avail_phone_h.min(if landscape {
            if self.state.bezel == DeviceBezel::IPad {
                (avail_phone_h * 0.86).clamp(560.0, 840.0)
            } else {
                (avail_phone_h * 0.80).clamp(520.0, 760.0)
            }
        } else {
            (avail_phone_h * 0.90).clamp(620.0, 900.0)
        });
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

        Some(((pw + tb_extra_w).max(280.0), (ph + tb_extra_h).max(280.0)))
    }
}

struct PendingAirplayMeta {
    id: u64,
    name: String,
    model: String,
    ipad: i32,
}

struct PendingUsbMeta {
    name: String,
    model: String,
    ipad: i32,
}

struct ProMirrorApp {
    session: String,
    proxy: EventLoopProxy<AppWakeEvent>,
    shared_config: AppConfig,
    slots: Vec<MirrorWindowSlot>,

    // Shared GPU + Parallel Decode Pool (each window slot owns its OWN GpuNv12Processor + OWN Virtual Camera 1..4!)
    d3d: Option<D3d11Context>,
    decode_pool: Option<VideoDecodePool>,

    // Shared IPC + Audio + 32-bit iOS AirPlay Bridge + Pure-Rust 64-bit Native USB & AirPlay Hosts
    _ctrl_shm: Option<SharedControlBlock>,
    audio_ctrl: Arc<AudioControl>,
    audio_engine: Option<WasapiAudioEngine>,
    bridge: Option<BridgeClient>,
    native_usb: Option<NativeUsbHost>,
    native_airplay: Option<NativeAirPlayHost>,

    // Pending device metadata (NO ghost black windows created before first real decoded frame!)
    pending_airplay: VecDeque<PendingAirplayMeta>,
    pending_usb: Option<PendingUsbMeta>,
    stream_via_usb: HashMap<u32, bool>,
    stream_rotations: HashMap<u32, i32>,

    // Driver / VCam registration background receivers
    driver_install_rx: Option<std::sync::mpsc::Receiver<Result<u32, String>>>,
    vcam_register_rx: Option<std::sync::mpsc::Receiver<Result<u32, String>>>,
    auto_driver_attempted: bool,
    driver_poll_until: Option<Instant>,
    last_driver_poll: Instant,

    start_time: Instant,
    last_housekeeping: Instant,
    video_deadline: Option<Instant>,
    _mmcss: MmcssGuard,
}

impl ProMirrorApp {
    fn new(proxy: EventLoopProxy<AppWakeEvent>) -> Self {
        let session = format!("pm_v2_{}", std::process::id());
        let shared_config = AppConfig::load();
        let audio_ctrl = AudioControl::new();
        Self {
            session,
            proxy,
            shared_config,
            slots: Vec::with_capacity(MAX_DEVICE_WINDOWS),
            d3d: None,
            decode_pool: None,
            _ctrl_shm: None,
            audio_ctrl,
            audio_engine: None,
            bridge: None,
            native_usb: None,
            native_airplay: None,
            pending_airplay: VecDeque::new(),
            pending_usb: None,
            stream_via_usb: HashMap::new(),
            stream_rotations: HashMap::new(),
            driver_install_rx: None,
            vcam_register_rx: None,
            auto_driver_attempted: false,
            driver_poll_until: None,
            last_driver_poll: Instant::now(),
            start_time: Instant::now(),
            last_housekeeping: Instant::now(),
            video_deadline: None,
            _mmcss: MmcssGuard::enter("Games"),
        }
    }

    fn init_runtime(&mut self, event_loop: &ActiveEventLoop) {
        let cfg = self.shared_config.clone();
        let d3d = D3d11Context::new().expect("D3D11Context init");

        // Primary Window (Slot 0) starts on Home; hides Home automatically when Device #1 mirrors!
        let mut primary = MirrorWindowSlot::create(
            event_loop,
            &d3d,
            cfg.clone(),
            "ProMirror",
            (DEFAULT_HOME_W, DEFAULT_HOME_H),
            0,
        )
        .expect("primary window");
        center_window_in_work_area(&primary.window);

        let ctrl_shm = SharedControlBlock::create_or_open(&self.session).expect("control SHM");
        let v_shm = video_shm_name(&self.session);
        let v_evt = video_event_name(&self.session);
        let video_consumer =
            ShmRingConsumer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
                .expect("video ring");

        // Start dedicated multi-threaded per-stream H.264 decode pool (ZERO UI thread blocking!)
        let decode_pool = VideoDecodePool::start(
            video_consumer,
            d3d.mf_dxgi_manager.clone(),
            self.proxy.clone(),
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

        let use_native_airplay =
            cfg.airplay_enabled && std::env::var("PROMIRROR_NATIVE_AIRPLAY").as_deref() == Ok("1");
        let prefer_pure_mdns = std::env::var("PROMIRROR_PURE_MDNS").as_deref() == Ok("1");
        let native_airplay = if use_native_airplay {
            primary.state.bridge_ready = true;
            Some(NativeAirPlayHost::start(
                cfg.airplay_name.clone(),
                cfg.airplay_resolution,
                prefer_pure_mdns,
                decode_pool.direct_spawner(),
                self.audio_ctrl.clone(),
                self.proxy.clone(),
            ))
        } else {
            None
        };

        // Spawn 32-bit headless iOS AirPlay bridge ONLY when legacy AirPlay or legacy USB is needed.
        // When Pure-Rust 64-bit USB + Pure-Rust AirPlay (or AirPlay disabled) are active,
        // ZERO 32-bit bridge process is spawned!
        let need_bridge = (cfg.airplay_enabled && !use_native_airplay) || !use_native_usb;
        let bridge = if need_bridge {
            let b = BridgeClient::spawn(
                &self.session,
                &cfg.airplay_name,
                cfg.airplay_resolution,
                cfg.airplay_enabled && !use_native_airplay,
                !use_native_usb,
                self.proxy.clone(),
            )
            .ok();
            if b.is_none() {
                primary.state.set_toast("Không tìm thấy promirror-bridge-x86.exe");
            }
            b
        } else {
            primary.state.bridge_ready = true;
            None
        };

        let want_vcam = cfg.vcam_enabled;
        self.slots.push(primary);
        self.d3d = Some(d3d);
        self.decode_pool = Some(decode_pool);
        self._ctrl_shm = Some(ctrl_shm);
        self.audio_engine = Some(audio_engine);
        self.bridge = bridge;
        self.native_usb = native_usb;
        self.native_airplay = native_airplay;

        if want_vcam {
            self.set_vcam_enabled(true);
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
            slot.processor.set_color_grading(cg);
            if let Some(exp) = slot.vcam_exporter.as_mut() {
                exp.set_color_grading(cg);
            }
            slot.state.config = cfg.clone();
            slot.last_video_dirty = true;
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
            if let Some(d3d) = self.d3d.as_ref() {
                slot.sync_output_bounds(d3d);
                if let Some(out) = slot.output.as_ref() {
                    ensure_outer_above_output(
                        window_hwnd(&slot.window),
                        window_hwnd(&out.window),
                        cfg.topmost,
                    );
                }
            }
            slot.window.request_redraw();
        }
        cfg.save();
    }

    fn set_vcam_enabled(&mut self, enabled: bool) {
        let cg = self.shared_config.color_grading();
        let any_mirroring = self.slots.iter().any(|s| s.state.mirroring);
        let mut any_failed = false;

        if enabled {
            if let Some(d3d) = self.d3d.as_ref() {
                for (i, slot) in self.slots.iter_mut().enumerate() {
                    if slot.state.mirroring || (!any_mirroring && i == 0) {
                        if !slot.start_vcam(d3d, cg) {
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

    /// Binds a real decoded video stream (`stream_id` with `w > 0 && h > 0`) to a window:
    /// - If `stream_id` is already bound -> returns its slot.
    /// - If Primary Window (Slot 0) is idle (Home/Guide) -> hides Home & uses Slot 0!
    /// - If an existing mirroring slot lost its stream during rotation -> reuses that same slot!
    /// - Otherwise -> spawns ONE new floating window ALREADY ready to show live video (ZERO ghost black windows!).
    fn bind_slot_for_live_stream(
        &mut self,
        event_loop: &ActiveEventLoop,
        stream_id: u32,
        w: u32,
        h: u32,
    ) -> Option<(usize, bool)> {
        if let Some(i) = self.slots.iter().position(|s| s.stream_id == Some(stream_id)) {
            return Some((i, false));
        }

        let via_usb = self.stream_via_usb.get(&stream_id).copied().unwrap_or(false);
        // The USB bridge can announce rotation before the first decoded surface arrives.
        let rotation = self.stream_rotations.get(&stream_id).copied().unwrap_or(0);

        // Reuse any mirroring slot that temporarily lost its decoder (e.g. AirPlay rotation)
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.state.mirroring && s.stream_id.is_none() && s.state.via_usb == via_usb)
        {
            let slot = &mut self.slots[i];
            slot.stream_id = Some(stream_id);
            slot.stream_closed_at = None;
            let rotation_changed = slot.state.stream_rotation != rotation;
            slot.state.stream_rotation = rotation;
            tracing::debug!(stream_id, rotation, via_usb, "replacement video stream bound");
            return Some((i, rotation_changed));
        }

        // Reuse Primary Window if it is currently idle (Home/Guide -> hides Home automatically!)
        let free_vcam_slot = self.allocate_free_vcam_slot();
        let idx = if let Some(i) = self.slots.iter().position(|s| !s.state.mirroring) {
            self.slots[i].vcam_slot = free_vcam_slot;
            self.slots[i].state.vcam_slot = free_vcam_slot;
            i
        } else {
            if self.slots.len() >= MAX_DEVICE_WINDOWS {
                return None;
            }
            let d3d = self.d3d.as_ref()?;
            let num = self.slots.len() + 1;
            let init_sz = if w > h { (820.0, 480.0) } else { (440.0, 820.0) };
            let mut slot = MirrorWindowSlot::create(
                event_loop,
                d3d,
                self.shared_config.clone(),
                &format!("ProMirror #{num}"),
                init_sz,
                free_vcam_slot,
            )
            .ok()?;
            if let Some(first) = self.slots.first() {
                slot.state.bridge_ready = first.state.bridge_ready;
                slot.state.airplay_ok = first.state.airplay_ok;
                slot.state.usb_service_ok = first.state.usb_service_ok;
            }
            self.slots.push(slot);
            self.slots.len() - 1
        };

        // Attach pending AirPlay / USB metadata to this live slot
        let slot = &mut self.slots[idx];
        slot.stream_id = Some(stream_id);
        slot.stream_closed_at = None;
        slot.state.via_usb = via_usb;
        slot.state.mirroring = true;
        slot.state.page = ScreenPage::Mirroring;
        slot.state.mirror_settings_sub = None;
        slot.state.user_rotation = 0;
        slot.state.stream_rotation = rotation;
        slot.state.video_w = w;
        slot.state.video_h = h;
        tracing::debug!(stream_id, rotation, via_usb, w, h, "video stream bound");

        if via_usb {
            if let Some(meta) = self.pending_usb.take() {
                if !meta.name.is_empty() {
                    slot.state.device_name = meta.name.clone();
                    slot.window.set_title(&format!("ProMirror - {} (USB)", meta.name));
                }
                if !meta.model.is_empty() {
                    slot.state.device_model = meta.model;
                }
                slot.state.bezel = classify_bezel(meta.ipad, w, h);
            } else {
                slot.state.bezel = classify_bezel(0, w, h);
            }
        } else if let Some(meta) = self.pending_airplay.pop_front() {
            slot.airplay_id = Some(meta.id);
            if !meta.name.is_empty() {
                slot.state.device_name = meta.name.clone();
                slot.window.set_title(&format!("ProMirror - {}", meta.name));
            }
            if !meta.model.is_empty() {
                slot.state.device_model = meta.model;
            }
            slot.state.bezel = classify_bezel(meta.ipad, w, h);
        } else {
            slot.state.bezel = classify_bezel(0, w, h);
        }

        // Spawn dedicated 100% clean borderless Output window beneath the Preview bezel!
        if let Some(d3d) = self.d3d.as_ref() {
            self.slots[idx].ensure_output_window(event_loop, d3d);
        }

        // If Virtual Camera is ON, immediately bind this device to its OWN dedicated Camera #1..#4!
        if self.shared_config.vcam_enabled {
            if let Some(d3d) = self.d3d.as_ref() {
                let cg = self.shared_config.color_grading();
                let _ = self.slots[idx].start_vcam(d3d, cg);
            }
        }

        let only_one = self.slots.iter().filter(|s| s.state.mirroring).count() == 1;
        if self.slots[idx].state.config.auto_fullscreen && only_one {
            self.slots[idx].state.fullscreen = true;
            self.slots[idx]
                .window
                .set_fullscreen(Some(Fullscreen::Borderless(None)));
            if let Some(d3d) = self.d3d.as_ref() {
                self.slots[idx].sync_output_bounds(d3d);
            }
        }

        Some((idx, true))
    }

    fn poll_bridge_events(&mut self) {
        let mut pending = Vec::new();
        if let Some(bridge) = self.bridge.as_ref() {
            while let Ok(ev) = bridge.events.try_recv() {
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
                    while let Some(idx) = self.slots.iter().position(|slot| slot.state.mirroring) {
                        self.disconnect_slot_index(idx, false);
                    }
                    self.pending_airplay.clear();
                    self.pending_usb = None;
                    let streams = std::mem::take(&mut self.stream_via_usb);
                    self.stream_rotations.clear();
                    if let Some(pool) = &self.decode_pool {
                        for id in streams.into_keys() {
                            pool.close_stream(id);
                        }
                    }
                    for slot in &mut self.slots {
                        slot.state.bridge_ready = false;
                        slot.state.airplay_ok = false;
                        slot.state.usb_service_ok = false;
                        slot.state.set_toast("Dịch vụ AirPlay và USB đã dừng");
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
                } => {
                    if !connected {
                        // Handle disconnect on BOTH mirror channel (type 1) and control channel (type 0)!
                        self.pending_airplay.retain(|p| p.id != id);
                        if let Some(idx) =
                            self.slots.iter().position(|s| s.airplay_id == Some(id))
                        {
                            self.disconnect_slot_index(idx, false);
                            need_layout = true;
                        }
                    } else if connect_type == 1 {
                        // Store pending metadata; window spawns ONLY when first real video frame arrives!
                        if !self.slots.iter().any(|s| s.airplay_id == Some(id))
                            && !self.pending_airplay.iter().any(|p| p.id == id)
                        {
                            self.pending_airplay.push_back(PendingAirplayMeta {
                                id,
                                name,
                                model: String::new(),
                                ipad: 0,
                            });
                        }
                    }
                }
                BridgeEvent::AirplayWindow {
                    id,
                    w,
                    h,
                    ipad,
                    model,
                } => {
                    if let Some(slot) = self.slots.iter_mut().find(|s| s.airplay_id == Some(id)) {
                        if !model.is_empty() {
                            slot.state.device_model = model;
                        }
                        slot.state.bezel = classify_bezel(ipad, w, h);
                        if w > 0 && h > 0 && (slot.state.video_w != w || slot.state.video_h != h) {
                            slot.state.video_w = w;
                            slot.state.video_h = h;
                            slot.needs_redraw = true;
                            need_layout = true;
                        }
                    } else if let Some(p) = self.pending_airplay.iter_mut().find(|p| p.id == id) {
                        if !model.is_empty() {
                            p.model = model;
                        }
                        p.ipad = ipad;
                    }
                }
                BridgeEvent::StreamOpen { stream_id, via_usb } => {
                    self.stream_via_usb.insert(stream_id, via_usb);
                }
                BridgeEvent::StreamClose { stream_id } => {
                    self.stream_via_usb.remove(&stream_id);
                    self.stream_rotations.remove(&stream_id);
                    if let Some(pool) = &self.decode_pool {
                        pool.close_stream(stream_id);
                    }
                    if let Some(idx) = self.slots.iter().position(|s| s.stream_id == Some(stream_id))
                    {
                        if self.slots[idx].airplay_id.is_none() && !self.slots[idx].state.via_usb {
                            self.disconnect_slot_index(idx, false);
                            need_layout = true;
                        } else {
                            // Wait at most 450ms for a rotation replacement stream; otherwise auto-close!
                            self.slots[idx].stream_id = None;
                            self.slots[idx].stream_closed_at = Some(Instant::now());
                        }
                    }
                }
                BridgeEvent::StreamRot { stream_id, rot } => {
                    if self.stream_via_usb.contains_key(&stream_id) {
                        let r = rot.rem_euclid(4);
                        self.stream_rotations.insert(stream_id, r);
                        let slot = self.slots.iter_mut().find(|slot| slot.stream_id == Some(stream_id));
                        tracing::debug!(stream_id, rotation = r, bound = slot.is_some(), "stream rotation received");
                        if let Some(slot) = slot {
                            if slot.state.stream_rotation != r {
                                slot.state.stream_rotation = r;
                                slot.last_video_dirty = true;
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
                                self.disconnect_slot_index(idx, false);
                                need_layout = true;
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
                    } else {
                        self.pending_usb = Some(PendingUsbMeta { name, model, ipad });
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

    /// Presents ready frames and briefly spaces bursts that would otherwise arrive back-to-back.
    fn drain_decoded_frames(&mut self, event_loop: &ActiveEventLoop) {
        let Some(pool) = &self.decode_pool else { return };
        let (ready, deadline) = pool.take_ready(&self.stream_via_usb, Instant::now());
        self.video_deadline = deadline;
        let mut need_layout = false;

        for ready in ready {
            let ev = ready.frame;
            let sid = ev.stream_id;
            if ev.visible_w == 0 || ev.visible_h == 0 {
                continue;
            }
            let Some((idx, is_new_slot)) =
                self.bind_slot_for_live_stream(event_loop, sid, ev.visible_w, ev.visible_h)
            else {
                continue;
            };
            if is_new_slot {
                need_layout = true;
            }

            let slot = &mut self.slots[idx];
            slot.rx_frames += ready.received;
            slot.dropped_frames += ready.dropped;
            slot.dec_ms_sum += ready.decode_ms;
            slot.full_range = ev.full_range;
            slot.state.hw_decode = ev.hw_active;

            if slot.state.video_w != ev.visible_w || slot.state.video_h != ev.visible_h {
                slot.state.video_w = ev.visible_w;
                slot.state.video_h = ev.visible_h;
                slot.state.bezel = classify_bezel(
                    if slot.state.bezel == DeviceBezel::IPad {
                        1
                    } else {
                        0
                    },
                    ev.visible_w,
                    ev.visible_h,
                );
                need_layout = true;
            }

            if !slot.state.paused {
                let tg = Instant::now();
                if let Ok(prepared) = slot.processor.prepare_surface(&ev.surface) {
                    slot.last_prepared = Some(prepared);
                    if slot.pending_present_qpc.replace((ev.capture_qpc, ev.decoded_qpc)).is_some() {
                        slot.dropped_frames += 1;
                    }
                    slot.last_video_dirty = true;
                    if !slot.state.using_output_window {
                        slot.needs_redraw = true;
                    }
                    slot.gpu_ms_sum += tg.elapsed().as_secs_f64() * 1000.0;
                }
            }
        }

        // Update dedicated Output window SwapChain (direct 60/120 FPS, ZERO egui overhead!)
        // + fallback VRAM texture + EACH SLOT'S OWN dedicated Virtual Camera (Camera 1..4)!
        if let Some(d3d) = self.d3d.as_ref() {
            for slot in &mut self.slots {
                let cur_rot = slot.state.total_rotation();
                if slot.last_video_dirty || cur_rot != slot.last_rendered_rot {
                    let dims_opt = slot.last_prepared.as_ref().map(|p| {
                        if cur_rot % 2 == 1 {
                            (p.visible_height, p.visible_width)
                        } else {
                            (p.visible_width, p.visible_height)
                        }
                    });
                    if let Some((ew, eh)) = dims_opt {
                        if slot.state.using_output_window && slot.output.is_some() {
                            // Fast zero-overhead direct present onto dedicated clean Output window!
                            slot.present_to_output(d3d);
                        } else if let Some(prepared) = slot.last_prepared.as_ref() {
                            // Fallback single-window path
                            let need_new = slot
                                .video_target
                                .as_ref()
                                .map(|t| t.width != ew || t.height != eh)
                                .unwrap_or(true);
                            if need_new {
                                if let Ok(tgt) = VideoSurfaceTarget::new(&d3d.device, ew, eh) {
                                    slot.egui_renderer
                                        .set_user_texture(VIDEO_TEXTURE_ID, Some(tgt.srv.clone()));
                                    slot.video_target = Some(tgt);
                                }
                            }
                            if let Some(tgt) = slot.video_target.as_ref() {
                                let _ = slot.processor.render_prepared_to_rtv(
                                    prepared,
                                    &tgt.rtv,
                                    tgt.width,
                                    tgt.height,
                                    cur_rot,
                                    slot.full_range,
                                );
                            }
                            slot.needs_redraw = true;
                            slot.window.request_redraw();
                        }

                        // Export directly to THIS window's dedicated Virtual Camera (ProMirror Video #1..#4)!
                        if slot.vcam_session.is_some() {
                            if let Some((nw, nh)) = fit_native_size_for_vcam(ew, eh) {
                                slot.sync_vcam_native_resolution(nw, nh);
                            }
                            if let (Some(prepared), Some(writer), Some(exp)) = (
                                slot.last_prepared.as_ref(),
                                slot.vcam_writer.as_mut(),
                                slot.vcam_exporter.as_mut(),
                            ) {
                                if let Some((cw, ch, cfmt)) = writer.consumer_requested_mode(2000.0) {
                                    let vw = cw.clamp(64, 2560);
                                    let vh = ch.clamp(64, 2560);
                                    if let Ok((ow, oh, stride)) = exp.export_prepared(
                                        prepared,
                                        vw,
                                        vh,
                                        cur_rot,
                                        slot.full_range,
                                        cfmt,
                                        &mut slot.vcam_buf,
                                    ) {
                                        writer.publish_frame(
                                            ow,
                                            oh,
                                            stride,
                                            cfmt,
                                            slot.full_range,
                                            (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                                            &slot.vcam_buf,
                                        );
                                    }
                                } else if writer.is_consumer_active(2000.0) {
                                    let (vw, vh) =
                                        fit_native_size_for_vcam(ew, eh).unwrap_or((1920, 1080));
                                    if let Ok((ow, oh, stride)) = exp.export_prepared(
                                        prepared,
                                        vw,
                                        vh,
                                        cur_rot,
                                        slot.full_range,
                                        VCAM_FMT_NV12,
                                        &mut slot.vcam_buf,
                                    ) {
                                        writer.publish_frame(
                                            ow,
                                            oh,
                                            stride,
                                            VCAM_FMT_NV12,
                                            slot.full_range,
                                            (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                                            &slot.vcam_buf,
                                        );
                                    }
                                } else {
                                    writer.heartbeat();
                                }
                            }
                        }

                        slot.last_rendered_rot = cur_rot;
                        slot.last_video_dirty = false;
                    }
                }
            }
        }

        if need_layout {
            self.sync_global_flags();
            self.auto_layout_windows();
        }
    }

    fn update_telemetry_and_timers(&mut self) {
        // Auto-close any mirroring window whose H.264 stream ended > 450ms ago without replacement
        let mut expired: Vec<usize> = Vec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.state.mirroring && slot.stream_id.is_none() {
                if let Some(t) = slot.stream_closed_at {
                    if t.elapsed() >= Duration::from_millis(450) {
                        expired.push(i);
                    }
                }
            }
        }
        if !expired.is_empty() {
            for idx in expired.into_iter().rev() {
                self.disconnect_slot_index(idx, false);
            }
            self.auto_layout_windows();
        }

        for slot in &mut self.slots {
            let elapsed = slot.last_stat_tick.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let s = elapsed.as_secs_f64();
                slot.state.fps_rx = (slot.rx_frames as f64 / s) as f32;
                slot.state.fps_out = (slot.out_frames as f64 / s) as f32;
                slot.state.dec_ms = (slot.dec_ms_sum / (slot.rx_frames.max(1) as f64)) as f32;
                slot.state.gpu_ms = (slot.gpu_ms_sum / (slot.out_frames.max(1) as f64)) as f32;
                slot.state.e2e_ms = (slot.e2e_ms_sum / (slot.out_frames.max(1) as f64)) as f32;
                if slot.state.mirroring {
                    let capture_to_decode_ms =
                        slot.capture_to_decode_ms_sum / slot.out_frames.max(1) as f64;
                    let decode_to_submit_ms = f64::from(slot.state.e2e_ms) - capture_to_decode_ms;

                    // Compute inter-frame pacing stats (min / p99 / max ms & 1% low FPS)
                    let (dt_min, dt_p99, dt_max, fps_1p_low) = if !slot.present_dts_ms.is_empty() {
                        slot.present_dts_ms
                            .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                        let len = slot.present_dts_ms.len();
                        let mn = slot.present_dts_ms[0];
                        let p99 = slot.present_dts_ms[((len as f32 * 0.99) as usize).min(len - 1)];
                        let mx = slot.present_dts_ms[len - 1];
                        let low = if p99 > 0.1 { 1000.0 / p99 } else { 0.0 };
                        (mn, p99, mx, low)
                    } else {
                        (0.0, 0.0, 0.0, 0.0)
                    };

                    let a_pkts_now = self
                        .audio_ctrl
                        .telemetry
                        .packets_received
                        .load(Ordering::Relaxed);
                    let a_pkts_delta = a_pkts_now.saturating_sub(slot.last_audio_pkts);
                    slot.last_audio_pkts = a_pkts_now;
                    let a_rate = self
                        .audio_ctrl
                        .telemetry
                        .in_sample_rate
                        .load(Ordering::Relaxed);
                    let a_under = self.audio_ctrl.telemetry.underruns.load(Ordering::Relaxed);
                    let a_over = self.audio_ctrl.telemetry.overruns.load(Ordering::Relaxed);
                    let a_buf_ms = self
                        .audio_ctrl
                        .telemetry
                        .buffer_ms_x10
                        .load(Ordering::Relaxed) as f32
                        / 10.0;

                    tracing::debug!(
                        stream_id = ?slot.stream_id,
                        usb = slot.state.via_usb,
                        decoded_fps = slot.state.fps_rx,
                        submitted_fps = slot.state.fps_out,
                        dropped = slot.dropped_frames,
                        gaps_over_25ms = slot.late_presents,
                        capture_to_submit_ms = slot.state.e2e_ms,
                        capture_to_decode_ms,
                        decode_to_submit_ms,
                        "video statistics"
                    );

                    // Append 1 lightweight telemetry line/sec to %LOCALAPPDATA%\ProMirror\live_metrics.log
                    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
                        let dir = PathBuf::from(local_app).join("ProMirror");
                        let _ = std::fs::create_dir_all(&dir);
                        let path = dir.join("live_metrics.log");
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                        {
                            use std::io::Write as _;
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            let _ = writeln!(
                                f,
                                "ts={ts} dev=\"{}\" via={} res={}x{} rot={} hw={} rx_fps={:.1} out_fps={:.1} low1p={:.1} dt_min={:.2} dt_p99={:.2} dt_max={:.2} dec_ms={:.2} gpu_ms={:.2} c2d_ms={:.2} d2s_ms={:.2} e2e_avg={:.2} e2e_max={:.2} drop={} late25={} aud_hz={} aud_pkts={} aud_buf={:.1}ms und={} ovr={}",
                                slot.state.device_name,
                                if slot.state.via_usb { "usb-rust" } else { "airplay" },
                                slot.state.video_w,
                                slot.state.video_h,
                                slot.state.total_rotation(),
                                if slot.state.hw_decode {
                                    self.d3d.as_ref().map(|d| d.hw_engine_name()).unwrap_or("D3D11VA")
                                } else {
                                    "SW"
                                },
                                slot.state.fps_rx,
                                slot.state.fps_out,
                                fps_1p_low,
                                dt_min,
                                dt_p99,
                                dt_max,
                                slot.state.dec_ms,
                                slot.state.gpu_ms,
                                capture_to_decode_ms,
                                decode_to_submit_ms,
                                slot.state.e2e_ms,
                                slot.e2e_max_ms,
                                slot.dropped_frames,
                                slot.late_presents,
                                a_rate,
                                a_pkts_delta,
                                a_buf_ms,
                                a_under,
                                a_over,
                            );
                        }
                    }
                }
                if let Some(writer) = slot.vcam_writer.as_ref() {
                    writer.heartbeat();
                }
                slot.rx_frames = 0;
                slot.out_frames = 0;
                slot.dropped_frames = 0;
                slot.late_presents = 0;
                slot.dec_ms_sum = 0.0;
                slot.gpu_ms_sum = 0.0;
                slot.e2e_ms_sum = 0.0;
                slot.e2e_max_ms = 0.0;
                slot.capture_to_decode_ms_sum = 0.0;
                slot.present_dts_ms.clear();
                slot.last_stat_tick = Instant::now();
                if slot.state.toast_text.is_some()
                    || matches!(slot.state.page, ScreenPage::Settings(_))
                    || slot.state.mirror_settings_sub.is_some()
                {
                    slot.needs_redraw = true;
                }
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
            self.stream_via_usb.remove(&id);
            self.stream_rotations.remove(&id);
            if let Some(pool) = &self.decode_pool {
                pool.close_stream(id);
            }
        }
        if notify_bridge {
            if was_usb {
                if let Some(usb) = self.native_usb.as_ref() {
                    usb.disconnect();
                } else if let Some(b) = self.bridge.as_ref() {
                    b.restart_usb();
                }
            } else if let Some(b) = self.bridge.as_ref() {
                if let Some(id) = aid {
                    b.disconnect_id(id);
                } else {
                    b.disconnect();
                }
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
            let per_w_budget =
                ((wa_w - gap_px * ((count - 1) as f64)) * 0.96) / (count as f64) / scale;
            let per_h_budget = (wa_h * 0.95) / scale;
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
            if let Some(d3d) = self.d3d.as_ref() {
                slot.sync_output_bounds(d3d);
            }
            slot.needs_redraw = true;
            slot.window.request_redraw();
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
            slot.swapchain.resize(d3d, sz.width, sz.height);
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

            if let Some(rtv) = slot.swapchain.rtv.as_ref() {
                let clear = if slot.swapchain.is_transparent()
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
                    slot.swapchain.w,
                    slot.swapchain.h,
                    ppp,
                    &primitives,
                    clear,
                );
                let result = unsafe {
                    let hr = slot.swapchain.sc.Present(0, DXGI_PRESENT(0));
                    if d3d.is_discrete {
                        d3d.context.Flush();
                    }
                    hr
                };
                if !slot.state.using_output_window && result == windows::Win32::Foundation::S_OK {
                    slot.record_video_present();
                }
            }
            // Keep Output window perfectly aligned with any Preview UI toggle (toolbar/simple/fullscreen)
            if slot.output.is_some() {
                slot.sync_output_bounds(d3d);
            }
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
                if let Some(d3d) = self.d3d.as_ref() {
                    self.slots[idx].sync_output_bounds(d3d);
                }
            } else {
                self.auto_layout_windows();
            }
        }
        if actions.rotate_cw {
            let slot = &mut self.slots[idx];
            slot.state.user_rotation = (slot.state.user_rotation + 1).rem_euclid(4);
            slot.last_video_dirty = true;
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
            self.shared_config = self.slots[idx].state.config.clone();
            self.sync_shared_config_to_slots();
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
                self.native_airplay = None;
                if self.shared_config.airplay_enabled {
                    if let Some(pool) = self.decode_pool.as_ref() {
                        let prefer_pure_mdns =
                            std::env::var("PROMIRROR_PURE_MDNS").as_deref() == Ok("1");
                        self.native_airplay = Some(NativeAirPlayHost::start(
                            self.shared_config.airplay_name.clone(),
                            q,
                            prefer_pure_mdns,
                            pool.direct_spawner(),
                            self.audio_ctrl.clone(),
                            self.proxy.clone(),
                        ));
                    }
                }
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
            if self.native_airplay.is_some()
                || std::env::var("PROMIRROR_NATIVE_AIRPLAY").as_deref() == Ok("1")
            {
                self.native_airplay = None;
                if self.shared_config.airplay_enabled {
                    if let Some(pool) = self.decode_pool.as_ref() {
                        let prefer_pure_mdns =
                            std::env::var("PROMIRROR_PURE_MDNS").as_deref() == Ok("1");
                        self.native_airplay = Some(NativeAirPlayHost::start(
                            self.shared_config.airplay_name.clone(),
                            self.shared_config.airplay_resolution,
                            prefer_pure_mdns,
                            pool.direct_spawner(),
                            self.audio_ctrl.clone(),
                            self.proxy.clone(),
                        ));
                    }
                } else if let Some(primary) = self.slots.first_mut() {
                    primary.state.airplay_ok = false;
                }
            } else if self.native_usb.is_some() {
                // Pure-Rust USB owns wired connections, so the 32-bit bridge ONLY hosts AirPlay.
                // Respawning the bridge process guarantees libairplay.dll's Bonjour sockets are
                // 100% closed and flushed (libairplay's in-process StopAirplay leaks old mDNS
                // handles and causes duplicate ProMirror entries on iPhone).
                self.bridge = None;
                if self.shared_config.airplay_enabled {
                    std::thread::sleep(Duration::from_millis(150));
                    match BridgeClient::spawn(
                        &self.session,
                        &self.shared_config.airplay_name,
                        self.shared_config.airplay_resolution,
                        true,
                        false,
                        self.proxy.clone(),
                    ) {
                        Ok(b) => {
                            self.bridge = Some(b);
                        }
                        Err(e) => {
                            if let Some(primary) = self.slots.first_mut() {
                                primary.state.set_toast(format!("Lỗi khởi động lại AirPlay: {e}"));
                            }
                        }
                    }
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
        let Some(d3d) = self.d3d.as_ref() else {
            return;
        };
        let Some(slot) = self.slots.get_mut(idx) else {
            return;
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ext = if slot.state.config.screenshot_png { "png" } else { "jpg" };
        let path: PathBuf = slot
            .state
            .config
            .output_dir
            .join(format!("ProMirror_{ts}.{ext}"));

        // Render on-demand to a temporary native-resolution VideoSurfaceTarget when using dedicated Output window!
        let mut temp_target: Option<VideoSurfaceTarget> = None;
        if slot.video_target.is_none() {
            if let Some(prepared) = slot.last_prepared.as_ref() {
                let cur_rot = slot.state.total_rotation();
                let (ew, eh) = if cur_rot % 2 == 1 {
                    (prepared.visible_height, prepared.visible_width)
                } else {
                    (prepared.visible_width, prepared.visible_height)
                };
                if let Ok(tgt) = VideoSurfaceTarget::new(&d3d.device, ew, eh) {
                    let _ = slot.processor.render_prepared_to_rtv(
                        prepared,
                        &tgt.rtv,
                        tgt.width,
                        tgt.height,
                        cur_rot,
                        slot.full_range,
                    );
                    temp_target = Some(tgt);
                }
            }
        }
        let Some(tgt) = slot.video_target.as_ref().or(temp_target.as_ref()) else {
            return;
        };
        match tgt.save_screenshot(&d3d.device, &d3d.context, &path, slot.state.config.screenshot_png)
        {
            Ok(()) => slot.state.set_toast(format!(
                "Đã lưu ảnh: {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
            Err(e) => slot.state.set_toast(format!("Lỗi chụp ảnh: {e}")),
        }
        slot.needs_redraw = true;
        slot.window.request_redraw();
    }
}

impl ApplicationHandler<AppWakeEvent> for ProMirrorApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.slots.is_empty() {
            self.init_runtime(event_loop);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: AppWakeEvent) {
        // Woken INSTANTLY (< 0.2ms) by parallel decode workers whenever ANY phone finishes a frame!
        self.poll_bridge_events();
        self.drain_decoded_frames(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Low-overhead 33ms housekeeping tick (zero 250Hz spin!); video frames wake instantly via user_event!
        if self.last_housekeeping.elapsed() >= Duration::from_millis(25) {
            self.last_housekeeping = Instant::now();
            self.poll_bridge_events();
            self.update_telemetry_and_timers();
        }
        self.drain_decoded_frames(event_loop);
        for slot in &self.slots {
            if slot.needs_redraw {
                slot.window.request_redraw();
            }
        }
        let housekeeping = self.last_housekeeping + Duration::from_millis(25);
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            self.video_deadline.map_or(housekeeping, |video| video.min(housekeeping)),
        ));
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
                    if let Some(sid) = self.slots[idx].stream_id {
                        if let Some(b) = self.bridge.as_ref() {
                            b.set_audio_focus(sid);
                        }
                    }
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
                WindowEvent::Resized(new_sz) => {
                    if let Some(d3d) = self.d3d.as_ref() {
                        if let Some(out) = self.slots[idx].output.as_mut() {
                            if new_sz.width >= 64 && new_sz.height >= 64 {
                                out.swapchain.resize(d3d, new_sz.width, new_sz.height);
                            }
                        }
                        self.slots[idx].present_to_output(d3d);
                    }
                }
                WindowEvent::RedrawRequested => {
                    if let Some(d3d) = self.d3d.as_ref() {
                        self.slots[idx].present_to_output(d3d);
                    }
                }
                _ => {}
            }
            return;
        }

        let Some(idx) = self.slots.iter().position(|s| s.id() == window_id) else {
            return;
        };
        let ppp = self.slots[idx].window.scale_factor() as f32;

        match event {
            WindowEvent::Focused(true) => {
                if let Some(sid) = self.slots[idx].stream_id {
                    if let Some(b) = self.bridge.as_ref() {
                        b.set_audio_focus(sid);
                    }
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
            WindowEvent::Moved(_) => {
                if let Some(d3d) = self.d3d.as_ref() {
                    self.slots[idx].sync_output_bounds(d3d);
                }
            }
            WindowEvent::Resized(new_sz) => {
                if let Some(d3d) = self.d3d.as_ref() {
                    self.slots[idx].swapchain.resize(d3d, new_sz.width, new_sz.height);
                    self.slots[idx].sync_output_bounds(d3d);
                    self.slots[idx].needs_redraw = true;
                    self.slots[idx].window.request_redraw();
                }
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

fn main() {
    preserve_timer_and_boost_process();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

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
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    #[test]
    fn blocked_resize_keeps_the_old_render_target_usable() {
        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let ctx = D3d11Context::new().unwrap();
        let window = TestWindow(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("STATIC"), w!("ProMirror resize check"), WS_POPUP,
                0, 0, 320, 240, None, None, None, None,
            ).unwrap()
        });
        let mut swapchain = SwapChainWrap::create_hwnd_fallback(&ctx, window.0, 320, 240).unwrap();
        // DXGI rejects ResizeBuffers while an external reference to a back buffer exists.
        let held_buffer = unsafe { swapchain.sc.GetBuffer::<ID3D11Texture2D>(0).unwrap() };
        swapchain.resize(&ctx, 640, 360);
        assert_eq!((swapchain.w, swapchain.h), (320, 240));
        assert!(swapchain.rtv.is_some());
        swapchain.resize(&ctx, 320, 240);
        assert!(swapchain.rtv.is_some());

        drop(held_buffer);
        swapchain.resize(&ctx, 640, 360);
        assert_eq!((swapchain.w, swapchain.h), (640, 360));
        assert!(swapchain.rtv.is_some());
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
}
