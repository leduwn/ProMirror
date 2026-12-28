use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use windows::core::{PCWSTR, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, PeekMessageW,
    PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, MSG, PM_REMOVE, SW_SHOW, WINDOW_EX_STYLE, WM_DESTROY, WM_KEYDOWN, WM_SIZE,
    WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::d3d11_ctx::D3d11Context;
use crate::gpu_processor::{GpuNv12Processor, PreparedSurface};
use crate::mf_decoder::DecodedSurface;

static CLOSED: AtomicBool = AtomicBool::new(false);
static RESIZE_PENDING: AtomicBool = AtomicBool::new(false);
static ROTATION: AtomicI32 = AtomicI32::new(0);

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            RESIZE_PENDING.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            // Press 'R' to rotate 90 deg on GPU instantly.
            if wparam.0 == ('R' as usize) {
                ROTATION.fetch_add(1, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            CLOSED.store(true, Ordering::Relaxed);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct PreviewWindow {
    hwnd: HWND,
    swapchain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    width: u32,
    height: u32,
    allow_tearing: bool,
}

impl PreviewWindow {
    /// Creates a clean, non-layered Win32 window backed by a DXGI Flip-Model SwapChain.
    /// Zero `WS_EX_LAYERED` overhead and capture-friendly for OBS / WGC.
    pub fn new(ctx: &D3d11Context, title: &str, init_w: i32, init_h: i32) -> Result<Self> {
        CLOSED.store(false, Ordering::Relaxed);
        RESIZE_PENDING.store(false, Ordering::Relaxed);
        ROTATION.store(0, Ordering::Relaxed);

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls_name: Vec<u16> = "ProMirrorRustPreviewWnd\0".encode_utf16().collect();
            let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                init_w,
                init_h,
                None,
                None,
                hinst,
                None,
            )?;

            let _ = ShowWindow(hwnd, SW_SHOW);

            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;

            let sc_flags = if ctx.allow_tearing {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
            } else {
                0
            };

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: sc_flags,
            };

            let swapchain =
                ctx.factory
                    .CreateSwapChainForHwnd(&ctx.device, hwnd, &desc, None, None)?;
            let _ = ctx.factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let mut win = Self {
                hwnd,
                swapchain,
                rtv: None,
                width: w,
                height: h,
                allow_tearing: ctx.allow_tearing,
            };
            win.rebuild_rtv(ctx)?;
            Ok(win)
        }
    }

    pub fn pump_events(&self) -> bool {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !CLOSED.load(Ordering::Relaxed)
    }

    pub fn current_rotation(&self) -> i32 {
        ROTATION.load(Ordering::Relaxed)
    }

    pub fn present_surface(
        &mut self,
        ctx: &D3d11Context,
        proc: &mut GpuNv12Processor,
        surface: &DecodedSurface,
        full_range: bool,
    ) -> Result<()> {
        let prepared = proc.prepare_surface(surface)?;
        self.present_prepared(ctx, proc, &prepared, full_range)
    }

    pub fn present_prepared(
        &mut self,
        ctx: &D3d11Context,
        proc: &mut GpuNv12Processor,
        prepared: &PreparedSurface,
        full_range: bool,
    ) -> Result<()> {
        if RESIZE_PENDING.swap(false, Ordering::Relaxed) {
            self.handle_resize(ctx)?;
        }
        let Some(rtv) = &self.rtv else {
            return Ok(());
        };

        let rot = ROTATION.load(Ordering::Relaxed);
        proc.render_prepared_to_rtv(prepared, rtv, self.width, self.height, rot, full_range)?;

        unsafe {
            let present_flags = if self.allow_tearing {
                DXGI_PRESENT_ALLOW_TEARING
            } else {
                windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0)
            };
            // SyncInterval = 0 ensures a 60Hz laptop display never back-pressures a 90/120fps pipeline.
            self.swapchain.Present(0, present_flags).ok()?;
        }
        Ok(())
    }

    fn handle_resize(&mut self, ctx: &D3d11Context) -> Result<()> {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            if w == self.width && h == self.height {
                return Ok(());
            }
            self.rtv = None;
            let sc_flags = if self.allow_tearing {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
            } else {
                DXGI_SWAP_CHAIN_FLAG(0).0 as u32
            };
            self.swapchain
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(sc_flags as i32))?;
            self.width = w;
            self.height = h;
            self.rebuild_rtv(ctx)?;
        }
        Ok(())
    }

    fn rebuild_rtv(&mut self, ctx: &D3d11Context) -> Result<()> {
        unsafe {
            let backbuf: ID3D11Texture2D = self.swapchain.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            ctx.device
                .CreateRenderTargetView(&backbuf, None, Some(&mut rtv))?;
            self.rtv = rtv;
        }
        Ok(())
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        unsafe {
            self.rtv = None;
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
