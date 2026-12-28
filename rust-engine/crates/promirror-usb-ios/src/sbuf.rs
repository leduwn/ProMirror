//! CoreMedia `sbuf` (`CMSampleBuffer`) parser, AVCC-to-Annex-B converter, and
//! `satt` orientation rotation extractor (`FUN_100232f0`, `FUN_10029670`, `FUN_1002a7d0`).

use crate::cm_types::{
    fourcc, read_atom, read_expected_atom, write_atom, CmDict, CmTime, DictValue,
};
use crate::fdsc::FormatDescription;
use crate::{Result, UsbIosError};

/// Verified iOS QuickTime screen rotation values from `satt` index key `1`
/// (`FUN_1002a7d0`: `0` -> 0°, `4` -> 90°, `3` -> 180°, `7` -> 270°).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenRotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl ScreenRotation {
    /// Map the exact integer value from `satt` attachment key `1` (`FUN_1002a7d0`).
    pub fn from_satt_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Deg0),
            4 => Some(Self::Deg90),
            3 => Some(Self::Deg180),
            7 => Some(Self::Deg270),
            _ => None,
        }
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

/// CoreMedia `CMSampleTimingInfo` (72 bytes = three 24-byte `CMTime` structs, `FUN_10023f90`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SampleTimingInfo {
    pub duration: CmTime,
    pub presentation_time_stamp: CmTime,
    pub decode_time_stamp: CmTime,
}

impl SampleTimingInfo {
    pub const WIRE_SIZE: usize = 72;

    pub fn from_le_bytes(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(UsbIosError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        Ok(Self {
            duration: CmTime::from_le_bytes(&buf[0..24])?,
            presentation_time_stamp: CmTime::from_le_bytes(&buf[24..48])?,
            decode_time_stamp: CmTime::from_le_bytes(&buf[48..72])?,
        })
    }
}

/// Zero-copy borrowed view of a CoreMedia `sbuf` (`CMSampleBuffer`) for hot-path streaming.
/// Borrows `sample_data` directly from the USB framer buffer without copying `sdat`.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleBufferRef<'a> {
    pub output_presentation_ts: CmTime,
    pub format_desc: Option<FormatDescription>,
    pub sample_data: &'a [u8],
    pub rotation: Option<ScreenRotation>,
}

impl<'a> SampleBufferRef<'a> {
    /// Zero-copy decode of an `sbuf` (`0x73627566`) atom (`FUN_100232f0`).
    pub fn decode(buf: &'a [u8]) -> Result<(Self, &'a [u8])> {
        let (mut payload, rest) = read_expected_atom(buf, fourcc::SBUF)?;

        let mut opts = CmTime::default();
        let mut format_desc = None;
        let mut sample_data: &'a [u8] = &[];
        let mut rotation = None;

        while !payload.is_empty() {
            let atom_start = payload;
            let (magic, atom_payload, next_payload) = read_atom(payload)?;
            let atom_full = &atom_start[..8 + atom_payload.len()];
            payload = next_payload;

            match magic {
                fourcc::OPTS => {
                    opts = CmTime::from_le_bytes(atom_payload)?;
                }
                fourcc::FDSC => {
                    let (fd, _) = FormatDescription::decode(atom_full)?;
                    format_desc = Some(fd);
                }
                fourcc::SDAT => {
                    sample_data = atom_payload;
                }
                fourcc::SATT => {
                    if let Ok((dict, _)) = CmDict::decode_with_magic(atom_full, fourcc::SATT) {
                        rotation = extract_rotation_from_satt(&dict);
                    }
                }
                _ => {}
            }
        }

        Ok((
            Self {
                output_presentation_ts: opts,
                format_desc,
                sample_data,
                rotation,
            },
            rest,
        ))
    }

    /// Single-allocation AVCC -> Annex-B conversion (prepending SPS/PPS on IDR frames in the
    /// same `Vec` allocation — zero intermediate buffer copies!).
    pub fn video_to_annex_b(&self, cached_params_annex_b: Option<&[u8]>) -> Result<(Vec<u8>, bool)> {
        let inline_params = match &self.format_desc {
            Some(FormatDescription::Video(v)) => Some(v.to_annex_b_params()),
            _ => None,
        };
        let params_slice = inline_params.as_deref().or(cached_params_annex_b);
        avcc_to_annex_b_single_alloc(self.sample_data, params_slice)
    }
}

fn extract_rotation_from_satt(dict: &CmDict) -> Option<ScreenRotation> {
    let rot_val = dict
        .entries
        .get(1)
        .and_then(|(_, v)| match v {
            DictValue::Number(n) => n.as_i64(),
            _ => None,
        })
        .or_else(|| {
            dict.get_idx(1).and_then(|v| match v {
                DictValue::Number(n) => n.as_i64(),
                _ => None,
            })
        });
    rot_val.and_then(ScreenRotation::from_satt_code)
}

/// Convert 4-byte BE AVCC NALUs into a single Annex-B `Vec<u8>`, prepending `sps_pps_annex_b`
/// inside the exact same allocation when an IDR slice (NAL type 5) is present.
pub fn avcc_to_annex_b_single_alloc(
    avcc: &[u8],
    sps_pps_annex_b: Option<&[u8]>,
) -> Result<(Vec<u8>, bool)> {
    // Fast header-only pass to validate lengths & detect IDR without allocating.
    let mut is_idr = false;
    let mut off = 0usize;
    let mut out_len = 0usize;
    while off < avcc.len() {
        if off + 4 > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + 4,
                actual: avcc.len(),
            });
        }
        let nalu_len =
            u32::from_be_bytes([avcc[off], avcc[off + 1], avcc[off + 2], avcc[off + 3]]) as usize;
        off += 4;
        if nalu_len == 0 {
            continue;
        }
        if off + nalu_len > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + nalu_len,
                actual: avcc.len(),
            });
        }
        if (avcc[off] & 0x1F) == 5 {
            is_idr = true;
        }
        out_len += 4 + nalu_len;
        off += nalu_len;
    }

    let prefix = if is_idr {
        sps_pps_annex_b.unwrap_or(&[])
    } else {
        &[]
    };
    let mut out = Vec::with_capacity(prefix.len() + out_len);
    if !prefix.is_empty() {
        out.extend_from_slice(prefix);
    }

    off = 0;
    while off < avcc.len() {
        let nalu_len =
            u32::from_be_bytes([avcc[off], avcc[off + 1], avcc[off + 2], avcc[off + 3]]) as usize;
        off += 4;
        if nalu_len == 0 {
            continue;
        }
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(&avcc[off..off + nalu_len]);
        off += nalu_len;
    }

    Ok((out, is_idr))
}

/// Parsed CoreMedia `sbuf` (`CMSampleBuffer`) (`FUN_100232f0`).
#[derive(Debug, Clone, PartialEq)]
pub struct SampleBuffer {
    pub output_presentation_ts: CmTime,
    pub num_samples: u32,
    pub format_desc: Option<FormatDescription>,
    pub sample_data: Vec<u8>,
    pub sample_sizes: Vec<u32>,
    pub sample_timings: Vec<SampleTimingInfo>,
    pub attachments: Option<CmDict>,
    pub rotation: Option<ScreenRotation>,
}

impl SampleBuffer {
    /// Decode an `sbuf` (`0x73627566`) atom (`FUN_100232f0`, lines 27963–28120).
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8])> {
        let (mut payload, rest) = read_expected_atom(buf, fourcc::SBUF)?;

        let mut opts = CmTime::default();
        let mut num_samples = 0u32;
        let mut format_desc = None;
        let mut sample_data = Vec::new();
        let mut sample_sizes = Vec::new();
        let mut sample_timings = Vec::new();
        let mut attachments = None;
        let mut rotation = None;

        while !payload.is_empty() {
            let atom_start = payload;
            let (magic, atom_payload, next_payload) = read_atom(payload)?;
            let atom_full = &atom_start[..8 + atom_payload.len()];
            payload = next_payload;

            match magic {
                fourcc::OPTS => {
                    opts = CmTime::from_le_bytes(atom_payload)?;
                }
                fourcc::NSMP => {
                    if atom_payload.len() < 4 {
                        return Err(UsbIosError::Truncated {
                            expected: 4,
                            actual: atom_payload.len(),
                        });
                    }
                    num_samples = u32::from_le_bytes(atom_payload[0..4].try_into().unwrap());
                }
                fourcc::FDSC => {
                    let (fd, _) = FormatDescription::decode(atom_full)?;
                    format_desc = Some(fd);
                }
                fourcc::SDAT => {
                    sample_data = atom_payload.to_vec();
                }
                fourcc::SSIZ => {
                    for chunk in atom_payload.chunks_exact(4) {
                        sample_sizes.push(u32::from_le_bytes(chunk.try_into().unwrap()));
                    }
                }
                fourcc::STIA => {
                    for chunk in atom_payload.chunks_exact(SampleTimingInfo::WIRE_SIZE) {
                        sample_timings.push(SampleTimingInfo::from_le_bytes(chunk)?);
                    }
                }
                fourcc::SATT => {
                    // `satt` IS itself the dictionary container (FUN_100232f0 line 28044:
                    // `FUN_10024b30(atom_full, len, 0x73617474)`), containing `keyv` entries directly.
                    if let Ok((dict, _)) = CmDict::decode_with_magic(atom_full, fourcc::SATT) {
                        rotation = extract_rotation_from_satt(&dict);
                        attachments = Some(dict);
                    }
                }
                fourcc::SARY | fourcc::FREE => {
                    // Sample attachments array / alignment padding — safe to ignore.
                }
                _ => {
                    // Unknown future CoreMedia sub-atom — skip gracefully by declared length.
                }
            }
        }

        Ok((
            Self {
                output_presentation_ts: opts,
                num_samples,
                format_desc,
                sample_data,
                sample_sizes,
                sample_timings,
                attachments,
                rotation,
            },
            rest,
        ))
    }

    /// Convert AVCC (`[len: u32 BE][NALU]`) video `sample_data` into an H.264 Annex-B
    /// (`00 00 00 01`) byte stream (`FUN_10029670`), optionally prepending cached or inline
    /// SPS/PPS parameter sets when the frame contains an IDR slice (NAL type 5) or carries
    /// a new `fdsc`.
    ///
    /// Returns `(annex_b_bytes, is_keyframe)`.
    pub fn video_to_annex_b(&self, cached_params_annex_b: Option<&[u8]>) -> Result<(Vec<u8>, bool)> {
        let mut nalus = avcc_to_annex_b(&self.sample_data)?;
        let is_idr = contains_h264_idr(&nalus);

        let inline_params = match &self.format_desc {
            Some(FormatDescription::Video(v)) => Some(v.to_annex_b_params()),
            _ => None,
        };
        let params_slice = inline_params.as_deref().or(cached_params_annex_b);

        if is_idr {
            if let Some(params) = params_slice {
                if !params.is_empty() {
                    let mut combined = Vec::with_capacity(params.len() + nalus.len());
                    combined.extend_from_slice(params);
                    combined.append(&mut nalus);
                    return Ok((combined, true));
                }
            }
        }

        Ok((nalus, is_idr))
    }

    /// Encode an `sbuf` atom (primarily for unit/integration testing).
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        write_atom(&mut body, fourcc::OPTS, &self.output_presentation_ts.to_le_bytes());
        write_atom(&mut body, fourcc::NSMP, &self.num_samples.to_le_bytes());
        if let Some(fd) = &self.format_desc {
            fd.encode(&mut body);
        }
        if !self.sample_data.is_empty() {
            write_atom(&mut body, fourcc::SDAT, &self.sample_data);
        }
        if let Some(att) = &self.attachments {
            att.encode_with_magic(fourcc::SATT, &mut body);
        }
        write_atom(out, fourcc::SBUF, &body);
    }
}

/// Convert 4-byte **big-endian** length-prefixed AVCC H.264 NAL units into Annex-B
/// (`00 00 00 01`) start codes (`FUN_10029670`, line 32312).
pub fn avcc_to_annex_b(avcc: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(avcc.len());
    let mut off = 0usize;
    while off < avcc.len() {
        if off + 4 > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + 4,
                actual: avcc.len(),
            });
        }
        let nalu_len = u32::from_be_bytes([avcc[off], avcc[off + 1], avcc[off + 2], avcc[off + 3]])
            as usize;
        off += 4;
        if nalu_len == 0 {
            continue;
        }
        if off + nalu_len > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + nalu_len,
                actual: avcc.len(),
            });
        }
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(&avcc[off..off + nalu_len]);
        off += nalu_len;
    }
    Ok(out)
}

/// Check if an Annex-B H.264 stream contains an IDR picture slice (NAL unit type 5).
pub fn contains_h264_idr(annex_b: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < annex_b.len() {
        if annex_b[i] == 0x00
            && annex_b[i + 1] == 0x00
            && annex_b[i + 2] == 0x00
            && annex_b[i + 3] == 0x01
        {
            let nal_type = annex_b[i + 4] & 0x1F;
            if nal_type == 5 {
                return true;
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cm_types::CmNumber;
    use crate::fdsc::{build_avcc_record, VideoFormatDescription};

    #[test]
    fn avcc_4byte_be_converts_to_annex_b_and_detects_idr() {
        let mut avcc = Vec::new();
        let sei = [0x06u8, 0x05, 0x01, 0xAA];
        let idr = [0x65u8, 0x88, 0x84, 0x21, 0xA0];
        avcc.extend_from_slice(&(sei.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&sei);
        avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&idr);

        let annex_b = avcc_to_annex_b(&avcc).unwrap();
        assert_eq!(&annex_b[0..4], &[0, 0, 0, 1]);
        assert_eq!(&annex_b[4..8], &sei);
        assert_eq!(&annex_b[8..12], &[0, 0, 0, 1]);
        assert_eq!(&annex_b[12..17], &idr);
        assert!(contains_h264_idr(&annex_b));
    }

    #[test]
    fn sbuf_roundtrip_extracts_rotation_and_prepends_sps_pps_on_idr() {
        let sps = vec![0x67, 0x64, 0x00, 0x2A];
        let pps = vec![0x68, 0xEB, 0xE3, 0xCB];
        let avcc_cfg = build_avcc_record(&sps, &pps);

        let mut sdat = Vec::new();
        let idr = [0x65u8, 0x88, 0x80];
        sdat.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        sdat.extend_from_slice(&idr);

        let mut satt = CmDict::new();
        satt.push_idx(0x0010, DictValue::Number(CmNumber::I32(1)));
        satt.push_idx(0x0011, DictValue::Number(CmNumber::I32(4))); // entry[1] = 4 -> 90 deg

        let sbuf = SampleBuffer {
            output_presentation_ts: CmTime::valid_nanos(500_000_000),
            num_samples: 1,
            format_desc: Some(FormatDescription::Video(VideoFormatDescription {
                width: 1170,
                height: 2532,
                codec: fourcc::AVC1,
                sps_list: vec![sps.clone()],
                pps_list: vec![pps.clone()],
                avcc_raw: avcc_cfg,
                nal_length_size: 4,
            })),
            sample_data: sdat,
            sample_sizes: Vec::new(),
            sample_timings: Vec::new(),
            attachments: Some(satt),
            rotation: Some(ScreenRotation::Deg90),
        };

        let mut encoded = Vec::new();
        sbuf.encode(&mut encoded);
        let (decoded, rest) = SampleBuffer::decode(&encoded).unwrap();
        assert!(rest.is_empty());
        assert_eq!(decoded.rotation, Some(ScreenRotation::Deg90));
        assert_eq!(decoded.output_presentation_ts.to_micros(), 500_000);

        let (annex_b, is_idr) = decoded.video_to_annex_b(None).unwrap();
        assert!(is_idr);
        // Must start with 00 00 00 01 + SPS + 00 00 00 01 + PPS + 00 00 00 01 + IDR
        assert_eq!(&annex_b[0..4], &[0, 0, 0, 1]);
        assert_eq!(&annex_b[4..8], &sps[..]);
        assert_eq!(&annex_b[8..12], &[0, 0, 0, 1]);
        assert_eq!(&annex_b[12..16], &pps[..]);
        assert_eq!(&annex_b[16..20], &[0, 0, 0, 1]);
        assert_eq!(&annex_b[20..23], &idr);
    }

    #[test]
    fn rotation_mapping_matches_fun_1002a7d0() {
        assert_eq!(ScreenRotation::from_satt_code(0), Some(ScreenRotation::Deg0));
        assert_eq!(ScreenRotation::from_satt_code(4), Some(ScreenRotation::Deg90));
        assert_eq!(ScreenRotation::from_satt_code(3), Some(ScreenRotation::Deg180));
        assert_eq!(ScreenRotation::from_satt_code(7), Some(ScreenRotation::Deg270));
        assert_eq!(ScreenRotation::from_satt_code(99), None);
    }
}
