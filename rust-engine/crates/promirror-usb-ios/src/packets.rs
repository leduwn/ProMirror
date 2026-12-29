//! Top-level CoreMedia CMIO USB packet framing, decoding, and reply/command builders
//! (`FUN_10029b70`, `FUN_1002ad20`, `FUN_1002a7d0`, `FUN_1002b8f0`, `FUN_1002b990`,
//! `FUN_1002bf90`, `FUN_1002cd80`, `FUN_1002cdf0`).

use crate::cm_types::{
    fourcc, AudioStreamBasicDescription, CmDict, CmNumber, CmTime, DictValue,
};
use crate::sbuf::SampleBuffer;
use crate::{Result, UsbIosError};

/// Maximum single CMIO USB packet size (16 MiB sanity guard against corrupt USB reads).
pub const MAX_CMIO_PACKET_SIZE: usize = 16 * 1024 * 1024;

/// Exact 16-byte PING packet (`DAT_1005df88..97`, `FUN_1002cd80`).
pub const PING_PACKET_BYTES: [u8; 16] = [
    0x10, 0x00, 0x00, 0x00, // length = 16 LE
    0x67, 0x6E, 0x69, 0x70, // 'ping' (0x70696E67 LE)
    0x00, 0x00, 0x00, 0x00, // low u32 = 0
    0x01, 0x00, 0x00, 0x00, // high u32 = 1
];

/// Parsed top-level CMIO USB packet received from an iOS device.
#[derive(Debug, Clone, PartialEq)]
pub enum CmioPacket {
    Ping {
        payload: [u8; 8],
    },
    Sync(SyncPacket),
    Asyn(AsynPacket),
    Unknown {
        magic: u32,
        body: Vec<u8>,
    },
}

/// Parsed inbound `SYNC` (`0x73796E63`) packet (28-byte header + body).
#[derive(Debug, Clone, PartialEq)]
pub struct SyncPacket {
    pub clock_ref: u64,
    pub sub_magic: u32,
    pub correlation_id: u64,
    pub body: Vec<u8>,
}

/// Parsed inbound `ASYN` (`0x6173796E`) packet (20-byte header + body).
#[derive(Debug, Clone, PartialEq)]
pub struct AsynPacket {
    pub clock_ref: u64,
    pub sub_magic: u32,
    pub body: Vec<u8>,
}

impl AsynPacket {
    /// Parse `feed` or `eat!` body as a [`SampleBuffer`] (`sbuf`).
    pub fn parse_sample_buffer(&self) -> Result<SampleBuffer> {
        let (sbuf, _) = SampleBuffer::decode(&self.body)?;
        Ok(sbuf)
    }
}

/// Zero-copy borrowed top-level CMIO USB packet referencing [`CmioFramer`]'s internal buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmioPacketRef<'a> {
    Ping {
        payload: [u8; 8],
    },
    Sync {
        clock_ref: u64,
        sub_magic: u32,
        correlation_id: u64,
        body: &'a [u8],
    },
    Asyn {
        clock_ref: u64,
        sub_magic: u32,
        body: &'a [u8],
    },
    Unknown {
        magic: u32,
        body: &'a [u8],
    },
}

/// Zero-copy decode of a complete CMIO USB packet slice.
pub fn decode_packet_ref(raw: &[u8]) -> Result<CmioPacketRef<'_>> {
    if raw.len() < 8 {
        return Err(UsbIosError::Truncated {
            expected: 8,
            actual: raw.len(),
        });
    }
    let total_len = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let magic = u32::from_le_bytes(raw[4..8].try_into().unwrap());
    if total_len < 8 || total_len > raw.len() {
        return Err(UsbIosError::InvalidLength {
            len: total_len as u32,
            reason: "packet length out of bounds",
        });
    }
    let pkt = &raw[..total_len];

    match magic {
        fourcc::PING => {
            if pkt.len() < 16 {
                return Err(UsbIosError::Truncated {
                    expected: 16,
                    actual: pkt.len(),
                });
            }
            let payload: [u8; 8] = pkt[8..16].try_into().unwrap();
            Ok(CmioPacketRef::Ping { payload })
        }
        fourcc::SYNC => {
            if pkt.len() < 28 {
                return Err(UsbIosError::Truncated {
                    expected: 28,
                    actual: pkt.len(),
                });
            }
            let clock_ref = u64::from_le_bytes(pkt[8..16].try_into().unwrap());
            let sub_magic = u32::from_le_bytes(pkt[16..20].try_into().unwrap());
            let correlation_id = u64::from_le_bytes(pkt[20..28].try_into().unwrap());
            Ok(CmioPacketRef::Sync {
                clock_ref,
                sub_magic,
                correlation_id,
                body: &pkt[28..],
            })
        }
        fourcc::ASYN => {
            if pkt.len() < 20 {
                return Err(UsbIosError::Truncated {
                    expected: 20,
                    actual: pkt.len(),
                });
            }
            let clock_ref = u64::from_le_bytes(pkt[8..16].try_into().unwrap());
            let sub_magic = u32::from_le_bytes(pkt[16..20].try_into().unwrap());
            Ok(CmioPacketRef::Asyn {
                clock_ref,
                sub_magic,
                body: &pkt[20..],
            })
        }
        other => Ok(CmioPacketRef::Unknown {
            magic: other,
            body: &pkt[8..],
        }),
    }
}

/// Decode a single complete CMIO USB packet (whose 4-byte LE length equals `raw.len()`).
pub fn decode_packet(raw: &[u8]) -> Result<CmioPacket> {
    match decode_packet_ref(raw)? {
        CmioPacketRef::Ping { payload } => Ok(CmioPacket::Ping { payload }),
        CmioPacketRef::Sync {
            clock_ref,
            sub_magic,
            correlation_id,
            body,
        } => Ok(CmioPacket::Sync(SyncPacket {
            clock_ref,
            sub_magic,
            correlation_id,
            body: body.to_vec(),
        })),
        CmioPacketRef::Asyn {
            clock_ref,
            sub_magic,
            body,
        } => Ok(CmioPacket::Asyn(AsynPacket {
            clock_ref,
            sub_magic,
            body: body.to_vec(),
        })),
        CmioPacketRef::Unknown { magic, body } => Ok(CmioPacket::Unknown {
            magic,
            body: body.to_vec(),
        }),
    }
}

/// Streaming frame accumulator that reassembles length-prefixed (`u32 LE`) CMIO packets
/// across arbitrary 64 KB USB bulk IN reads (`FUN_10019c70`).
#[derive(Debug, Default)]
pub struct CmioFramer {
    buf: Vec<u8>,
    read_pos: usize,
}

impl CmioFramer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(512 * 1024),
            read_pos: 0,
        }
    }

    /// Append raw bytes from a USB bulk IN transfer.
    pub fn push(&mut self, chunk: &[u8]) {
        if self.read_pos > 0 && self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
        } else if self.read_pos > 256 * 1024 {
            self.buf.drain(..self.read_pos);
            self.read_pos = 0;
        }
        self.buf.extend_from_slice(chunk);
    }

    /// Zero-copy pop of the next complete raw packet slice from the internal buffer.
    pub fn next_packet_slice(&mut self) -> Result<Option<&[u8]>> {
        let avail = self.buf.len() - self.read_pos;
        if avail < 8 {
            return Ok(None);
        }
        let start = self.read_pos;
        let total_len = u32::from_le_bytes([
            self.buf[start],
            self.buf[start + 1],
            self.buf[start + 2],
            self.buf[start + 3],
        ]) as usize;
        if total_len < 8 || total_len > MAX_CMIO_PACKET_SIZE {
            return Err(UsbIosError::InvalidLength {
                len: total_len as u32,
                reason: "CMIO USB packet length outside valid range [8, 16MiB]",
            });
        }
        if avail < total_len {
            return Ok(None);
        }
        self.read_pos = start + total_len;
        Ok(Some(&self.buf[start..start + total_len]))
    }

    /// Reset internal buffer offsets once all packets have been consumed.
    pub fn compact_if_empty(&mut self) {
        if self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
        }
    }

    /// Pop the next complete raw packet as an owned `Vec<u8>`.
    pub fn next_packet(&mut self) -> Result<Option<Vec<u8>>> {
        let pkt = self.next_packet_slice()?.map(|s| s.to_vec());
        self.compact_if_empty();
        Ok(pkt)
    }

    pub fn buffered_len(&self) -> usize {
        self.buf.len() - self.read_pos
    }
}

// -----------------------------------------------------------------------------
// Outbound Host -> Device Packet Builders (100% verified byte layouts)
// -----------------------------------------------------------------------------

/// Build 16-byte `PING` packet (`FUN_1002cd80`).
pub fn build_ping() -> [u8; 16] {
    PING_PACKET_BYTES
}

/// Build 20-byte `ASYN/need` packet requesting the next video frame (`FUN_1002b8f0`).
pub fn build_asyn_need(clock_ref: u64) -> [u8; 20] {
    build_asyn_empty(clock_ref, fourcc::NEED)
}

/// Build 20-byte `ASYN/hpa0` packet stopping audio capture (`FUN_1002c450`).
pub fn build_asyn_hpa0(audio_clock_ref: u64) -> [u8; 20] {
    build_asyn_empty(audio_clock_ref, fourcc::HPA0)
}

/// Build 20-byte `ASYN/hpd0` packet stopping video capture (`FUN_1002c4f0`).
pub fn build_asyn_hpd0() -> [u8; 20] {
    build_asyn_empty(1, fourcc::HPD0)
}

fn build_asyn_empty(clock_ref: u64, sub_magic: u32) -> [u8; 20] {
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&20u32.to_le_bytes());
    out[4..8].copy_from_slice(&fourcc::ASYN.to_le_bytes());
    out[8..16].copy_from_slice(&clock_ref.to_le_bytes());
    out[16..20].copy_from_slice(&sub_magic.to_le_bytes());
    out
}

/// Build an `ASYN` packet carrying a binary `dict` payload (`FUN_1002c5f0`).
pub fn build_asyn_dict(clock_ref: u64, sub_magic: u32, dict: &CmDict) -> Vec<u8> {
    let dict_bytes = dict.encode();
    let total_len = (20 + dict_bytes.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&fourcc::ASYN.to_le_bytes());
    out.extend_from_slice(&clock_ref.to_le_bytes());
    out.extend_from_slice(&sub_magic.to_le_bytes());
    out.extend_from_slice(&dict_bytes);
    out
}

/// Build `ASYN/hpd1` video capability packet (`FUN_1002bf90`, `clock_ref = 1`).
///
/// Exact verified keys:
/// - `"Valeria"` -> `bulv(false)`
/// - `"DisplaySize"` -> `dict { "Width": nmbv(f64), "Height": nmbv(f64) }`
///
/// Note: Intentionally omits `HEVCDecoderSupports444` (matching `FUN_1002bf90`) so iOS
/// streams H.264 (`avc1`) compatible with D3D11VA hardware zero-copy decoding.
pub fn build_asyn_hpd1(display_width: f64, display_height: f64) -> Vec<u8> {
    let mut display_size = CmDict::new();
    display_size.push_str("Width", DictValue::Number(CmNumber::F64(display_width)));
    display_size.push_str("Height", DictValue::Number(CmNumber::F64(display_height)));

    let mut root = CmDict::new();
    root.push_str("Valeria", DictValue::Bool(false));
    root.push_str("DisplaySize", DictValue::Dict(display_size));

    build_asyn_dict(1, fourcc::HPD1, &root)
}

/// Build `ASYN/hpa1` audio capability packet (`FUN_1002b990`, `clock_ref = device_audio_clock`).
///
/// Exact verified keys & `.rdata` constants:
/// - `"BufferAheadInterval"` -> `f64(0.073)` (`DAT_10060e70`)
/// - `"deviceUID"` -> `"Valeria"`
/// - `"ScreenLatency"` -> `f64(0.04)` (`DAT_10060e68`)
/// - `"formats"` -> `datv(56B AudioStreamRangedDescription @ 48 kHz 16-bit stereo LPCM)`
/// - `"EDIDAC3Support"` -> `i32(0)`
/// - `"deviceName"` -> `"Valeria"`
pub fn build_asyn_hpa1(device_audio_clock: u64, asbd: AudioStreamBasicDescription) -> Vec<u8> {
    let mut root = CmDict::new();
    root.push_str(
        "BufferAheadInterval",
        DictValue::Number(CmNumber::F64(0.073)),
    );
    root.push_str("deviceUID", DictValue::String("Valeria".into()));
    root.push_str("ScreenLatency", DictValue::Number(CmNumber::F64(0.04)));
    root.push_str(
        "formats",
        DictValue::Data(asbd.to_ranged_56_bytes().to_vec()),
    );
    root.push_str("EDIDAC3Support", DictValue::Number(CmNumber::I32(0)));
    root.push_str("deviceName", DictValue::String("Valeria".into()));

    build_asyn_dict(device_audio_clock, fourcc::HPA1, &root)
}

/// Build a generic `rply` packet: `[20 + payload.len()][rply][corr_id][status=0][payload]`.
pub fn build_reply(correlation_id: u64, payload: &[u8]) -> Vec<u8> {
    let total_len = (20 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&fourcc::RPLY.to_le_bytes());
    out.extend_from_slice(&correlation_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // status = 0 (OK)
    out.extend_from_slice(payload);
    out
}

/// Build 24-byte `rply` for `SYNC/go! ` (`FUN_100298f0`) and `SYNC/stop` (`FUN_10029a20`).
pub fn build_reply_u32_zero(correlation_id: u64) -> Vec<u8> {
    build_reply(correlation_id, &0u32.to_le_bytes())
}

/// Build 28-byte `rply` returning a 64-bit clock reference (`FUN_1002cdf0`: `cwpa`, `clok`, `cvrp`).
pub fn build_reply_clock_ref(correlation_id: u64, clock_ref: u64) -> Vec<u8> {
    build_reply(correlation_id, &clock_ref.to_le_bytes())
}

/// Build 28-byte `rply` returning an `f64` clock skew (`FUN_10029980`: `skew`).
pub fn build_reply_skew(correlation_id: u64, skew: f64) -> Vec<u8> {
    build_reply(correlation_id, &skew.to_le_bytes())
}

/// Build 44-byte `rply` returning a 24-byte `CMTime` (`FUN_10029ac0`: `time`).
pub fn build_reply_time(correlation_id: u64, time: CmTime) -> Vec<u8> {
    build_reply(correlation_id, &time.to_le_bytes())
}

/// Build `rply` for `SYNC/afmt` containing `dict { "Error": i32(0) }` (`FUN_10029700`, `FUN_1002a640`).
pub fn build_reply_afmt_ok(correlation_id: u64) -> Vec<u8> {
    let mut dict = CmDict::new();
    dict.push_str("Error", DictValue::Number(CmNumber::I32(0)));
    build_reply(correlation_id, &dict.encode())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_packet_matches_rdata_bytes_exactly() {
        let p = build_ping();
        assert_eq!(
            p,
            [
                0x10, 0x00, 0x00, 0x00, 0x67, 0x6E, 0x69, 0x70, 0x00, 0x00, 0x00, 0x00, 0x01,
                0x00, 0x00, 0x00
            ]
        );
        assert_eq!(
            decode_packet(&p).unwrap(),
            CmioPacket::Ping {
                payload: [0, 0, 0, 0, 1, 0, 0, 0]
            }
        );
    }

    #[test]
    fn asyn_need_matches_fun_1002b8f0() {
        let pkt = build_asyn_need(0x1122_3344_5566_7788);
        assert_eq!(pkt.len(), 20);
        let decoded = decode_packet(&pkt).unwrap();
        assert_eq!(
            decoded,
            CmioPacket::Asyn(AsynPacket {
                clock_ref: 0x1122_3344_5566_7788,
                sub_magic: fourcc::NEED,
                body: Vec::new(),
            })
        );
    }

    #[test]
    fn hpd1_and_hpa1_encode_all_verified_keys() {
        let hpd1 = build_asyn_hpd1(2560.0, 1440.0);
        let CmioPacket::Asyn(a) = decode_packet(&hpd1).unwrap() else {
            panic!("expected ASYN");
        };
        assert_eq!(a.clock_ref, 1);
        assert_eq!(a.sub_magic, fourcc::HPD1);
        let (dict, rest) = CmDict::decode(&a.body).unwrap();
        assert!(rest.is_empty());
        assert_eq!(dict.get_str("Valeria"), Some(&DictValue::Bool(false)));
        let Some(DictValue::Dict(ds)) = dict.get_str("DisplaySize") else {
            panic!("missing DisplaySize");
        };
        assert_eq!(ds.get_str("Width"), Some(&DictValue::Number(CmNumber::F64(2560.0))));
        assert_eq!(ds.get_str("Height"), Some(&DictValue::Number(CmNumber::F64(1440.0))));

        let hpa1 = build_asyn_hpa1(0xDEAD_BEEF, AudioStreamBasicDescription::default_lpcm_48k());
        let CmioPacket::Asyn(a2) = decode_packet(&hpa1).unwrap() else {
            panic!("expected ASYN");
        };
        assert_eq!(a2.clock_ref, 0xDEAD_BEEF);
        assert_eq!(a2.sub_magic, fourcc::HPA1);
        let (adict, _) = CmDict::decode(&a2.body).unwrap();
        assert_eq!(
            adict.get_str("BufferAheadInterval"),
            Some(&DictValue::Number(CmNumber::F64(0.073)))
        );
        assert_eq!(
            adict.get_str("ScreenLatency"),
            Some(&DictValue::Number(CmNumber::F64(0.04)))
        );
        assert_eq!(
            adict.get_str("EDIDAC3Support"),
            Some(&DictValue::Number(CmNumber::I32(0)))
        );
        assert_eq!(
            adict.get_str("deviceUID"),
            Some(&DictValue::String("Valeria".into()))
        );
        let Some(DictValue::Data(fmt)) = adict.get_str("formats") else {
            panic!("missing formats");
        };
        assert_eq!(fmt.len(), 56);
    }

    #[test]
    fn framer_reassembles_split_and_coalesced_packets() {
        let p1 = build_ping();
        let p2 = build_asyn_need(42);
        let mut combined = Vec::new();
        combined.extend_from_slice(&p1);
        combined.extend_from_slice(&p2);

        let mut framer = CmioFramer::new();
        framer.push(&combined[..5]);
        assert!(framer.next_packet().unwrap().is_none());
        framer.push(&combined[5..20]);
        assert_eq!(framer.next_packet().unwrap().unwrap(), p1);
        assert!(framer.next_packet().unwrap().is_none());
        framer.push(&combined[20..]);
        assert_eq!(framer.next_packet().unwrap().unwrap(), p2);
        assert!(framer.next_packet().unwrap().is_none());
        assert_eq!(framer.buffered_len(), 0);
    }
}
