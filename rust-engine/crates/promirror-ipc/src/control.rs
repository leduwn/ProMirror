use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use windows::core::{Error, PCWSTR, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};

use crate::vcam_shm::VCAM_FMT_YUY2;

pub const MAGIC_CONTROL_BLOCK: u32 = 0x504D_4354; // "PMCT"

pub fn control_shm_name(session: &str) -> String {
    format!("Local\\ProMirror_Ctrl_{session}")
}

/// Cross-architecture (i686 C#/Rust <-> x86_64 Rust Engine) atomic control & telemetry block.
/// Zero locks, zero allocation, exact same layout on 32-bit and 64-bit Windows.
#[repr(C, align(64))]
pub struct EngineControlBlock {
    pub magic: u32,
    pub version: u32,
    /// Target Win32 HWND (e.g. ProMirror's `DisplayCtrliOS.Handle`) where x64 engine embeds DXGI Flip-Model view.
    /// 0 means no active mirror window (hide embedded renderer).
    pub target_hwnd: AtomicU64,
    /// GPU rotation steps: 0=0°, 1=90° CW, 2=180°, 3=270° CW.
    pub rotation: AtomicI32,
    /// 1 = publish frames to Windows 11 Virtual Camera (`ProMirror Video`), 0 = off.
    pub vcam_enabled: AtomicU32,
    /// Virtual camera output width (default 1920).
    pub vcam_width: AtomicU32,
    /// Virtual camera output height (default 1080).
    pub vcam_height: AtomicU32,
    /// 1 = NV12, 2 = YUY2 (default YUY2: fastest GPU 1-pass readback & sharp in TikTok LIVE Studio).
    pub vcam_format: AtomicU32,
    /// 1 = mute WASAPI audio, 0 = unmuted.
    pub audio_muted: AtomicU32,
    /// Volume as f32::to_bits() (default 1.0).
    pub audio_volume_bits: AtomicU32,
    /// 1 = request clean shutdown of x64 engine.
    pub shutdown_requested: AtomicU32,

    // --- Live telemetry written by x64 engine (readable by ProMirror UI) ---
    pub rx_fps_x10: AtomicU32,
    pub out_fps_x10: AtomicU32,
    pub decode_ms_x100: AtomicU32,
    pub gpu_ms_x100: AtomicU32,
    pub video_width: AtomicU32,
    pub video_height: AtomicU32,
    pub hw_decode_active: AtomicU32,
    pub vcam_active: AtomicU32,
    pub host_pid: AtomicU32,
    pub engine_pid: AtomicU32,
    /// Real-time GPU color grading (applied to both Preview and Virtual Camera):
    /// - `color_brightness`: signed percent offset (-50..+50, default 0; PUBG=+4, EyeCare=-3)
    /// - `color_contrast`: percent scale (50..150, default 100; PUBG=108, EyeCare=96)
    /// - `color_saturation`: percent scale (0..200, default 100; PUBG=117, EyeCare=92)
    /// - `color_warmth`: signed temperature (-50..+50, default 0; PUBG=-3, EyeCare=+18)
    /// - `color_sharpness`: CAS sharpening percent (0..100, default 12; PUBG=22, EyeCare=10)
    pub color_brightness: AtomicI32,
    pub color_contrast: AtomicU32,
    pub color_saturation: AtomicU32,
    pub color_warmth: AtomicI32,
    pub color_sharpness: AtomicU32,
    /// Automatic stream-level rotation from iOS USB CoreMedia metadata (0=0°, 1=90° CW, 2=180°, 3=270° CW).
    /// AirPlay always keeps this at 0 (AirPlay rotates pixels directly in the H.264 bitstream).
    pub stream_rotation: AtomicI32,
    pub _pad: [u32; 1],
}

const _: () = {
    assert!(size_of::<EngineControlBlock>() == 128);
};

pub struct SharedControlBlock {
    mapping: HANDLE,
    view: *mut EngineControlBlock,
}

unsafe impl Send for SharedControlBlock {}
unsafe impl Sync for SharedControlBlock {}

impl SharedControlBlock {
    pub fn create_or_open(session: &str) -> Result<Self> {
        let name = control_shm_name(session);
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain(Some(0)).collect();
        unsafe {
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                size_of::<EngineControlBlock>() as u32,
                PCWSTR(wide.as_ptr()),
            )?;
            let existed = windows::Win32::Foundation::GetLastError()
                == windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
            let view = MapViewOfFile(
                mapping,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                size_of::<EngineControlBlock>(),
            );
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                return Err(err);
            }
            let ptr = view.Value as *mut EngineControlBlock;
            if !existed || (*ptr).magic != MAGIC_CONTROL_BLOCK {
                std::ptr::write_bytes(ptr as *mut u8, 0, size_of::<EngineControlBlock>());
                (*ptr).magic = MAGIC_CONTROL_BLOCK;
                (*ptr).version = 1;
                (*ptr).vcam_enabled.store(1, Ordering::Release);
                (*ptr).vcam_width.store(1920, Ordering::Release);
                (*ptr).vcam_height.store(1080, Ordering::Release);
                (*ptr).vcam_format.store(VCAM_FMT_YUY2, Ordering::Release);
                (*ptr)
                    .audio_volume_bits
                    .store(1.0f32.to_bits(), Ordering::Release);
                (*ptr).color_brightness.store(0, Ordering::Release);
                (*ptr).color_contrast.store(100, Ordering::Release);
                (*ptr).color_saturation.store(100, Ordering::Release);
                (*ptr).color_warmth.store(0, Ordering::Release);
                (*ptr).color_sharpness.store(12, Ordering::Release);
            }
            Ok(Self { mapping, view: ptr })
        }
    }

    pub fn open_existing(session: &str) -> Result<Self> {
        let name = control_shm_name(session);
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain(Some(0)).collect();
        unsafe {
            let mapping = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(wide.as_ptr()))?;
            let view = MapViewOfFile(
                mapping,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                size_of::<EngineControlBlock>(),
            );
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                return Err(err);
            }
            let ptr = view.Value as *mut EngineControlBlock;
            Ok(Self { mapping, view: ptr })
        }
    }

    #[inline]
    pub fn block(&self) -> &EngineControlBlock {
        unsafe { &*self.view }
    }
}

impl Drop for SharedControlBlock {
    fn drop(&mut self) {
        if !self.view.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut _,
                });
            }
            self.view = null_mut();
        }
        unsafe {
            let _ = CloseHandle(self.mapping);
        }
    }
}
