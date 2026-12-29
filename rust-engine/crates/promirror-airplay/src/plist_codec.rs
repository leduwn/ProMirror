//! Pure-Rust Apple Binary Plist (`bplist00`) codec for AirPlay `/info` and `SETUP`.

use std::io::Cursor;

use plist::{Dictionary, Value};

/// Standard AirPlay 1 Screen Mirroring feature bitmask (`0x5A7FFEE6`).
pub const AIRPLAY_DEFAULT_FEATURES: u64 = 0x5A7F_FEE6;

/// Display capability profile advertised in `GET /info` `displays` array.
/// Controls the resolution and framerate iOS selects for AirPlay Screen Mirroring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayProfile {
    pub width_pixels: u32,
    pub height_pixels: u32,
    pub max_fps: u32,
    pub overscanned: bool,
    pub rotation: bool,
}

impl DisplayProfile {
    /// Square 720P @ 60 FPS box (landscape 1280x592, portrait 592x1280).
    pub fn hd_720p_60() -> Self {
        Self {
            width_pixels: 1280,
            height_pixels: 1280,
            max_fps: 60,
            overscanned: false,
            rotation: true,
        }
    }

    /// Square 1080P @ 60 FPS box (landscape 1920x888, portrait 888x1920).
    pub fn hd_1080p_60() -> Self {
        Self {
            width_pixels: 1920,
            height_pixels: 1920,
            max_fps: 60,
            overscanned: false,
            rotation: true,
        }
    }

    /// Square 2K @ 60 FPS box (landscape 2560x1184, portrait 1184x2560).
    pub fn qhd_2k_60() -> Self {
        Self {
            width_pixels: 2560,
            height_pixels: 2560,
            max_fps: 60,
            overscanned: false,
            rotation: true,
        }
    }

    pub fn uhd_4k_60() -> Self {
        Self {
            width_pixels: 3840,
            height_pixels: 3840,
            max_fps: 60,
            overscanned: false,
            rotation: true,
        }
    }
}

impl Default for DisplayProfile {
    fn default() -> Self {
        Self::qhd_2k_60()
    }
}

#[derive(Debug, Clone)]
pub struct ServerInfoConfig {
    pub mac_address: String,
    pub service_name: String,
    pub ed25519_public_key: [u8; 32],
    pub pi_uuid: String,
    pub features: u64,
    pub display: DisplayProfile,
}

impl ServerInfoConfig {
    pub fn new(mac_address: impl Into<String>, service_name: impl Into<String>, pk: [u8; 32]) -> Self {
        Self {
            mac_address: mac_address.into(),
            service_name: service_name.into(),
            ed25519_public_key: pk,
            pi_uuid: "2e388006-13ba-4041-9a67-25dd4a43d536".to_string(),
            features: AIRPLAY_DEFAULT_FEATURES,
            display: DisplayProfile::default(),
        }
    }
}

/// Checks whether a `GET /info` request asks exclusively for `txtAirPlay`
/// (either via URI query or inside a binary/XML plist body `{ "qualifier": ["txtAirPlay"] }`).
pub fn info_request_wants_txt_only(uri: &str, body: &[u8]) -> bool {
    if uri.contains("txtAirPlay") {
        return true;
    }
    if body.is_empty() {
        return false;
    }
    let Ok(val) = Value::from_reader(Cursor::new(body)) else {
        return false;
    };
    let Some(dict) = val.as_dictionary() else {
        return false;
    };
    let Some(arr) = dict.get("qualifier").and_then(Value::as_array) else {
        return false;
    };
    arr.iter()
        .any(|v| v.as_string() == Some("txtAirPlay"))
}

/// Encodes `GET /info` response as Apple Binary Plist (`bplist00`), including the
/// `displays` capability array (enables 2K / 1080p @ 60 FPS on iOS 15–27).
pub fn build_server_info_bplist(cfg: &ServerInfoConfig) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    root.insert("deviceID".into(), Value::String(cfg.mac_address.clone()));
    root.insert("macAddress".into(), Value::String(cfg.mac_address.clone()));
    root.insert("model".into(), Value::String("AppleTV3,2C".into()));
    root.insert("name".into(), Value::String(cfg.service_name.clone()));
    root.insert("features".into(), Value::Integer(cfg.features.into()));
    root.insert("pi".into(), Value::String(cfg.pi_uuid.clone()));
    root.insert("vv".into(), Value::Integer(2u64.into()));
    root.insert("statusFlags".into(), Value::Integer(68u64.into()));
    root.insert("keepAliveLowPower".into(), Value::Integer(1u64.into()));
    root.insert("sourceVersion".into(), Value::String("350.2".into()));
    root.insert("keepAliveSendStatsAsBody".into(), Value::Boolean(true));
    root.insert("pk".into(), Value::Data(cfg.ed25519_public_key.to_vec()));
    root.insert("initialVolume".into(), Value::Real(0.0));

    let mut disp0 = Dictionary::new();
    disp0.insert(
        "uuid".into(),
        Value::String("e5f7a68d-7b0f-4305-984b-974f677a150b".into()),
    );
    disp0.insert(
        "widthPixels".into(),
        Value::Integer((cfg.display.width_pixels as u64).into()),
    );
    disp0.insert(
        "heightPixels".into(),
        Value::Integer((cfg.display.height_pixels as u64).into()),
    );
    disp0.insert(
        "width".into(),
        Value::Integer((cfg.display.width_pixels as u64).into()),
    );
    disp0.insert(
        "height".into(),
        Value::Integer((cfg.display.height_pixels as u64).into()),
    );
    disp0.insert("widthPhysical".into(), Value::Boolean(false));
    disp0.insert("heightPhysical".into(), Value::Boolean(false));
    disp0.insert("overscanned".into(), Value::Boolean(cfg.display.overscanned));
    disp0.insert("rotation".into(), Value::Boolean(cfg.display.rotation));
    disp0.insert("features".into(), Value::Integer(14u64.into()));
    disp0.insert(
        "maxFPS".into(),
        Value::Integer((cfg.display.max_fps.max(30) as u64).into()),
    );
    disp0.insert(
        "refreshRate".into(),
        Value::Real(1.0 / (cfg.display.max_fps.max(30) as f64)),
    );
    root.insert("displays".into(), Value::Array(vec![Value::Dictionary(disp0)]));

    let mut lat0 = Dictionary::new();
    lat0.insert("type".into(), Value::Integer(100u64.into()));
    lat0.insert("audioType".into(), Value::String("default".into()));
    lat0.insert("inputLatencyMicros".into(), Value::Integer(0u64.into()));
    lat0.insert("outputLatencyMicros".into(), Value::Integer(0u64.into()));
    root.insert("audioLatencies".into(), Value::Array(vec![Value::Dictionary(lat0)]));

    let mut fmt0 = Dictionary::new();
    fmt0.insert("type".into(), Value::Integer(100u64.into()));
    fmt0.insert("audioInputFormats".into(), Value::Integer(0x03ff_fffcu64.into()));
    fmt0.insert("audioOutputFormats".into(), Value::Integer(0x03ff_fffcu64.into()));
    root.insert("audioFormats".into(), Value::Array(vec![Value::Dictionary(fmt0)]));

    encode_bplist(&Value::Dictionary(root))
}

/// Encodes `GET /info` with `txtAirPlay` DNS-SD TXT byte payload wrapped in Binary Plist.
pub fn build_txt_airplay_bplist(txt_bytes: &[u8]) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    root.insert("txtAirPlay".into(), Value::Data(txt_bytes.to_vec()));
    encode_bplist(&Value::Dictionary(root))
}

/// Encodes `SETUP` Phase 1 response (before `streams` are opened): returns `eventPort` & `timingPort`.
pub fn build_setup_phase1_response_bplist(
    event_port: u16,
    timing_port: u16,
) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    root.insert("eventPort".into(), Value::Integer((event_port as u64).into()));
    root.insert("timingPort".into(), Value::Integer((timing_port as u64).into()));
    encode_bplist(&Value::Dictionary(root))
}

/// Encodes `SETUP` response for Video Mirroring stream (`type = 110`).
pub fn build_setup_video_response_bplist(
    video_port: u16,
    event_port: u16,
    timing_port: u16,
) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    root.insert("eventPort".into(), Value::Integer((event_port as u64).into()));
    root.insert("timingPort".into(), Value::Integer((timing_port as u64).into()));

    let mut s_vid = Dictionary::new();
    s_vid.insert("type".into(), Value::Integer(110u64.into()));
    s_vid.insert("dataPort".into(), Value::Integer((video_port as u64).into()));
    root.insert("streams".into(), Value::Array(vec![Value::Dictionary(s_vid)]));
    encode_bplist(&Value::Dictionary(root))
}

/// Encodes `SETUP` response for RAOP Audio stream (`type = 96`).
pub fn build_setup_audio_response_bplist(
    audio_data_port: u16,
    audio_control_port: u16,
) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    let mut s_aud = Dictionary::new();
    s_aud.insert("type".into(), Value::Integer(96u64.into()));
    s_aud.insert(
        "dataPort".into(),
        Value::Integer((audio_data_port as u64).into()),
    );
    s_aud.insert(
        "controlPort".into(),
        Value::Integer((audio_control_port as u64).into()),
    );
    root.insert("streams".into(), Value::Array(vec![Value::Dictionary(s_aud)]));
    encode_bplist(&Value::Dictionary(root))
}

/// Encodes combined `SETUP` response Binary Plist advertising video/audio/timing ports.
/// `audio_ports` holds the audio data port and control port.
pub fn build_setup_response_bplist(
    video_port: u16,
    audio_ports: Option<(u16, u16)>,
    timing_port: u16,
    event_port: u16,
) -> Result<Vec<u8>, plist::Error> {
    let mut root = Dictionary::new();
    root.insert("eventPort".into(), Value::Integer((event_port as u64).into()));
    root.insert("timingPort".into(), Value::Integer((timing_port as u64).into()));

    let mut streams = Vec::new();
    let mut s_vid = Dictionary::new();
    s_vid.insert("type".into(), Value::Integer(110u64.into()));
    s_vid.insert("dataPort".into(), Value::Integer((video_port as u64).into()));
    streams.push(Value::Dictionary(s_vid));

    if let Some((data_port, control_port)) = audio_ports {
        let mut s_aud = Dictionary::new();
        s_aud.insert("type".into(), Value::Integer(96u64.into()));
        s_aud.insert("dataPort".into(), Value::Integer((data_port as u64).into()));
        s_aud.insert(
            "controlPort".into(),
            Value::Integer((control_port as u64).into()),
        );
        streams.push(Value::Dictionary(s_aud));
    }

    root.insert("streams".into(), Value::Array(streams));
    encode_bplist(&Value::Dictionary(root))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupStreamSpec {
    pub stream_type: u64,
    pub stream_connection_id: Option<u64>,
    /// Audio compression type (`ct`): `1 = PCM`, `2 = ALAC`, `4 = AAC`, `8 = AAC-ELD`.
    pub compression_type: Option<u64>,
    /// Audio samples per frame (`spf`, typically `480` for AAC-ELD or `352` for ALAC).
    pub samples_per_frame: Option<u64>,
    /// Audio sample rate (`sr`, typically `44100`).
    pub sample_rate: Option<u64>,
    /// Client-side audio control port (`controlPort`).
    pub control_port: Option<u16>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSetupRequest {
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub model: Option<String>,
    pub os_version: Option<String>,
    pub eiv: Option<[u8; 16]>,
    pub ekey: Option<Vec<u8>>,
    pub timing_port: Option<u16>,
    pub timing_protocol: Option<String>,
    pub stream_connection_id: Option<u64>,
    pub stream_types: Vec<u64>,
    pub streams: Vec<SetupStreamSpec>,
}

/// Parses an inbound AirPlay `SETUP` Binary or XML Plist body from an iPhone/iPad.
pub fn parse_setup_request(body: &[u8]) -> Result<ParsedSetupRequest, plist::Error> {
    let val = Value::from_reader(Cursor::new(body))?;
    let mut out = ParsedSetupRequest::default();
    let Some(dict) = val.as_dictionary() else {
        return Ok(out);
    };

    out.device_id = dict.get("deviceID").and_then(Value::as_string).map(str::to_string);
    out.device_name = dict.get("name").and_then(Value::as_string).map(str::to_string);
    out.model = dict.get("model").and_then(Value::as_string).map(str::to_string);
    out.os_version = dict.get("osVersion").and_then(Value::as_string).map(str::to_string);
    out.timing_port = dict
        .get("timingPort")
        .and_then(Value::as_unsigned_integer)
        .and_then(|v| u16::try_from(v).ok());
    out.timing_protocol = dict
        .get("timingProtocol")
        .and_then(Value::as_string)
        .map(str::to_string);

    if let Some(eiv_bytes) = dict.get("eiv").and_then(Value::as_data) {
        if eiv_bytes.len() == 16 {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(eiv_bytes);
            out.eiv = Some(arr);
        }
    }
    if let Some(ekey_bytes) = dict.get("ekey").and_then(Value::as_data) {
        out.ekey = Some(ekey_bytes.to_vec());
    }

    if let Some(streams) = dict.get("streams").and_then(Value::as_array) {
        for s in streams {
            if let Some(sd) = s.as_dictionary() {
                let mut spec = SetupStreamSpec::default();
                if let Some(t) = sd.get("type").and_then(Value::as_unsigned_integer) {
                    spec.stream_type = t;
                    out.stream_types.push(t);
                }
                if let Some(cid) = sd
                    .get("streamConnectionID")
                    .and_then(Value::as_unsigned_integer)
                {
                    spec.stream_connection_id = Some(cid);
                    out.stream_connection_id = Some(cid);
                }
                spec.compression_type = sd.get("ct").and_then(Value::as_unsigned_integer);
                spec.samples_per_frame = sd.get("spf").and_then(Value::as_unsigned_integer);
                spec.sample_rate = sd.get("sr").and_then(Value::as_unsigned_integer);
                spec.control_port = sd
                    .get("controlPort")
                    .and_then(Value::as_unsigned_integer)
                    .and_then(|v| u16::try_from(v).ok());
                out.streams.push(spec);
            }
        }
    }
    Ok(out)
}

/// Parses optional `streams` array from a `TEARDOWN` request body (per-stream teardown).
/// Empty return means full session teardown.
pub fn parse_teardown_stream_types(body: &[u8]) -> Vec<u64> {
    if body.is_empty() {
        return Vec::new();
    }
    let Ok(val) = Value::from_reader(Cursor::new(body)) else {
        return Vec::new();
    };
    let Some(streams) = val
        .as_dictionary()
        .and_then(|d| d.get("streams"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    streams
        .iter()
        .filter_map(|s| s.as_dictionary()?.get("type")?.as_unsigned_integer())
        .collect()
}

fn encode_bplist(val: &Value) -> Result<Vec<u8>, plist::Error> {
    let mut out = Vec::with_capacity(512);
    val.to_writer_binary(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_info_bplist_roundtrips_with_expected_fields() {
        let cfg = ServerInfoConfig::new("AA:BB:CC:DD:EE:FF", "ProMirror[TEST]", [0x42; 32]);
        let bytes = build_server_info_bplist(&cfg).unwrap();
        assert!(bytes.starts_with(b"bplist00"));

        let parsed = Value::from_reader(Cursor::new(&bytes)).unwrap();
        let d = parsed.as_dictionary().unwrap();
        assert_eq!(d.get("name").and_then(Value::as_string), Some("ProMirror[TEST]"));
        assert_eq!(
            d.get("features").and_then(Value::as_unsigned_integer),
            Some(AIRPLAY_DEFAULT_FEATURES)
        );
        assert_eq!(d.get("pk").and_then(Value::as_data).map(<[u8]>::len), Some(32));
    }

    #[test]
    fn setup_request_and_response_bplist_parse_cleanly() {
        let mut req = Dictionary::new();
        req.insert("name".into(), Value::String("iPhone 16 Pro".into()));
        req.insert("model".into(), Value::String("iPhone17,1".into()));
        req.insert("eiv".into(), Value::Data(vec![0x11; 16]));
        req.insert("ekey".into(), Value::Data(vec![0x22; 72]));
        let mut s = Dictionary::new();
        s.insert("type".into(), Value::Integer(110u64.into()));
        s.insert("streamConnectionID".into(), Value::Integer(123456789u64.into()));
        req.insert("streams".into(), Value::Array(vec![Value::Dictionary(s)]));

        let raw = encode_bplist(&Value::Dictionary(req)).unwrap();
        let parsed = parse_setup_request(&raw).unwrap();
        assert_eq!(parsed.device_name.as_deref(), Some("iPhone 16 Pro"));
        assert_eq!(parsed.model.as_deref(), Some("iPhone17,1"));
        assert_eq!(parsed.eiv, Some([0x11; 16]));
        assert_eq!(parsed.ekey.as_ref().map(Vec::len), Some(72));
        assert_eq!(parsed.stream_connection_id, Some(123456789));
        assert_eq!(parsed.stream_types, vec![110]);

        let resp = build_setup_response_bplist(36000, Some((36001, 36007)), 36002, 0).unwrap();
        assert!(resp.starts_with(b"bplist00"));
    }
}
