//! Pure-Rust 64-bit AirPlay Mirroring protocol building blocks.
//!
//! Step 1 of the incremental migration off legacy 32-bit C/C++ DLLs:
//! - `rtsp`: Bounded streaming RTSP/1.0 & HTTP/1.1 parser and response serializer.
//! - `plist_codec`: Pure-Rust Apple binary plist (`bplist00`) encoder/decoder for `/info` & `SETUP`.
//! - `crypto`: Ed25519/X25519 Pair-Setup & Pair-Verify, AES-128-CTR video stream cipher,
//!   and an explicit `FairPlayProvider` boundary trait.
//! - `mirror_framing`: 128-byte AirPlay Mirroring TCP stream demuxer + AVCC/avcC -> Annex-B converter.
//! - `rtp_audio`: Strict RFC 3550 RTP audio packet parser with CSRC/extension/padding support.

pub mod crypto;
pub mod mirror_framing;
pub mod plist_codec;
pub mod rtp_audio;
pub mod rtsp;
