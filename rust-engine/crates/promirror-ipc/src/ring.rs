use std::ffi::OsStr;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_ALL_ACCESS,
};

use crate::protocol::{
    align_up_8, PacketHeader, RingHeader, FLAG_ACTIVE, FLAG_SHUTDOWN, IPC_VERSION, KIND_WRAP_PAD,
};

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn qpc_now() -> i64 {
    let mut counter = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
    }
    counter
}

static QPC_FREQ: OnceLock<i64> = OnceLock::new();

pub fn qpc_freq() -> i64 {
    *QPC_FREQ.get_or_init(|| {
        let mut freq = 1i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        freq.max(1)
    })
}

pub fn qpc_delta_ms(start_qpc: i64, end_qpc: i64) -> f64 {
    let delta = end_qpc.saturating_sub(start_qpc);
    (delta as f64) * 1000.0 / (qpc_freq() as f64)
}

struct SharedMapping {
    mapping: HANDLE,
    event: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    capacity: usize,
}

unsafe impl Send for SharedMapping {}

impl SharedMapping {
    fn create(shm_name: &str, event_name: &str, magic: u32, capacity: usize) -> io::Result<Self> {
        if !capacity.is_power_of_two() || capacity < 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "capacity must be a power of two >= 4096",
            ));
        }
        let total_size = size_of::<RingHeader>() + capacity;
        let shm_w = to_wide_null(shm_name);
        let evt_w = to_wide_null(event_name);

        unsafe {
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                ((total_size as u64) >> 32) as u32,
                (total_size as u64 & 0xFFFF_FFFF) as u32,
                PCWSTR(shm_w.as_ptr()),
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("CreateFileMappingW: {e}")))?;

            let existed = GetLastError() == ERROR_ALREADY_EXISTS;

            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, total_size);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                return Err(io::Error::last_os_error());
            }

            let event = CreateEventW(None, false, false, PCWSTR(evt_w.as_ptr())).map_err(|e| {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(mapping);
                io::Error::new(io::ErrorKind::Other, format!("CreateEventW: {e}"))
            })?;

            let hdr = view.Value as *mut RingHeader;
            if !existed || (*hdr).magic != magic || (*hdr).capacity != capacity as u32 {
                ptr::write_bytes(hdr, 0, 1);
                (*hdr).magic = magic;
                (*hdr).version = IPC_VERSION;
                (*hdr).capacity = capacity as u32;
                (*hdr).flags = FLAG_ACTIVE;
            } else {
                (*hdr).flags = FLAG_ACTIVE;
            }

            Ok(Self {
                mapping,
                event,
                view,
                capacity,
            })
        }
    }

    fn open(shm_name: &str, event_name: &str, expected_magic: u32) -> io::Result<Self> {
        let shm_w = to_wide_null(shm_name);
        let evt_w = to_wide_null(event_name);

        unsafe {
            let mapping = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(shm_w.as_ptr()))
                .map_err(|e| {
                    io::Error::new(io::ErrorKind::NotFound, format!("OpenFileMappingW: {e}"))
                })?;

            // Map header first to read capacity.
            let view_hdr = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<RingHeader>());
            if view_hdr.Value.is_null() {
                let _ = CloseHandle(mapping);
                return Err(io::Error::last_os_error());
            }

            let hdr = &*(view_hdr.Value as *const RingHeader);
            let magic = hdr.magic;
            let version = hdr.version;
            let capacity = hdr.capacity as usize;
            let _ = UnmapViewOfFile(view_hdr);

            if magic != expected_magic || version != IPC_VERSION || !capacity.is_power_of_two() {
                let _ = CloseHandle(mapping);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid ring header magic=0x{magic:08X} ver={version} cap={capacity}"),
                ));
            }

            let total_size = size_of::<RingHeader>() + capacity;
            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, total_size);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                return Err(io::Error::last_os_error());
            }

            let event = OpenEventW(EVENT_ALL_ACCESS, false, PCWSTR(evt_w.as_ptr())).map_err(|e| {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(mapping);
                io::Error::new(io::ErrorKind::NotFound, format!("OpenEventW: {e}"))
            })?;

            Ok(Self {
                mapping,
                event,
                view,
                capacity,
            })
        }
    }

    #[inline]
    fn header(&self) -> &RingHeader {
        unsafe { &*(self.view.Value as *const RingHeader) }
    }

    #[inline]
    fn data_ptr(&self) -> *mut u8 {
        unsafe { (self.view.Value as *mut u8).add(size_of::<RingHeader>()) }
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.mapping);
        }
    }
}

/// Lock-free Single-Producer ring writer over Windows Shared Memory.
pub struct ShmRingProducer {
    inner: SharedMapping,
}

impl ShmRingProducer {
    pub fn create(shm_name: &str, event_name: &str, magic: u32, capacity: usize) -> io::Result<Self> {
        Ok(Self {
            inner: SharedMapping::create(shm_name, event_name, magic, capacity)?,
        })
    }

    /// Attaches to a ring the consumer already created. The shutdown mark a previous producer
    /// left behind is cleared, so a restarted bridge is not mistaken for a finished one.
    pub fn open(shm_name: &str, event_name: &str, magic: u32) -> io::Result<Self> {
        let inner = SharedMapping::open(shm_name, event_name, magic)?;
        unsafe {
            (*(inner.view.Value as *mut RingHeader)).flags = FLAG_ACTIVE;
        }
        Ok(Self { inner })
    }

    #[inline]
    pub fn available_bytes(&self) -> u64 {
        let h = self.inner.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Relaxed);
        w.saturating_sub(r)
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    pub fn dropped_packets(&self) -> u64 {
        self.inner.header().dropped_packets.load(Ordering::Relaxed)
    }

    pub fn mark_shutdown(&self) {
        unsafe {
            let hdr = self.inner.view.Value as *mut RingHeader;
            (*hdr).flags |= FLAG_SHUTDOWN;
            let _ = SetEvent(self.inner.event);
        }
    }

    /// Signals the consumer wait event immediately (used when UI resizes or rotates on a static screen).
    pub fn wake_consumer(&self) {
        unsafe {
            let _ = SetEvent(self.inner.event);
        }
    }

    /// Writes one packet (header + payload) into the ring buffer without blocking.
    /// Returns `Ok(true)` if written, `Ok(false)` if dropped due to full ring.
    pub fn try_push(&self, header: PacketHeader, payload: &[u8]) -> io::Result<bool> {
        self.try_push_prefixed(header, &[], payload)
    }

    /// Writes two slices as one record, publishing the header and both slices together.
    pub fn try_push_prefixed(&self, mut header: PacketHeader, prefix: &[u8], payload: &[u8]) -> io::Result<bool> {
        let cap = self.inner.capacity;
        let mask = (cap - 1) as u64;
        let hdr_sz = size_of::<PacketHeader>();
        let payload_len = prefix.len().saturating_add(payload.len());

        if payload_len > cap.saturating_sub(hdr_sz * 2) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "packet larger than ring capacity",
            ));
        }

        let record_sz = hdr_sz + align_up_8(payload_len);
        header.payload_len = payload_len as u32;

        let ring_hdr = self.inner.header();
        let write_pos = ring_hdr.write_pos.load(Ordering::Relaxed);
        let read_pos = ring_hdr.read_pos.load(Ordering::Acquire);
        let used = write_pos.saturating_sub(read_pos) as usize;
        let free = cap.saturating_sub(used);

        let offset = (write_pos & mask) as usize;
        let tail_space = cap - offset;

        // If the packet doesn't fit contiguously before wrap-around, emit a wrap pad sentinel.
        let need_wrap = tail_space < record_sz;
        let total_needed = if need_wrap {
            tail_space + record_sz
        } else {
            record_sz
        };

        if free < total_needed {
            ring_hdr.dropped_packets.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        }

        let base = self.inner.data_ptr();
        let mut cur_write = write_pos;

        unsafe {
            if need_wrap {
                if tail_space >= hdr_sz {
                    let pad = PacketHeader {
                        kind: KIND_WRAP_PAD,
                        payload_len: (tail_space - hdr_sz) as u32,
                        ..Default::default()
                    };
                    ptr::write_unaligned(base.add(offset) as *mut PacketHeader, pad);
                }
                cur_write += tail_space as u64;
            }

            let dst_off = (cur_write & mask) as usize;
            ptr::write_unaligned(base.add(dst_off) as *mut PacketHeader, header);
            let dst_payload = base.add(dst_off + hdr_sz);
            if !prefix.is_empty() {
                ptr::copy_nonoverlapping(prefix.as_ptr(), dst_payload, prefix.len());
            }
            if !payload.is_empty() {
                ptr::copy_nonoverlapping(payload.as_ptr(), dst_payload.add(prefix.len()), payload.len());
            }
        }

        ring_hdr
            .write_pos
            .store(cur_write + record_sz as u64, Ordering::Release);

        unsafe {
            let _ = SetEvent(self.inner.event);
        }
        Ok(true)
    }
}

/// Lock-free Single-Consumer ring reader over Windows Shared Memory.
pub struct ShmRingConsumer {
    inner: SharedMapping,
}

impl ShmRingConsumer {
    pub fn create(shm_name: &str, event_name: &str, magic: u32, capacity: usize) -> io::Result<Self> {
        Ok(Self {
            inner: SharedMapping::create(shm_name, event_name, magic, capacity)?,
        })
    }

    pub fn open(shm_name: &str, event_name: &str, magic: u32) -> io::Result<Self> {
        Ok(Self {
            inner: SharedMapping::open(shm_name, event_name, magic)?,
        })
    }

    #[inline]
    pub fn available_bytes(&self) -> u64 {
        let h = self.inner.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Relaxed);
        w.saturating_sub(r)
    }

    pub fn dropped_packets(&self) -> u64 {
        self.inner.header().dropped_packets.load(Ordering::Relaxed)
    }

    pub fn is_shutdown(&self) -> bool {
        (self.inner.header().flags & FLAG_SHUTDOWN) != 0
    }

    /// Waits up to `timeout_ms` for producer notification.
    pub fn wait_for_data(&self, timeout_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.inner.event, timeout_ms) == WAIT_OBJECT_0 }
    }

    /// Pops the next packet into `out_buf` (reusing allocation). Returns `None` if empty.
    pub fn try_pop(&self, out_buf: &mut Vec<u8>) -> Option<PacketHeader> {
        let cap = self.inner.capacity;
        let mask = (cap - 1) as u64;
        let hdr_sz = size_of::<PacketHeader>();
        let ring_hdr = self.inner.header();
        let base = self.inner.data_ptr();

        loop {
            let read_pos = ring_hdr.read_pos.load(Ordering::Relaxed);
            let write_pos = ring_hdr.write_pos.load(Ordering::Acquire);
            if read_pos >= write_pos {
                return None;
            }

            let offset = (read_pos & mask) as usize;
            let tail_space = cap - offset;
            if tail_space < hdr_sz {
                ring_hdr
                    .read_pos
                    .store(read_pos + tail_space as u64, Ordering::Release);
                continue;
            }

            let pkt = unsafe { ptr::read_unaligned(base.add(offset) as *const PacketHeader) };
            if pkt.kind == KIND_WRAP_PAD {
                ring_hdr
                    .read_pos
                    .store(read_pos + tail_space as u64, Ordering::Release);
                continue;
            }

            let payload_len = pkt.payload_len as usize;
            let record_sz = hdr_sz + align_up_8(payload_len);
            if read_pos + (record_sz as u64) > write_pos || offset + record_sz > cap {
                // Corrupt/incomplete guard: advance to write_pos to recover cleanly.
                ring_hdr.read_pos.store(write_pos, Ordering::Release);
                return None;
            }

            out_buf.clear();
            if out_buf.capacity() < payload_len {
                out_buf.reserve(payload_len - out_buf.len());
            }
            if payload_len > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(base.add(offset + hdr_sz), out_buf.as_mut_ptr(), payload_len);
                    out_buf.set_len(payload_len);
                }
            }

            ring_hdr
                .read_pos
                .store(read_pos + record_sz as u64, Ordering::Release);
            return Some(pkt);
        }
    }
}
