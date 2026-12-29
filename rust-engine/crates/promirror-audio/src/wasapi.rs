use std::collections::VecDeque;
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use promirror_ipc::protocol::{audio_event_name, audio_shm_name, KIND_PCM_AUDIO, MAGIC_AUDIO_RING};
use promirror_ipc::ring::ShmRingConsumer;
use windows::core::{PCWSTR, Result, GUID};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::resampler::{AdaptiveResampler, StereoRing};

// WAVE_FORMAT_PCM = 1, WAVE_FORMAT_IEEE_FLOAT = 3, WAVE_FORMAT_EXTENSIBLE = 0xFFFE
const WF_PCM: u16 = 1;
const WF_IEEE_FLOAT: u16 = 3;
const WF_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00AA00389B71}
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00AA00389B71);

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_vb_cable: bool,
}

#[derive(Default)]
pub struct AudioTelemetry {
    pub in_sample_rate: AtomicU32,
    pub out_sample_rate: AtomicU32,
    pub out_channels: AtomicU32,
    pub underruns: AtomicU64,
    pub overruns: AtomicU64,
    pub packets_received: AtomicU64,
    pub buffer_ms_x10: AtomicU32,
}

pub struct AudioControl {
    pub volume_bits: AtomicU32,
    pub muted: AtomicBool,
    pub stop: AtomicBool,
    pub telemetry: AudioTelemetry,
    direct_queue: Mutex<VecDeque<(u32, u32, Vec<u8>)>>,
}

impl AudioControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            telemetry: AudioTelemetry::default(),
            direct_queue: Mutex::new(VecDeque::with_capacity(32)),
        })
    }

    /// Push raw 16-bit interleaved LPCM directly from a native 64-bit receiver (e.g., `promirror-usb-ios`)
    /// bypassing shared-memory IPC. Survives audio output device switches automatically.
    pub fn push_direct_pcm(&self, sample_rate: u32, channels: u32, pcm: Vec<u8>) {
        if pcm.is_empty() {
            return;
        }
        if let Ok(mut q) = self.direct_queue.lock() {
            if q.len() >= 32 {
                q.pop_front();
                self.telemetry.overruns.fetch_add(1, Ordering::Relaxed);
            }
            q.push_back((sample_rate, channels, pcm));
        }
    }

    fn drain_direct_pcm(&self, out: &mut Vec<(u32, u32, Vec<u8>)>) {
        if let Ok(mut q) = self.direct_queue.lock() {
            while let Some(item) = q.pop_front() {
                out.push(item);
            }
        }
    }

    pub fn set_volume(&self, vol: f32) {
        self.volume_bits
            .store(vol.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }

    pub fn effective_gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            self.volume()
        }
    }
}

/// Enumerates all active Windows WASAPI playback devices (Speakers, Headsets, VB-Cable `CABLE Input`).
pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = list_output_devices_inner();
        if com_ok {
            CoUninitialize();
        }
        res
    }
}

unsafe fn list_output_devices_inner() -> Result<Vec<AudioDeviceInfo>> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
    let count = collection.GetCount()?;
    let mut list = Vec::with_capacity(count as usize);

    for i in 0..count {
        let dev = match collection.Item(i) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let id = dev
            .GetId()
            .ok()
            .and_then(|pw| {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const c_void));
                s
            })
            .unwrap_or_default();
        let name = read_device_friendly_name(&dev).unwrap_or_else(|| format!("Audio Device #{i}"));
        let lower = name.to_ascii_lowercase();
        let is_vb_cable = lower.contains("cable input") || lower.contains("vb-audio");
        list.push(AudioDeviceInfo {
            id,
            name,
            is_vb_cable,
        });
    }
    Ok(list)
}

unsafe fn read_device_friendly_name(dev: &IMMDevice) -> Option<String> {
    let store = dev.OpenPropertyStore(STGM_READ).ok()?;
    let val = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
    let s = val.to_string();
    if s.is_empty() { None } else { Some(s) }
}

pub struct WasapiAudioEngine {
    control: Arc<AudioControl>,
    worker: Option<JoinHandle<()>>,
}

impl WasapiAudioEngine {
    /// Spawns a low-latency WASAPI playback thread consuming raw PCM from `AudioRing_<session>`.
    /// If `device_query` is `None`, uses default Windows playback device; otherwise matches by
    /// device ID or friendly-name substring (e.g. `"CABLE Input"`).
    pub fn start(
        session: &str,
        device_query: Option<String>,
        control: Arc<AudioControl>,
    ) -> Self {
        let session_owned = session.to_string();
        let ctrl_clone = control.clone();
        let handle = thread::Builder::new()
            .name("promirror-wasapi".into())
            .spawn(move || {
                if let Err(e) = wasapi_thread_main(&session_owned, device_query.as_deref(), &ctrl_clone)
                {
                    tracing::error!(?e, "WASAPI audio thread exited with error");
                }
            })
            .ok();

        Self {
            control,
            worker: handle,
        }
    }

    pub fn stop(mut self) {
        self.control.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WasapiAudioEngine {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn wasapi_thread_main(
    session: &str,
    device_query: Option<&str>,
    control: &AudioControl,
) -> Result<()> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let _mmcss = enter_pro_audio_mmcss();

        let result = wasapi_loop(session, device_query, control);

        if com_ok {
            CoUninitialize();
        }
        result
    }
}

unsafe fn wasapi_loop(
    session: &str,
    device_query: Option<&str>,
    control: &AudioControl,
) -> Result<()> {
    let a_shm = audio_shm_name(session);
    let a_evt = audio_event_name(session);
    let consumer = ShmRingConsumer::create(&a_shm, &a_evt, MAGIC_AUDIO_RING, 2 * 1024 * 1024)?;

    while !control.stop.load(Ordering::Acquire) {
        if let Err(e) = wasapi_session_loop(&consumer, device_query, control) {
            tracing::warn!(?e, "WASAPI audio session interrupted; retrying in 250ms");
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    Ok(())
}

unsafe fn wasapi_session_loop(
    consumer: &ShmRingConsumer,
    device_query: Option<&str>,
    control: &AudioControl,
) -> Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = select_device(&enumerator, device_query)?;
    let dev_name = read_device_friendly_name(&device).unwrap_or_else(|| "Default Audio".into());

    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix_fmt_ptr = audio_client.GetMixFormat()?;
    let mix_fmt = *mix_fmt_ptr;
    let out_rate = mix_fmt.nSamplesPerSec;
    let out_channels = mix_fmt.nChannels as usize;
    let is_float = is_format_ieee_float(mix_fmt_ptr);

    // 20 ms shared-mode buffer (event-driven -> ~10ms actual wakeup cadence on Windows 11).
    audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        200_000,
        0,
        mix_fmt_ptr,
        None,
    )?;
    CoTaskMemFree(Some(mix_fmt_ptr as *const c_void));

    let buf_frames = audio_client.GetBufferSize()?;
    let wake_evt = CreateEventW(None, false, false, PCWSTR::null())?;
    audio_client.SetEventHandle(wake_evt)?;
    let render_client: IAudioRenderClient = audio_client.GetService()?;

    control.telemetry.out_sample_rate.store(out_rate, Ordering::Relaxed);
    control
        .telemetry
        .out_channels
        .store(out_channels as u32, Ordering::Relaxed);

    tracing::info!(
        device = %dev_name,
        out_rate,
        out_channels,
        is_float,
        buf_frames,
        "WASAPI low-latency audio output started (MMCSS Pro Audio)"
    );

    audio_client.Start()?;

    let mut ring = StereoRing::new(16384); // ~370ms max capacity @ 44.1kHz
    let mut resampler = AdaptiveResampler::new(28.0);
    let mut in_rate: u32 = 44100;
    let mut pkt_buf = Vec::with_capacity(16 * 1024);
    let mut direct_batch: Vec<(u32, u32, Vec<u8>)> = Vec::with_capacity(16);
    let mut mix_scratch: Vec<[f32; 2]> = Vec::with_capacity(buf_frames as usize);

    while !control.stop.load(Ordering::Acquire) {
        let wait = WaitForSingleObject(wake_evt, 50);

        // Drain all arrived PCM packets from Shared Memory immediately.
        while let Some(hdr) = consumer.try_pop(&mut pkt_buf) {
            if hdr.kind == KIND_PCM_AUDIO && !pkt_buf.is_empty() {
                let r = if hdr.width_or_rate >= 8000 {
                    hdr.width_or_rate
                } else {
                    44100
                };
                if r != in_rate {
                    in_rate = r;
                    ring.clear();
                    resampler.reset();
                }
                // AirPlay Wi-Fi audio arrives over UDP with 25-35ms burst jitter; 42ms target
                // keeps latency crisp while eliminating Wi-Fi underrun crackles.
                resampler.set_target_fill_ms(42.0);
                let ch = if hdr.height_or_ch >= 1 {
                    hdr.height_or_ch
                } else {
                    2
                };
                ring.push_i16_bytes(&pkt_buf, ch);
                control
                    .telemetry
                    .packets_received
                    .fetch_add(1, Ordering::Relaxed);
                control.telemetry.in_sample_rate.store(in_rate, Ordering::Relaxed);
            }
        }

        // Also drain zero-IPC direct PCM packets pushed by native 64-bit receivers (e.g., USB iOS).
        direct_batch.clear();
        control.drain_direct_pcm(&mut direct_batch);
        for (rate, ch, bytes) in direct_batch.drain(..) {
            let r = if rate >= 8000 { rate } else { 48000 };
            if r != in_rate {
                in_rate = r;
                ring.clear();
                resampler.reset();
            }
            // Wired USB audio arrives smoothly paced; keep ultra-tight 24ms buffer.
            resampler.set_target_fill_ms(24.0);
            let channels = if ch >= 1 { ch } else { 2 };
            ring.push_i16_bytes(&bytes, channels);
            control
                .telemetry
                .packets_received
                .fetch_add(1, Ordering::Relaxed);
            control.telemetry.in_sample_rate.store(in_rate, Ordering::Relaxed);
        }

        if wait != WAIT_OBJECT_0 {
            continue;
        }

        let padding = match audio_client.GetCurrentPadding() {
            Ok(p) => p,
            Err(e) => {
                // Device invalidated/unplugged -> cleanly break and auto-reconnect in outer loop.
                let _ = audio_client.Stop();
                let _ = CloseHandle(wake_evt);
                return Err(e);
            }
        };
        let avail = buf_frames.saturating_sub(padding) as usize;
        if avail == 0 {
            continue;
        }

        mix_scratch.resize(avail, [0.0, 0.0]);
        let gain = control.effective_gain();
        resampler.process(&mut ring, in_rate, out_rate, gain, &mut mix_scratch);

        if let Ok(dst_ptr) = render_client.GetBuffer(avail as u32) {
            if is_float {
                let out_f32 =
                    std::slice::from_raw_parts_mut(dst_ptr as *mut f32, avail * out_channels);
                for (i, &[l, r]) in mix_scratch.iter().enumerate() {
                    let base = i * out_channels;
                    if out_channels == 1 {
                        out_f32[base] = 0.5 * (l + r);
                    } else {
                        out_f32[base] = l;
                        out_f32[base + 1] = r;
                        for c in 2..out_channels {
                            out_f32[base + c] = 0.0;
                        }
                    }
                }
            } else {
                let out_i16 =
                    std::slice::from_raw_parts_mut(dst_ptr as *mut i16, avail * out_channels);
                for (i, &[l, r]) in mix_scratch.iter().enumerate() {
                    let li = (l * 32767.0) as i16;
                    let ri = (r * 32767.0) as i16;
                    let base = i * out_channels;
                    if out_channels == 1 {
                        out_i16[base] = ((l + r) * 16383.5) as i16;
                    } else {
                        out_i16[base] = li;
                        out_i16[base + 1] = ri;
                        for c in 2..out_channels {
                            out_i16[base + c] = 0;
                        }
                    }
                }
            }
            let _ = render_client.ReleaseBuffer(avail as u32, 0);
        }

        let buf_ms_x10 = ((ring.len() as f64) * 10_000.0 / (in_rate.max(8000) as f64)) as u32;
        control
            .telemetry
            .buffer_ms_x10
            .store(buf_ms_x10, Ordering::Relaxed);
        control
            .telemetry
            .underruns
            .store(ring.underruns, Ordering::Relaxed);
        control
            .telemetry
            .overruns
            .store(ring.overruns, Ordering::Relaxed);
    }

    let _ = audio_client.Stop();
    let _ = CloseHandle(wake_evt);
    Ok(())
}

unsafe fn select_device(
    enumerator: &IMMDeviceEnumerator,
    query: Option<&str>,
) -> Result<IMMDevice> {
    if let Some(q) = query {
        let q_low = q.trim().to_ascii_lowercase();
        if !q_low.is_empty() && q_low != "default" {
            let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = collection.GetCount()?;
            for i in 0..count {
                if let Ok(dev) = collection.Item(i) {
                    let id = dev
                        .GetId()
                        .ok()
                        .and_then(|pw| {
                            let s = pw.to_string().ok();
                            CoTaskMemFree(Some(pw.0 as *const c_void));
                            s
                        })
                        .unwrap_or_default();
                    let name = read_device_friendly_name(&dev).unwrap_or_default();
                    if id.eq_ignore_ascii_case(q) || name.to_ascii_lowercase().contains(&q_low) {
                        return Ok(dev);
                    }
                }
            }
            tracing::warn!(query = q, "requested audio device not found; falling back to default");
        }
    }
    enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
}

unsafe fn is_format_ieee_float(fmt: *const WAVEFORMATEX) -> bool {
    let wf = *fmt;
    if wf.wFormatTag == WF_IEEE_FLOAT {
        return true;
    }
    if wf.wFormatTag == WF_PCM {
        return false;
    }
    if wf.wFormatTag == WF_EXTENSIBLE && wf.cbSize >= 22 {
        let ext = &*(fmt as *const WAVEFORMATEXTENSIBLE);
        let sub = std::ptr::addr_of!(ext.SubFormat).read_unaligned();
        return sub == SUBTYPE_IEEE_FLOAT;
    }
    false
}

struct ProAudioMmcssGuard {
    handle: *mut c_void,
    revert_fn: Option<unsafe extern "system" fn(*mut c_void) -> i32>,
}

impl Drop for ProAudioMmcssGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            if let Some(f) = self.revert_fn {
                unsafe {
                    let _ = f(self.handle);
                }
            }
        }
    }
}

unsafe fn enter_pro_audio_mmcss() -> ProAudioMmcssGuard {
    let dll: Vec<u16> = OsStr::new("avrt.dll").encode_wide().chain(Some(0)).collect();
    let Ok(hmod) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
        return ProAudioMmcssGuard {
            handle: std::ptr::null_mut(),
            revert_fn: None,
        };
    };
    let set_fn = GetProcAddress(hmod, windows::core::s!("AvSetMmThreadCharacteristicsW"));
    let rev_fn = GetProcAddress(hmod, windows::core::s!("AvRevertMmThreadCharacteristics"));
    if let (Some(set_p), Some(rev_p)) = (set_fn, rev_fn) {
        let set: unsafe extern "system" fn(*const u16, *mut u32) -> *mut c_void =
            std::mem::transmute(set_p);
        let rev: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(rev_p);
        let task: Vec<u16> = OsStr::new("Pro Audio")
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut idx = 0u32;
        let handle = set(task.as_ptr(), &mut idx);
        return ProAudioMmcssGuard {
            handle,
            revert_fn: Some(rev),
        };
    }
    ProAudioMmcssGuard {
        handle: std::ptr::null_mut(),
        revert_fn: None,
    }
}
