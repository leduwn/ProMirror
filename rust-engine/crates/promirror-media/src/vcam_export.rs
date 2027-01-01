use std::ffi::c_void;
use std::mem::size_of;

use promirror_ipc::vcam_shm::VCAM_FMT_YUY2;
use windows::core::{PCSTR, Result};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_SAMPLE_DESC,
};

use crate::d3d11_ctx::GpuGate;
use crate::gpu_processor::{ColorGrading, PreparedSurface};

const EXPORT_SHADER_SRC: &str = include_str!("../../../shaders/nv12_to_yuy2_bt709.hlsl");

#[repr(C)]
#[derive(Copy, Clone)]
struct ExportParams {
    uv_scale: [f32; 2],
    rotation: i32,
    full_range: i32,
    dst_scale: [f32; 2],
    out_size: [f32; 2],
    tex_size: [f32; 2],
    brightness: f32,
    contrast: f32,
    saturation: f32,
    warmth: f32,
    sharpness: f32,
    vivid_range: i32,
}

/// Double-buffered ping-pong staging pair so `Map(READ)` reads frame N-1 while GPU
/// writes frame N asynchronously — completely eliminating CPU-GPU pipeline stalls!
struct RtStagingPair {
    rt_tex: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    staging: [ID3D11Texture2D; 2],
    write_idx: usize,
    primed: bool,
    width: u32,
    height: u32,
}

impl RtStagingPair {
    unsafe fn create(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<Self> {
        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut rt_tex: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))?;
        let rt_tex = rt_tex.unwrap();

        let mut rtv: Option<ID3D11RenderTargetView> = None;
        device.CreateRenderTargetView(&rt_tex, None, Some(&mut rtv))?;
        let rtv = rtv.unwrap();

        let stg_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut s0: Option<ID3D11Texture2D> = None;
        let mut s1: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&stg_desc, None, Some(&mut s0))?;
        device.CreateTexture2D(&stg_desc, None, Some(&mut s1))?;

        Ok(Self {
            rt_tex,
            rtv,
            staging: [s0.unwrap(), s1.unwrap()],
            write_idx: 0,
            primed: false,
            width,
            height,
        })
    }
}

/// Universal D3D11 Virtual Camera Frame Exporter.
/// Produces sharp, tight-stride BT.709 `NV12` or `YUY2` buffers directly from GPU VRAM
/// without any RGB round-trip loss, working identically on Intel/AMD iGPU, NVIDIA GTX/RTX, and WARP.
pub struct GpuVcamExporter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    gate: GpuGate,
    vs: ID3D11VertexShader,
    ps_yuy2: ID3D11PixelShader,
    ps_nv12_y: ID3D11PixelShader,
    ps_nv12_uv: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
    color_grading: ColorGrading,
    nonblocking_readback: bool,
    yuy2_pair: Option<RtStagingPair>,
    nv12_y_pair: Option<RtStagingPair>,
    nv12_uv_pair: Option<RtStagingPair>,
}

impl GpuVcamExporter {
    pub fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            let vs_blob = compile_hlsl(EXPORT_SHADER_SRC, "vs_main\0", "vs_5_0\0")?;
            let ps_yuy2_blob = compile_hlsl(EXPORT_SHADER_SRC, "ps_yuy2\0", "ps_5_0\0")?;
            let ps_y_blob = compile_hlsl(EXPORT_SHADER_SRC, "ps_nv12_y\0", "ps_5_0\0")?;
            let ps_uv_blob = compile_hlsl(EXPORT_SHADER_SRC, "ps_nv12_uv\0", "ps_5_0\0")?;

            let mut vs = None;
            device.CreateVertexShader(blob_slice(&vs_blob), None, Some(&mut vs))?;
            let mut ps_yuy2 = None;
            device.CreatePixelShader(blob_slice(&ps_yuy2_blob), None, Some(&mut ps_yuy2))?;
            let mut ps_nv12_y = None;
            device.CreatePixelShader(blob_slice(&ps_y_blob), None, Some(&mut ps_nv12_y))?;
            let mut ps_nv12_uv = None;
            device.CreatePixelShader(blob_slice(&ps_uv_blob), None, Some(&mut ps_nv12_uv))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<ExportParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cbuf = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;

            Ok(Self {
                gate: GpuGate::new(&device),
                device,
                context,
                vs: vs.unwrap(),
                ps_yuy2: ps_yuy2.unwrap(),
                ps_nv12_y: ps_nv12_y.unwrap(),
                ps_nv12_uv: ps_nv12_uv.unwrap(),
                sampler: sampler.unwrap(),
                cbuf: cbuf.unwrap(),
                color_grading: ColorGrading::default(),
                nonblocking_readback: false,
                yuy2_pair: None,
                nv12_y_pair: None,
                nv12_uv_pair: None,
            })
        }
    }

    pub fn set_color_grading(&mut self, cg: ColorGrading) {
        self.color_grading = cg;
    }

    /// Releases all GPU render targets & staging textures immediately when Virtual Camera is OFF.
    pub fn set_nonblocking_readback(&mut self) {
        self.nonblocking_readback = true;
    }

    pub fn release_targets(&mut self) {
        self.yuy2_pair = None;
        self.nv12_y_pair = None;
        self.nv12_uv_pair = None;
    }

    /// Exports a prepared GPU NV12 surface to tight-stride `YUY2` or `NV12` bytes in `out_buf`.
    /// Returns `(out_w, out_h, stride_bytes)`.
    pub fn export_prepared(
        &mut self,
        surf: &PreparedSurface,
        out_w: u32,
        out_h: u32,
        rotation: i32,
        full_range: bool,
        vcam_format: u32,
        out_buf: &mut Vec<u8>,
    ) -> Result<(u32, u32, u32)> {
        let w = (out_w.max(64)) & !1;
        let h = (out_h.max(64)) & !1;
        let rot = rotation.rem_euclid(4);

        let (eff_w, eff_h) = if rot % 2 == 1 {
            (surf.visible_height as f32, surf.visible_width as f32)
        } else {
            (surf.visible_width as f32, surf.visible_height as f32)
        };
        let src_aspect = (eff_w / eff_h.max(1.0)).max(0.01);
        let dst_aspect = (w as f32) / (h as f32);
        let dst_scale = if ((dst_aspect / src_aspect) - 1.0).abs() < 0.015 {
            // Snap near-identical rounded even-pixel aspects (e.g. 1920x888 vs 2560x1184) to exact 1.0 full-bleed!
            [1.0, 1.0]
        } else if dst_aspect > src_aspect {
            [src_aspect / dst_aspect, 1.0]
        } else {
            [1.0, dst_aspect / src_aspect]
        };

        let cg = self.color_grading;
        let params = ExportParams {
            uv_scale: surf.uv_scale,
            rotation: rot,
            full_range: if full_range { 1 } else { 0 },
            dst_scale,
            out_size: [w as f32, h as f32],
            tex_size: surf.tex_size,
            brightness: cg.brightness,
            contrast: cg.contrast,
            saturation: cg.saturation,
            warmth: cg.warmth,
            sharpness: cg.sharpness,
            vivid_range: if cg.vivid_range { 1 } else { 0 },
        };

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(
                &params as *const ExportParams as *const u8,
                mapped.pData as *mut u8,
                size_of::<ExportParams>(),
            );
            self.context.Unmap(&self.cbuf, 0);

            if vcam_format == VCAM_FMT_YUY2 {
                let half_w = w / 2;
                let need_new = self
                    .yuy2_pair
                    .as_ref()
                    .map(|p| p.width != half_w || p.height != h)
                    .unwrap_or(true);
                if need_new {
                    self.yuy2_pair = Some(RtStagingPair::create(
                        &self.device,
                        half_w,
                        h,
                        DXGI_FORMAT_R8G8B8A8_UNORM,
                    )?);
                }
                let pair = self.yuy2_pair.as_mut().unwrap();
                let w_idx = pair.write_idx;
                let r_idx = if pair.primed { 1 - w_idx } else { w_idx };
                pair.write_idx = 1 - w_idx;
                pair.primed = true;
                let rtv = pair.rtv.clone();
                let rt_tex = pair.rt_tex.clone();
                let dst_stg = pair.staging[w_idx].clone();
                let src_stg = pair.staging[r_idx].clone();

                self.draw_pass(surf, &rtv, &self.ps_yuy2, half_w, h);
                self.context.CopyResource(&dst_stg, &rt_tex);
                // Flush GPU copy immediately so Intel/AMD/NVIDIA submits frame N's DMA copy
                // in parallel without batching 2-3 frames and stalling future Map(READ)!
                self.context.Flush();

                let row_bytes = (w * 2) as usize;
                let total_bytes = row_bytes * h as usize;
                out_buf.clear();
                if out_buf.capacity() < total_bytes {
                    out_buf.reserve(total_bytes - out_buf.len());
                }
                self.readback_2d(&src_stg, row_bytes, h as usize, out_buf.as_mut_ptr())?;
                out_buf.set_len(total_bytes);
                Ok((w, h, w * 2))
            } else {
                // NV12 (default)
                let need_y = self
                    .nv12_y_pair
                    .as_ref()
                    .map(|p| p.width != w || p.height != h)
                    .unwrap_or(true);
                if need_y {
                    self.nv12_y_pair = Some(RtStagingPair::create(
                        &self.device,
                        w,
                        h,
                        DXGI_FORMAT_R8_UNORM,
                    )?);
                    self.nv12_uv_pair = Some(RtStagingPair::create(
                        &self.device,
                        w / 2,
                        h / 2,
                        DXGI_FORMAT_R8G8_UNORM,
                    )?);
                }
                let py = self.nv12_y_pair.as_mut().unwrap();
                let w_idx = py.write_idx;
                let r_idx = if py.primed { 1 - w_idx } else { w_idx };
                py.write_idx = 1 - w_idx;
                py.primed = true;
                let py_rtv = py.rtv.clone();
                let py_rt = py.rt_tex.clone();
                let py_dst = py.staging[w_idx].clone();
                let py_src = py.staging[r_idx].clone();

                let puv = self.nv12_uv_pair.as_mut().unwrap();
                puv.write_idx = 1 - w_idx;
                puv.primed = true;
                let puv_rtv = puv.rtv.clone();
                let puv_rt = puv.rt_tex.clone();
                let puv_dst = puv.staging[w_idx].clone();
                let puv_src = puv.staging[r_idx].clone();

                self.draw_pass(surf, &py_rtv, &self.ps_nv12_y, w, h);
                self.draw_pass(surf, &puv_rtv, &self.ps_nv12_uv, w / 2, h / 2);

                self.context.CopyResource(&py_dst, &py_rt);
                self.context.CopyResource(&puv_dst, &puv_rt);
                // Submit GPU copy commands immediately to prevent Intel iGPU command-buffer
                // batching from causing periodic Map(READ) micro-stutters.
                self.context.Flush();

                let y_size = (w as usize) * (h as usize);
                let uv_size = (w as usize) * (h as usize / 2);
                let total_bytes = y_size + uv_size;
                out_buf.clear();
                if out_buf.capacity() < total_bytes {
                    out_buf.reserve(total_bytes - out_buf.len());
                }
                self.readback_2d(&py_src, w as usize, h as usize, out_buf.as_mut_ptr())?;
                self.readback_2d(
                    &puv_src,
                    w as usize,
                    (h / 2) as usize,
                    out_buf.as_mut_ptr().add(y_size),
                )?;
                out_buf.set_len(total_bytes);
                Ok((w, h, w))
            }
        }
    }

    unsafe fn draw_pass(
        &self,
        surf: &PreparedSurface,
        rtv: &ID3D11RenderTargetView,
        ps: &ID3D11PixelShader,
        vp_w: u32,
        vp_h: u32,
    ) {
        let _gate = self.gate.enter();
        self.context
            .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: vp_w as f32,
            Height: vp_h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        self.context.RSSetViewports(Some(&[vp]));
        self.context
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        self.context.IASetInputLayout(None);
        self.context.VSSetShader(&self.vs, None);
        self.context.PSSetShader(ps, None);
        self.context
            .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
        self.context
            .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        self.context.PSSetShaderResources(
            0,
            Some(&[Some(surf.srv_y.clone()), Some(surf.srv_uv.clone())]),
        );
        self.context.Draw(4, 0);
        // Unbind SRVs/RTVs to avoid D3D11 hazard warnings.
        self.context.PSSetShaderResources(0, Some(&[None, None]));
        self.context.OMSetRenderTargets(Some(&[None]), None);
    }

    unsafe fn readback_2d(
        &self,
        staging: &ID3D11Texture2D,
        row_bytes: usize,
        rows: usize,
        dst: *mut u8,
    ) -> Result<()> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let flags = if self.nonblocking_readback {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        } else {
            0
        };
        self.context.Map(staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped))?;
        let pitch = mapped.RowPitch as usize;
        let src_base = mapped.pData as *const u8;
        if pitch == row_bytes {
            std::ptr::copy_nonoverlapping(src_base, dst, row_bytes * rows);
        } else {
            for r in 0..rows {
                std::ptr::copy_nonoverlapping(
                    src_base.add(r * pitch),
                    dst.add(r * row_bytes),
                    row_bytes,
                );
            }
        }
        self.context.Unmap(staging, 0);
        Ok(())
    }
}

unsafe fn compile_hlsl(src: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let hr = D3DCompile(
        src.as_ptr() as *const c_void,
        src.len(),
        PCSTR::null(),
        None,
        None,
        PCSTR(entry.as_ptr()),
        PCSTR(target.as_ptr()),
        0,
        0,
        &mut code,
        Some(&mut err),
    );
    if let Err(e) = hr {
        if let Some(eb) = err {
            let msg = std::str::from_utf8(blob_slice(&eb)).unwrap_or("HLSL compile error");
            tracing::error!(entry, target, msg, "VCam export HLSL compile failed");
        }
        return Err(e);
    }
    Ok(code.unwrap())
}

unsafe fn blob_slice<'a>(blob: &'a ID3DBlob) -> &'a [u8] {
    std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
}
