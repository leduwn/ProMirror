use std::mem::{align_of, size_of};
use std::sync::atomic::AtomicU64;

pub const MAGIC_VIDEO_RING: u32 = 0x504D_5256; // "PMRV"
pub const MAGIC_AUDIO_RING: u32 = 0x504D_5241; // "PMRA"
pub const IPC_VERSION: u32 = 1;

pub const FLAG_ACTIVE: u32 = 1 << 0;
pub const FLAG_SHUTDOWN: u32 = 1 << 1;

/// Packet kinds carried inside the shared-memory ring buffer.
pub const KIND_H264_EXTRADATA: u32 = 1;
pub const KIND_H264_AU: u32 = 2;
pub const KIND_HEVC_AU: u32 = 3;
pub const KIND_PCM_AUDIO: u32 = 4;
pub const KIND_STREAM_RESET: u32 = 5;
pub const KIND_WINDOW_INFO: u32 = 6;
/// Internal sentinel written at the tail when the remaining space is too small
/// for the next packet; consumer skips straight to offset 0.
pub const KIND_WRAP_PAD: u32 = 0xFFFF_FFFF;

pub const PKT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const PKT_FLAG_AVCC_FORMAT: u32 = 1 << 1;
/// The standalone receiver must restart decoding from an IDR after a gap or format change.
pub const PKT_FLAG_DISCONTINUITY: u32 = 1 << 2;

/// Fixed-size cross-architecture (i686 <-> x86_64) ring buffer header.
/// Placed at offset 0 of the shared memory mapping; payload ring starts at byte 128.
#[repr(C, align(64))]
pub struct RingHeader {
    pub magic: u32,
    pub version: u32,
    pub capacity: u32,
    pub flags: u32,
    pub write_pos: AtomicU64,
    pub _pad1: [u8; 40],
    pub read_pos: AtomicU64,
    pub dropped_packets: AtomicU64,
    pub _pad2: [u8; 48],
}

/// Fixed-size cross-architecture packet header (40 bytes, 8-byte aligned).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PacketHeader {
    pub kind: u32,
    pub flags: u32,
    pub payload_len: u32,
    pub width_or_rate: u32,
    pub height_or_ch: u32,
    pub _reserved: u32,
    pub pts_us: i64,
    pub capture_qpc: i64,
}

const _: () = {
    assert!(size_of::<RingHeader>() == 128);
    assert!(align_of::<RingHeader>() == 64);
    assert!(size_of::<PacketHeader>() == 40);
};

#[inline]
pub const fn align_up_8(n: usize) -> usize {
    (n + 7) & !7
}

pub fn video_shm_name(session: &str) -> String {
    format!("Local\\ProMirror_VideoRing_{}", session)
}

pub fn audio_shm_name(session: &str) -> String {
    format!("Local\\ProMirror_AudioRing_{}", session)
}

pub fn video_event_name(session: &str) -> String {
    format!("Local\\ProMirror_VideoEvent_{}", session)
}

pub fn audio_event_name(session: &str) -> String {
    format!("Local\\ProMirror_AudioEvent_{}", session)
}
