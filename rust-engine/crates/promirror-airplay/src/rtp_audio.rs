//! Strict RFC 3550 RTP Audio packet parser, RAOP codec helpers, and AirPlay UDP NTP Timing codec.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
///
/// The wall clock is read once and then carried on by the monotonic clock. The phone paces its
/// stream by this value, so it must not jump when Windows corrects the time.
pub fn now_ntp_timestamp() -> u64 {
    static START: OnceLock<(Instant, Duration)> = OnceLock::new();
    let (at, wall) = START.get_or_init(|| {
        (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default())
    });
    let dur = *wall + at.elapsed();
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

/// Builds the 32-byte Timing Request (`0x80 0xD2`) a receiver sends to the phone's timing port.
pub fn build_ntp_timing_request(send_ntp: u64) -> [u8; 32] {
    let mut req = [0u8; 32];
    req[0] = 0x80;
    req[1] = 0xD2;
    req[3] = 0x07;
    req[24..32].copy_from_slice(&send_ntp.to_be_bytes());
    req
}

/// Builds an 8-byte AirPlay RTCP Retransmit Request (`0x80 0xD5`) asking the iPhone's
/// RAOP control port to resend `count` audio RTP packets starting at `first_seq`.
pub fn build_rtcp_retransmit_request(first_seq: u16, count: u16) -> [u8; 8] {
    let seq = first_seq.to_be_bytes();
    let cnt = count.max(1).to_be_bytes();
    [0x80, 0xD5, 0x00, 0x01, seq[0], seq[1], cnt[0], cnt[1]]
}

/// Unwraps an AirPlay RTCP Retransmit Response (`0x80 0xD6`) arriving on the RAOP control port.
/// Strips the 4-byte RTCP header and returns the embedded original RTP audio packet.
pub fn parse_rtcp_retransmit_response(packet: &[u8]) -> Option<&[u8]> {
    if packet.len() >= 16 && (packet[0] & 0xC0) == 0x80 && packet[1] == 0xD6 {
        Some(&packet[4..])
    } else {
        None
    }
}

/// Signed distance `(a - b)` in modular 16-bit RTP sequence space.
#[inline]
pub fn seq_diff(a: u16, b: u16) -> i16 {
    a.wrapping_sub(b) as i16
}

/// Decrypted RTP audio frame held in [`RtpReorderBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderedAudioPacket {
    pub sequence_number: u16,
    pub timestamp: u32,
    pub codec: AudioCodec,
    pub payload: Vec<u8>,
}

/// Lightweight sliding-window UDP reorder buffer for Wi-Fi RAOP audio (handles `u16` wraparound,
/// out-of-order packets, duplicate suppression, and missing-packet RTCP resend detection).
pub struct RtpReorderBuffer {
    next_seq: Option<u16>,
    max_window: usize,
    pending: Vec<OrderedAudioPacket>,
}

impl RtpReorderBuffer {
    pub fn new(max_window: usize) -> Self {
        let cap = max_window.clamp(2, 32);
        Self {
            next_seq: None,
            max_window: cap,
            pending: Vec::with_capacity(cap),
        }
    }

    pub fn reset(&mut self) {
        self.next_seq = None;
        self.pending.clear();
    }

    /// Inserts one RTP audio packet and returns:
    /// - `ready`: packets ready to emit strictly in sequence order,
    /// - `missing`: optional `(first_missing_seq, count)` to request via RTCP `0x80 0xD5`.
    pub fn push(
        &mut self,
        pkt: OrderedAudioPacket,
    ) -> (Vec<OrderedAudioPacket>, Option<(u16, u16)>) {
        let mut ready = Vec::new();

        let Some(expected) = self.next_seq else {
            self.next_seq = Some(pkt.sequence_number.wrapping_add(1));
            ready.push(pkt);
            return (ready, None);
        };

        let d = seq_diff(pkt.sequence_number, expected);
        if d < 0 {
            // Late duplicate or already-flushed old packet -> ignore cleanly.
            return (ready, None);
        }

        if d == 0 {
            ready.push(pkt);
            let mut cur = expected.wrapping_add(1);
            loop {
                if let Some(pos) = self.pending.iter().position(|p| p.sequence_number == cur) {
                    ready.push(self.pending.swap_remove(pos));
                    cur = cur.wrapping_add(1);
                } else {
                    break;
                }
            }
            self.next_seq = Some(cur);
            return (ready, None);
        }

        // Huge jump (> 256 packets, e.g. audio pause/resume or FLUSH) -> resync immediately.
        if d > 256 {
            self.pending.clear();
            self.next_seq = Some(pkt.sequence_number.wrapping_add(1));
            ready.push(pkt);
            return (ready, None);
        }

        // Out-of-order future packet: buffer if not already present.
        if !self.pending.iter().any(|p| p.sequence_number == pkt.sequence_number) {
            self.pending.push(pkt);
        }

        // Ask iPhone to retransmit missing gap `[expected .. earliest_buffered)`.
        let gap = (d as u16).min(8);
        let missing = Some((expected, gap));

        // Never allow latency to grow beyond `max_window`: advance past unrecoverable loss.
        if self.pending.len() >= self.max_window || d as usize >= self.max_window {
            self.pending.sort_by_key(|p| seq_diff(p.sequence_number, expected));
            if let Some(first) = self.pending.first() {
                let mut cur = first.sequence_number;
                let mut drained = Vec::new();
                while let Some(pos) = self.pending.iter().position(|p| p.sequence_number == cur) {
                    drained.push(self.pending.swap_remove(pos));
                    cur = cur.wrapping_add(1);
                }
                ready.extend(drained);
                self.next_seq = Some(cur);
            }
        }

        (ready, missing)
    }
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

    #[test]
    fn timing_request_is_answered_with_its_own_send_time() {
        let sent = now_ntp_timestamp();
        let request = build_ntp_timing_request(sent);
        let reply = build_ntp_timing_response(&request, sent + 1, sent + 2).unwrap();
        assert_eq!(reply[1], 0xD3);
        assert_eq!(reply[8..16], sent.to_be_bytes());
        assert!(now_ntp_timestamp() >= sent);
    }

    #[test]
    fn reorder_buffer_handles_out_of_order_wraparound_and_rtcp_retransmit() {
        let mut buf = RtpReorderBuffer::new(4);
        let mk = |seq: u16| OrderedAudioPacket {
            sequence_number: seq,
            timestamp: seq as u32 * 480,
            codec: AudioCodec::AacEld,
            payload: vec![seq as u8],
        };

        // First packet at 65534 -> emitted immediately, next expected = 65535
        let (r, m) = buf.push(mk(65534));
        assert_eq!(r.len(), 1);
        assert!(m.is_none());

        // Packet 0 arrives before 65535 (wraparound!) -> buffered, requests resend of 65535
        let (r, m) = buf.push(mk(0));
        assert!(r.is_empty());
        assert_eq!(m, Some((65535, 1)));

        // RTCP 0xD5 request + 0xD6 response round-trip check
        let req = build_rtcp_retransmit_request(65535, 1);
        assert_eq!(&req[0..2], &[0x80, 0xD5]);
        assert_eq!(u16::from_be_bytes([req[4], req[5]]), 65535);
        let mut resp = vec![0x80, 0xD6, 0x00, 0x00];
        resp.extend_from_slice(&[0x80, 0x60, 0xFF, 0xFF, 0, 0, 0, 1, 0, 0, 0, 2, 0xAA, 0xBB]);
        let inner = parse_rtcp_retransmit_response(&resp).unwrap();
        assert_eq!(inner.len(), 14);

        // Retransmitted 65535 arrives -> emits 65535 AND 0 in strict order!
        let (r, m) = buf.push(mk(65535));
        assert!(m.is_none());
        let seqs: Vec<u16> = r.into_iter().map(|p| p.sequence_number).collect();
        assert_eq!(seqs, vec![65535, 0]);
    }
}
