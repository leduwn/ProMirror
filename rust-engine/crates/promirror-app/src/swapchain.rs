use promirror_media::d3d11_ctx::D3d11Context;
use windows::core::{Interface, HRESULT};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGISwapChain1, IDXGISwapChain2, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

struct DCompState {
    _device: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

pub struct SwapChainWrap {
    sc: IDXGISwapChain1,
    pub rtv: Option<ID3D11RenderTargetView>,
    dcomp: Option<DCompState>,
    sc_flags: u32,
    present_flags: DXGI_PRESENT,
    pub w: u32,
    pub h: u32,
}

// Used by one thread at a time, on a multithread-protected device.
unsafe impl Send for SwapChainWrap {}

impl SwapChainWrap {
    pub fn new(ctx: &D3d11Context, hwnd: HWND, w: u32, h: u32) -> windows::core::Result<Self> {
        let w = w.max(64);
        let h = h.max(64);
        if let Ok(dc_wrap) = Self::try_create_dcomp(ctx, hwnd, w, h) {
            return Ok(dc_wrap);
        }
        Self::for_window(ctx, hwnd, w, h, false)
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
                present_flags: DXGI_PRESENT(0),
                w,
                h,
            })
        }
    }

    /// An opaque swap chain drawn straight into `hwnd`.
    ///
    /// The default copies every frame into the window, which is what every version of OBS and
    /// TikTok LIVE Studio can capture. `low_latency` hands the frame to the compositor without
    /// that copy and lets Windows show it mid-refresh where the monitor allows. A window that has
    /// used one kind cannot switch to the other.
    pub fn for_window(
        ctx: &D3d11Context,
        hwnd: HWND,
        w: u32,
        h: u32,
        low_latency: bool,
    ) -> windows::core::Result<Self> {
        let w = w.max(64) & !1;
        let h = h.max(64) & !1;
        unsafe {
            let copy = (DXGI_SWAP_EFFECT_DISCARD, 2u32, 0u32);
            let flip = (DXGI_SWAP_EFFECT_FLIP_DISCARD, 3u32, 0u32);
            let tearing =
                (flip.0, flip.1, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32);
            let candidates: &[_] = match (low_latency, ctx.allow_tearing) {
                (true, true) => &[tearing, flip, copy],
                (true, false) => &[flip, copy],
                (false, _) => &[copy, flip],
            };
            let mut last_err = None;
            for &(effect, buf_count, sc_flags) in candidates {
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
                    Flags: sc_flags,
                };
                match ctx
                    .factory
                    .CreateSwapChainForHwnd(&ctx.device, hwnd, &desc, None, None)
                {
                    Ok(sc) => {
                        // DXGI would answer Alt+Enter by switching to exclusive fullscreen, on
                        // another thread than the one that presents.
                        let _ = ctx.factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                        let back: ID3D11Texture2D = sc.GetBuffer(0)?;
                        let mut rtv = None;
                        ctx.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                        return Ok(Self {
                            sc,
                            rtv,
                            dcomp: None,
                            sc_flags,
                            present_flags: if sc_flags == 0 {
                                DXGI_PRESENT(0)
                            } else {
                                DXGI_PRESENT_ALLOW_TEARING
                            },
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

    pub fn is_transparent(&self) -> bool {
        self.dcomp.is_some()
    }

    pub fn present(&self) -> HRESULT {
        unsafe { self.sc.Present(0, self.present_flags) }
    }

    pub fn resize(&mut self, ctx: &D3d11Context, w: u32, h: u32) {
        let w = w.max(64) & !1;
        let h = h.max(64) & !1;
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
                    Err(error) => tracing::warn!(%error, width = w, height = h, "video swap chain resize failed"),
                }
            }
            // A failed ResizeBuffers can leave the old back buffer usable. Reacquire its view
            // so a resize back to the previous dimensions can still present video.
            let target = self.sc.GetBuffer::<ID3D11Texture2D>(0).and_then(|back| {
                ctx.device.CreateRenderTargetView(&back, None, Some(&mut self.rtv))
            });
            if let Err(error) = target {
                tracing::warn!(%error, "video swap chain render target unavailable");
            }
        }
    }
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
        let mut swapchain = SwapChainWrap::for_window(&ctx, window.0, 320, 240, false).unwrap();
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
}
