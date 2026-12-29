use std::mem::{size_of, ManuallyDrop};

use windows::core::{Interface, Result, GUID, VARIANT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFMediaType_Video,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoArea, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_VERSION, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

// CLSID_CMSH264DecoderMFT = {62CE7E72-4C71-4D20-B15D-452831A87D9D}
const CLSID_MS_H264_DECODER_MFT: GUID = GUID::from_u128(0x62CE7E72_4C71_4D20_B15D_452831A87D9D);

// MF_SA_D3D11_AWARE = {206B4FC8-FCF9-4C51-AFE3-9764369E33A0}
const MF_SA_D3D11_AWARE: GUID = GUID::from_u128(0x206B4FC8_FCF9_4C51_AFE3_9764369E33A0);

// CODECAPI_AVLowLatencyMode = {9C27891A-ED7A-40E1-88E8-B22727A024EE}
const CODECAPI_AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9C27891A_ED7A_40E1_88E8_B22727A024EE);

// CODECAPI_AVDecVideoAcceleration_H264 = {F7DB8A2F-4F48-4EE8-AE31-8B6FBE558AE3}
const CODECAPI_AV_DEC_VIDEO_ACCEL_H264: GUID =
    GUID::from_u128(0xF7DB8A2F_4F48_4EE8_AE31_8B6FBE558AE3);

// MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT = {851745D5-C3D6-476D-9527-498EF2D10D18}
const MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT: GUID =
    GUID::from_u128(0x851745D5_C3D6_476D_9527_498EF2D10D18);

pub enum DecodedSurface {
    /// Zero-copy NV12 texture resident directly in GPU VRAM (Intel QuickSync / NVIDIA NVDEC / AMD VCN).
    D3d11 {
        texture: ID3D11Texture2D,
        subresource: u32,
        tex_width: u32,
        tex_height: u32,
        visible_width: u32,
        visible_height: u32,
        pts_us: i64,
        /// Keep IMFSample alive until the GPU copy completes so the decoder doesn't recycle the surface prematurely.
        _sample: IMFSample,
    },
    /// Automatic CPU-buffer fallback (used on older drivers or WARP without D3D11VA output).
    CpuNv12 {
        data: Vec<u8>,
        stride: u32,
        tex_height: u32,
        visible_width: u32,
        visible_height: u32,
        pts_us: i64,
    },
}

pub struct MfH264Decoder {
    transform: ManuallyDrop<IMFTransform>,
    hw_active: bool,
    provider_allocates_samples: bool,
    tex_width: u32,
    tex_height: u32,
    visible_width: u32,
    visible_height: u32,
    default_stride: u32,
    mf_started: bool,
    com_inited: bool,
}

impl MfH264Decoder {
    pub fn new(
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
        init_width: u32,
        init_height: u32,
    ) -> Result<Self> {
        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let com_inited = com_hr.is_ok();
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MS_H264_DECODER_MFT, None, CLSCTX_INPROC_SERVER)?;

            let mut hw_active = false;
            if let Ok(attrs) = transform.GetAttributes() {
                // Enable lowest possible frame-reordering latency on every machine.
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

                let d3d11_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0);
                if d3d11_aware != 0 {
                    if let Some(mgr) = dxgi_manager {
                        let raw_ptr = mgr.as_raw() as usize;
                        if transform
                            .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw_ptr)
                            .is_ok()
                        {
                            hw_active = true;
                        } else {
                            tracing::warn!(
                                "MFT_MESSAGE_SET_D3D_MANAGER rejected; using software decode + GPU shader fallback"
                            );
                        }
                    }
                }
            }

            // Enable hardware H.264 acceleration (NVDEC / VCN / QSV) & zero-reorder low-latency mode.
            // Note: CLSID_CMSH264DecoderMFT expects VT_UI4 (`1u32`) for ICodecAPI properties
            // (VT_BOOL returns E_INVALIDARG on Windows 11); try `1u32` first and fallback to `true`.
            if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
                let v_u32 = VARIANT::from(1u32);
                let v_bool = VARIANT::from(true);
                let accel_ok = codec_api
                    .SetValue(&CODECAPI_AV_DEC_VIDEO_ACCEL_H264, &v_u32)
                    .is_ok();
                let low_lat_ok = codec_api
                    .SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v_u32)
                    .or_else(|_| codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v_bool))
                    .is_ok();
                tracing::info!(
                    accel_ok,
                    low_lat_ok,
                    "ICodecAPI hardware H.264 + low-latency configured"
                );
            }

            // Keep D3D11VA output surface pool tight (4 surfaces) for minimal VRAM & queue delay.
            if let Ok(out_attrs) = transform.GetOutputStreamAttributes(0) {
                let _ = out_attrs.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, 4);
            }

            let w = init_width.max(64);
            let h = init_height.max(64);

            let in_type: IMFMediaType = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            let _ = in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
            set_frame_size(&in_type, w, h)?;
            transform.SetInputType(0, &in_type, 0)?;

            let mut dec = Self {
                transform: ManuallyDrop::new(transform),
                hw_active,
                provider_allocates_samples: false,
                tex_width: w,
                tex_height: h,
                visible_width: w,
                visible_height: h,
                default_stride: w,
                mf_started: true,
                com_inited,
            };

            dec.configure_nv12_output()?;
            dec.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            dec.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            tracing::info!(
                hw_active = dec.hw_active,
                provider_allocs = dec.provider_allocates_samples,
                w = dec.visible_width,
                h = dec.visible_height,
                "MfH264Decoder initialized"
            );

            Ok(dec)
        }
    }

    pub fn is_hw_active(&self) -> bool {
        self.hw_active
    }

    pub fn flush(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }

    unsafe fn configure_nv12_output(&mut self) -> Result<()> {
        let mut idx = 0u32;
        let mut selected: Option<IMFMediaType> = None;
        while let Ok(mt) = self.transform.GetOutputAvailableType(0, idx) {
            if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_NV12 {
                    selected = Some(mt);
                    break;
                }
            }
            idx += 1;
        }

        let out_type = match selected {
            Some(mt) => mt,
            None => {
                let mt = MFCreateMediaType()?;
                mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                set_frame_size(&mt, self.tex_width, self.tex_height)?;
                mt
            }
        };

        self.transform.SetOutputType(0, &out_type, 0)?;
        self.read_output_geometry(&out_type);

        let info = self.transform.GetOutputStreamInfo(0)?;
        self.provider_allocates_samples =
            (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
        Ok(())
    }

    unsafe fn read_output_geometry(&mut self, mt: &IMFMediaType) {
        if let Ok(packed) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            let w = (packed >> 32) as u32;
            let h = (packed & 0xFFFF_FFFF) as u32;
            if w > 0 && h > 0 {
                self.tex_width = w;
                self.tex_height = h;
                self.visible_width = w;
                self.visible_height = h;
                self.default_stride = w;
            }
        }

        if let Ok(stride) = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            let s = (stride as i32).unsigned_abs();
            if s >= self.tex_width {
                self.default_stride = s;
            }
        }

        // Read display aperture to crop away 16px macroblock padding (e.g. 1408->1400, 1088->1080).
        let mut area_bytes = [0u8; size_of::<MFVideoArea>()];
        if mt
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area_bytes, None)
            .is_ok()
        {
            let area: MFVideoArea = std::ptr::read_unaligned(area_bytes.as_ptr() as *const _);
            if area.Area.cx > 0 && area.Area.cy > 0 {
                self.visible_width = area.Area.cx as u32;
                self.visible_height = area.Area.cy as u32;
            }
        }
    }

    /// Feeds one Annex-B H.264 access unit and drains outputs, retrying on `MF_E_NOTACCEPTING`
    /// so NO H.264 P-frame or IDR is ever silently dropped (preventing reference-frame corruption).
    pub fn feed_annexb_and_drain(
        &mut self,
        data: &[u8],
        pts_us: i64,
        out: &mut Vec<DecodedSurface>,
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        for attempt in 0..4 {
            match self.feed_annexb(data, pts_us) {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING && attempt < 3 => {
                    let _ = self.drain_frames(out);
                }
                Err(e) => return Err(e),
            }
        }
        self.drain_frames(out)
    }

    /// Feeds one Annex-B H.264 access unit (or SPS/PPS) into the decoder.
    pub fn feed_annexb(&mut self, data: &[u8], pts_us: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        unsafe {
            let sample = MFCreateSample()?;
            let buf: IMFMediaBuffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut dst_ptr = std::ptr::null_mut();
            buf.Lock(&mut dst_ptr, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst_ptr, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            sample.AddBuffer(&buf)?;
            if pts_us > 0 {
                sample.SetSampleTime(pts_us * 10)?; // 100ns units
            }
            self.transform.ProcessInput(0, &sample, 0)?;
            Ok(())
        }
    }

    /// Drains all currently decoded frames from the MFT without blocking.
    pub fn drain_frames(&mut self, out: &mut Vec<DecodedSurface>) -> Result<()> {
        unsafe {
            loop {
                let mut provided_sample: Option<IMFSample> = None;
                if !self.provider_allocates_samples {
                    let info = self.transform.GetOutputStreamInfo(0)?;
                    let alloc_sz = if info.cbSize > 0 {
                        info.cbSize
                    } else {
                        self.default_stride * self.tex_height * 3 / 2
                    };
                    let sample = MFCreateSample()?;
                    let buf = MFCreateMemoryBuffer(alloc_sz)?;
                    sample.AddBuffer(&buf)?;
                    provided_sample = Some(sample);
                }

                let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(provided_sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;

                let hr = self.transform.ProcessOutput(0, &mut odb, &mut status);
                // Always take ownership of ManuallyDrop fields to avoid leaks.
                let out_sample = std::mem::ManuallyDrop::take(&mut odb[0].pSample);
                let _out_events = std::mem::ManuallyDrop::take(&mut odb[0].pEvents);

                match hr {
                    Ok(()) => {
                        if let Some(sample) = out_sample {
                            if let Some(surface) = self.extract_surface(sample) {
                                out.push(surface);
                            }
                        } else {
                            break;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.configure_nv12_output()?;
                        tracing::info!(
                            tex_w = self.tex_width,
                            tex_h = self.tex_height,
                            vis_w = self.visible_width,
                            vis_h = self.visible_height,
                            hw_active = self.hw_active,
                            "MF decoder stream format changed"
                        );
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }

    unsafe fn extract_surface(&self, sample: IMFSample) -> Option<DecodedSurface> {
        let pts_us = sample.GetSampleTime().unwrap_or(0) / 10;
        let buf = sample.GetBufferByIndex(0).ok()?;

        // Path 1 (Preferred): Zero-copy D3D11VA surface in GPU VRAM.
        if let Ok(dxgi_buf) = buf.cast::<IMFDXGIBuffer>() {
            let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
            if dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut raw_tex).is_ok()
                && !raw_tex.is_null()
            {
                let texture = ID3D11Texture2D::from_raw(raw_tex);
                let subresource = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                let mut desc = Default::default();
                texture.GetDesc(&mut desc);
                return Some(DecodedSurface::D3d11 {
                    texture,
                    subresource,
                    tex_width: desc.Width,
                    tex_height: desc.Height,
                    visible_width: self.visible_width.min(desc.Width),
                    visible_height: self.visible_height.min(desc.Height),
                    pts_us,
                    _sample: sample,
                });
            }
        }

        // Path 2 (Universal Fallback): CPU NV12 buffer -> still uploaded to GPU HLSL shader!
        let contig = sample.ConvertToContiguousBuffer().unwrap_or(buf);
        let mut src_ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        contig.Lock(&mut src_ptr, None, Some(&mut cur_len)).ok()?;
        let data = std::slice::from_raw_parts(src_ptr, cur_len as usize).to_vec();
        let _ = contig.Unlock();

        Some(DecodedSurface::CpuNv12 {
            data,
            stride: self.default_stride,
            tex_height: self.tex_height,
            visible_width: self.visible_width,
            visible_height: self.visible_height,
            pts_us,
        })
    }
}

impl Drop for MfH264Decoder {
    fn drop(&mut self) {
        unsafe {
            // Release IMFTransform BEFORE MFShutdown / CoUninitialize to prevent teardown crash!
            ManuallyDrop::drop(&mut self.transform);
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_inited {
                CoUninitialize();
            }
        }
    }
}

unsafe fn set_frame_size(mt: &IMFMediaType, w: u32, h: u32) -> Result<()> {
    let packed = ((w as u64) << 32) | (h as u64);
    mt.SetUINT64(&MF_MT_FRAME_SIZE, packed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d11_ctx::D3d11Context;
    use promirror_ipc::sps::{avcc_extradata_to_annexb, avcc_packet_to_annexb};

    #[test]
    fn measure_mft_frame_buffering_lag_on_real_iphone_stream() {
        let path = r"D:\App\ProMirror\rust-engine\sample_live.h264";
        let Ok(raw) = std::fs::read(path) else {
            return;
        };
        let (sps_pps, sps) = avcc_extradata_to_annexb(&raw[..37]).unwrap();
        let info = sps.unwrap();
        let ctx = D3d11Context::new().unwrap();
        let mut dec = MfH264Decoder::new(ctx.mf_dxgi_manager.as_ref(), info.width, info.height).unwrap();

        let mut off = 37usize;
        let mut scratch = Vec::new();
        let mut combined = Vec::new();
        let mut out = Vec::new();
        let mut in_count = 0usize;
        let mut out_count = 0usize;
        let mut first_out_at_in = None;
        let mut max_lag = 0usize;

        while off + 4 <= raw.len() && in_count < 120 {
            let ln = u32::from_be_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]) as usize;
            let pkt = &raw[off..off + 4 + ln];
            off += 4 + ln;
            let (is_idr, _) = avcc_packet_to_annexb(pkt, &mut scratch);
            in_count += 1;
            let payload: &[u8] = if is_idr || in_count == 1 {
                combined.clear();
                combined.extend_from_slice(&sps_pps);
                combined.extend_from_slice(&scratch);
                &combined
            } else {
                &scratch
            };
            out.clear();
            dec.feed_annexb_and_drain(payload, (in_count as i64) * 16_667, &mut out).unwrap();
            out_count += out.len();
            if first_out_at_in.is_none() && out_count > 0 {
                first_out_at_in = Some(in_count);
            }
            let lag = in_count.saturating_sub(out_count);
            if lag > max_lag {
                max_lag = lag;
            }
            if in_count <= 15 {
                let pts = out.first().map(|s| match s {
                    DecodedSurface::D3d11 { pts_us, .. } | DecodedSurface::CpuNv12 { pts_us, .. } => *pts_us,
                });
                println!("AU #{in_count:2} (idr={is_idr}): out_batch={} total_out={out_count:2} lag={} first_pts={pts:?}", out.len(), lag);
            }
        }
        println!("SUMMARY: hw={} in={in_count} out={out_count} first_out_at_in={first_out_at_in:?} steady_lag={} max_lag={max_lag}",
            dec.is_hw_active(), in_count - out_count);
        assert!(out_count > 0);
    }
}
