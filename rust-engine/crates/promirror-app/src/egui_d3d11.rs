use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;

use egui::{ClippedPrimitive, ImageData, TextureId, TexturesDelta};
use promirror_media::d3d11_ctx::GpuGate;
use windows::core::{PCSTR, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32_UINT,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};

pub const VIDEO_TEXTURE_ID: TextureId = TextureId::User(1);

const EGUI_HLSL: &str = r#"
cbuffer ScreenSize : register(b0) {
    float2 screen_size;
    float2 _pad;
};

struct VsIn {
    float2 pos   : POSITION;
    float2 uv    : TEXCOORD0;
    float4 color : COLOR0;
};

struct VsOut {
    float4 pos   : SV_Position;
    float2 uv    : TEXCOORD0;
    float4 color : COLOR0;
};

VsOut vs_main(VsIn i) {
    VsOut o;
    float x = (i.pos.x / screen_size.x) * 2.0 - 1.0;
    float y = 1.0 - (i.pos.y / screen_size.y) * 2.0;
    o.pos = float4(x, y, 0.0, 1.0);
    o.uv = i.uv;
    o.color = i.color;
    return o;
}

Texture2D tex0 : register(t0);
SamplerState samp0 : register(s0);

float4 ps_main(VsOut i) : SV_Target {
    float4 t = tex0.Sample(samp0, i.uv);
    return t * i.color;
}
"#;

#[repr(C)]
#[derive(Copy, Clone)]
struct EguiVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
}

struct ManagedTex {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
}

/// Offscreen GPU render target holding the decoded + color-graded iPhone frame directly in VRAM,
/// exposed as `VIDEO_TEXTURE_ID` (`TextureId::User(1)`) to `egui` for zero-copy compositing!
pub struct VideoSurfaceTarget {
    pub tex: ID3D11Texture2D,
    pub rtv: ID3D11RenderTargetView,
    pub srv: ID3D11ShaderResourceView,
    pub width: u32,
    pub height: u32,
}

impl VideoSurfaceTarget {
    pub fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let w = width.max(64);
        let h = height.max(64);
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();

            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;

            Ok(Self {
                tex,
                rtv: rtv.unwrap(),
                srv: srv.unwrap(),
                width: w,
                height: h,
            })
        }
    }

    /// Reads the picture back from the GPU.
    pub fn read_image(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> std::result::Result<image::RgbaImage, String> {
        unsafe {
            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&stg_desc, None, Some(&mut stg))
                .map_err(|e| format!("staging tex: {e}"))?;
            let stg = stg.unwrap();
            context.CopyResource(&stg, &self.tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&stg, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("map staging: {e}"))?;

            let w = self.width as usize;
            let h = self.height as usize;
            let pitch = mapped.RowPitch as usize;
            let mut rgba = vec![0u8; w * h * 4];
            let src_base = mapped.pData as *const u8;
            for y in 0..h {
                let row = std::slice::from_raw_parts(src_base.add(y * pitch), w * 4);
                let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    dst[x * 4] = row[x * 4 + 2];     // R
                    dst[x * 4 + 1] = row[x * 4 + 1]; // G
                    dst[x * 4 + 2] = row[x * 4];     // B
                    dst[x * 4 + 3] = 255;            // A
                }
            }
            context.Unmap(&stg, 0);

            image::RgbaImage::from_raw(self.width, self.height, rgba)
                .ok_or_else(|| "invalid image buffer".to_string())
        }
    }
}

/// Saves a screenshot. Encoding takes a noticeable fraction of a second.
pub fn save_image(
    img: image::RgbaImage,
    path: &Path,
    as_png: bool,
) -> std::result::Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if as_png {
        img.save_with_format(path, image::ImageFormat::Png)
    } else {
        image::DynamicImage::ImageRgba8(img)
            .to_rgb8()
            .save_with_format(path, image::ImageFormat::Jpeg)
    }
    .map_err(|e| e.to_string())
}

pub struct EguiD3d11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    gate: GpuGate,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    cbuf: ID3D11Buffer,
    blend: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    vb: Option<ID3D11Buffer>,
    vb_cap: usize,
    ib: Option<ID3D11Buffer>,
    ib_cap: usize,
    textures: HashMap<TextureId, ManagedTex>,
    user_textures: HashMap<TextureId, ID3D11ShaderResourceView>,
}

impl EguiD3d11Renderer {
    pub fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            let vs_blob = compile_hlsl("vs_main\0", "vs_5_0\0")?;
            let ps_blob = compile_hlsl("ps_main\0", "ps_5_0\0")?;

            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );

            let mut vs = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;

            let layout_desc = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut input_layout = None;
            device.CreateInputLayout(&layout_desc, vs_bytes, Some(&mut input_layout))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cbuf = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;

            // egui outputs premultiplied alpha colors -> ONE + INV_SRC_ALPHA!
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend))?;

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: false.into(),
                ..Default::default()
            };
            let mut rasterizer = None;
            device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer))?;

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

            Ok(Self {
                gate: GpuGate::new(&device),
                device,
                context,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                input_layout: input_layout.unwrap(),
                cbuf: cbuf.unwrap(),
                blend: blend.unwrap(),
                rasterizer: rasterizer.unwrap(),
                sampler: sampler.unwrap(),
                vb: None,
                vb_cap: 0,
                ib: None,
                ib_cap: 0,
                textures: HashMap::new(),
                user_textures: HashMap::new(),
            })
        }
    }

    pub fn set_user_texture(&mut self, id: TextureId, srv: Option<ID3D11ShaderResourceView>) {
        if let Some(s) = srv {
            self.user_textures.insert(id, s);
        } else {
            self.user_textures.remove(&id);
        }
    }

    pub fn update_textures(&mut self, delta: &TexturesDelta) -> Result<()> {
        for (id, img_delta) in &delta.set {
            let (w, h, pixels) = image_data_to_premultiplied_rgba(&img_delta.image);
            if let Some([ox, oy]) = img_delta.pos {
                if let Some(entry) = self.textures.get_mut(id) {
                    let ox = ox as u32;
                    let oy = oy as u32;
                    unsafe {
                        let box_r = D3D11_BOX {
                            left: ox,
                            top: oy,
                            front: 0,
                            right: ox + w as u32,
                            bottom: oy + h as u32,
                            back: 1,
                        };
                        self.context.UpdateSubresource(
                            &entry.tex,
                            0,
                            Some(&box_r),
                            pixels.as_ptr() as *const c_void,
                            (w * 4) as u32,
                            0,
                        );
                    }
                    continue;
                }
            }

            unsafe {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: pixels.as_ptr() as *const c_void,
                    SysMemPitch: (w * 4) as u32,
                    SysMemSlicePitch: 0,
                };
                let mut tex: Option<ID3D11Texture2D> = None;
                self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
                let tex = tex.unwrap();
                let mut srv: Option<ID3D11ShaderResourceView> = None;
                self.device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
                self.textures.insert(
                    *id,
                    ManagedTex {
                        tex,
                        srv: srv.unwrap(),
                    },
                );
            }
        }

        for id in &delta.free {
            self.textures.remove(id);
        }
        Ok(())
    }

    pub fn paint(
        &mut self,
        rtv: &ID3D11RenderTargetView,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        clear_rgba: [f32; 4],
    ) -> Result<()> {
        if width_px == 0 || height_px == 0 {
            return Ok(());
        }
        let mut verts: Vec<EguiVertex> = Vec::with_capacity(2048);
        let mut indices: Vec<u32> = Vec::with_capacity(4096);
        let mut draws: Vec<(TextureId, RECT, u32, u32)> = Vec::with_capacity(primitives.len());

        for prim in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                continue;
            }
            let min_x = (prim.clip_rect.min.x * pixels_per_point).floor().clamp(0.0, width_px as f32) as i32;
            let min_y = (prim.clip_rect.min.y * pixels_per_point).floor().clamp(0.0, height_px as f32) as i32;
            let max_x = (prim.clip_rect.max.x * pixels_per_point).ceil().clamp(0.0, width_px as f32) as i32;
            let max_y = (prim.clip_rect.max.y * pixels_per_point).ceil().clamp(0.0, height_px as f32) as i32;
            if max_x <= min_x || max_y <= min_y {
                continue;
            }

            let base_v = verts.len() as u32;
            let start_i = indices.len() as u32;
            for v in &mesh.vertices {
                verts.push(EguiVertex {
                    pos: [v.pos.x, v.pos.y],
                    uv: [v.uv.x, v.uv.y],
                    color: v.color.to_array(),
                });
            }
            for &idx in &mesh.indices {
                indices.push(base_v + idx);
            }
            draws.push((
                mesh.texture_id,
                RECT {
                    left: min_x,
                    top: min_y,
                    right: max_x,
                    bottom: max_y,
                },
                start_i,
                mesh.indices.len() as u32,
            ));
        }

        if !draws.is_empty() {
            unsafe { self.ensure_buffers(verts.len(), indices.len())? };
        }

        // The video thread draws on the same context.
        let _gate = self.gate.enter();
        unsafe {
            self.context.ClearRenderTargetView(rtv, &clear_rgba);
            self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);

            if draws.is_empty() {
                return Ok(());
            }

            let mut mapped_v = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(
                self.vb.as_ref().unwrap(),
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped_v),
            )?;
            std::ptr::copy_nonoverlapping(
                verts.as_ptr() as *const u8,
                mapped_v.pData as *mut u8,
                verts.len() * size_of::<EguiVertex>(),
            );
            self.context.Unmap(self.vb.as_ref().unwrap(), 0);

            let mut mapped_i = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(
                self.ib.as_ref().unwrap(),
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped_i),
            )?;
            std::ptr::copy_nonoverlapping(
                indices.as_ptr() as *const u8,
                mapped_i.pData as *mut u8,
                indices.len() * size_of::<u32>(),
            );
            self.context.Unmap(self.ib.as_ref().unwrap(), 0);

            let screen_points = [
                (width_px as f32) / pixels_per_point,
                (height_px as f32) / pixels_per_point,
                0.0f32,
                0.0f32,
            ];
            let mut mapped_cb = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_cb))?;
            std::ptr::copy_nonoverlapping(
                screen_points.as_ptr() as *const u8,
                mapped_cb.pData as *mut u8,
                16,
            );
            self.context.Unmap(&self.cbuf, 0);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width_px as f32,
                Height: height_px as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[vp]));
            self.context.RSSetState(&self.rasterizer);
            self.context.OMSetBlendState(&self.blend, None, 0xFFFF_FFFF);
            self.context.IASetInputLayout(&self.input_layout);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            let stride = size_of::<EguiVertex>() as u32;
            let offset = 0u32;
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(&self.vb),
                Some(&stride),
                Some(&offset),
            );
            self.context
                .IASetIndexBuffer(self.ib.as_ref(), DXGI_FORMAT_R32_UINT, 0);

            self.context.VSSetShader(&self.vs, None);
            self.context.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.context.PSSetShader(&self.ps, None);
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));

            for (tex_id, scissor, start_idx, count) in draws {
                let srv = self
                    .user_textures
                    .get(&tex_id)
                    .or_else(|| self.textures.get(&tex_id).map(|m| &m.srv));
                if let Some(srv) = srv {
                    self.context.RSSetScissorRects(Some(&[scissor]));
                    self.context
                        .PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                    self.context.DrawIndexed(count, start_idx, 0);
                }
            }
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context.RSSetState(None);
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
        }

        Ok(())
    }

    unsafe fn ensure_buffers(&mut self, v_len: usize, i_len: usize) -> Result<()> {
        if v_len > self.vb_cap {
            let cap = (v_len.next_power_of_two()).max(4096);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (cap * size_of::<EguiVertex>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf = None;
            self.device.CreateBuffer(&desc, None, Some(&mut buf))?;
            self.vb = buf;
            self.vb_cap = cap;
        }
        if i_len > self.ib_cap {
            let cap = (i_len.next_power_of_two()).max(8192);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (cap * size_of::<u32>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf = None;
            self.device.CreateBuffer(&desc, None, Some(&mut buf))?;
            self.ib = buf;
            self.ib_cap = cap;
        }
        Ok(())
    }
}

fn image_data_to_premultiplied_rgba(img: &ImageData) -> (usize, usize, Vec<u8>) {
    match img {
        ImageData::Color(c) => {
            let mut out = Vec::with_capacity(c.pixels.len() * 4);
            for p in &c.pixels {
                out.extend_from_slice(&p.to_array());
            }
            (c.width(), c.height(), out)
        }
        ImageData::Font(f) => {
            let mut out = Vec::with_capacity(f.pixels.len() * 4);
            for p in f.srgba_pixels(None) {
                out.extend_from_slice(&p.to_array());
            }
            (f.width(), f.height(), out)
        }
    }
}

unsafe fn compile_hlsl(entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let hr = D3DCompile(
        EGUI_HLSL.as_ptr() as *const c_void,
        EGUI_HLSL.len(),
        PCSTR(b"egui_d3d11.hlsl\0".as_ptr()),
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
            let msg = std::slice::from_raw_parts(eb.GetBufferPointer() as *const u8, eb.GetBufferSize());
            tracing::error!(err = %String::from_utf8_lossy(msg), "egui HLSL compile failed");
        }
        return Err(e);
    }
    Ok(code.unwrap())
}
