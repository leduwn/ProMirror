//! CoreMedia `fdsc` (`CMFormatDescription`) parser & encoder for video (`vide`)
//! and audio (`soun`) tracks (`FUN_10020d00`, `FUN_10021140`, `FUN_10021390`, `FUN_10020e50`).

use crate::cm_types::{
    fourcc, read_expected_atom, write_atom, AudioStreamBasicDescription, CmDict, DictValue,
};
use crate::{Result, UsbIosError};

/// SampleDescriptionExtensionAtoms index key (`0x31`) and `avcC` index key (`0x69`),
/// verified from `FUN_10020e50` (lines 26586–26592).
pub const EXTN_KEY_SAMPLE_DESC_ATOMS: u16 = 0x0031;
pub const EXTN_KEY_AVCC: u16 = 0x0069;

/// Parsed CoreMedia `fdsc` FormatDescription.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatDescription {
    Video(VideoFormatDescription),
    Audio(AudioFormatDescription),
}

/// Video format description (`mdia == 'vide'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFormatDescription {
    pub width: u32,
    pub height: u32,
    pub codec: u32,
    pub sps_list: Vec<Vec<u8>>,
    pub pps_list: Vec<Vec<u8>>,
    pub avcc_raw: Vec<u8>,
    pub nal_length_size: u8,
}

impl VideoFormatDescription {
    /// Build Annex-B (`00 00 00 01`) parameter sets byte stream (all SPS followed by all PPS)
    /// suitable for prepending before an IDR frame fed to D3D11VA / Media Foundation / FFmpeg.
    pub fn to_annex_b_params(&self) -> Vec<u8> {
        let cap: usize = self
            .sps_list
            .iter()
            .chain(self.pps_list.iter())
            .map(|n| 4 + n.len())
            .sum();
        let mut out = Vec::with_capacity(cap);
        for sps in &self.sps_list {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(sps);
        }
        for pps in &self.pps_list {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(pps);
        }
        out
    }
}

/// Audio format description (`mdia == 'soun'`).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFormatDescription {
    pub asbd: AudioStreamBasicDescription,
}

impl FormatDescription {
    /// Decode an `fdsc` (`0x66647363`) atom (`FUN_10020d00`).
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8])> {
        let (payload, rest) = read_expected_atom(buf, fourcc::FDSC)?;
        let (mdia_bytes, after_mdia) = read_expected_atom(payload, fourcc::MDIA)?;
        if mdia_bytes.len() != 4 {
            return Err(UsbIosError::InvalidLength {
                len: (mdia_bytes.len() + 8) as u32,
                reason: "mdia atom must be 12 bytes",
            });
        }
        let media_type = u32::from_le_bytes(mdia_bytes[0..4].try_into().unwrap());
        match media_type {
            fourcc::SOUN => {
                let (asbd_bytes, _) = read_expected_atom(after_mdia, fourcc::ASBD)?;
                let asbd = AudioStreamBasicDescription::from_le_bytes(asbd_bytes)?;
                Ok((Self::Audio(AudioFormatDescription { asbd }), rest))
            }
            fourcc::VIDE => {
                let (vdim_bytes, after_vdim) = read_expected_atom(after_mdia, fourcc::VDIM)?;
                if vdim_bytes.len() != 8 {
                    return Err(UsbIosError::InvalidLength {
                        len: (vdim_bytes.len() + 8) as u32,
                        reason: "vdim atom must be 16 bytes",
                    });
                }
                let width = u32::from_le_bytes(vdim_bytes[0..4].try_into().unwrap());
                let height = u32::from_le_bytes(vdim_bytes[4..8].try_into().unwrap());

                let (codc_bytes, after_codc) = read_expected_atom(after_vdim, fourcc::CODC)?;
                if codc_bytes.len() != 4 {
                    return Err(UsbIosError::InvalidLength {
                        len: (codc_bytes.len() + 8) as u32,
                        reason: "codc atom must be 12 bytes",
                    });
                }
                let codec = u32::from_le_bytes(codc_bytes[0..4].try_into().unwrap());

                let (extn, _) = CmDict::decode_with_magic(after_codc, fourcc::EXTN)?;
                let avcc_raw = extract_avcc_from_extn(&extn)?;
                let (sps_list, pps_list, nal_length_size) = parse_avcc_record(&avcc_raw)?;

                Ok((
                    Self::Video(VideoFormatDescription {
                        width,
                        height,
                        codec,
                        sps_list,
                        pps_list,
                        avcc_raw,
                        nal_length_size,
                    }),
                    rest,
                ))
            }
            other => Err(UsbIosError::MalformedData(format!(
                "unsupported fdsc media type 0x{other:08X}"
            ))),
        }
    }

    /// Encode back into an `fdsc` (`0x66647363`) atom (useful for tests & round-trips).
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        match self {
            Self::Audio(audio) => {
                write_atom(&mut body, fourcc::MDIA, &fourcc::SOUN.to_le_bytes());
                write_atom(&mut body, fourcc::ASBD, &audio.asbd.to_le_bytes());
            }
            Self::Video(video) => {
                write_atom(&mut body, fourcc::MDIA, &fourcc::VIDE.to_le_bytes());
                let mut vdim = [0u8; 8];
                vdim[0..4].copy_from_slice(&video.width.to_le_bytes());
                vdim[4..8].copy_from_slice(&video.height.to_le_bytes());
                write_atom(&mut body, fourcc::VDIM, &vdim);
                write_atom(&mut body, fourcc::CODC, &video.codec.to_le_bytes());

                let mut inner = CmDict::new();
                inner.push_idx(EXTN_KEY_AVCC, DictValue::Data(video.avcc_raw.clone()));
                let mut extn = CmDict::new();
                extn.push_idx(EXTN_KEY_SAMPLE_DESC_ATOMS, DictValue::Dict(inner));
                extn.encode_with_magic(fourcc::EXTN, &mut body);
            }
        }
        write_atom(out, fourcc::FDSC, &body);
    }
}

fn extract_avcc_from_extn(extn: &CmDict) -> Result<Vec<u8>> {
    let atoms_dict = match extn.get_idx(EXTN_KEY_SAMPLE_DESC_ATOMS) {
        Some(DictValue::Dict(d)) => d,
        _ => {
            return Err(UsbIosError::MalformedData(
                "fdsc extn missing index 0x31 SampleDescriptionExtensionAtoms dict".into(),
            ));
        }
    };
    match atoms_dict.get_idx(EXTN_KEY_AVCC) {
        Some(DictValue::Data(bytes)) => Ok(bytes.clone()),
        _ => Err(UsbIosError::MalformedData(
            "fdsc extn[0x31] missing index 0x69 avcC data".into(),
        )),
    }
}

/// Parse ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`).
///
/// Matches `FUN_10020e50` (SPS at offset 6..8 length BE, data at 8; PPS after SPS)
/// and safely handles full 16-bit BE lengths and multiple SPS/PPS entries.
pub fn parse_avcc_record(avcc: &[u8]) -> Result<(Vec<Vec<u8>>, Vec<Vec<u8>>, u8)> {
    if avcc.len() < 7 {
        return Err(UsbIosError::Truncated {
            expected: 7,
            actual: avcc.len(),
        });
    }
    let nal_length_size = (avcc[4] & 0x03) + 1;
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut off = 6usize;

    let mut sps_list = Vec::with_capacity(num_sps);
    for _ in 0..num_sps {
        if off + 2 > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + 2,
                actual: avcc.len(),
            });
        }
        let sps_len = u16::from_be_bytes([avcc[off], avcc[off + 1]]) as usize;
        off += 2;
        if off + sps_len > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + sps_len,
                actual: avcc.len(),
            });
        }
        sps_list.push(avcc[off..off + sps_len].to_vec());
        off += sps_len;
    }

    if off >= avcc.len() {
        return Err(UsbIosError::Truncated {
            expected: off + 1,
            actual: avcc.len(),
        });
    }
    let num_pps = avcc[off] as usize;
    off += 1;

    let mut pps_list = Vec::with_capacity(num_pps);
    for _ in 0..num_pps {
        if off + 2 > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + 2,
                actual: avcc.len(),
            });
        }
        let pps_len = u16::from_be_bytes([avcc[off], avcc[off + 1]]) as usize;
        off += 2;
        if off + pps_len > avcc.len() {
            return Err(UsbIosError::Truncated {
                expected: off + pps_len,
                actual: avcc.len(),
            });
        }
        pps_list.push(avcc[off..off + pps_len].to_vec());
        off += pps_len;
    }

    Ok((sps_list, pps_list, nal_length_size))
}

/// Build a valid `AVCDecoderConfigurationRecord` from a single SPS and PPS (for tests).
pub fn build_avcc_record(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let profile = sps.get(1).copied().unwrap_or(0x64);
    let compat = sps.get(2).copied().unwrap_or(0x00);
    let level = sps.get(3).copied().unwrap_or(0x2A);

    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    out.push(0x01); // configurationVersion
    out.push(profile);
    out.push(compat);
    out.push(level);
    out.push(0xFF); // 4-byte NAL lengths (0x03 | 0xFC)
    out.push(0xE1); // 1 SPS (0x01 | 0xE0)
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(0x01); // 1 PPS
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_fdsc_roundtrip_extracts_sps_pps_and_dimensions() {
        let sps = vec![0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9, 0x40];
        let pps = vec![0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0];
        let avcc = build_avcc_record(&sps, &pps);

        let fd = FormatDescription::Video(VideoFormatDescription {
            width: 1170,
            height: 2532,
            codec: fourcc::AVC1,
            sps_list: vec![sps.clone()],
            pps_list: vec![pps.clone()],
            avcc_raw: avcc,
            nal_length_size: 4,
        });

        let mut raw = Vec::new();
        fd.encode(&mut raw);
        let (parsed, rest) = FormatDescription::decode(&raw).unwrap();
        assert!(rest.is_empty());
        assert_eq!(parsed, fd);

        if let FormatDescription::Video(v) = parsed {
            let annex_b = v.to_annex_b_params();
            assert_eq!(&annex_b[0..4], &[0, 0, 0, 1]);
            assert_eq!(&annex_b[4..4 + sps.len()], &sps[..]);
            let pps_off = 4 + sps.len();
            assert_eq!(&annex_b[pps_off..pps_off + 4], &[0, 0, 0, 1]);
            assert_eq!(&annex_b[pps_off + 4..], &pps[..]);
        }
    }

    #[test]
    fn audio_fdsc_roundtrip() {
        let fd = FormatDescription::Audio(AudioFormatDescription {
            asbd: AudioStreamBasicDescription::default_lpcm_48k(),
        });
        let mut raw = Vec::new();
        fd.encode(&mut raw);
        let (parsed, rest) = FormatDescription::decode(&raw).unwrap();
        assert!(rest.is_empty());
        assert_eq!(parsed, fd);
    }
}
