use std::collections::VecDeque;
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_core::audio_route::select_audible;
use promirror_core::jitter::JitterTarget;
use promirror_core::resampler::{AdaptiveResampler, StereoRing};
use promirror_ipc::protocol::{
    audio_event_name, audio_shm_name, KIND_PCM_AUDIO, KIND_STREAM_RESET, MAGIC_AUDIO_RING,
};
use promirror_ipc::ring::{qpc_now, ShmRingConsumer};
use windows::core::{implement, Error, Result, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use crate::output::Output;

/// Audio source id of everything that arrives through the 32-bit bridge. Native receivers use
/// their stream id, which is always larger.
pub const BRIDGE_SOURCE: u32 = 1;
/// Stream ids of phones connected by cable, whose sound arrives evenly.
const USB_SOURCES: std::ops::Range<u32> = 10_000..20_000;

/// Lateness to allow for before any has been measured (`startup`) vs steady-state calm floor.
/// Typical home 5 GHz Wi-Fi has 8-15 ms natural RTT jitter with occasional 25-35 ms spikes, so
/// a 16 ms steady floor keeps audio crackle-free while remaining imperceptible (< 45 ms lip-sync).
const WIFI_STARTUP_JITTER_MS: f64 = 22.0;
const WIFI_STEADY_JITTER_MS: f64 = 16.0;
const USB_STARTUP_JITTER_MS: f64 = 3.5;
const USB_STEADY_JITTER_MS: f64 = 2.0;
/// A source that has sent nothing for this long no longer competes for the output.
const SOURCE_SILENT_MS: f64 = 500.0;
/// The sound card always has at least this much queued.
const MIN_QUEUED_MS: f64 = 4.0;
/// Ignore OS sleep/hibernate wake gaps when counting late WASAPI wakes.
const SLEEP_GAP_MS: f64 = 500.0;
/// Step `periods` back down after this long of clean on-time wakes.
const PERIOD_RECOVERY_SECS: u64 = 30;
const EVENT_TIMEOUT_MS: u32 = 50;
const DEAD_DEVICE_MS: u32 = 1_000;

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
    /// Everything between a packet's arrival and the sound card: buffer plus device queue.
    pub latency_ms_x10: AtomicU32,
}

/// Sound handed over by a native receiver in this process.
struct DirectPcm {
    source: u32,
    arrival_qpc: i64,
    rate: u32,
    channels: u32,
    pcm: Vec<u8>,
}

pub struct AudioControl {
    pub volume_bits: AtomicU32,
    pub muted: AtomicBool,
    pub stop: AtomicBool,
    pub telemetry: AudioTelemetry,
    /// Source to be heard when several are playing; 0 leaves the choice to the player.
    focus: AtomicU32,
    direct_queue: Mutex<VecDeque<DirectPcm>>,
}

impl AudioControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            telemetry: AudioTelemetry::default(),
            focus: AtomicU32::new(0),
            direct_queue: Mutex::new(VecDeque::with_capacity(32)),
        })
    }

    /// Hands over 16-bit interleaved PCM from a native receiver, bypassing shared memory.
    /// `source` is the receiver's stream id.
    pub fn push_direct_pcm(&self, source: u32, rate: u32, channels: u32, pcm: Vec<u8>) {
        if pcm.is_empty() {
            return;
        }
        let packet = DirectPcm { source, arrival_qpc: qpc_now(), rate, channels, pcm };
        if let Ok(mut q) = self.direct_queue.lock() {
            if q.len() >= 32 {
                q.pop_front();
            }
            q.push_back(packet);
        }
    }

    fn drain_direct_pcm(&self, out: &mut Vec<DirectPcm>) {
        if let Ok(mut q) = self.direct_queue.lock() {
            out.extend(q.drain(..));
        }
    }

    /// Chooses which source is heard: [`BRIDGE_SOURCE`] or a native receiver's stream id.
    pub fn set_focus(&self, source: u32) {
        self.focus.store(source, Ordering::Relaxed);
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
    let mut player = Player::new(consumer);

    while !control.stop.load(Ordering::Acquire) {
        if let Err(e) = play_on_device(device_query, &mut player, control) {
            tracing::warn!(?e, "audio output interrupted; reopening in 250 ms");
            thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}

/// Plays until the engine stops, the device fails, or a better device should be used.
unsafe fn play_on_device(
    device_query: Option<&str>,
    player: &mut Player,
    control: &AudioControl,
) -> Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    // Watching starts before choosing, so that no change is missed in between.
    let changes = DeviceChanges::watch(&enumerator);
    let (device, wanted) = select_device(&enumerator, device_query)?;
    let output = Output::open(&device)?;
    player.resampler.restart_output();
    let out_rate = output.rate;
    control.telemetry.out_sample_rate.store(out_rate, Ordering::Relaxed);
    control
        .telemetry
        .out_channels
        .store(output.channels as u32, Ordering::Relaxed);
    tracing::info!(
        device = %read_device_friendly_name(&device).unwrap_or_else(|| "Default Audio".into()),
        rate = out_rate,
        channels = output.channels,
        period_ms = output.period_ms(),
        buffer_frames = output.buffer_frames,
        "audio output started"
    );

    // Data is queued for this many periods, so the thread may be that much late.
    let base_periods = (MIN_QUEUED_MS / output.period_ms()).ceil().max(1.0) as u32;
    let mut periods = base_periods;
    let mut late_wakes = 0;
    let mut late_since = Instant::now();
    let mut healthy_since = Instant::now();
    let mut last_fill = Instant::now();
    let mut missed_events = 0;
    output.start(periods)?;

    while !control.stop.load(Ordering::Acquire) {
        if changes.should_reopen(wanted) {
            tracing::info!("audio devices changed; choosing the output again");
            return Ok(());
        }
        let signalled = output.wait(EVENT_TIMEOUT_MS);
        player.receive(control);
        if signalled {
            missed_events = 0;
        } else {
            missed_events += 1;
            if missed_events * EVENT_TIMEOUT_MS >= DEAD_DEVICE_MS {
                return Err(Error::new(E_FAIL, "sound card stopped asking for data"));
            }
        }

        let queue_frames = (periods * output.period_frames).min(output.buffer_frames);
        let queue_ms = queue_frames as f64 * 1000.0 / out_rate as f64;
        let elapsed_ms = last_fill.elapsed().as_secs_f64() * 1000.0;
        if elapsed_ms > queue_ms + output.period_ms() && elapsed_ms < SLEEP_GAP_MS {
            // The device wanted more than was queued before this thread got to run. Ignore OS
            // sleep/resume gaps so waking from sleep never permanently inflates latency.
            healthy_since = Instant::now();
            if late_since.elapsed() > Duration::from_secs(10) {
                late_since = Instant::now();
                late_wakes = 0;
            }
            late_wakes += 1;
            if late_wakes >= 3 && queue_frames < output.buffer_frames {
                periods += 1;
                late_wakes = 0;
                tracing::info!(periods, "audio thread runs late; queueing more");
            }
        } else if elapsed_ms >= SLEEP_GAP_MS {
            // Resumed from OS sleep/hibernate: reset timers cleanly without ratcheting latency.
            late_wakes = 0;
            late_since = Instant::now();
            healthy_since = Instant::now();
        } else if periods > base_periods && healthy_since.elapsed() >= Duration::from_secs(PERIOD_RECOVERY_SECS) {
            // Audio thread has run on time continuously: recover low latency step by step.
            periods -= 1;
            healthy_since = Instant::now();
            tracing::info!(periods, "audio thread healthy; lowering device queue back down");
        }
        last_fill = Instant::now();

        let want = queue_frames.saturating_sub(output.padding()?);
        if want > 0 {
            let samples = player.render(want as usize, out_rate, output.period_ms(), control);
            output.write(samples)?;
        }
        player.report(queue_ms, control);
    }
    Ok(())
}

/// Tracks changes to the set of sound devices.
struct DeviceChanges {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    flags: Arc<ChangeFlags>,
}

#[derive(Default)]
struct ChangeFlags {
    default_changed: AtomicBool,
    devices_changed: AtomicBool,
}

impl DeviceChanges {
    fn watch(enumerator: &IMMDeviceEnumerator) -> Self {
        let flags = Arc::new(ChangeFlags::default());
        let client: IMMNotificationClient = DeviceListener { flags: flags.clone() }.into();
        if let Err(e) = unsafe { enumerator.RegisterEndpointNotificationCallback(&client) } {
            tracing::warn!(?e, "cannot follow sound device changes");
        }
        Self { enumerator: enumerator.clone(), client, flags }
    }

    fn should_reopen(&self, wanted: Wanted) -> bool {
        match wanted {
            Wanted::Default => self.flags.default_changed.load(Ordering::Acquire),
            Wanted::Chosen => false,
            // The chosen device may be back.
            Wanted::Missing => {
                self.flags.default_changed.load(Ordering::Acquire)
                    || self.flags.devices_changed.load(Ordering::Acquire)
            }
        }
    }
}

impl Drop for DeviceChanges {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

#[implement(IMMNotificationClient)]
struct DeviceListener {
    flags: Arc<ChangeFlags>,
}

#[allow(non_snake_case)]
impl IMMNotificationClient_Impl for DeviceListener_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        self.flags.devices_changed.store(true, Ordering::Release);
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        self.flags.devices_changed.store(true, Ordering::Release);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            self.flags.default_changed.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// How the opened device relates to the user's choice.
#[derive(Clone, Copy, PartialEq)]
enum Wanted {
    Default,
    Chosen,
    /// The chosen device is not present; the default one stands in for it.
    Missing,
}

/// Sound received from phones, on its way to the sound card.
struct Player {
    consumer: ShmRingConsumer,
    ring: StereoRing,
    resampler: AdaptiveResampler,
    jitter: JitterTarget,
    in_rate: u32,
    /// Source being heard, and when each source last sent something.
    source: u32,
    heard: Vec<(u32, f64)>,
    /// Session inside the bridge that the current sound comes from.
    bridge_audio_id: u32,
    ticks_per_ms: f64,
    packet: Vec<u8>,
    direct: Vec<DirectPcm>,
    mixed: Vec<[f32; 2]>,
}

impl Player {
    fn new(consumer: ShmRingConsumer) -> Self {
        let mut freq = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        Self {
            consumer,
            ring: StereoRing::new(32768), // ~743 ms at 44.1 kHz (absorbs large Wi-Fi bursts with 0 overruns)
            resampler: AdaptiveResampler::new(22.0),
            jitter: JitterTarget::with_floors(WIFI_STARTUP_JITTER_MS, WIFI_STEADY_JITTER_MS),
            in_rate: 44100,
            source: 0,
            heard: Vec::with_capacity(8),
            bridge_audio_id: 0,
            ticks_per_ms: (freq.max(1000) as f64) / 1000.0,
            packet: Vec::with_capacity(16 * 1024),
            direct: Vec::with_capacity(32),
            mixed: Vec::with_capacity(4096),
        }
    }

    fn receive(&mut self, control: &AudioControl) {
        let mut packet = std::mem::take(&mut self.packet);
        while let Some(hdr) = self.consumer.try_pop(&mut packet) {
            match hdr.kind {
                KIND_PCM_AUDIO if !packet.is_empty() => {
                    if hdr._reserved != self.bridge_audio_id {
                        self.bridge_audio_id = hdr._reserved;
                        if self.source == BRIDGE_SOURCE {
                            self.restart(WIFI_STARTUP_JITTER_MS, WIFI_STEADY_JITTER_MS);
                        }
                    }
                    let rate = if hdr.width_or_rate >= 8000 { hdr.width_or_rate } else { 44100 };
                    let channels = hdr.height_or_ch.max(1);
                    self.accept(BRIDGE_SOURCE, hdr.capture_qpc, rate, channels, &packet, control);
                }
                KIND_STREAM_RESET
                    if self.source == BRIDGE_SOURCE && hdr._reserved == self.bridge_audio_id =>
                {
                    self.ring.clear();
                    self.resampler.reset();
                }
                _ => {}
            }
        }
        self.packet = packet;

        let mut direct = std::mem::take(&mut self.direct);
        control.drain_direct_pcm(&mut direct);
        for p in direct.drain(..) {
            let rate = if p.rate >= 8000 { p.rate } else { 48000 };
            self.accept(p.source, p.arrival_qpc, rate, p.channels.max(1), &p.pcm, control);
        }
        self.direct = direct;
    }

    /// Queues sound from `source` if that is the one to be heard.
    fn accept(
        &mut self,
        source: u32,
        arrival_qpc: i64,
        rate: u32,
        channels: u32,
        pcm: &[u8],
        control: &AudioControl,
    ) {
        let now_ms = arrival_qpc as f64 / self.ticks_per_ms;
        match self.heard.iter_mut().find(|(s, _)| *s == source) {
            Some(entry) => entry.1 = now_ms,
            None => self.heard.push((source, now_ms)),
        }
        self.heard.retain(|(_, at)| now_ms - at < SOURCE_SILENT_MS);
        let focus = control.focus.load(Ordering::Relaxed);
        let audible = select_audible(focus, self.source, self.heard.iter().map(|(s, _)| *s));
        if audible != self.source {
            self.source = audible;
            if USB_SOURCES.contains(&audible) {
                self.restart(USB_STARTUP_JITTER_MS, USB_STEADY_JITTER_MS);
            } else {
                self.restart(WIFI_STARTUP_JITTER_MS, WIFI_STEADY_JITTER_MS);
            }
        }
        if source != audible {
            return;
        }
        if rate != self.in_rate {
            self.in_rate = rate;
            self.ring.clear();
            self.resampler.reset();
        }
        let frames = pcm.len() / (channels as usize * 2);
        self.jitter.on_packet(now_ms, frames as f64 * 1000.0 / rate as f64);
        self.ring.push_i16_bytes(pcm, channels);
        control.telemetry.in_sample_rate.store(rate, Ordering::Relaxed);
        control.telemetry.packets_received.fetch_add(1, Ordering::Relaxed);
    }

    fn restart(&mut self, startup_floor_ms: f64, steady_floor_ms: f64) {
        self.ring.clear();
        self.resampler.reset();
        self.jitter = JitterTarget::with_floors(startup_floor_ms, steady_floor_ms);
    }

    fn render(
        &mut self,
        frames: usize,
        out_rate: u32,
        period_ms: f64,
        control: &AudioControl,
    ) -> &[[f32; 2]] {
        self.mixed.resize(frames, [0.0; 2]);
        self.resampler
            .set_fill(self.jitter.target_ms(period_ms), self.jitter.packet_ms());
        self.resampler.process(
            &mut self.ring,
            self.in_rate,
            out_rate,
            control.effective_gain(),
            &mut self.mixed,
        );
        &self.mixed
    }

    fn report(&self, queue_ms: f64, control: &AudioControl) {
        let t = &control.telemetry;
        let buffered = self.ring.len() as f64 * 1000.0 / self.in_rate as f64;
        t.buffer_ms_x10.store((buffered * 10.0) as u32, Ordering::Relaxed);
        t.latency_ms_x10
            .store(((buffered + queue_ms) * 10.0) as u32, Ordering::Relaxed);
        t.underruns.store(self.ring.underruns, Ordering::Relaxed);
        t.overruns.store(self.ring.overruns, Ordering::Relaxed);
    }
}

unsafe fn select_device(
    enumerator: &IMMDeviceEnumerator,
    query: Option<&str>,
) -> Result<(IMMDevice, Wanted)> {
    let mut wanted = Wanted::Default;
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
                        return Ok((dev, Wanted::Chosen));
                    }
                }
            }
            wanted = Wanted::Missing;
            tracing::warn!(query = q, "requested audio device not found; falling back to default");
        }
    }
    Ok((enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?, wanted))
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
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    let dll: Vec<u16> = OsStr::new("avrt.dll").encode_wide().chain(Some(0)).collect();
    let Ok(hmod) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
        return ProAudioMmcssGuard {
            handle: std::ptr::null_mut(),
            revert_fn: None,
        };
    };
    let set_fn = GetProcAddress(hmod, windows::core::s!("AvSetMmThreadCharacteristicsW"));
    let prio_fn = GetProcAddress(hmod, windows::core::s!("AvSetMmThreadPriority"));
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
        if !handle.is_null() {
            if let Some(pp) = prio_fn {
                // AVRT_PRIORITY_CRITICAL = 2: prevents GPU/browser/OS spikes from starving WASAPI.
                let set_prio: unsafe extern "system" fn(*mut c_void, i32) -> i32 =
                    std::mem::transmute(pp);
                let _ = set_prio(handle, 2);
            }
        }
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
