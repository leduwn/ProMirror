use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{PCSTR, Result};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D11_SRV_DIMENSION_TEXTURE2D, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_SAMPLER_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};

use crate::d3d11_ctx::GpuGate;
use crate::mf_decoder::DecodedSurface;

pub struct PreparedSurface {
    pub srv_y: ID3D11ShaderResourceView,
    pub srv_uv: ID3D11ShaderResourceView,
    pub uv_scale: [f32; 2],
    pub tex_size: [f32; 2],
    pub visible_width: u32,
    pub visible_height: u32,
}

const SHADER_SRC: &str = include_str!("../../../shaders/nv12_to_bgra_bt709.hlsl");

/// Real-time GPU color grading parameters applied identically to Output, Preview & Virtual Camera.
/// Matches the original ApowerMirror (`WXMedia.dll`) multiplicative Brightness -> Saturation -> Contrast
/// pipeline plus `FrameColor` (`J420` Standard vs `I420` Vivid range).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ColorGrading {
    pub brightness: f32,   // 0.0..2.0   (1.0 = neutral, multiplicative — pure black stays #000000)
    pub contrast: f32,     // 0.0..2.0   (1.0 = neutral)
    pub saturation: f32,   // 0.0..2.0   (1.0 = neutral)
    pub warmth: f32,       // -50..+50   (0.0 = neutral, negative=cool, positive=warm)
    pub sharpness: f32,    // 0.0..1.0   (0.18 = subtle default, 0.24 = PUBG)
    pub vivid_range: bool, // true = FrameColor=0 ("Rực rỡ"), false = FrameColor=1 ("Tiêu chuẩn")
}

impl Default for ColorGrading {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            warmth: 0.0,
            sharpness: 0.18,
            vivid_range: false,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ShaderParams {
    uv_scale: [f32; 2],
    rotation: i32,
    full_range: i32,
    dst_scale: [f32; 2],
    tex_size: [f32; 2],
    brightness: f32,
    contrast: f32,
    saturation: f32,
    warmth: f32,
    sharpness: f32,
    vivid_range: i32,
    _pad0: [f32; 2],
}

struct Nv12GpuCache {
    tex: ID3D11Texture2D,
    srv_y: ID3D11ShaderResourceView,
    srv_uv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

struct CpuPlaneCache {
    tex_y: ID3D11Texture2D,
    tex_uv: ID3D11Texture2D,
    srv_y: ID3D11ShaderResourceView,
    srv_uv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

pub struct GpuNv12Processor {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    gate: GpuGate,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
    color_grading: ColorGrading,
    nv12_cache: Option<Nv12GpuCache>,
    cpu_cache: Option<CpuPlaneCache>,
}

impl GpuNv12Processor {
    pub fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            let vs_blob = compile_shader("vs_main\0", "vs_5_0\0")?;
            let ps_blob = compile_shader("ps_main\0", "ps_5_0\0")?;

            let mut vs: Option<ID3D11VertexShader> = None;
            device.CreateVertexShader(
                std::slice::from_raw_parts(
                    vs_blob.GetBufferPointer() as *const u8,
                    vs_blob.GetBufferSize(),
                ),
                None,
                Some(&mut vs),
            )?;

            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreatePixelShader(
                std::slice::from_raw_parts(
                    ps_blob.GetBufferPointer() as *const u8,
                    ps_blob.GetBufferSize(),
                ),
                None,
                Some(&mut ps),
            )?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<ShaderParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cbuf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;

            Ok(Self {
                gate: GpuGate::new(&device),
                device,
                context,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                sampler: sampler.unwrap(),
                cbuf: cbuf.unwrap(),
                color_grading: ColorGrading::default(),
                nv12_cache: None,
                cpu_cache: None,
            })
        }
    }

    pub fn set_color_grading(&mut self, cg: ColorGrading) {
        self.color_grading = cg;
    }

    /// Prepares GPU Shader Resource Views (Y + UV) from either a zero-copy D3D11VA VRAM texture
    /// or a CPU NV12 fallback buffer ONCE per frame so both Preview and Virtual Camera share it.
    pub fn prepare_surface(&mut self, surface: &DecodedSurface) -> Result<PreparedSurface> {
        let (srv_y, srv_uv, uv_scale, tex_size, visible_width, visible_height) = match surface {
            DecodedSurface::D3d11 {
                texture,
                subresource,
                tex_width,
                tex_height,
                visible_width,
                visible_height,
                ..
            } => {
                self.ensure_nv12_cache(*tex_width, *tex_height)?;
                let cache = self.nv12_cache.as_ref().unwrap();
                unsafe {
                    // Ultra-fast GPU-to-GPU copy inside VRAM (<0.1ms) guarantees SRV compatibility
                    // across all Intel / AMD / NVIDIA drivers even when decoder array lacks BIND_SHADER_RESOURCE.
                    self.context.CopySubresourceRegion(
                        &cache.tex,
                        0,
                        0,
                        0,
                        0,
                        texture,
                        *subresource,
                        None,
                    );
                }
                let uv_scale = [
                    (*visible_width as f32) / (*tex_width as f32),
                    (*visible_height as f32) / (*tex_height as f32),
                ];
                (
                    cache.srv_y.clone(),
                    cache.srv_uv.clone(),
                    uv_scale,
                    [*tex_width as f32, *tex_height as f32],
                    *visible_width,
                    *visible_height,
                )
            }
            DecodedSurface::CpuNv12 {
                data,
                stride,
                tex_height,
                visible_width,
                visible_height,
                ..
            } => {
                let w = (*visible_width).max(2) & !1;
                let h = (*visible_height).max(2) & !1;
                self.ensure_cpu_cache(w, h)?;
                let cache = self.cpu_cache.as_ref().unwrap();
                let stride_usize = (*stride as usize).max(w as usize);
                let y_plane_total = stride_usize * (*tex_height as usize);
                unsafe {
                    if data.len() >= stride_usize * (h as usize) {
                        self.context.UpdateSubresource(
                            &cache.tex_y,
                            0,
                            None,
                            data.as_ptr() as *const c_void,
                            stride_usize as u32,
                            0,
                        );
                    }
                    if data.len() >= y_plane_total + stride_usize * (h as usize / 2) {
                        self.context.UpdateSubresource(
                            &cache.tex_uv,
                            0,
                            None,
                            data.as_ptr().add(y_plane_total) as *const c_void,
                            stride_usize as u32,
                            0,
                        );
                    }
                }
                (
                    cache.srv_y.clone(),
                    cache.srv_uv.clone(),
                    [1.0f32, 1.0f32],
                    [w as f32, h as f32],
                    w,
                    h,
                )
            }
        };

        Ok(PreparedSurface {
            srv_y,
            srv_uv,
            uv_scale,
            tex_size,
            visible_width,
            visible_height,
        })
    }

    /// Renders a decoded NV12 surface (either zero-copy VRAM or CPU fallback) into `rtv`.
    pub fn render_to_rtv(
        &mut self,
        surface: &DecodedSurface,
        rtv: &ID3D11RenderTargetView,
        dst_w: u32,
        dst_h: u32,
        rotation: i32,
        full_range: bool,
    ) -> Result<()> {
        if dst_w == 0 || dst_h == 0 {
            return Ok(());
        }
        let prepared = self.prepare_surface(surface)?;
        self.render_prepared_to_rtv(&prepared, rtv, dst_w, dst_h, rotation, full_range)
    }

    pub fn render_prepared_to_rtv(
        &mut self,
        prepared: &PreparedSurface,
        rtv: &ID3D11RenderTargetView,
        dst_w: u32,
        dst_h: u32,
        rotation: i32,
        full_range: bool,
    ) -> Result<()> {
        if dst_w == 0 || dst_h == 0 {
            return Ok(());
        }
        let (srv_y, srv_uv, uv_scale, vis_w, vis_h) = (
            prepared.srv_y.clone(),
            prepared.srv_uv.clone(),
            prepared.uv_scale,
            prepared.visible_width,
            prepared.visible_height,
        );

        let rot = rotation.rem_euclid(4);
        let (eff_w, eff_h) = if rot % 2 == 1 {
            (vis_h as f32, vis_w as f32)
        } else {
            (vis_w as f32, vis_h as f32)
        };
        let src_aspect = (eff_w / eff_h.max(1.0)).max(0.01);
        let dst_aspect = (dst_w as f32) / (dst_h as f32);
        let aspect_rel_diff = ((dst_aspect / src_aspect) - 1.0).abs();
        let dst_scale = if aspect_rel_diff < 0.004 {
            // Within 0.4% (exact native even-pixel rounding tolerance): fill edge-to-edge cleanly.
            [1.0, 1.0]
        } else if dst_aspect > src_aspect {
            [src_aspect / dst_aspect, 1.0]
        } else {
            [1.0, dst_aspect / src_aspect]
        };

        let cg = self.color_grading;
        let params = ShaderParams {
            uv_scale,
            rotation: rot,
            full_range: if full_range { 1 } else { 0 },
            dst_scale,
            tex_size: prepared.tex_size,
            brightness: cg.brightness,
            contrast: cg.contrast,
            saturation: cg.saturation,
            warmth: cg.warmth,
            sharpness: cg.sharpness,
            vivid_range: if cg.vivid_range { 1 } else { 0 },
            _pad0: [0.0; 2],
        };

        let _gate = self.gate.enter();
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(
                &params as *const ShaderParams as *const u8,
                mapped.pData as *mut u8,
                size_of::<ShaderParams>(),
            );
            self.context.Unmap(&self.cbuf, 0);

            if dst_scale[0] < 0.999 || dst_scale[1] < 0.999 {
                let clear = [0.0f32, 0.0, 0.0, 1.0];
                self.context.ClearRenderTargetView(rtv, &clear);
            }
            self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: dst_w as f32,
                Height: dst_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[vp]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.context.IASetInputLayout(None);
            self.context.VSSetShader(&self.vs, None);
            self.context.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.context.PSSetShader(&self.ps, None);
            self.context.PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context
                .PSSetShaderResources(0, Some(&[Some(srv_y), Some(srv_uv)]));

            self.context.Draw(4, 0);

            // Unbind SRVs cleanly so subsequent CopySubresourceRegion never triggers resource hazards.
            self.context.PSSetShaderResources(0, Some(&[None, None]));
        }

        Ok(())
    }

    fn ensure_nv12_cache(&mut self, width: u32, height: u32) -> Result<()> {
        if let Some(c) = &self.nv12_cache {
            if c.width == width && c.height == height {
                return Ok(());
            }
        }
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();

            let srv_y_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut srv_y: Option<ID3D11ShaderResourceView> = None;
            self.device
                .CreateShaderResourceView(&tex, Some(&srv_y_desc), Some(&mut srv_y))?;

            let srv_uv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut srv_uv: Option<ID3D11ShaderResourceView> = None;
            self.device
                .CreateShaderResourceView(&tex, Some(&srv_uv_desc), Some(&mut srv_uv))?;

            self.nv12_cache = Some(Nv12GpuCache {
                tex,
                srv_y: srv_y.unwrap(),
                srv_uv: srv_uv.unwrap(),
                width,
                height,
            });
            Ok(())
        }
    }

    fn ensure_cpu_cache(&mut self, width: u32, height: u32) -> Result<()> {
        if let Some(c) = &self.cpu_cache {
            if c.width == width && c.height == height {
                return Ok(());
            }
        }
        unsafe {
            let desc_y = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut tex_y: Option<ID3D11Texture2D> = None;
            self.device.CreateTexture2D(&desc_y, None, Some(&mut tex_y))?;
            let tex_y = tex_y.unwrap();

            let desc_uv = D3D11_TEXTURE2D_DESC {
                Width: width / 2,
                Height: height / 2,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut tex_uv: Option<ID3D11Texture2D> = None;
            self.device.CreateTexture2D(&desc_uv, None, Some(&mut tex_uv))?;
            let tex_uv = tex_uv.unwrap();

            let mut srv_y: Option<ID3D11ShaderResourceView> = None;
            self.device.CreateShaderResourceView(&tex_y, None, Some(&mut srv_y))?;
            let mut srv_uv: Option<ID3D11ShaderResourceView> = None;
            self.device.CreateShaderResourceView(&tex_uv, None, Some(&mut srv_uv))?;

            self.cpu_cache = Some(CpuPlaneCache {
                tex_y,
                tex_uv,
                srv_y: srv_y.unwrap(),
                srv_uv: srv_uv.unwrap(),
                width,
                height,
            });
            Ok(())
        }
    }
}

unsafe fn compile_shader(entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let hr = D3DCompile(
        SHADER_SRC.as_ptr() as *const c_void,
        SHADER_SRC.len(),
        PCSTR(b"nv12_to_bgra_bt709.hlsl\0".as_ptr()),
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
        if let Some(err_blob) = err {
            let msg = std::slice::from_raw_parts(
                err_blob.GetBufferPointer() as *const u8,
                err_blob.GetBufferSize(),
            );
            tracing::error!(error = %String::from_utf8_lossy(msg), "HLSL compile failed");
        }
        return Err(e);
    }
    Ok(code.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlsl_lanczos2_shader_compiles_cleanly() {
        unsafe {
            let vs = compile_shader("vs_main\0", "vs_5_0\0")
                .expect("vs_main HLSL compilation failed");
            let ps = compile_shader("ps_main\0", "ps_5_0\0")
                .expect("ps_main HLSL compilation failed");
            assert!(vs.GetBufferSize() > 0);
            assert!(ps.GetBufferSize() > 0);
        }
    }

    #[test]
    fn gpu_nv12_processor_and_vcam_exporter_initialize_on_d3d11() {
        assert_eq!(size_of::<ShaderParams>() % 16, 0);
        let d3d = crate::d3d11_ctx::D3d11Context::new()
            .expect("D3d11Context::new failed");
        let _proc = GpuNv12Processor::new(d3d.device.clone(), d3d.context.clone())
            .expect("GpuNv12Processor::new failed");
        let _vcam = crate::vcam_export::GpuVcamExporter::new(d3d.device.clone(), d3d.context.clone())
            .expect("GpuVcamExporter::new failed");
    }
}
