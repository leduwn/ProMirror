//! Strict RFC 3550 RTP Audio packet parser for AirPlay RAOP audio streams.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Lpcm16Stereo,
    AacEld,
    Alac,
    Unknown,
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
