use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{fence, AtomicI64, AtomicU32, AtomicU64, Ordering};

use windows::core::{Error, PCWSTR, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_TEMPORARY, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY, PAGE_READWRITE,
};

use crate::ring::{qpc_delta_ms, qpc_now};

pub const VCAM_SHM_MAGIC: u32 = 0x504D_5643; // "PMVC"
pub const VCAM_SHM_VERSION: u32 = 1;
pub const VCAM_SLOT_COUNT: usize = 3;
/// 8 MiB per slot -> comfortably fits up to 2560x1440 YUY2 (7.37 MB) or 2560x1440 NV12 (5.53 MB).
pub const VCAM_MAX_SLOT_BYTES: usize = 8 * 1024 * 1024;
pub const VCAM_HEADER_STRIDE: usize = 4096;
pub const VCAM_TOTAL_BYTES: usize = VCAM_HEADER_STRIDE + VCAM_SLOT_COUNT * VCAM_MAX_SLOT_BYTES;

pub const VCAM_FMT_NV12: u32 = 1;
pub const VCAM_FMT_YUY2: u32 = 2;

pub const VCAM_MAX_CAMERAS: usize = 4;
pub const VCAM_GLOBAL_SHM_NAME: &str = "Global\\ProMirror_VCam_Frames";
pub const VCAM_BACKING_FILE_DIR: &str = "C:\\ProgramData\\ProMirror";
pub const VCAM_BACKING_FILE_PATH: &str = "C:\\ProgramData\\ProMirror\\vcam_frames.shm";
pub const VCAM_LAST_DEVICE_SIZE_PATH: &str = "C:\\ProgramData\\ProMirror\\last_device_size.txt";

pub fn vcam_global_shm_name(slot: usize) -> String {
    if slot == 0 {
        VCAM_GLOBAL_SHM_NAME.to_string()
    } else {
        format!("{VCAM_GLOBAL_SHM_NAME}_{}", slot + 1)
    }
}

pub fn vcam_backing_file_path(slot: usize) -> PathBuf {
    if slot == 0 {
        PathBuf::from(VCAM_BACKING_FILE_PATH)
    } else {
        PathBuf::from(format!(
            "{VCAM_BACKING_FILE_DIR}\\vcam_frames_{}.shm",
            slot + 1
        ))
    }
}

pub fn vcam_last_device_size_path(slot: usize) -> PathBuf {
    if slot == 0 {
        PathBuf::from(VCAM_LAST_DEVICE_SIZE_PATH)
    } else {
        PathBuf::from(format!(
            "{VCAM_BACKING_FILE_DIR}\\last_device_size_{}.txt",
            slot + 1
        ))
    }
}

/// SDDL granting:
/// - SYSTEM (SY) + Administrators (BA) + Creator Owner (OW): Full control
/// - Authenticated Users (AU) + LOCAL SERVICE (LS, Windows FrameServer): Read/Write
///   (so FrameServer can write `consumer_heartbeat_qpc` for on-demand GPU VCam export!)
/// - ALL APPLICATION PACKAGES (AC, S-1-15-2-1): Read
const VCAM_SDDL: &str =
    "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;AU)(A;;GRGW;;;LS)(A;;GR;;;AC)";

#[repr(C, align(64))]
pub struct VcamSlotMeta {
    /// Seqlock counter: odd while writer is mutating this slot, even when committed.
    pub seqlock: AtomicU64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    pub full_range: u32,
    pub data_len: u32,
    pub pts_100ns: i64,
    pub frame_id: u64,
    pub _pad: [u64; 2],
}

#[repr(C, align(64))]
pub struct VcamShmHeader {
    pub magic: u32,
    pub version: u32,
    pub max_slot_bytes: u32,
    pub slot_count: u32,
    pub active_slot: AtomicU32,
    pub producer_pid: AtomicU32,
    pub frame_seq: AtomicU64,
    pub producer_heartbeat_qpc: AtomicI64,
    pub consumer_heartbeat_qpc: AtomicI64,
    pub native_width: AtomicU32,
    pub native_height: AtomicU32,
    pub consumer_width: AtomicU32,
    pub consumer_height: AtomicU32,
    pub consumer_format: AtomicU32,
    pub _pad0: [u32; 3],
    pub slots: [VcamSlotMeta; VCAM_SLOT_COUNT],
}

const _: () = {
    assert!(size_of::<VcamSlotMeta>() == 64);
    assert!(size_of::<VcamShmHeader>() <= VCAM_HEADER_STRIDE);
};

#[derive(Debug, Clone, Copy)]
pub struct VcamFrameMeta {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    pub full_range: bool,
    pub data_len: u32,
    pub pts_100ns: i64,
    pub frame_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcamTransportMode {
    GlobalSection,
    FileBacked,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

struct OwnedSecurityDescriptor {
    ptr: PSECURITY_DESCRIPTOR,
}

impl OwnedSecurityDescriptor {
    fn from_sddl(sddl: &str) -> Result<Self> {
        let wide = to_wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
        }
        Ok(Self { ptr: sd })
    }

    fn as_sa(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.ptr.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.ptr.0.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(self.ptr.0));
            }
        }
    }
}

/// Producer side (lives in `promirror-media` / `promirror-app`).
/// Automatically chooses `Global\ProMirror_VCam_Frames` when privileged, or falls back seamlessly
/// to coherent file-backed shared memory in `C:\ProgramData\ProMirror\vcam_frames.shm` for
/// standard non-admin Windows users so Session 0 FrameServer (`LOCAL SERVICE`) can always read it.
pub struct VcamShmWriter {
    file_handle: Option<HANDLE>,
    mapping: HANDLE,
    view: *mut u8,
    mode: VcamTransportMode,
    backing_path: Option<PathBuf>,
    next_slot: usize,
    frame_counter: u64,
}

unsafe impl Send for VcamShmWriter {}
unsafe impl Sync for VcamShmWriter {}

impl VcamShmWriter {
    pub fn open_default() -> Result<Self> {
        Self::open_slot(0)
    }

    pub fn open_slot(slot: usize) -> Result<Self> {
        let idx = slot.min(VCAM_MAX_CAMERAS - 1);
        let g = vcam_global_shm_name(idx);
        let p = vcam_backing_file_path(idx);
        Self::open_with_paths(&g, &p)
    }

    pub fn open_with_paths(global_name: &str, backing_file: &Path) -> Result<Self> {
        // 1. Try Global\ section (succeeds when elevated or when FrameServer already created it).
        if let Ok(writer) = Self::try_create_named_section(global_name) {
            return Ok(writer);
        }
        // 2. Universal non-admin path: coherent file-backed shared memory.
        Self::create_file_backed(backing_file)
    }

    pub fn try_create_named_section(name: &str) -> Result<Self> {
        let sd = OwnedSecurityDescriptor::from_sddl(VCAM_SDDL)?;
        let sa = sd.as_sa();
        let wide = to_wide(name);
        let size_hi = ((VCAM_TOTAL_BYTES as u64) >> 32) as u32;
        let size_lo = (VCAM_TOTAL_BYTES as u64 & 0xFFFF_FFFF) as u32;

        unsafe {
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&sa),
                PAGE_READWRITE,
                size_hi,
                size_lo,
                PCWSTR(wide.as_ptr()),
            )?;
            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, VCAM_TOTAL_BYTES);
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                return Err(err);
            }
            let writer = Self {
                file_handle: None,
                mapping,
                view: view.Value as *mut u8,
                mode: VcamTransportMode::GlobalSection,
                backing_path: None,
                next_slot: 0,
                frame_counter: 0,
            };
            writer.init_header();
            Ok(writer)
        }
    }

    pub fn create_file_backed(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let sd = OwnedSecurityDescriptor::from_sddl(VCAM_SDDL).ok();
        let sa = sd.as_ref().map(|s| s.as_sa());
        let wide = to_wide(&path.to_string_lossy());
        let size_hi = ((VCAM_TOTAL_BYTES as u64) >> 32) as u32;
        let size_lo = (VCAM_TOTAL_BYTES as u64 & 0xFFFF_FFFF) as u32;

        unsafe {
            let file = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                sa.as_ref().map(|s| s as *const SECURITY_ATTRIBUTES),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_TEMPORARY,
                HANDLE::default(),
            )?;

            let mapping = CreateFileMappingW(
                file,
                sa.as_ref().map(|s| s as *const SECURITY_ATTRIBUTES),
                PAGE_READWRITE,
                size_hi,
                size_lo,
                PCWSTR::null(),
            );
            let mapping = match mapping {
                Ok(h) => h,
                Err(e) => {
                    let _ = CloseHandle(file);
                    return Err(e);
                }
            };

            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, VCAM_TOTAL_BYTES);
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
                return Err(err);
            }

            let writer = Self {
                file_handle: Some(file),
                mapping,
                view: view.Value as *mut u8,
                mode: VcamTransportMode::FileBacked,
                backing_path: Some(path.to_path_buf()),
                next_slot: 0,
                frame_counter: 0,
            };
            writer.init_header();
            Ok(writer)
        }
    }

    pub fn mode(&self) -> VcamTransportMode {
        self.mode
    }

    pub fn backing_path(&self) -> Option<&Path> {
        self.backing_path.as_deref()
    }

    #[inline]
    fn header(&self) -> &VcamShmHeader {
        unsafe { &*(self.view as *const VcamShmHeader) }
    }

    #[inline]
    fn header_mut(&mut self) -> &mut VcamShmHeader {
        unsafe { &mut *(self.view as *mut VcamShmHeader) }
    }

    #[inline]
    fn slot_ptr_mut(&mut self, slot: usize) -> *mut u8 {
        unsafe { self.view.add(VCAM_HEADER_STRIDE + slot * VCAM_MAX_SLOT_BYTES) }
    }

    fn init_header(&self) {
        let hdr = unsafe { &mut *(self.view as *mut VcamShmHeader) };
        hdr.magic = VCAM_SHM_MAGIC;
        hdr.version = VCAM_SHM_VERSION;
        hdr.max_slot_bytes = VCAM_MAX_SLOT_BYTES as u32;
        hdr.slot_count = VCAM_SLOT_COUNT as u32;
        hdr.active_slot.store(0, Ordering::Release);
        hdr.producer_pid.store(std::process::id(), Ordering::Release);
        hdr.frame_seq.store(0, Ordering::Release);
        hdr.producer_heartbeat_qpc.store(qpc_now(), Ordering::Release);
        hdr.consumer_heartbeat_qpc.store(0, Ordering::Release);
        for slot in &mut hdr.slots {
            slot.seqlock.store(0, Ordering::Release);
            slot.width = 0;
            slot.height = 0;
            slot.stride = 0;
            slot.format = 0;
            slot.full_range = 0;
            slot.data_len = 0;
            slot.pts_100ns = 0;
            slot.frame_id = 0;
        }
    }

    /// Publishes a complete NV12 or YUY2 frame into the next triple-buffer slot lock-free.
    pub fn publish_frame(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
        full_range: bool,
        pts_100ns: i64,
        pixels: &[u8],
    ) -> bool {
        if pixels.is_empty() || pixels.len() > VCAM_MAX_SLOT_BYTES {
            return false;
        }

        let slot_idx = self.next_slot % VCAM_SLOT_COUNT;
        self.next_slot = (slot_idx + 1) % VCAM_SLOT_COUNT;
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let frame_id = self.frame_counter;

        let dst = self.slot_ptr_mut(slot_idx);
        let hdr = self.header_mut();
        let meta = &mut hdr.slots[slot_idx];

        // Begin seqlock write (transition to odd).
        let seq = meta.seqlock.load(Ordering::Relaxed);
        meta.seqlock.store(seq.wrapping_add(1), Ordering::Release);
        fence(Ordering::SeqCst);

        unsafe {
            copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
        }
        meta.width = width;
        meta.height = height;
        meta.stride = stride;
        meta.format = format;
        meta.full_range = if full_range { 1 } else { 0 };
        meta.data_len = pixels.len() as u32;
        meta.pts_100ns = pts_100ns;
        meta.frame_id = frame_id;

        // End seqlock write (transition to even).
        fence(Ordering::Release);
        meta.seqlock.store(seq.wrapping_add(2), Ordering::Release);

        // Publish active slot index + heartbeat.
        hdr.active_slot.store(slot_idx as u32, Ordering::Release);
        hdr.producer_heartbeat_qpc.store(qpc_now(), Ordering::Release);
        hdr.frame_seq.store(frame_id, Ordering::Release);
        true
    }

    pub fn heartbeat(&self) {
        self.header()
            .producer_heartbeat_qpc
            .store(qpc_now(), Ordering::Release);
    }

    /// Publishes the mirrored device's exact post-rotation native resolution (e.g. 2560x1184)
    /// so `promirror_vcam.dll` advertises it as Mode #0 ("Recommended / Default") with zero black bars.
    pub fn set_native_size(&self, width: u32, height: u32) {
        let hdr = self.header();
        hdr.native_width.store(width & !1, Ordering::Release);
        hdr.native_height.store(height & !1, Ordering::Release);
    }

    /// Returns the exact `(width, height, format)` currently negotiated by OBS / TikTok LIVE Studio
    /// when a consumer is actively streaming.
    pub fn consumer_requested_mode(&self, max_age_ms: f64) -> Option<(u32, u32, u32)> {
        if !self.is_consumer_active(max_age_ms) {
            return None;
        }
        let hdr = self.header();
        let w = hdr.consumer_width.load(Ordering::Acquire);
        let h = hdr.consumer_height.load(Ordering::Acquire);
        let fmt = hdr.consumer_format.load(Ordering::Acquire);
        if w >= 64 && h >= 64 && (fmt == VCAM_FMT_NV12 || fmt == VCAM_FMT_YUY2) {
            Some((w & !1, h & !1, fmt))
        } else {
            None
        }
    }

    /// True if a Virtual Camera consumer (OBS / TikTok LIVE Studio via Windows FrameServer)
    /// has actively requested frames within `max_age_ms`. Lets the GPU engine skip expensive
    /// staging readback completely when no app has the camera open.
    pub fn is_consumer_active(&self, max_age_ms: f64) -> bool {
        let hb = self.header().consumer_heartbeat_qpc.load(Ordering::Acquire);
        if hb <= 0 {
            return false;
        }
        qpc_delta_ms(hb, qpc_now()) <= max_age_ms
    }
}

impl Drop for VcamShmWriter {
    fn drop(&mut self) {
        // Clear heartbeat so VCam immediately enters clean standby mode on app exit.
        if !self.view.is_null() {
            self.header().producer_heartbeat_qpc.store(0, Ordering::Release);
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut _,
                });
            }
            self.view = null_mut();
        }
        unsafe {
            let _ = CloseHandle(self.mapping);
            if let Some(f) = self.file_handle {
                let _ = CloseHandle(f);
            }
        }
    }
}

/// Reader side (runs inside `promirror_vcam.dll` under Windows FrameServer `LOCAL SERVICE`
/// or in-process tests). Read-only mapping, wait-free seqlock verification.
pub struct VcamShmReader {
    file_handle: Option<HANDLE>,
    mapping: HANDLE,
    view: *const u8,
    writable: bool,
    mode: VcamTransportMode,
}

unsafe impl Send for VcamShmReader {}
unsafe impl Sync for VcamShmReader {}

impl VcamShmReader {
    pub fn open_default() -> Result<Self> {
        Self::open_slot(0)
    }

    pub fn open_slot(slot: usize) -> Result<Self> {
        let idx = slot.min(VCAM_MAX_CAMERAS - 1);
        let g = vcam_global_shm_name(idx);
        let p = vcam_backing_file_path(idx);
        Self::open_with_paths(&g, &p)
    }

    pub fn open_with_paths(global_name: &str, backing_file: &Path) -> Result<Self> {
        if let Ok(r) = Self::try_open_named_section(global_name) {
            return Ok(r);
        }
        Self::open_file_backed(backing_file)
    }

    pub fn try_open_named_section(name: &str) -> Result<Self> {
        let wide = to_wide(name);
        unsafe {
            let (mapping, access, writable) =
                match OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(wide.as_ptr())) {
                    Ok(m) => (m, FILE_MAP_ALL_ACCESS, true),
                    Err(_) => (
                        OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr()))?,
                        FILE_MAP_READ,
                        false,
                    ),
                };
            let view = MapViewOfFile(mapping, access, 0, 0, VCAM_TOTAL_BYTES);
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                return Err(err);
            }
            let reader = Self {
                file_handle: None,
                mapping,
                view: view.Value as *const u8,
                writable,
                mode: VcamTransportMode::GlobalSection,
            };
            if reader.header().magic != VCAM_SHM_MAGIC {
                return Err(Error::from_win32());
            }
            Ok(reader)
        }
    }

    pub fn open_file_backed(path: &Path) -> Result<Self> {
        let wide = to_wide(&path.to_string_lossy());
        unsafe {
            let (file, writable) = match CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_TEMPORARY,
                HANDLE::default(),
            ) {
                Ok(f) => (f, true),
                Err(_) => (
                    CreateFileW(
                        PCWSTR(wide.as_ptr()),
                        FILE_GENERIC_READ.0,
                        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                        None,
                        OPEN_EXISTING,
                        FILE_ATTRIBUTE_TEMPORARY,
                        HANDLE::default(),
                    )?,
                    false,
                ),
            };

            let protect = if writable { PAGE_READWRITE } else { PAGE_READONLY };
            let access = if writable { FILE_MAP_ALL_ACCESS } else { FILE_MAP_READ };
            let mapping = CreateFileMappingW(file, None, protect, 0, 0, PCWSTR::null());
            let mapping = match mapping {
                Ok(h) => h,
                Err(e) => {
                    let _ = CloseHandle(file);
                    return Err(e);
                }
            };

            let view = MapViewOfFile(mapping, access, 0, 0, VCAM_TOTAL_BYTES);
            if view.Value.is_null() {
                let err = Error::from_win32();
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
                return Err(err);
            }

            let reader = Self {
                file_handle: Some(file),
                mapping,
                view: view.Value as *const u8,
                writable,
                mode: VcamTransportMode::FileBacked,
            };
            if reader.header().magic != VCAM_SHM_MAGIC {
                return Err(Error::from_win32());
            }
            Ok(reader)
        }
    }

    /// Signals to the producer engine that a Virtual Camera consumer (OBS / TikTok LIVE Studio)
    /// is actively streaming frames right now and tells the GPU exporter the exact negotiated mode.
    pub fn touch_consumer_heartbeat(&self) {
        if self.writable && !self.view.is_null() {
            self.header()
                .consumer_heartbeat_qpc
                .store(qpc_now(), Ordering::Release);
        }
    }

    pub fn set_consumer_mode(&self, width: u32, height: u32, format: u32) {
        if self.writable && !self.view.is_null() {
            let hdr = self.header();
            hdr.consumer_width.store(width & !1, Ordering::Release);
            hdr.consumer_height.store(height & !1, Ordering::Release);
            hdr.consumer_format.store(format, Ordering::Release);
            hdr.consumer_heartbeat_qpc.store(qpc_now(), Ordering::Release);
        }
    }

    /// Reads the mirrored device's exact post-rotation native resolution published by `ProMirror-Engine.exe`.
    pub fn native_size(&self) -> Option<(u32, u32)> {
        let hdr = self.header();
        if hdr.magic != VCAM_SHM_MAGIC {
            return None;
        }
        let w = hdr.native_width.load(Ordering::Acquire);
        let h = hdr.native_height.load(Ordering::Acquire);
        if w >= 64 && h >= 64 {
            Some((w & !1, h & !1))
        } else {
            None
        }
    }

    pub fn mode(&self) -> VcamTransportMode {
        self.mode
    }

    #[inline]
    fn header(&self) -> &VcamShmHeader {
        unsafe { &*(self.view as *const VcamShmHeader) }
    }

    #[inline]
    fn slot_ptr(&self, slot: usize) -> *const u8 {
        unsafe { self.view.add(VCAM_HEADER_STRIDE + slot * VCAM_MAX_SLOT_BYTES) }
    }

    /// True if producer published a frame or heartbeat within `max_age_ms`.
    pub fn is_producer_alive(&self, max_age_ms: f64) -> bool {
        let hdr = self.header();
        if hdr.magic != VCAM_SHM_MAGIC {
            return false;
        }
        let hb = hdr.producer_heartbeat_qpc.load(Ordering::Acquire);
        if hb <= 0 {
            return false;
        }
        qpc_delta_ms(hb, qpc_now()) <= max_age_ms
    }

    /// Wait-free tear-free copy of the newest committed frame into `out_buf`.
    pub fn read_latest_frame(&self, out_buf: &mut Vec<u8>) -> Option<VcamFrameMeta> {
        let hdr = self.header();
        if hdr.magic != VCAM_SHM_MAGIC || hdr.frame_seq.load(Ordering::Acquire) == 0 {
            return None;
        }

        let primary = (hdr.active_slot.load(Ordering::Acquire) as usize) % VCAM_SLOT_COUNT;
        let fallback = (primary + VCAM_SLOT_COUNT - 1) % VCAM_SLOT_COUNT;

        for &slot_idx in &[primary, fallback, primary] {
            let meta = &hdr.slots[slot_idx];
            let s1 = meta.seqlock.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                continue;
            }
            let len = meta.data_len as usize;
            if len == 0 || len > VCAM_MAX_SLOT_BYTES {
                continue;
            }

            let snap = VcamFrameMeta {
                width: meta.width,
                height: meta.height,
                stride: meta.stride,
                format: meta.format,
                full_range: meta.full_range != 0,
                data_len: meta.data_len,
                pts_100ns: meta.pts_100ns,
                frame_id: meta.frame_id,
            };

            out_buf.clear();
            if out_buf.capacity() < len {
                out_buf.reserve(len - out_buf.len());
            }
            unsafe {
                copy_nonoverlapping(self.slot_ptr(slot_idx), out_buf.as_mut_ptr(), len);
                out_buf.set_len(len);
            }

            fence(Ordering::Acquire);
            let s2 = meta.seqlock.load(Ordering::Acquire);
            if s1 == s2 && (s2 & 1) == 0 {
                return Some(snap);
            }
        }
        None
    }
}

impl Drop for VcamShmReader {
    fn drop(&mut self) {
        if !self.view.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut _,
                });
            }
            self.view = std::ptr::null();
        }
        unsafe {
            let _ = CloseHandle(self.mapping);
            if let Some(f) = self.file_handle {
                let _ = CloseHandle(f);
            }
        }
    }
}
