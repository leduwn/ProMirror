//! In-process 32-bit (`i686`) Rust hook DLL loaded directly by `ProMirror.exe`!
//! Keeps 100% of ProMirror's existing C# WinForms/WPF UI intact while replacing
//! `WXMedia.dll` (D3D9Ex / CPU YUV->RGB / SoundPlayer) with our zero-copy Rust x64 Engine.

#![cfg(target_arch = "x86")]

pub mod abi;
pub mod iat_hook;
pub mod media_hooks;
pub mod net_hooks;

use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use promirror_ipc::control::SharedControlBlock;
use promirror_ipc::protocol::{
    audio_event_name, audio_shm_name, video_event_name, video_shm_name, MAGIC_AUDIO_RING,
    MAGIC_VIDEO_RING,
};
use promirror_ipc::ring::ShmRingProducer;
use windows::core::PCSTR;
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessInformation, ProcessPowerThrottling, SetProcessInformation,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE,
};

static CONTROL: OnceLock<SharedControlBlock> = OnceLock::new();
static TIMER_PERIOD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn emit_stream_open(_stream_id: u32, _via: &str) {}
pub(crate) fn emit_stream_close(_stream_id: u32) {}
pub(crate) fn emit_stream_rot(_stream_id: u32, _rot: i32) {}

/// Enables 1ms timer resolution INSIDE the host process (`ProMirror.exe`) where `libairplay.dll`
/// runs! Because Windows 10 2004+ / Windows 11 `timeBeginPeriod(1)` is strictly PER-PROCESS and
/// our IAT hooks bypass `WXMedia.dll` initialization, without this `libairplay.dll`'s
/// `MirrorDataFunc` `WXSleepMs(1)` sleeps 15.6ms per empty-queue poll -> bursty FPS & latency!
unsafe fn enable_host_1ms_timer() {
    if TIMER_PERIOD_ACTIVE.swap(true, Ordering::AcqRel) {
        return;
    }
    let proc = GetCurrentProcess();
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    let sz = std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    if GetProcessInformation(
        proc,
        ProcessPowerThrottling,
        &mut state as *mut _ as *mut std::ffi::c_void,
        sz,
    )
    .is_ok()
    {
        state.ControlMask |= PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        state.StateMask &= !PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let _ = SetProcessInformation(
            proc,
            ProcessPowerThrottling,
            &state as *const _ as *const std::ffi::c_void,
            sz,
        );
    }
    if let Ok(winmm) = LoadLibraryA(PCSTR(b"winmm.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(winmm, PCSTR(b"timeBeginPeriod\0".as_ptr())) {
            let f: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(p);
            let _ = f(1);
        }
    }
}

unsafe fn disable_host_1ms_timer() {
    if !TIMER_PERIOD_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Ok(winmm) = GetModuleHandleA(PCSTR(b"winmm.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(winmm, PCSTR(b"timeEndPeriod\0".as_ptr())) {
            let f: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(p);
            let _ = f(1);
        }
    }
}

/// Installs all 10 `WXMedia.dll` IAT hooks on already-loaded `libairplay.dll` inside `ProMirror.exe`,
/// and connects the lock-free Video/Audio Shared Memory rings + Control Block for `session`.
/// Returns number of hooked IAT slots (`10` on full success, negative error code on failure).
#[no_mangle]
pub unsafe extern "C" fn pm_hook_install(session_utf8: *const u8, session_len: i32) -> i32 {
    let session = if session_utf8.is_null() || session_len <= 0 {
        "promirror"
    } else {
        let slice = std::slice::from_raw_parts(session_utf8, session_len as usize);
        std::str::from_utf8(slice).unwrap_or("promirror")
    };

    if CONTROL.get().is_none() {
        match SharedControlBlock::create_or_open(session) {
            Ok(ctrl) => {
                ctrl.block()
                    .host_pid
                    .store(std::process::id(), Ordering::Release);
                let _ = CONTROL.set(ctrl);
            }
            Err(_) => return -1,
        }
    }

    let v_shm = video_shm_name(session);
    let v_evt = video_event_name(session);
    let a_shm = audio_shm_name(session);
    let a_evt = audio_event_name(session);

    let video_prod = match ShmRingProducer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
    {
        Ok(p) => p,
        Err(_) => return -2,
    };
    let audio_prod = match ShmRingProducer::create(&a_shm, &a_evt, MAGIC_AUDIO_RING, 2 * 1024 * 1024)
    {
        Ok(p) => p,
        Err(_) => return -3,
    };

    media_hooks::init_ipc(video_prod, audio_prod);

    // Request 1ms timer resolution in ProMirror.exe so libairplay.dll's WXSleepMs(1) never
    // falls back to 15.6ms Windows default timer granularity!
    enable_host_1ms_timer();

    let Ok(h_airplay) = GetModuleHandleA(PCSTR(b"libairplay.dll\0".as_ptr()))
        .or_else(|_| LoadLibraryA(PCSTR(b"libairplay.dll\0".as_ptr())))
    else {
        return -4;
    };

    let hooked = media_hooks::install_wxmedia_hooks(h_airplay);
    // Also hook libwxaus.dll (iOS USB) automatically if already loaded in this process.
    if let Ok(h_aus) = GetModuleHandleA(PCSTR(b"libwxaus.dll\0".as_ptr())) {
        let _ = media_hooks::install_wxmedia_hooks_on_aus(h_aus);
    }
    hooked as i32
}

/// Optional explicit call before/after `libwxaus.dll` is loaded to route wired iOS USB video & audio
/// through the 64-bit Rust D3D11VA + Virtual Camera + WASAPI engine as well, and suppress
/// `WXDeviceInitMirror` / `WXVideoRenderCreate` (32-bit D3D9/DXVA2 RAM bloat).
#[no_mangle]
pub unsafe extern "C" fn pm_hook_install_aus() -> i32 {
    let Ok(h_aus) = GetModuleHandleA(PCSTR(b"libwxaus.dll\0".as_ptr()))
        .or_else(|_| LoadLibraryA(PCSTR(b"libwxaus.dll\0".as_ptr())))
    else {
        return -4;
    };
    media_hooks::install_wxmedia_hooks_on_aus(h_aus) as i32
}

pub(crate) fn set_stream_rotation(rotation: i32) {
    if let Some(ctrl) = CONTROL.get() {
        ctrl.block()
            .stream_rotation
            .store(rotation.rem_euclid(4), Ordering::Release);
    }
}

pub(crate) fn ensure_target_hwnd_if_zero(hwnd: u64) {
    if hwnd == 0 {
        return;
    }
    if let Some(ctrl) = CONTROL.get() {
        let _ = ctrl.block().target_hwnd.compare_exchange(
            0,
            hwnd,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_set_target_hwnd(hwnd: u64) {
    if let Some(ctrl) = CONTROL.get() {
        ctrl.block().target_hwnd.store(hwnd, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_set_rotation(rotation: i32) {
    if let Some(ctrl) = CONTROL.get() {
        ctrl.block()
            .rotation
            .store(rotation.rem_euclid(4), Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_set_vcam(enabled: i32, width: u32, height: u32, fmt: u32) {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        b.vcam_enabled
            .store(if enabled != 0 { 1 } else { 0 }, Ordering::Release);
        if width >= 64 {
            b.vcam_width.store(width & !1, Ordering::Release);
        }
        if height >= 64 {
            b.vcam_height.store(height & !1, Ordering::Release);
        }
        if fmt == 1 || fmt == 2 {
            b.vcam_format.store(fmt, Ordering::Release);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_set_audio(muted: i32, volume: f32) {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        b.audio_muted
            .store(if muted != 0 { 1 } else { 0 }, Ordering::Release);
        b.audio_volume_bits
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_set_color(
    brightness: i32,
    contrast_pct: u32,
    saturation_pct: u32,
    warmth: i32,
    sharpness_pct: u32,
) {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        b.color_brightness
            .store(brightness.clamp(-50, 50), Ordering::Release);
        b.color_contrast
            .store(contrast_pct.clamp(50, 150), Ordering::Release);
        b.color_saturation
            .store(saturation_pct.clamp(0, 200), Ordering::Release);
        b.color_warmth
            .store(warmth.clamp(-50, 50), Ordering::Release);
        b.color_sharpness
            .store(sharpness_pct.clamp(0, 100), Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_get_telemetry(
    rx_fps_x10: *mut u32,
    out_fps_x10: *mut u32,
    dec_ms_x100: *mut u32,
    hw_active: *mut u32,
    vcam_active: *mut u32,
) {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        if !rx_fps_x10.is_null() {
            *rx_fps_x10 = b.rx_fps_x10.load(Ordering::Relaxed);
        }
        if !out_fps_x10.is_null() {
            *out_fps_x10 = b.out_fps_x10.load(Ordering::Relaxed);
        }
        if !dec_ms_x100.is_null() {
            *dec_ms_x100 = b.decode_ms_x100.load(Ordering::Relaxed);
        }
        if !hw_active.is_null() {
            *hw_active = b.hw_decode_active.load(Ordering::Relaxed);
        }
        if !vcam_active.is_null() {
            *vcam_active = b.vcam_active.load(Ordering::Relaxed);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_get_video_size(out_w: *mut u32, out_h: *mut u32) {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        if !out_w.is_null() {
            *out_w = b.video_width.load(Ordering::Relaxed);
        }
        if !out_h.is_null() {
            *out_h = b.video_height.load(Ordering::Relaxed);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_wake_engine() {
    media_hooks::wake_video_engine();
}

#[no_mangle]
pub unsafe extern "C" fn pm_hook_shutdown() {
    if let Some(ctrl) = CONTROL.get() {
        let b = ctrl.block();
        b.target_hwnd.store(0, Ordering::Release);
        b.shutdown_requested.store(1, Ordering::Release);
    }
    media_hooks::signal_shutdown();
    disable_host_1ms_timer();
}
