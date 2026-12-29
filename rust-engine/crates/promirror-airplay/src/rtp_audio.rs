//! Strict RFC 3550 RTP Audio packet parser, RAOP codec helpers, and AirPlay UDP NTP Timing codec.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds between NTP epoch (1900-01-01) and Unix epoch (1970-01-01).
const NTP_UNIX_OFFSET_SECS: u64 = 2_208_988_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Lpcm16Stereo,
    AacEld,
    Alac,
    AacLc,
    Unknown,
}

impl AudioCodec {
    /// Map Apple AirPlay `SETUP` `ct` (compression type) field to [`AudioCodec`].
    pub fn from_setup_ct(ct: u64) -> Self {
        match ct {
            1 => Self::Lpcm16Stereo,
            2 => Self::Alac,
            4 => Self::AacLc,
            8 => Self::AacEld,
            _ => Self::Unknown,
        }
    }
}

/// Returns the current 64-bit NTP timestamp (`[seconds: u32 BE][fraction: u32 BE]`).
pub fn now_ntp_timestamp() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs().wrapping_add(NTP_UNIX_OFFSET_SECS) as u32;
    let frac = (((dur.subsec_nanos() as u64) << 32) / 1_000_000_000) as u32;
    ((secs as u64) << 32) | (frac as u64)
}

/// Handles a 32-byte AirPlay UDP NTP Timing Request (`0x80 0xD2 ...`) and builds the
/// corresponding 32-byte Timing Response (`0x80 0xD3 ...`, verified against `UxPlay` `raop_rtp.c`).
pub fn build_ntp_timing_response(req: &[u8], recv_ntp: u64, send_ntp: u64) -> Option<[u8; 32]> {
    if req.len() < 32 || (req[0] & 0xC0) != 0x80 || req[1] != 0xD2 {
        return None;
    }
    let mut resp = [0u8; 32];
    resp[0] = 0x80;
    resp[1] = 0xD3; // Timing Response
    resp[2] = 0x00;
    resp[3] = 0x07;
    // bytes 4..8 = 0
    // bytes 8..16 = Reference Time (echo client's transmit timestamp from req[24..32])
    resp[8..16].copy_from_slice(&req[24..32]);
    // bytes 16..24 = Receive Timestamp (t2)
    resp[16..24].copy_from_slice(&recv_ntp.to_be_bytes());
    // bytes 24..32 = Transmit Timestamp (t3)
    resp[24..32].copy_from_slice(&send_ntp.to_be_bytes());
    Some(resp)
}

/// Parses `volume: <dB>` from an AirPlay `SET_PARAMETER` text body (`text/parameters`).
pub fn parse_set_parameter_volume(body: &[u8]) -> Option<f32> {
    let text = std::str::from_utf8(body).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("volume:") {
            return rest.trim().parse::<f32>().ok();
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    pub version: u8,
    pub padding: bool,
    pub extension: bool,
    pub csrc_count: u8,
    pub marker: bool,
    pub payload_type: u8,
    pub sequence_number: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub header_len: usize,
    pub padding_len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRtpAudio<'a> {
    pub header: RtpHeader,
    pub codec: AudioCodec,
    pub payload: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtpAudioError {
    PacketTooShort,
    InvalidVersion(u8),
    TruncatedCsrc,
    TruncatedExtension,
    InvalidPadding,
    UnalignedLpcm16,
}

pub fn parse_rtp_audio(packet: &[u8], expected_codec: AudioCodec) -> Result<ParsedRtpAudio<'_>, RtpAudioError> {
    if packet.len() < 12 {
        return Err(RtpAudioError::PacketTooShort);
    }

    let b0 = packet[0];
    let version = (b0 >> 6) & 0x03;
    if version != 2 {
        return Err(RtpAudioError::InvalidVersion(version));
    }
    let padding = (b0 & 0x20) != 0;
    let extension = (b0 & 0x10) != 0;
    let csrc_count = b0 & 0x0F;

    let b1 = packet[1];
    let marker = (b1 & 0x80) != 0;
    let payload_type = b1 & 0x7F;
    let sequence_number = u16::from_be_bytes([packet[2], packet[3]]);
    let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);

    let mut offset = 12 + (csrc_count as usize) * 4;
    if packet.len() < offset {
        return Err(RtpAudioError::TruncatedCsrc);
    }

    if extension {
        if packet.len() < offset + 4 {
            return Err(RtpAudioError::TruncatedExtension);
        }
        let ext_words = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        offset += 4 + ext_words * 4;
        if packet.len() < offset {
            return Err(RtpAudioError::TruncatedExtension);
        }
    }

    let padding_len = if padding {
        let p = packet[packet.len() - 1] as usize;
        if p == 0 || p > (packet.len() - offset) {
            return Err(RtpAudioError::InvalidPadding);
        }
        p
    } else {
        0
    };

    let payload = &packet[offset..packet.len() - padding_len];
    if expected_codec == AudioCodec::Lpcm16Stereo && (payload.is_empty() || payload.len() % 4 != 0) {
        return Err(RtpAudioError::UnalignedLpcm16);
    }

    Ok(ParsedRtpAudio {
        header: RtpHeader {
            version,
            padding,
            extension,
            csrc_count,
            marker,
            payload_type,
            sequence_number,
            timestamp,
            ssrc,
            header_len: offset,
            padding_len,
        },
        codec: expected_codec,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_csrc_extension_and_padding_rtp() {
        // V=2, P=1, X=1, CC=1 -> 0b10_1_1_0001 = 0xB1; M=1, PT=96 -> 0xE0
        let mut pkt = vec![
            0xB1, 0xE0, 0x01, 0x23, 0x00, 0x00, 0x04, 0x00, 0xDE, 0xAD, 0xBE, 0xEF,
            // 1 CSRC (4 bytes)
            0x11, 0x22, 0x33, 0x44,
            // Extension header: profile=0xBEDE, len=1 word (4 bytes)
            0xBE, 0xDE, 0x00, 0x01, 0xAA, 0xBB, 0xCC, 0xDD,
            // 8 bytes LPCM16 stereo payload
            1, 2, 3, 4, 5, 6, 7, 8,
            // 2 bytes padding
            0x00, 0x02,
        ];
        let parsed = parse_rtp_audio(&pkt, AudioCodec::Lpcm16Stereo).unwrap();
        assert_eq!(parsed.header.sequence_number, 0x0123);
        assert_eq!(parsed.header.timestamp, 1024);
        assert_eq!(parsed.header.payload_type, 96);
        assert_eq!(parsed.payload, &[1, 2, 3, 4, 5, 6, 7, 8]);

        // Unaligned LPCM must be rejected
        pkt.truncate(24 + 3);
        pkt[0] = 0x91; // clear P bit
        assert_eq!(
            parse_rtp_audio(&pkt, AudioCodec::Lpcm16Stereo),
            Err(RtpAudioError::UnalignedLpcm16)
        );
    }
}
