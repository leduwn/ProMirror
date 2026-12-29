use promirror_ipc::vcam_shm::{VCAM_FMT_NV12, VCAM_FMT_YUY2, VCAM_MAX_SLOT_BYTES};
use windows::core::{GUID, Result};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MFCreateMediaType, MFMediaType_Video, MFNominalRange_0_255,
    MFVideoFormat_NV12, MFVideoFormat_YUY2, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
    MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FIXED_SIZE_SAMPLES, MF_MT_FRAME_RATE,
    MF_MT_FRAME_RATE_RANGE_MAX, MF_MT_FRAME_RATE_RANGE_MIN, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SAMPLE_SIZE, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
};

/// 4 Unique COM CLSIDs for Multi-Device ProMirror Virtual Camera Sources (Camera 1..4):
/// Slot 0 keeps `{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B70}` / `"ProMirror Video"` for 100% backward compatibility.
pub const VCAM_SLOT_COUNT: usize = 4;

pub const CLSID_PROMIRROR_VCAM: GUID = GUID::from_u128(0x7A9E4B2C_6F1D_4E8A_9C3B_5D2F8E1A4B70);
pub const CLSID_PROMIRROR_VCAM_STR: &str = "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B70}";

pub const CLSID_PROMIRROR_VCAMS: [GUID; VCAM_SLOT_COUNT] = [
    GUID::from_u128(0x7A9E4B2C_6F1D_4E8A_9C3B_5D2F8E1A4B70),
    GUID::from_u128(0x7A9E4B2C_6F1D_4E8A_9C3B_5D2F8E1A4B71),
    GUID::from_u128(0x7A9E4B2C_6F1D_4E8A_9C3B_5D2F8E1A4B72),
    GUID::from_u128(0x7A9E4B2C_6F1D_4E8A_9C3B_5D2F8E1A4B73),
];

pub const CLSID_PROMIRROR_VCAM_STRS: [&str; VCAM_SLOT_COUNT] = [
    "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B70}",
    "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B71}",
    "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B72}",
    "{7A9E4B2C-6F1D-4E8A-9C3B-5D2F8E1A4B73}",
];

pub const VCAM_FRIENDLY_NAME: &str = "ProMirror Video";

pub const VCAM_FRIENDLY_NAMES: [&str; VCAM_SLOT_COUNT] = [
    "ProMirror Video",
    "ProMirror Video 2",
    "ProMirror Video 3",
    "ProMirror Video 4",
];

pub fn clsid_to_slot(clsid: &GUID) -> Option<usize> {
    CLSID_PROMIRROR_VCAMS.iter().position(|g| g == clsid)
}

/// `PINNAME_VIDEO_CAPTURE` = `{FB6C4281-0353-11D1-905F-0000C0CC16BA}`
pub const PINNAME_VIDEO_CAPTURE: GUID = GUID::from_u128(0xFB6C4281_0353_11D1_905F_0000C0CC16BA);

/// `KSCATEGORY_VIDEO_CAMERA` = `{E5323777-F976-4F5B-9B55-B94699C46E44}`
pub const KSCATEGORY_VIDEO_CAMERA: GUID = GUID::from_u128(0xE5323777_F976_4F5B_9B55_B94699C46E44);

/// `MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES` = `{17145FD1-1B2B-423C-8001-2B6833ED3588}`
pub const MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES: GUID =
    GUID::from_u128(0x17145FD1_1B2B_423C_8001_2B6833ED3588);

/// `MFFrameSourceTypes_Color = 0x0001`
pub const MF_FRAME_SOURCE_TYPES_COLOR: u32 = 1;

#[derive(Debug, Clone, Copy)]
pub struct VideoModeSpec {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub format: u32, // VCAM_FMT_NV12 or VCAM_FMT_YUY2
}

impl VideoModeSpec {
    pub fn sample_size(&self) -> u32 {
        if self.format == VCAM_FMT_NV12 {
            self.width * self.height * 3 / 2
        } else {
            self.width * self.height * 2
        }
    }

    pub fn stride(&self) -> u32 {
        if self.format == VCAM_FMT_NV12 {
            self.width
        } else {
            self.width * 2
        }
    }

    pub fn frame_duration_100ns(&self) -> i64 {
        let num = self.fps_num.max(1) as i64;
        let den = self.fps_den.max(1) as i64;
        (10_000_000i64 * den) / num
    }
}

/// Curated modes exposed to OBS Studio, TikTok LIVE Studio, and Windows Camera.
/// Ordered with sharp 1080p60 NV12 default first, followed by 120fps, 90fps,
/// 1728x1080 (game aspect), 1080x1920 (portrait TikTok), and 720p lightweight fallback.
pub const SUPPORTED_MODES: &[VideoModeSpec] = &[
    // 1920x1080 Landscape (standard 60/30/120/90)
    VideoModeSpec { width: 1920, height: 1080, fps_num: 60, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 60, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 30, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 30, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 120, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 120, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 90, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1920, height: 1080, fps_num: 90, fps_den: 1, format: VCAM_FMT_YUY2 },
    // 1728x1080 Landscape (gaming 16:10 / iPhone horizontal crop)
    VideoModeSpec { width: 1728, height: 1080, fps_num: 120, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1728, height: 1080, fps_num: 120, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1728, height: 1080, fps_num: 60, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1728, height: 1080, fps_num: 60, fps_den: 1, format: VCAM_FMT_YUY2 },
    // 1080x1920 Portrait (crisp 1:1 TikTok LIVE vertical)
    VideoModeSpec { width: 1080, height: 1920, fps_num: 60, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1080, height: 1920, fps_num: 60, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1080, height: 1920, fps_num: 30, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1080, height: 1920, fps_num: 120, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1080, height: 1920, fps_num: 120, fps_den: 1, format: VCAM_FMT_YUY2 },
    // 1280x720 Lightweight fallback for low-end laptops
    VideoModeSpec { width: 1280, height: 720, fps_num: 60, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1280, height: 720, fps_num: 60, fps_den: 1, format: VCAM_FMT_YUY2 },
    VideoModeSpec { width: 1280, height: 720, fps_num: 30, fps_den: 1, format: VCAM_FMT_NV12 },
    VideoModeSpec { width: 1280, height: 720, fps_num: 120, fps_den: 1, format: VCAM_FMT_NV12 },
];

/// Normalizes any iPhone or iPad resolution to 4px-aligned width / 2px-aligned height
/// fitting inside `VCAM_MAX_SLOT_BYTES` (8 MiB YUY2) while preserving its EXACT aspect ratio
/// (zero black bars, clean NV12/YUY2 stride on OBS & TikTok LIVE Studio!).
pub fn fit_native_size_for_vcam(w: u32, h: u32) -> Option<(u32, u32)> {
    if w < 64 || h < 64 {
        return None;
    }
    let mut fw = (w & !3).max(64);
    let mut fh = (h & !1).max(64);
    // Ensure both YUY2 (w*h*2) and NV12 fit comfortably inside VCAM_MAX_SLOT_BYTES (8 MiB).
    let max_pixels = (VCAM_MAX_SLOT_BYTES / 2) as f64;
    let pixels = (fw as f64) * (fh as f64);
    if pixels > max_pixels || fw > 2560 || fh > 2560 {
        let scale_pix = (max_pixels / pixels).sqrt();
        let scale_dim = 2560.0 / (fw.max(fh) as f64);
        let scale = scale_pix.min(scale_dim);
        fw = (((fw as f64) * scale) as u32 & !3).max(64);
        fh = (((fh as f64) * scale) as u32 & !1).max(64);
    }
    Some((fw, fh))
}

/// Builds a scaled native-aspect resolution whose longer edge equals `target_long_edge`
/// (4px-aligned width / 2px-aligned height for NV12/YUY2), preserving the EXACT device aspect ratio!
fn scaled_native_aspect(w: u32, h: u32, target_long_edge: u32) -> Option<(u32, u32)> {
    let long = w.max(h);
    if long <= target_long_edge + 32 {
        return None;
    }
    let scale = (target_long_edge as f64) / (long as f64);
    let sw = (((w as f64) * scale).round() as u32 & !3).max(64);
    let sh = (((h as f64) * scale).round() as u32 & !1).max(64);
    if sw >= 64 && sh >= 64 {
        Some((sw, sh))
    } else {
        None
    }
}

/// Builds the Virtual Camera media-type list.
/// When the mirrored phone's native resolution `(nw, nh)` is known, we expose ONLY exact
/// native-aspect-ratio modes (Native 100%, ~1080p native-aspect, ~720p native-aspect)
/// and intentionally DO NOT mix in forced 16:9 `1920x1080` / `1280x720` modes!
/// This prevents TikTok LIVE Studio & OBS auto-pickers from selecting 16:9 and adding black bars.
pub fn build_modes_for_native(native: Option<(u32, u32)>) -> Vec<VideoModeSpec> {
    let mut modes = Vec::with_capacity(24);
    let push_unique = |list: &mut Vec<VideoModeSpec>, m: VideoModeSpec| {
        if !list.iter().any(|x| {
            x.width == m.width
                && x.height == m.height
                && x.fps_num == m.fps_num
                && x.fps_den == m.fps_den
                && x.format == m.format
        }) {
            list.push(m);
        }
    };

    if let Some((w, h)) = native.and_then(|(nw, nh)| fit_native_size_for_vcam(nw, nh)) {
        // Tier 1: Exact 1:1 native resolution (e.g. 2560x1184 or 1184x2560)
        for &(fps, fmt) in &[
            (60, VCAM_FMT_NV12),
            (60, VCAM_FMT_YUY2),
            (30, VCAM_FMT_NV12),
            (30, VCAM_FMT_YUY2),
            (120, VCAM_FMT_NV12),
            (120, VCAM_FMT_YUY2),
        ] {
            push_unique(&mut modes, VideoModeSpec { width: w, height: h, fps_num: fps, fps_den: 1, format: fmt });
        }

        // Tier 2: ~1920-long-edge exact native aspect (e.g. 1920x888 for 19.5:9 iPhone — zero black bars!)
        if let Some((w2, h2)) = scaled_native_aspect(w, h, 1920) {
            for &(fps, fmt) in &[
                (60, VCAM_FMT_NV12),
                (60, VCAM_FMT_YUY2),
                (30, VCAM_FMT_NV12),
                (30, VCAM_FMT_YUY2),
                (120, VCAM_FMT_NV12),
            ] {
                push_unique(&mut modes, VideoModeSpec { width: w2, height: h2, fps_num: fps, fps_den: 1, format: fmt });
            }
        }

        // Tier 3: ~1280-long-edge exact native aspect (e.g. 1280x592 — TikTok LIVE Studio default 720p tier, zero black bars!)
        if let Some((w3, h3)) = scaled_native_aspect(w, h, 1280) {
            for &(fps, fmt) in &[
                (60, VCAM_FMT_NV12),
                (60, VCAM_FMT_YUY2),
                (30, VCAM_FMT_NV12),
                (30, VCAM_FMT_YUY2),
            ] {
                push_unique(&mut modes, VideoModeSpec { width: w3, height: h3, fps_num: fps, fps_den: 1, format: fmt });
            }
        }

        return modes;
    }

    // Fallback before any iOS device has ever connected to this camera slot
    for &m in SUPPORTED_MODES {
        push_unique(&mut modes, m);
    }
    modes
}

#[inline]
pub fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

#[inline]
pub fn unpack_u32_pair(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

pub unsafe fn build_media_type(spec: VideoModeSpec) -> Result<IMFMediaType> {
    let mt = MFCreateMediaType()?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    let subtype = if spec.format == VCAM_FMT_NV12 {
        MFVideoFormat_NV12
    } else {
        MFVideoFormat_YUY2
    };
    mt.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(spec.width, spec.height))?;
    let fps_packed = pack_u32_pair(spec.fps_num, spec.fps_den);
    mt.SetUINT64(&MF_MT_FRAME_RATE, fps_packed)?;
    mt.SetUINT64(&MF_MT_FRAME_RATE_RANGE_MIN, pack_u32_pair(30, 1))?;
    mt.SetUINT64(&MF_MT_FRAME_RATE_RANGE_MAX, fps_packed)?;
    mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
    mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    mt.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
    mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, spec.stride())?;
    let sample_size = spec.sample_size();
    mt.SetUINT32(&MF_MT_SAMPLE_SIZE, sample_size)?;
    let bitrate = (sample_size as u64)
        .saturating_mul(8)
        .saturating_mul(spec.fps_num as u64)
        / (spec.fps_den.max(1) as u64);
    mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate.min(u32::MAX as u64) as u32)?;

    // Explicit BT.709 colorimetry so TikTok LIVE Studio & OBS display vibrant true colors.
    mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
    mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
    mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
    Ok(mt)
}

pub unsafe fn parse_media_type(mt: &IMFMediaType) -> VideoModeSpec {
    let subtype = mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or(MFVideoFormat_NV12);
    let format = if subtype == MFVideoFormat_YUY2 {
        VCAM_FMT_YUY2
    } else {
        VCAM_FMT_NV12
    };
    let (w, h) = mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .map(unpack_u32_pair)
        .unwrap_or((1920, 1080));
    let (fps_num, fps_den) = mt
        .GetUINT64(&MF_MT_FRAME_RATE)
        .map(unpack_u32_pair)
        .unwrap_or((60, 1));
    VideoModeSpec {
        width: w.max(64) & !1,
        height: h.max(64) & !1,
        fps_num: fps_num.max(1),
        fps_den: fps_den.max(1),
        format,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_modes_exclude_forced_16_9_and_preserve_exact_aspect() {
        let modes = build_modes_for_native(Some((2560, 1184)));
        assert!(!modes.is_empty());
        assert_eq!((modes[0].width, modes[0].height), (2560, 1184));
        let expected_ar = 2560.0f64 / 1184.0;
        for m in &modes {
            // Never leak forced 16:9 1920x1080 or 1280x720 when phone aspect is 19.5:9!
            assert_ne!((m.width, m.height), (1920, 1080));
            assert_ne!((m.width, m.height), (1280, 720));
            let ar = (m.width as f64) / (m.height as f64);
            assert!(
                ((ar / expected_ar) - 1.0).abs() < 0.01,
                "mode {}x{} broke native aspect ratio (got {:.4}, expected {:.4})",
                m.width,
                m.height,
                ar,
                expected_ar
            );
        }
    }
}
