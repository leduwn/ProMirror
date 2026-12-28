//! CoreMedia CMIO USB primitive types, FourCC constants, `CMTime`, `ASBD`,
//! and binary `dict`/`extn` wire encoder & decoder.
//!
//! All integers, floats, lengths, and FourCC magics are encoded in **little-endian**
//! (`FUN_1001f350`, `FUN_1001f400`, `FUN_1001f430`, `FUN_1001f450`).

use crate::{Result, UsbIosError};
use crate::fdsc::FormatDescription;

/// Verified CoreMedia CMIO USB FourCC constants (stored as `u32`, serialized LE).
pub mod fourcc {
    // Top-level packet envelopes
    pub const PING: u32 = 0x7069_6E67; // 'ping'
    pub const ASYN: u32 = 0x6173_796E; // 'asyn'
    pub const SYNC: u32 = 0x7379_6E63; // 'sync'
    pub const RPLY: u32 = 0x7270_6C79; // 'rply'

    // SYNC sub-types
    pub const GO: u32 = 0x676F_2120; // 'go! '
    pub const CWPA: u32 = 0x6377_7061; // 'cwpa'
    pub const CLOK: u32 = 0x636C_6F6B; // 'clok'
    pub const CVRP: u32 = 0x6376_7270; // 'cvrp'
    pub const AFMT: u32 = 0x6166_6D74; // 'afmt'
    pub const TIME: u32 = 0x7469_6D65; // 'time'
    pub const SKEW: u32 = 0x736B_6577; // 'skew'
    pub const STOP: u32 = 0x7374_6F70; // 'stop'

    // ASYN sub-types (device -> host)
    pub const FEED: u32 = 0x6665_6564; // 'feed'
    pub const EAT: u32 = 0x6561_7421; // 'eat!'
    pub const SPRP: u32 = 0x7370_7270; // 'sprp'
    pub const RELS: u32 = 0x7265_6C73; // 'rels'
    pub const SRAT: u32 = 0x7372_6174; // 'srat'
    pub const TBAS: u32 = 0x7462_6173; // 'tbas'
    pub const TJMP: u32 = 0x746A_6D70; // 'tjmp'

    // ASYN sub-types (host -> device)
    pub const NEED: u32 = 0x6E65_6564; // 'need'
    pub const HPD1: u32 = 0x6870_6431; // 'hpd1'
    pub const HPD0: u32 = 0x6870_6430; // 'hpd0'
    pub const HPA1: u32 = 0x6870_6131; // 'hpa1'
    pub const HPA0: u32 = 0x6870_6130; // 'hpa0'

    // CMSampleBuffer & FormatDescription atoms
    pub const SBUF: u32 = 0x7362_7566; // 'sbuf'
    pub const OPTS: u32 = 0x6F70_7473; // 'opts'
    pub const NSMP: u32 = 0x6E73_6D70; // 'nsmp'
    pub const FDSC: u32 = 0x6664_7363; // 'fdsc'
    pub const SDAT: u32 = 0x7364_6174; // 'sdat'
    pub const SSIZ: u32 = 0x7373_697A; // 'ssiz'
    pub const STIA: u32 = 0x7374_6961; // 'stia'
    pub const SATT: u32 = 0x7361_7474; // 'satt'
    pub const SARY: u32 = 0x7361_7279; // 'sary'
    pub const FREE: u32 = 0x6672_6565; // 'free'

    // FormatDescription children
    pub const MDIA: u32 = 0x6D64_6961; // 'mdia'
    pub const VIDE: u32 = 0x7669_6465; // 'vide'
    pub const SOUN: u32 = 0x736F_756E; // 'soun'
    pub const VDIM: u32 = 0x7664_696D; // 'vdim'
    pub const CODC: u32 = 0x636F_6463; // 'codc'
    pub const AVC1: u32 = 0x6176_6331; // 'avc1'
    pub const LPCM: u32 = 0x6C70_636D; // 'lpcm'
    pub const ASBD: u32 = 0x6173_6264; // 'asbd'
    pub const EXTN: u32 = 0x6578_746E; // 'extn'

    // Binary dictionary atoms
    pub const DICT: u32 = 0x6469_6374; // 'dict'
    pub const KEYV: u32 = 0x6B65_7976; // 'keyv'
    pub const STRK: u32 = 0x7374_726B; // 'strk'
    pub const IDXK: u32 = 0x6964_786B; // 'idxk'
    pub const STRV: u32 = 0x7374_7276; // 'strv'
    pub const DATV: u32 = 0x6461_7476; // 'datv'
    pub const NMBV: u32 = 0x6E6D_6276; // 'nmbv'
    pub const BULV: u32 = 0x6275_6C76; // 'bulv'
}

/// Format a `u32` FourCC as readable ASCII (e.g. `0x70696E67` -> `"ping"`).
pub fn fourcc_display(code: u32) -> String {
    let bytes = code.to_be_bytes();
    bytes
        .iter()
        .map(|&b| if (0x20..=0x7E).contains(&b) { b as char } else { '.' })
        .collect()
}

/// Read an 8-byte LE atom header `[len: u32 LE][magic: u32 LE]` and return
/// `(magic, payload_slice, rest_slice)`.
pub fn read_atom(buf: &[u8]) -> Result<(u32, &[u8], &[u8])> {
    if buf.len() < 8 {
        return Err(UsbIosError::Truncated {
            expected: 8,
            actual: buf.len(),
        });
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let magic = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if len < 8 {
        return Err(UsbIosError::InvalidLength {
            len: len as u32,
            reason: "atom length smaller than 8-byte header",
        });
    }
    if buf.len() < len {
        return Err(UsbIosError::Truncated {
            expected: len,
            actual: buf.len(),
        });
    }
    Ok((magic, &buf[8..len], &buf[len..]))
}

/// Read an atom whose magic must match `expected_magic`.
pub fn read_expected_atom(buf: &[u8], expected_magic: u32) -> Result<(&[u8], &[u8])> {
    let (magic, payload, rest) = read_atom(buf)?;
    if magic != expected_magic {
        return Err(UsbIosError::UnexpectedMagic {
            expected: expected_magic,
            actual: magic,
        });
    }
    Ok((payload, rest))
}

/// Append a generic CMIO atom `[8 + payload.len(): u32 LE][magic: u32 LE][payload]` to `out`.
pub fn write_atom(out: &mut Vec<u8>, magic: u32, payload: &[u8]) {
    let total_len = (8 + payload.len()) as u32;
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(payload);
}

/// CoreMedia `CMTime` (exact 24-byte LE layout, `FUN_10024120` & `FUN_100241f0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CmTime {
    pub value: i64,
    pub timescale: u32,
    pub flags: u32,
    pub epoch: i64,
}

impl CmTime {
    pub const WIRE_SIZE: usize = 24;
    pub const FLAG_VALID: u32 = 1;

    pub const fn new(value: i64, timescale: u32, flags: u32, epoch: i64) -> Self {
        Self {
            value,
            timescale,
            flags,
            epoch,
        }
    }

    pub const fn valid_nanos(nanos: i64) -> Self {
        Self {
            value: nanos,
            timescale: 1_000_000_000,
            flags: Self::FLAG_VALID,
            epoch: 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        (self.flags & Self::FLAG_VALID) != 0 && self.timescale != 0
    }

    /// Convert to microseconds (`u64`), returning `0` if invalid or negative.
    pub fn to_micros(&self) -> u64 {
        if !self.is_valid() || self.value <= 0 {
            return 0;
        }
        ((self.value as i128 * 1_000_000) / self.timescale as i128) as u64
    }

    pub fn from_le_bytes(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(UsbIosError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        Ok(Self {
            value: i64::from_le_bytes(buf[0..8].try_into().unwrap()),
            timescale: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            flags: u32::from_le_bytes(buf[12..16].try_into().unwrap()),
            epoch: i64::from_le_bytes(buf[16..24].try_into().unwrap()),
        })
    }

    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..8].copy_from_slice(&self.value.to_le_bytes());
        out[8..12].copy_from_slice(&self.timescale.to_le_bytes());
        out[12..16].copy_from_slice(&self.flags.to_le_bytes());
        out[16..24].copy_from_slice(&self.epoch.to_le_bytes());
        out
    }
}

/// CoreAudio `AudioStreamBasicDescription` (exact 40-byte LE layout, `FUN_10020720` / `FUN_100207e0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioStreamBasicDescription {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

impl AudioStreamBasicDescription {
    pub const WIRE_SIZE: usize = 40;
    /// Default 48 kHz 16-bit signed integer packed stereo LPCM (`FUN_10020720`).
    pub const fn default_lpcm_48k() -> Self {
        Self {
            sample_rate: 48_000.0,
            format_id: fourcc::LPCM,
            format_flags: 0x0000_000C, // kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels_per_frame: 2,
            bits_per_channel: 16,
            reserved: 0,
        }
    }

    pub fn from_le_bytes(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(UsbIosError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        Ok(Self {
            sample_rate: f64::from_le_bytes(buf[0..8].try_into().unwrap()),
            format_id: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            format_flags: u32::from_le_bytes(buf[12..16].try_into().unwrap()),
            bytes_per_packet: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
            frames_per_packet: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
            bytes_per_frame: u32::from_le_bytes(buf[24..28].try_into().unwrap()),
            channels_per_frame: u32::from_le_bytes(buf[28..32].try_into().unwrap()),
            bits_per_channel: u32::from_le_bytes(buf[32..36].try_into().unwrap()),
            reserved: u32::from_le_bytes(buf[36..40].try_into().unwrap()),
        })
    }

    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..8].copy_from_slice(&self.sample_rate.to_le_bytes());
        out[8..12].copy_from_slice(&self.format_id.to_le_bytes());
        out[12..16].copy_from_slice(&self.format_flags.to_le_bytes());
        out[16..20].copy_from_slice(&self.bytes_per_packet.to_le_bytes());
        out[20..24].copy_from_slice(&self.frames_per_packet.to_le_bytes());
        out[24..28].copy_from_slice(&self.bytes_per_frame.to_le_bytes());
        out[28..32].copy_from_slice(&self.channels_per_frame.to_le_bytes());
        out[32..36].copy_from_slice(&self.bits_per_channel.to_le_bytes());
        out[36..40].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }

    /// Encode as the 56-byte (`0x38`) `AudioStreamRangedDescription` used in `hpa1`
    /// `formats` (`FUN_10020830`: 40-byte ASBD + `min_rate: f64 LE` + `max_rate: f64 LE`).
    pub fn to_ranged_56_bytes(&self) -> [u8; 56] {
        let mut out = [0u8; 56];
        out[0..40].copy_from_slice(&self.to_le_bytes());
        out[40..48].copy_from_slice(&self.sample_rate.to_le_bytes());
        out[48..56].copy_from_slice(&self.sample_rate.to_le_bytes());
        out
    }
}

/// Typed numeric scalar inside a `nmbv` atom (`FUN_1001edd0`, `FUN_1001efa0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CmNumber {
    /// Tag `3`: 4-byte `i32 LE` (`FUN_1001ec50`).
    I32(i32),
    /// Tag `4`: 8-byte `i64 LE`.
    I64(i64),
    /// Tag `5`: 4-byte `u32 LE` (also used for 32-bit float/uint in some CMIO payloads).
    U32(u32),
    /// Tag `6`: 8-byte `f64 LE` (`FUN_1001ed10`).
    F64(f64),
}

impl CmNumber {
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I32(v) => Some(v as i64),
            Self::I64(v) => Some(v),
            Self::U32(v) => Some(v as i64),
            Self::F64(_) => None,
        }
    }

    pub fn as_f64(&self) -> f64 {
        match *self {
            Self::I32(v) => v as f64,
            Self::I64(v) => v as f64,
            Self::U32(v) => v as f64,
            Self::F64(v) => v,
        }
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self> {
        if payload.is_empty() {
            return Err(UsbIosError::Truncated {
                expected: 5,
                actual: 0,
            });
        }
        match payload[0] {
            3 => {
                if payload.len() != 5 {
                    return Err(UsbIosError::MalformedData(format!(
                        "nmbv tag 3 (i32) expected 5 bytes, got {}",
                        payload.len()
                    )));
                }
                Ok(Self::I32(i32::from_le_bytes(payload[1..5].try_into().unwrap())))
            }
            4 => {
                if payload.len() != 9 {
                    return Err(UsbIosError::MalformedData(format!(
                        "nmbv tag 4 (i64) expected 9 bytes, got {}",
                        payload.len()
                    )));
                }
                Ok(Self::I64(i64::from_le_bytes(payload[1..9].try_into().unwrap())))
            }
            5 => {
                if payload.len() != 5 {
                    return Err(UsbIosError::MalformedData(format!(
                        "nmbv tag 5 (u32) expected 5 bytes, got {}",
                        payload.len()
                    )));
                }
                Ok(Self::U32(u32::from_le_bytes(payload[1..5].try_into().unwrap())))
            }
            6 => {
                if payload.len() != 9 {
                    return Err(UsbIosError::MalformedData(format!(
                        "nmbv tag 6 (f64) expected 9 bytes, got {}",
                        payload.len()
                    )));
                }
                Ok(Self::F64(f64::from_le_bytes(payload[1..9].try_into().unwrap())))
            }
            other => Err(UsbIosError::MalformedData(format!(
                "unknown nmbv tag byte 0x{other:02X}"
            ))),
        }
    }

    pub fn encode_atom(&self, out: &mut Vec<u8>) {
        let mut payload = [0u8; 9];
        let len = match *self {
            Self::I32(v) => {
                payload[0] = 3;
                payload[1..5].copy_from_slice(&v.to_le_bytes());
                5
            }
            Self::I64(v) => {
                payload[0] = 4;
                payload[1..9].copy_from_slice(&v.to_le_bytes());
                9
            }
            Self::U32(v) => {
                payload[0] = 5;
                payload[1..5].copy_from_slice(&v.to_le_bytes());
                5
            }
            Self::F64(v) => {
                payload[0] = 6;
                payload[1..9].copy_from_slice(&v.to_le_bytes());
                9
            }
        };
        write_atom(out, fourcc::NMBV, &payload[..len]);
    }
}

/// Key in a CMIO binary dictionary (`strk` or `idxk`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DictKey {
    String(String),
    Index(u16),
}

/// Value in a CMIO binary dictionary (`FUN_10025890`, `FUN_10025e00`).
#[derive(Debug, Clone, PartialEq)]
pub enum DictValue {
    Dict(CmDict),
    String(String),
    Data(Vec<u8>),
    Number(CmNumber),
    Bool(bool),
    FormatDesc(Box<FormatDescription>),
}

/// Ordered CMIO binary dictionary (`dict` / `extn` containing `keyv` entries).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CmDict {
    pub entries: Vec<(DictKey, DictValue)>,
}

impl CmDict {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn push_str(&mut self, key: impl Into<String>, value: DictValue) {
        self.entries.push((DictKey::String(key.into()), value));
    }

    pub fn push_idx(&mut self, key: u16, value: DictValue) {
        self.entries.push((DictKey::Index(key), value));
    }

    pub fn get_str(&self, key: &str) -> Option<&DictValue> {
        self.entries.iter().find_map(|(k, v)| match k {
            DictKey::String(s) if s == key => Some(v),
            _ => None,
        })
    }

    pub fn get_idx(&self, key: u16) -> Option<&DictValue> {
        self.entries.iter().find_map(|(k, v)| match k {
            DictKey::Index(i) if *i == key => Some(v),
            _ => None,
        })
    }

    /// Encode as a `dict` (`0x64696374`) atom (`FUN_10025c20`).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_with_magic(fourcc::DICT, &mut out);
        out
    }

    /// Encode with a specific container FourCC (`dict` or `extn`).
    pub fn encode_with_magic(&self, container_magic: u32, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        for (key, value) in &self.entries {
            let mut kv_body = Vec::new();
            match key {
                DictKey::String(s) => write_atom(&mut kv_body, fourcc::STRK, s.as_bytes()),
                DictKey::Index(idx) => write_atom(&mut kv_body, fourcc::IDXK, &idx.to_le_bytes()),
            }
            encode_dict_value(value, &mut kv_body);
            write_atom(&mut body, fourcc::KEYV, &kv_body);
        }
        write_atom(out, container_magic, &body);
    }

    /// Decode a `dict` (`0x64696374`) atom (`FUN_10024b00` / `FUN_10024d10`).
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8])> {
        Self::decode_with_magic(buf, fourcc::DICT)
    }

    /// Decode a container atom with the given FourCC (`dict` or `extn`).
    pub fn decode_with_magic(buf: &[u8], expected_magic: u32) -> Result<(Self, &[u8])> {
        let (mut payload, rest) = read_expected_atom(buf, expected_magic)?;
        let mut dict = Self::new();
        while !payload.is_empty() {
            let (kv_payload, next_payload) = read_expected_atom(payload, fourcc::KEYV)?;
            payload = next_payload;

            let (key_magic, key_bytes, val_slice) = read_atom(kv_payload)?;
            let key = match key_magic {
                fourcc::STRK => {
                    let s = String::from_utf8_lossy(key_bytes)
                        .trim_end_matches('\0')
                        .to_string();
                    DictKey::String(s)
                }
                fourcc::IDXK => {
                    if key_bytes.len() < 2 {
                        return Err(UsbIosError::Truncated {
                            expected: 2,
                            actual: key_bytes.len(),
                        });
                    }
                    DictKey::Index(u16::from_le_bytes([key_bytes[0], key_bytes[1]]))
                }
                other => {
                    return Err(UsbIosError::MalformedData(format!(
                        "unexpected key atom FourCC 0x{other:08X} ({})",
                        fourcc_display(other)
                    )));
                }
            };

            let value = decode_dict_value(val_slice)?;
            dict.entries.push((key, value));
        }
        Ok((dict, rest))
    }
}

fn encode_dict_value(value: &DictValue, out: &mut Vec<u8>) {
    match value {
        DictValue::Dict(d) => d.encode_with_magic(fourcc::DICT, out),
        DictValue::String(s) => write_atom(out, fourcc::STRV, s.as_bytes()),
        DictValue::Data(bytes) => write_atom(out, fourcc::DATV, bytes),
        DictValue::Number(n) => n.encode_atom(out),
        DictValue::Bool(b) => write_atom(out, fourcc::BULV, &[if *b { 1u8 } else { 0u8 }]),
        DictValue::FormatDesc(fd) => fd.encode(out),
    }
}

fn decode_dict_value(buf: &[u8]) -> Result<DictValue> {
    let (magic, payload, _rest) = read_atom(buf)?;
    match magic {
        fourcc::DICT => {
            let (d, _) = CmDict::decode_with_magic(buf, fourcc::DICT)?;
            Ok(DictValue::Dict(d))
        }
        fourcc::STRV => Ok(DictValue::String(
            String::from_utf8_lossy(payload).into_owned(),
        )),
        fourcc::DATV => Ok(DictValue::Data(payload.to_vec())),
        fourcc::NMBV => Ok(DictValue::Number(CmNumber::decode_payload(payload)?)),
        fourcc::BULV => {
            if payload.is_empty() {
                return Err(UsbIosError::Truncated {
                    expected: 1,
                    actual: 0,
                });
            }
            Ok(DictValue::Bool(payload[0] == 1))
        }
        fourcc::FDSC => {
            let (fd, _) = FormatDescription::decode(buf)?;
            Ok(DictValue::FormatDesc(Box::new(fd)))
        }
        other => Err(UsbIosError::MalformedData(format!(
            "unsupported dict value FourCC 0x{other:08X} ({})",
            fourcc_display(other)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cm_time_roundtrip_24_bytes_le() {
        let t = CmTime::valid_nanos(123_456_789_000);
        let bytes = t.to_le_bytes();
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[8..12], &1_000_000_000u32.to_le_bytes());
        assert_eq!(&bytes[12..16], &1u32.to_le_bytes());
        let parsed = CmTime::from_le_bytes(&bytes).unwrap();
        assert_eq!(parsed, t);
        assert_eq!(parsed.to_micros(), 123_456_789);
    }

    #[test]
    fn asbd_ranged_56_bytes_matches_fun_10020830() {
        let asbd = AudioStreamBasicDescription::default_lpcm_48k();
        let raw = asbd.to_ranged_56_bytes();
        assert_eq!(raw.len(), 56);
        assert_eq!(f64::from_le_bytes(raw[0..8].try_into().unwrap()), 48_000.0);
        assert_eq!(u32::from_le_bytes(raw[8..12].try_into().unwrap()), fourcc::LPCM);
        assert_eq!(u32::from_le_bytes(raw[12..16].try_into().unwrap()), 0x0C);
        assert_eq!(u32::from_le_bytes(raw[28..32].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(raw[32..36].try_into().unwrap()), 16);
        assert_eq!(f64::from_le_bytes(raw[40..48].try_into().unwrap()), 48_000.0);
        assert_eq!(f64::from_le_bytes(raw[48..56].try_into().unwrap()), 48_000.0);
    }

    #[test]
    fn dict_string_and_index_roundtrip() {
        let mut nested = CmDict::new();
        nested.push_str("Width", DictValue::Number(CmNumber::F64(2560.0)));
        nested.push_str("Height", DictValue::Number(CmNumber::F64(1440.0)));

        let mut root = CmDict::new();
        root.push_str("Valeria", DictValue::Bool(false));
        root.push_str("DisplaySize", DictValue::Dict(nested));
        root.push_str("Error", DictValue::Number(CmNumber::I32(0)));
        root.push_str("deviceUID", DictValue::String("Valeria".into()));
        root.push_str("blob", DictValue::Data(vec![1, 2, 3, 4]));

        let encoded = root.encode();
        let (decoded, rest) = CmDict::decode(&encoded).unwrap();
        assert!(rest.is_empty());
        assert_eq!(decoded, root);
    }
}
