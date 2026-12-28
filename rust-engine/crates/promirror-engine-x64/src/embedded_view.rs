use std::ffi::c_void;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::gpu_processor::{GpuNv12Processor, PreparedSurface};
use windows::core::{w, Interface, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain1, IDXGISwapChain2, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    IsWindow, PostMessageW, RegisterClassW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWL_STYLE, HTTRANSPARENT, MSG, SWP_NOACTIVATE,
    SWP_NOCOPYBITS, SWP_NOREDRAW, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, WM_APP, WM_ERASEBKGND,
    WM_NCHITTEST, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    WS_POPUP, WS_VISIBLE,
};

const WM_PM_ATTACH: u32 = WM_APP + 1;
const WM_PM_DETACH: u32 = WM_APP + 2;
const WM_PM_RESIZE: u32 = WM_APP + 3;
const WM_PM_QUIT: u32 = WM_APP + 4;

struct AttachReq {
    parent: u64,
    ack: mpsc::Sender<(u32, u32)>,
}

struct ResizeReq {
    w: i32,
    h: i32,
    ack: mpsc::Sender<(u32, u32)>,
}

unsafe extern "system" fn child_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Pass 100% of mouse drags/clicks/menus/toolbar interactions straight through to ProMirror UI.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PM_ATTACH => {
            if wparam.0 != 0 {
                let req = Box::from_raw(wparam.0 as *mut AttachReq);
                let parent = HWND(req.parent as *mut c_void);
                let mut out_size = (16u32, 16u32);
                if !parent.0.is_null() && IsWindow(parent).as_bool() {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(parent, &mut rc);
                    let w = (rc.right - rc.left).max(16);
                    let h = (rc.bottom - rc.top).max(16);
                    out_size = (w as u32, h as u32);
                    let _ = SetWindowLongPtrW(
                        hwnd,
                        GWL_STYLE,
                        (WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS).0 as isize,
                    );
                    let _ = SetParent(hwnd, parent);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        0,
                        0,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOREDRAW,
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNA);
                }
                let _ = req.ack.send(out_size);
            }
            LRESULT(0)
        }
        WM_PM_DETACH => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = SetParent(hwnd, HWND::default());
            LRESULT(0)
        }
        WM_PM_RESIZE => {
            if wparam.0 != 0 {
                let req = Box::from_raw(wparam.0 as *mut ResizeReq);
                let w = req.w.max(16);
                let h = req.h.max(16);
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    0,
                    0,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOREDRAW,
                );
                let _ = req.ack.send((w as u32, h as u32));
            }
            LRESULT(0)
        }
        WM_PM_QUIT => {
            let _ = DestroyWindow(hwnd);
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Manages a triple-buffered, click-through DXGI Flip-Model (`FLIP_DISCARD`) child surface
/// hosted directly inside `ProMirror.exe`'s existing `DisplayCtrliOS` HWND.
pub struct EmbeddedDxgiView {
    child_hwnd: HWND,
    ui_thread: Option<JoinHandle<()>>,
    attached_parent: u64,
    swapchain: Option<IDXGISwapChain1>,
    rtv: Option<ID3D11RenderTargetView>,
    width: u32,
    height: u32,
}

impl EmbeddedDxgiView {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<usize>();
        let ui_thread = thread::Builder::new()
            .name("promirror-dxgi-ui".into())
            .spawn(move || unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let class_name = w!("ProMirrorRustDxgiChild");
                let wc = WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(child_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    class_name,
                    w!("ProMirror Rust GPU Surface"),
                    WS_POPUP | WS_CLIPSIBLINGS,
                    0,
                    0,
                    64,
                    64,
                    None,
                    None,
                    hinst,
                    None,
                )
                .unwrap_or(HWND::default());

                let _ = tx.send(hwnd.0 as usize);
                if hwnd.0.is_null() {
                    return;
                }

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .expect("failed to spawn DXGI UI thread");

        let raw_hwnd = rx.recv().unwrap_or(0);
        let child_hwnd = HWND(raw_hwnd as *mut c_void);

        Ok(Self {
            child_hwnd,
            ui_thread: Some(ui_thread),
            attached_parent: 0,
            swapchain: None,
            rtv: None,
            width: 0,
            height: 0,
        })
    }

    /// Synchronizes child HWND and DXGI swapchain with `target_hwnd`.
    /// Returns `true` whenever the surface was newly attached or resized (caller should
    /// immediately re-present the last decoded frame so static screens never turn black!).
    pub fn sync_target(&mut self, ctx: &D3d11Context, target_hwnd: u64) -> bool {
        if self.child_hwnd.0.is_null() {
            return false;
        }
        unsafe {
            let target_valid =
                target_hwnd != 0 && IsWindow(HWND(target_hwnd as *mut c_void)).as_bool();

            if !target_valid {
                if self.attached_parent != 0 {
                    self.rtv = None;
                    self.swapchain = None;
                    self.attached_parent = 0;
                    self.width = 0;
                    self.height = 0;
                    let _ = PostMessageW(self.child_hwnd, WM_PM_DETACH, WPARAM(0), LPARAM(0));
                }
                return false;
            }

            let parent = HWND(target_hwnd as *mut c_void);
            let mut rc = RECT::default();
            let _ = GetClientRect(parent, &mut rc);
            let cw = (rc.right - rc.left).max(16) as u32;
            let ch = (rc.bottom - rc.top).max(16) as u32;

            if self.attached_parent != target_hwnd {
                self.rtv = None;
                self.swapchain = None;
                self.attached_parent = target_hwnd;

                // Perform SetParent + WS_CHILD + sizing on UI thread BEFORE CreateSwapChainForHwnd
                // so the child HWND already has the exact geometry and parent.
                let (ack_tx, ack_rx) = mpsc::channel();
                let req = Box::into_raw(Box::new(AttachReq {
                    parent: target_hwnd,
                    ack: ack_tx,
                }));
                let _ = PostMessageW(
                    self.child_hwnd,
                    WM_PM_ATTACH,
                    WPARAM(req as usize),
                    LPARAM(0),
                );
                let (aw, ah) = ack_rx
                    .recv_timeout(std::time::Duration::from_millis(250))
                    .unwrap_or((cw, ch));
                self.width = aw;
                self.height = ah;

                match self.create_swapchain(ctx, aw, ah) {
                    Ok(()) => {
                        tracing::info!(
                            parent_hwnd = format_args!("0x{target_hwnd:X}"),
                            width = aw,
                            height = ah,
                            "embedded DXGI surface attached to ProMirror UI"
                        );
                        return true;
                    }
                    Err(e) => {
                        tracing::error!(?e, "failed to create embedded DXGI swapchain");
                        return false;
                    }
                }
            } else {
                // Verify BOTH parent client rect AND actual child HWND rect so initial
                // iPhone X bezel layout changes & rotations never leave a gap or stale rect!
                let mut child_rc = RECT::default();
                let _ = GetClientRect(self.child_hwnd, &mut child_rc);
                let child_w = (child_rc.right - child_rc.left).max(0) as u32;
                let child_h = (child_rc.bottom - child_rc.top).max(0) as u32;
                if cw != self.width || ch != self.height || child_w != cw || child_h != ch {
                    let (ack_tx, ack_rx) = mpsc::channel();
                    let req = Box::into_raw(Box::new(ResizeReq {
                        w: cw as i32,
                        h: ch as i32,
                        ack: ack_tx,
                    }));
                    let _ = PostMessageW(
                        self.child_hwnd,
                        WM_PM_RESIZE,
                        WPARAM(req as usize),
                        LPARAM(0),
                    );
                    let (rw, rh) = ack_rx
                        .recv_timeout(std::time::Duration::from_millis(120))
                        .unwrap_or((cw, ch));
                    self.width = rw;
                    self.height = rh;
                    if let Err(e) = self.resize_swapchain(ctx, rw, rh) {
                        tracing::warn!(?e, rw, rh, "resize_swapchain failed; recreating swapchain");
                        self.rtv = None;
                        self.swapchain = None;
                        let _ = self.create_swapchain(ctx, rw, rh);
                    }
                    return true;
                }
                false
            }
        }
    }

    pub fn present_prepared(
        &mut self,
        ctx: &D3d11Context,
        proc: &mut GpuNv12Processor,
        prepared: &PreparedSurface,
        rotation: i32,
        full_range: bool,
        vsync: bool,
    ) -> Result<bool> {
        let (Some(sc), Some(rtv)) = (self.swapchain.as_ref(), self.rtv.as_ref()) else {
            return Ok(false);
        };
        if self.width < 2 || self.height < 2 {
            return Ok(false);
        }

        proc.render_prepared_to_rtv(prepared, rtv, self.width, self.height, rotation, full_range)?;
        unsafe {
            // Non-blocking flip (SyncInterval=0): Windows 10/11 DWM automatically VSync-composes
            // WS_CHILD FLIP_DISCARD surfaces without stalling our decode/VCam thread for 16.67ms!
            let _ = vsync;
            let _ = sc.Present(0, DXGI_PRESENT(0));
        }
        let _ = ctx;
        Ok(true)
    }

    unsafe fn create_swapchain(&mut self, ctx: &D3d11Context, w: u32, h: u32) -> Result<()> {
        // Prefer DXGI_SWAP_EFFECT_DISCARD (Blt-Model) on WS_CHILD so DWM updates the parent
        // window's redirection bitmap: works with OBS Window Capture ("Automatic" / BitBlt),
        // OBS WGC, AND TikTok LIVE Studio (WGC) with zero black screen!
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
                .CreateSwapChainForHwnd(&ctx.device, self.child_hwnd, &desc, None, None)
            {
                Ok(sc) => {
                    if effect == DXGI_SWAP_EFFECT_FLIP_DISCARD {
                        if let Ok(sc2) = sc.cast::<IDXGISwapChain2>() {
                            let _ = sc2.SetMaximumFrameLatency(1);
                        }
                    }
                    self.swapchain = Some(sc);
                    self.rebuild_rtv(ctx)?;
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap())
    }

    unsafe fn resize_swapchain(&mut self, ctx: &D3d11Context, w: u32, h: u32) -> Result<()> {
        let Some(sc) = self.swapchain.as_ref() else {
            return Ok(());
        };
        self.rtv = None;
        ctx.context.OMSetRenderTargets(None, None);
        sc.ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
        self.rebuild_rtv(ctx)
    }

    unsafe fn rebuild_rtv(&mut self, ctx: &D3d11Context) -> Result<()> {
        let Some(sc) = self.swapchain.as_ref() else {
            return Ok(());
        };
        let backbuf: ID3D11Texture2D = sc.GetBuffer(0)?;
        let mut rtv = None;
        ctx.device
            .CreateRenderTargetView(&backbuf, None, Some(&mut rtv))?;
        self.rtv = rtv;
        Ok(())
    }
}

impl Drop for EmbeddedDxgiView {
    fn drop(&mut self) {
        self.rtv = None;
        self.swapchain = None;
        if !self.child_hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(self.child_hwnd, WM_PM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.ui_thread.take() {
            let _ = h.join();
        }
    }
}
