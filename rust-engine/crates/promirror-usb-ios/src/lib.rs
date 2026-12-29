//! Pure-Rust 64-bit Apple iOS USB QuickTime CoreMedia (CMIO) receiver.
//!
//! Implements the exact little-endian CMIO USB wire protocol verified against
//! `libwxaus.dll` and Apple's QuickTime CoreMedia USB screen capture interface.
//! See [`PROTOCOL_SPEC.md`](../PROTOCOL_SPEC.md) for verified byte layouts.

pub mod cm_types;
pub mod fdsc;
pub mod libusb0_transport;
pub mod packets;
pub mod sbuf;
pub mod session;
pub mod usb_transport;
pub mod usbmux_lockdown;

use std::fmt;

/// Unified error type for CMIO USB protocol parsing, encoding, and transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbIosError {
    /// Input buffer ended before the declared atom/packet length.
    Truncated { expected: usize, actual: usize },
    /// Atom or packet magic did not match the expected FourCC.
    UnexpectedMagic { expected: u32, actual: u32 },
    /// Declared length field is smaller than the minimum header size or exceeds limits.
    InvalidLength { len: u32, reason: &'static str },
    /// Malformed dictionary, number tag, AVCC/avcC, or sample buffer structure.
    MalformedData(String),
    /// USB device discovery, driver, or bulk I/O error.
    Transport(String),
}

impl fmt::Display for UsbIosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { expected, actual } => {
                write!(f, "truncated CMIO data: expected {expected} bytes, got {actual}")
            }
            Self::UnexpectedMagic { expected, actual } => {
                write!(
                    f,
                    "unexpected CMIO FourCC: expected 0x{expected:08X} ({}), got 0x{actual:08X} ({})",
                    cm_types::fourcc_display(*expected),
                    cm_types::fourcc_display(*actual),
                )
            }
            Self::InvalidLength { len, reason } => {
                write!(f, "invalid CMIO length {len}: {reason}")
            }
            Self::MalformedData(msg) => write!(f, "malformed CMIO payload: {msg}"),
            Self::Transport(msg) => write!(f, "USB transport error: {msg}"),
        }
    }
}

impl std::error::Error for UsbIosError {}

pub type Result<T> = std::result::Result<T, UsbIosError>;
