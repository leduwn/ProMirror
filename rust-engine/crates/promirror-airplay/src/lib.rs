//! Pure-Rust 64-bit AirPlay Mirroring protocol & session engine.
//!
//! - `rtsp`: Bounded streaming RTSP/1.0 & HTTP/1.1 parser and response serializer.
//! - `plist_codec`: Pure-Rust Apple binary plist (`bplist00`) encoder/decoder for `/info` & `SETUP`.
//! - `crypto`: Ed25519/X25519 Pair-Setup & Pair-Verify, AES-128-CTR video stream cipher,
//!   and an explicit `FairPlayProvider` boundary trait.
//! - `mirror_framing`: 128-byte AirPlay Mirroring TCP stream demuxer + AVCC/avcC -> Annex-B converter.
//! - `rtp_audio`: Strict RFC 3550 RTP audio packet parser with CSRC/extension/padding support.
//! - `discovery`: DNS-SD TXT builders and dynamic 64-bit Apple Bonjour (`dnssd.dll`) advertiser.
//! - `session`: Full TCP/UDP AirPlay RTSP control + Mirroring Video + RAOP Audio session engine.

pub mod audio_decoder;
pub mod crypto;
pub mod discovery;
pub mod mirror_framing;
pub mod plist_codec;
pub mod rtp_audio;
pub mod rtsp;
pub mod session;
