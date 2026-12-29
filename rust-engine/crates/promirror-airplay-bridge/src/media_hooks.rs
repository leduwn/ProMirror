use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use promirror_core::audio_route::AudioRouter;
use promirror_ipc::protocol::*;
use promirror_ipc::ring::{qpc_now, ShmRingProducer};
use promirror_ipc::sps::{
    avcc_extradata_to_annexb, avcc_packet_to_annexb, contains_idr_annexb, find_sps_in_annexb,
    is_annexb, patch_annexb_sps_zero_reorder,
};
use windows::core::PCSTR;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

use crate::iat_hook::{
    patch_iat_if_matches, RVA_IAT_AUS_WX_AIRPLAY_PUSH, RVA_IAT_AUS_WX_DEVICE_INIT_MIRROR,
    RVA_IAT_AUS_WX_H264_CREATE, RVA_IAT_AUS_WX_H264_DESTROY, RVA_IAT_AUS_WX_H264_GET_FRAME2,
    RVA_IAT_AUS_WX_H264_GET_HEIGHT, RVA_IAT_AUS_WX_H264_GET_WIDTH, RVA_IAT_AUS_WX_H264_SEND_PACKET,
    RVA_IAT_AUS_WX_SOUND_CREATE, RVA_IAT_AUS_WX_SOUND_DESTROY, RVA_IAT_AUS_WX_SOUND_WRITE,
    RVA_IAT_AUS_WX_VIDEO_RENDER_CHANGE_MODE, RVA_IAT_AUS_WX_VIDEO_RENDER_CREATE,
    RVA_IAT_AUS_WX_VIDEO_RENDER_DESTROY, RVA_IAT_AUS_WX_VIDEO_RENDER_DISPLAY,
    RVA_IAT_WX_AIRPLAY_PUSH, RVA_IAT_WX_DEVICE_INIT_MIRROR, RVA_IAT_WX_H264_CREATE,
    RVA_IAT_WX_H264_DESTROY, RVA_IAT_WX_H264_GET_FRAME, RVA_IAT_WX_H264_GET_HEIGHT,
    RVA_IAT_WX_H264_GET_WIDTH, RVA_IAT_WX_H264_SEND_PACKET, RVA_IAT_WX_H264_SET_HW,
    RVA_IAT_WX_SOUND_CREATE, RVA_IAT_WX_SOUND_DESTROY, RVA_IAT_WX_SOUND_WRITE,
    RVA_IAT_WX_VIDEO_RENDER_CHANGE_MODE, RVA_IAT_WX_VIDEO_RENDER_CREATE,
    RVA_IAT_WX_VIDEO_RENDER_CREATE_EX, RVA_IAT_WX_VIDEO_RENDER_DESTROY,
    RVA_IAT_WX_VIDEO_RENDER_DISPLAY,
};

struct BridgeIpc {
    video: Mutex<ShmRingProducer>,
    audio: Mutex<ShmRingProducer>,
}

static IPC: OnceLock<BridgeIpc> = OnceLock::new();
static LOGGED_FIRST_PACKET: AtomicBool = AtomicBool::new(false);
static NEXT_STREAM_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_AUDIO_ID: AtomicU32 = AtomicU32::new(1);
static AUDIO_ROUTER: Mutex<AudioRouter<Ipv4Addr>> = Mutex::new(AudioRouter::new());
/// The router's decision, readable from the audio threads without a lock.
static AUDIBLE_ID: AtomicU32 = AtomicU32::new(0);

/// Starts stream and audio ids after `base`. Each restart of the bridge gets its own range so
/// that the app never confuses a new stream with one that already ended.
pub fn set_id_base(base: u32) {
    NEXT_STREAM_ID.store(base + 1, Ordering::Relaxed);
    NEXT_AUDIO_ID.store(base + 1, Ordering::Relaxed);
}

fn route_audio(change: impl FnOnce(&mut AudioRouter<Ipv4Addr>)) {
    if let Ok(mut router) = AUDIO_ROUTER.lock() {
        change(&mut router);
        AUDIBLE_ID.store(router.audible(), Ordering::Relaxed);
    }
}

/// Makes the phone at `owner` the one that is heard.
pub fn set_audio_focus(owner: Ipv4Addr) {
    route_audio(|r| r.set_focus(Some(owner)));
}

pub(crate) fn alloc_stream_id() -> u32 {
    NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn alloc_audio_id(
    phones: &[Ipv4Addr],
    last_contact: Option<Ipv4Addr>,
    just_connected: bool,
) -> u32 {
    let id = NEXT_AUDIO_ID.fetch_add(1, Ordering::Relaxed);
    route_audio(|r| r.open(id, phones, last_contact, just_connected));
    id
}

pub(crate) fn release_audio_id(audio_id: u32) {
    route_audio(|r| r.close(audio_id));
}

pub(crate) fn is_audible(audio_id: u32) -> bool {
    AUDIBLE_ID.load(Ordering::Relaxed) == audio_id
}

pub(crate) unsafe fn boost_media_thread_pub(high: bool) {
    boost_media_thread(high);
}

pub(crate) fn push_video_reset(stream_id: u32) {
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_STREAM_RESET,
            _reserved: stream_id,
            capture_qpc: qpc_now(),
            ..Default::default()
        };
        if let Ok(v) = ipc.video.lock() {
            let _ = v.try_push(hdr, &[]);
        }
    }
}

pub(crate) fn push_video_extradata(stream_id: u32, w: u32, h: u32, pts_us: i64, annexb: &[u8]) {
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_H264_EXTRADATA,
            flags: 0,
            payload_len: annexb.len() as u32,
            width_or_rate: w,
            height_or_ch: h,
            _reserved: stream_id,
            pts_us,
            capture_qpc: qpc_now(),
        };
        if let Ok(v) = ipc.video.lock() {
            let _ = v.try_push(hdr, annexb);
        }
    }
}

pub(crate) fn push_video_au(
    stream_id: u32,
    w: u32,
    h: u32,
    flags: u32,
    pts_us: i64,
    capture_qpc: i64,
    prefix: &[u8],
    body: &[u8],
) -> bool {
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_H264_AU,
            flags,
            payload_len: 0,
            width_or_rate: w,
            height_or_ch: h,
            _reserved: stream_id,
            pts_us,
            capture_qpc,
        };
        if let Ok(v) = ipc.video.lock() {
            return matches!(v.try_push_prefixed(hdr, prefix, body), Ok(true));
        }
    }
    false
}

pub(crate) fn push_audio_pcm(audio_id: u32, sample_rate: u32, channels: u32, pcm: &[u8]) {
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_PCM_AUDIO,
            flags: 0,
            payload_len: pcm.len() as u32,
            width_or_rate: sample_rate,
            height_or_ch: channels,
            _reserved: audio_id,
            pts_us: 0,
            capture_qpc: qpc_now(),
        };
        if let Ok(a) = ipc.audio.lock() {
            let _ = a.try_push(hdr, pcm);
        }
    }
}

/// Tells the player to drop sound the phone has cancelled (pause or seek).
pub(crate) fn push_audio_flush(audio_id: u32) {
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_STREAM_RESET,
            _reserved: audio_id,
            capture_qpc: qpc_now(),
            ..Default::default()
        };
        if let Ok(a) = ipc.audio.lock() {
            let _ = a.try_push(hdr, &[]);
        }
    }
}

struct ShimDecoder {
    stream_id: u32,
    via_usb: bool,
    thread_boosted: bool,
    last_rot: i32,
    width: i32,
    height: i32,
    is_avcc: bool,
    sps_pps_annexb: Vec<u8>,
    need_sps_pps: bool,
    discontinuity: bool,
    annexb_scratch: Vec<u8>,
    /// Minimal pseudo-AVFrame buffer returned to `libwxaus.dll` from `WXH264DecGetFrame2`.
    fake_frame: Box<[u8; 0x80]>,
}

struct ShimAudio {
    audio_id: u32,
    sample_rate: i32,
    channels: i32,
    thread_boosted: bool,
}

/// Elevates the current `libairplay.dll` / `libshairplay-1.dll` recv/decrypt/audio thread
/// priority and registers with Windows MMCSS (`Games` / `Pro Audio` + Critical priority) so
/// Wi-Fi video & audio bursts are never preempted.
unsafe fn boost_media_thread(high: bool) {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    if let Ok(avrt) = LoadLibraryA(PCSTR(b"avrt.dll\0".as_ptr())) {
        if let Some(p) = GetProcAddress(avrt, PCSTR(b"AvSetMmThreadCharacteristicsA\0".as_ptr())) {
            let f: unsafe extern "system" fn(*const u8, *mut u32) -> *mut c_void =
                std::mem::transmute(p);
            let mut task_idx = 0u32;
            let task = if high { b"Games\0".as_ptr() } else { b"Pro Audio\0".as_ptr() };
            let handle = f(task, &mut task_idx);
            if !handle.is_null() {
                if let Some(pp) = GetProcAddress(avrt, PCSTR(b"AvSetMmThreadPriority\0".as_ptr())) {
                    // AVRT_PRIORITY_CRITICAL = 2 for Pro Audio, AVRT_PRIORITY_HIGH = 1 for Games.
                    let set_prio: unsafe extern "system" fn(*mut c_void, i32) -> i32 =
                        std::mem::transmute(pp);
                    let _ = set_prio(handle, if high { 1 } else { 2 });
                }
            }
        }
    }
}

pub fn init_ipc(video: ShmRingProducer, audio: ShmRingProducer) {
    let _ = IPC.set(BridgeIpc {
        video: Mutex::new(video),
        audio: Mutex::new(audio),
    });
}

pub fn signal_shutdown() {
    if let Some(ipc) = IPC.get() {
        if let Ok(v) = ipc.video.lock() {
            v.mark_shutdown();
        }
        if let Ok(a) = ipc.audio.lock() {
            a.mark_shutdown();
        }
    }
}

#[allow(dead_code)]
pub fn wake_video_engine() {
    if let Some(ipc) = IPC.get() {
        if let Ok(v) = ipc.video.lock() {
            v.wake_consumer();
        }
    }
}

pub unsafe fn install_wxmedia_hooks(h_airplay: HMODULE) -> usize {
    let h_wx = match GetModuleHandleA(PCSTR(b"WXMedia.dll\0".as_ptr()))
        .or_else(|_| LoadLibraryA(PCSTR(b"WXMedia.dll\0".as_ptr())))
    {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(?e, "failed to resolve WXMedia.dll for IAT interception");
            return 0;
        }
    };

    let entries: &[(&[u8], usize, *const c_void, &str)] = &[
        (b"WXDeviceInitMirror\0", RVA_IAT_WX_DEVICE_INIT_MIRROR, shim_device_init_mirror as *const c_void, "WXDeviceInitMirror"),
        (b"WXAirplayPush\0", RVA_IAT_WX_AIRPLAY_PUSH, shim_airplay_push as *const c_void, "WXAirplayPush"),
        (b"WXVideoRenderCreateEx\0", RVA_IAT_WX_VIDEO_RENDER_CREATE_EX, shim_video_render_create as *const c_void, "WXVideoRenderCreateEx"),
        (b"WXVideoRenderCreate\0", RVA_IAT_WX_VIDEO_RENDER_CREATE, shim_video_render_create as *const c_void, "WXVideoRenderCreate"),
        (b"WXVideoRenderDestroy\0", RVA_IAT_WX_VIDEO_RENDER_DESTROY, shim_video_render_destroy as *const c_void, "WXVideoRenderDestroy"),
        (b"WXVideoRenderChangeMode\0", RVA_IAT_WX_VIDEO_RENDER_CHANGE_MODE, shim_video_render_change_mode as *const c_void, "WXVideoRenderChangeMode"),
        (b"WXVideoRenderDisplay\0", RVA_IAT_WX_VIDEO_RENDER_DISPLAY, shim_video_render_display as *const c_void, "WXVideoRenderDisplay"),
        (b"WXH264DecSetHw\0", RVA_IAT_WX_H264_SET_HW, shim_h264_set_hw as *const c_void, "WXH264DecSetHw"),
        (b"WXH264DecCreate\0", RVA_IAT_WX_H264_CREATE, shim_h264_create_airplay as *const c_void, "WXH264DecCreate"),
        (b"WXH264DecDestroy\0", RVA_IAT_WX_H264_DESTROY, shim_h264_destroy as *const c_void, "WXH264DecDestroy"),
        (b"WXH264DecSendPacket\0", RVA_IAT_WX_H264_SEND_PACKET, shim_h264_send_packet as *const c_void, "WXH264DecSendPacket"),
        (b"WXH264DecGetWidth\0", RVA_IAT_WX_H264_GET_WIDTH, shim_h264_get_width as *const c_void, "WXH264DecGetWidth"),
        (b"WXH264DecGetHeight\0", RVA_IAT_WX_H264_GET_HEIGHT, shim_h264_get_height as *const c_void, "WXH264DecGetHeight"),
        (b"WXH264DecGetFrame\0", RVA_IAT_WX_H264_GET_FRAME, shim_h264_get_frame as *const c_void, "WXH264DecGetFrame"),
        (b"WXSoundPlayerCreate\0", RVA_IAT_WX_SOUND_CREATE, shim_sound_create as *const c_void, "WXSoundPlayerCreate"),
        (b"WXSoundPlayerWriteData\0", RVA_IAT_WX_SOUND_WRITE, shim_sound_write as *const c_void, "WXSoundPlayerWriteData"),
        (b"WXSoundPlayerDestroy\0", RVA_IAT_WX_SOUND_DESTROY, shim_sound_destroy as *const c_void, "WXSoundPlayerDestroy"),
    ];

    let mut applied = 0usize;
    for &(sym, rva, repl, label) in entries {
        if let Some(orig) = GetProcAddress(h_wx, PCSTR(sym.as_ptr())) {
            if patch_iat_if_matches(h_airplay, rva, orig as *const c_void, repl, label) {
                applied += 1;
            }
        } else {
            tracing::warn!(label, "symbol not found in WXMedia.dll");
        }
    }
    applied
}

/// Installs all 9 `WXMedia.dll` IAT hooks on `libwxaus.dll` (iOS USB QuickTime mirroring)
/// so wired iPhone mirroring also runs through the 64-bit Rust D3D11VA + VCam + WASAPI pipeline.
pub unsafe fn install_wxmedia_hooks_on_aus(h_aus: HMODULE) -> usize {
    let h_wx = match GetModuleHandleA(PCSTR(b"WXMedia.dll\0".as_ptr()))
        .or_else(|_| LoadLibraryA(PCSTR(b"WXMedia.dll\0".as_ptr())))
    {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(?e, "failed to resolve WXMedia.dll for libwxaus IAT interception");
            return 0;
        }
    };

    let entries: &[(&[u8], usize, *const c_void, &str)] = &[
        (b"WXDeviceInitMirror\0", RVA_IAT_AUS_WX_DEVICE_INIT_MIRROR, shim_device_init_mirror as *const c_void, "AUS:WXDeviceInitMirror"),
        (b"WXAirplayPush\0", RVA_IAT_AUS_WX_AIRPLAY_PUSH, shim_airplay_push as *const c_void, "AUS:WXAirplayPush"),
        (b"WXVideoRenderCreate\0", RVA_IAT_AUS_WX_VIDEO_RENDER_CREATE, shim_video_render_create as *const c_void, "AUS:WXVideoRenderCreate"),
        (b"WXVideoRenderDestroy\0", RVA_IAT_AUS_WX_VIDEO_RENDER_DESTROY, shim_video_render_destroy as *const c_void, "AUS:WXVideoRenderDestroy"),
        (b"WXVideoRenderChangeMode\0", RVA_IAT_AUS_WX_VIDEO_RENDER_CHANGE_MODE, shim_video_render_change_mode as *const c_void, "AUS:WXVideoRenderChangeMode"),
        (b"WXVideoRenderDisplay\0", RVA_IAT_AUS_WX_VIDEO_RENDER_DISPLAY, shim_video_render_display as *const c_void, "AUS:WXVideoRenderDisplay"),
        (b"WXH264DecCreate\0", RVA_IAT_AUS_WX_H264_CREATE, shim_h264_create_usb as *const c_void, "AUS:WXH264DecCreate"),
        (b"WXH264DecDestroy\0", RVA_IAT_AUS_WX_H264_DESTROY, shim_h264_destroy as *const c_void, "AUS:WXH264DecDestroy"),
        (b"WXH264DecSendPacket\0", RVA_IAT_AUS_WX_H264_SEND_PACKET, shim_h264_send_packet as *const c_void, "AUS:WXH264DecSendPacket"),
        (b"WXH264DecGetWidth\0", RVA_IAT_AUS_WX_H264_GET_WIDTH, shim_h264_get_width as *const c_void, "AUS:WXH264DecGetWidth"),
        (b"WXH264DecGetHeight\0", RVA_IAT_AUS_WX_H264_GET_HEIGHT, shim_h264_get_height as *const c_void, "AUS:WXH264DecGetHeight"),
        (b"WXH264DecGetFrame2\0", RVA_IAT_AUS_WX_H264_GET_FRAME2, shim_h264_get_frame2 as *const c_void, "AUS:WXH264DecGetFrame2"),
        (b"WXSoundPlayerCreate\0", RVA_IAT_AUS_WX_SOUND_CREATE, shim_sound_create as *const c_void, "AUS:WXSoundPlayerCreate"),
        (b"WXSoundPlayerWriteData\0", RVA_IAT_AUS_WX_SOUND_WRITE, shim_sound_write as *const c_void, "AUS:WXSoundPlayerWriteData"),
        (b"WXSoundPlayerDestroy\0", RVA_IAT_AUS_WX_SOUND_DESTROY, shim_sound_destroy as *const c_void, "AUS:WXSoundPlayerDestroy"),
    ];

    let mut applied = 0usize;
    for &(sym, rva, repl, label) in entries {
        if let Some(orig) = GetProcAddress(h_wx, PCSTR(sym.as_ptr())) {
            if patch_iat_if_matches(h_aus, rva, orig as *const c_void, repl, label) {
                applied += 1;
            }
        }
    }
    applied
}

// Stub out WXMedia's legacy 32-bit D3D9/DXVA2 device & renderer initialization completely!
// Without these hooks, libairplay.dll & libwxaus.dll initialize Direct3D9 + DXVA2 + Intel 32-bit
// shader compilers (igc32.dll / igd9trinity32.dll / igd9dxva32.dll / media_bin_32.dll) wasting
// ~100 MB of RAM inside ProMirror.exe even though 100% of video/audio runs in promirror-engine-x64.
unsafe extern "C" fn shim_device_init_mirror(_log_name: *const u16) {
    tracing::debug!("shim WXDeviceInitMirror suppressed (32-bit D3D9/DXVA2 disabled)");
}

unsafe extern "C" fn shim_airplay_push(_data: *mut c_void) {}

unsafe extern "C" fn shim_video_render_create(
    hwnd: *mut c_void,
    _width: i32,
    _height: i32,
) -> *mut c_void {
    // Failsafe: if either libairplay.dll or libwxaus.dll creates its renderer with a valid
    // DisplayCtrliOS HWND before C# calls SetTargetWindow, bind it immediately so the preview
    // can never stay black.
    if !hwnd.is_null() {
        crate::ensure_target_hwnd_if_zero(hwnd as usize as u64);
    }
    // Non-null sentinel so libairplay/libwxaus considers renderer valid and never falls back to SDL.
    0x1001usize as *mut c_void
}

unsafe extern "C" fn shim_video_render_destroy(_h_render: *mut c_void) {}

unsafe extern "C" fn shim_video_render_change_mode(_h_render: *mut c_void, _mode: i32) {}

unsafe extern "C" fn shim_video_render_display(
    _h_render: *mut c_void,
    _frame: *mut c_void,
    _fixed: i32,
    _rotate: i32,
) {
}

unsafe extern "C" fn shim_h264_set_hw(mode: i32) {
    tracing::debug!(mode, "shim WXH264DecSetHw ignored (handled by x64 D3D11VA)");
}

unsafe extern "C" fn shim_h264_create_airplay(extra_data: *const u8, extra_size: i32) -> *mut c_void {
    shim_h264_create_inner(extra_data, extra_size, false, "airplay")
}

unsafe extern "C" fn shim_h264_create_usb(extra_data: *const u8, extra_size: i32) -> *mut c_void {
    shim_h264_create_inner(extra_data, extra_size, true, "usb")
}

unsafe fn shim_h264_create_inner(
    extra_data: *const u8,
    extra_size: i32,
    via_usb: bool,
    via_tag: &str,
) -> *mut c_void {
    let stream_id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
    LOGGED_FIRST_PACKET.store(false, Ordering::Relaxed);
    if via_usb {
        crate::set_stream_rotation(0);
    }
    crate::emit_stream_open(stream_id, via_tag);
    let mut dec = Box::new(ShimDecoder {
        stream_id,
        via_usb,
        thread_boosted: false,
        last_rot: 0,
        width: 0,
        height: 0,
        is_avcc: false,
        sps_pps_annexb: Vec::new(),
        need_sps_pps: true,
        discontinuity: false,
        annexb_scratch: Vec::with_capacity(256 * 1024),
        fake_frame: Box::new([0u8; 0x80]),
    });

    if !extra_data.is_null() && extra_size > 0 {
        let slice = std::slice::from_raw_parts(extra_data, extra_size as usize);
        let payload_to_send: Vec<u8>;
        if let Some((annexb, sps)) = avcc_extradata_to_annexb(slice) {
            // Valid ISO/IEC 14496-15 avcC box (standard AirPlay Screen Mirroring format).
            dec.is_avcc = true;
            if let Some(info) = sps {
                dec.width = info.width as i32;
                dec.height = info.height as i32;
            }
            dec.sps_pps_annexb = annexb.clone();
            payload_to_send = annexb;
        } else if is_annexb(slice) {
            // Wired iOS USB (`libwxaus.dll`) passes Annex-B `[00 00 00 01][SPS][00 00 00 01][PPS]`.
            // Patch SPS with `max_num_reorder_frames = 0` so USB also gets 0-frame (<1ms) decode!
            dec.is_avcc = false;
            let (patched, sps, _) = patch_annexb_sps_zero_reorder(slice);
            if let Some(info) = sps {
                dec.width = info.width as i32;
                dec.height = info.height as i32;
            }
            let normalized = if !patched.is_empty() {
                patched
            } else {
                slice.to_vec()
            };
            dec.sps_pps_annexb = normalized.clone();
            payload_to_send = normalized;
        } else {
            payload_to_send = slice.to_vec();
        }
        tracing::info!(
            extra_size,
            is_avcc = dec.is_avcc,
            annexb_len = payload_to_send.len(),
            w = dec.width,
            h = dec.height,
            "shim WXH264DecCreate (normalized to Annex-B)"
        );
        if let Some(ipc) = IPC.get() {
            let hdr = PacketHeader {
                kind: KIND_H264_EXTRADATA,
                flags: 0,
                payload_len: payload_to_send.len() as u32,
                width_or_rate: dec.width.max(0) as u32,
                height_or_ch: dec.height.max(0) as u32,
                _reserved: dec.stream_id,
                pts_us: 0,
                capture_qpc: qpc_now(),
            };
            if let Ok(v) = ipc.video.lock() {
                let _ = v.try_push(hdr, &payload_to_send);
            }
        }
    } else {
        tracing::info!(stream_id = dec.stream_id, "shim WXH264DecCreate (no extradata)");
    }

    Box::into_raw(dec) as *mut c_void
}

unsafe extern "C" fn shim_h264_destroy(h_dec: *mut c_void) {
    let mut stream_id = 0u32;
    if !h_dec.is_null() {
        let dec = Box::from_raw(h_dec as *mut ShimDecoder);
        stream_id = dec.stream_id;
        if dec.via_usb {
            crate::set_stream_rotation(0);
        }
    }
    if stream_id != 0 {
        crate::emit_stream_close(stream_id);
    }
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_STREAM_RESET,
            _reserved: stream_id,
            capture_qpc: qpc_now(),
            ..Default::default()
        };
        if let Ok(v) = ipc.video.lock() {
            let _ = v.try_push(hdr, &[]);
        }
    }
    tracing::info!(stream_id, "shim WXH264DecDestroy");
}

unsafe extern "C" fn shim_h264_send_packet(
    h_dec: *mut c_void,
    data: *const u8,
    len: i32,
    pts: i64,
) -> i32 {
    let capture_qpc = qpc_now();
    if h_dec.is_null() || data.is_null() || len <= 0 {
        return 0;
    }
    let dec = &mut *(h_dec as *mut ShimDecoder);
    if !dec.thread_boosted {
        dec.thread_boosted = true;
        boost_media_thread(true);
    }
    let slice = std::slice::from_raw_parts(data, len as usize);

    // CRITICAL (verified in libairplay.dll @ 0x1005613A):
    // On iPhone portrait <-> landscape rotation, AirPlay sends a new `avcC` box (payload_type == 1).
    // Because h_dec already exists, libairplay feeds that raw `avcC` box directly into WXH264DecSendPacket!
    // A valid 4-byte AVCC packet < 512 bytes can NEVER have slice[0] == 1 (that would mean >= 16 MiB),
    // so checking `slice[0] == 1 && slice.len() < 512` + valid avcC SPS parse has zero false positives.
    if slice.len() >= 10 && slice.len() < 512 && slice[0] == 1 {
        if let Some((annexb_sps_pps, Some(info))) = avcc_extradata_to_annexb(slice) {
            dec.is_avcc = true;
            dec.width = info.width as i32;
            dec.height = info.height as i32;
            let changed = dec.sps_pps_annexb != annexb_sps_pps;
            dec.sps_pps_annexb = annexb_sps_pps.clone();
            dec.need_sps_pps = true;
            if changed {
                dec.discontinuity = true;
                tracing::info!(
                    w = dec.width,
                    h = dec.height,
                    avcc_len = slice.len(),
                    "mid-stream avcC intercepted in WXH264DecSendPacket (rotation/resolution change!)"
                );
                if let Some(ipc) = IPC.get() {
                    if let Ok(v) = ipc.video.lock() {
                        let reset_hdr = PacketHeader {
                            kind: KIND_STREAM_RESET,
                            _reserved: dec.stream_id,
                            capture_qpc: qpc_now(),
                            ..Default::default()
                        };
                        let _ = v.try_push(reset_hdr, &[]);
                        let ext_hdr = PacketHeader {
                            kind: KIND_H264_EXTRADATA,
                            flags: 0,
                            payload_len: annexb_sps_pps.len() as u32,
                            width_or_rate: info.width,
                            height_or_ch: info.height,
                            _reserved: dec.stream_id,
                            pts_us: pts,
                            capture_qpc: qpc_now(),
                        };
                        let _ = v.try_push(ext_hdr, &annexb_sps_pps);
                    }
                }
            }
            return 1;
        }
    }

    // CRITICAL (verified in libwxaus.dll @ 0x10029DAD):
    // Wired iOS USB sends standalone Annex-B `[00 00 00 01][SPS][00 00 00 01][PPS]` packets
    // (without any VCL slice) via `WXH264DecSendPacket` whenever iOS sends a format description!
    // Intercept, patch SPS for zero-reorder, and ONLY reset the decoder when SPS/PPS changed
    // (avoiding periodic micro-stutter if iOS resends identical SPS/PPS before keyframes).
    if !dec.is_avcc && slice.len() >= 10 && slice.len() < 1024 && is_annexb(slice) {
        let (patched, sps_opt, has_vcl) = patch_annexb_sps_zero_reorder(slice);
        if let Some(info) = sps_opt {
            if !has_vcl && !patched.is_empty() {
                dec.width = info.width as i32;
                dec.height = info.height as i32;
                let changed = dec.sps_pps_annexb != patched;
                dec.sps_pps_annexb = patched.clone();
                dec.need_sps_pps = true;
                if changed {
                    dec.discontinuity = true;
                    tracing::info!(
                        w = dec.width,
                        h = dec.height,
                        len = patched.len(),
                        "mid-stream Annex-B SPS/PPS intercepted from USB (resolution/format change)"
                    );
                    if let Some(ipc) = IPC.get() {
                        if let Ok(v) = ipc.video.lock() {
                            let reset_hdr = PacketHeader {
                                kind: KIND_STREAM_RESET,
                                _reserved: dec.stream_id,
                                capture_qpc: qpc_now(),
                                ..Default::default()
                            };
                            let _ = v.try_push(reset_hdr, &[]);
                            let ext_hdr = PacketHeader {
                                kind: KIND_H264_EXTRADATA,
                                flags: 0,
                                payload_len: patched.len() as u32,
                                width_or_rate: info.width,
                                height_or_ch: info.height,
                                _reserved: dec.stream_id,
                                pts_us: pts,
                                capture_qpc: qpc_now(),
                            };
                            let _ = v.try_push(ext_hdr, &patched);
                        }
                    }
                }
                return 1;
            }
        }
    }

    let mut flags = 0u32;

    // CRITICAL: Never guess with 3-byte `is_annexb` on an AVCC stream!
    // Any 256..511 byte AVCC P-frame starts with `00 00 01 xx`, which collides with 3-byte Annex-B!
    let (body_is_scratch, has_inline_sps) = if dec.is_avcc {
        let (is_idr, sps) = avcc_packet_to_annexb(slice, &mut dec.annexb_scratch);
        if dec.annexb_scratch.is_empty() {
            dec.discontinuity = true;
            dec.need_sps_pps = true;
            return 1;
        }
        if let Some(info) = sps {
            dec.width = info.width as i32;
            dec.height = info.height as i32;
        }
        if is_idr {
            flags |= PKT_FLAG_KEYFRAME;
        }
        (!dec.annexb_scratch.is_empty(), sps.is_some())
    } else if is_annexb(slice) {
        let sps = find_sps_in_annexb(slice);
        if contains_idr_annexb(slice) {
            flags |= PKT_FLAG_KEYFRAME;
        }
        if let Some(info) = sps {
            dec.width = info.width as i32;
            dec.height = info.height as i32;
            let (patched, _, _) = patch_annexb_sps_zero_reorder(slice);
            if !patched.is_empty() {
                dec.annexb_scratch = patched;
                (true, true)
            } else {
                (false, true)
            }
        } else {
            (false, false)
        }
    } else {
        let (is_idr, sps) = avcc_packet_to_annexb(slice, &mut dec.annexb_scratch);
        if let Some(info) = sps {
            dec.width = info.width as i32;
            dec.height = info.height as i32;
        }
        if is_idr {
            flags |= PKT_FLAG_KEYFRAME;
        }
        (!dec.annexb_scratch.is_empty(), sps.is_some())
    };

    let body: &[u8] = if body_is_scratch {
        &dec.annexb_scratch
    } else {
        slice
    };

    // Always prepend cached [SPS][PPS] directly onto every IDR (and first AU) so Media Foundation
    // never drops standalone extradata or decodes with stale resolution after portrait<->landscape switch.
    let need_prefix =
        !dec.sps_pps_annexb.is_empty() && !has_inline_sps && ((flags & PKT_FLAG_KEYFRAME) != 0 || dec.need_sps_pps);
    let prefix = if need_prefix { dec.sps_pps_annexb.as_slice() } else { &[] };
    dec.need_sps_pps = false;

    if !LOGGED_FIRST_PACKET.swap(true, Ordering::Relaxed) {
        tracing::info!(
            len = prefix.len() + body.len(),
            pts,
            w = dec.width,
            h = dec.height,
            flags,
            "first H.264 packet intercepted (Annex-B ready)"
        );
    }

    if let Some(ipc) = IPC.get() {
        if dec.discontinuity {
            flags |= PKT_FLAG_DISCONTINUITY;
        }
        let hdr = PacketHeader {
            kind: KIND_H264_AU,
            flags,
            payload_len: 0, // set by try_push_prefixed
            width_or_rate: dec.width.max(0) as u32,
            height_or_ch: dec.height.max(0) as u32,
            _reserved: dec.stream_id,
            pts_us: pts,
            capture_qpc,
        };
        if let Ok(v) = ipc.video.lock() {
            match v.try_push_prefixed(hdr, prefix, body) {
                Ok(true) if flags & PKT_FLAG_KEYFRAME != 0 => dec.discontinuity = false,
                Ok(true) => {}
                _ => {
                    dec.discontinuity = true;
                    dec.need_sps_pps = true;
                }
            }
        }
    }

    // Return 1 so libairplay checks GetWidth/GetHeight and emits WindowShowStruct updates.
    1
}

unsafe extern "C" fn shim_h264_get_width(h_dec: *mut c_void) -> i32 {
    if h_dec.is_null() {
        return 0;
    }
    (*(h_dec as *const ShimDecoder)).width
}

unsafe extern "C" fn shim_h264_get_height(h_dec: *mut c_void) -> i32 {
    if h_dec.is_null() {
        return 0;
    }
    (*(h_dec as *const ShimDecoder)).height
}

unsafe extern "C" fn shim_h264_get_frame(_h_dec: *mut c_void, _frame_type: i32) -> *mut c_void {
    // Returning NULL causes libairplay.dll (at 0x10054AB5) to cleanly skip
    // WXVideoRenderCreate / WXVideoRenderDisplay / D3D9 / SDL completely.
    std::ptr::null_mut()
}

unsafe extern "C" fn shim_h264_get_frame2(
    h_dec: *mut c_void,
    _frame_type: i32,
    rotate: i32,
) -> *mut c_void {
    if h_dec.is_null() {
        return std::ptr::null_mut();
    }
    let rot = rotate.rem_euclid(4);
    crate::set_stream_rotation(rot);

    let dec = &mut *(h_dec as *mut ShimDecoder);
    if dec.last_rot != rot {
        dec.last_rot = rot;
        crate::emit_stream_rot(dec.stream_id, rot);
    }
    if dec.width <= 0 || dec.height <= 0 {
        return std::ptr::null_mut();
    }
    let (out_w, out_h) = if rot % 2 == 1 {
        (dec.height, dec.width)
    } else {
        (dec.width, dec.height)
    };
    // Verified in libwxaus.dll @ 0x1002A11F..0x1002A58A:
    // libwxaus reads only `*(int*)(frame + 0x44)` (width) and `*(int*)(frame + 0x48)` (height)
    // to emit `m_CallBackWndState` (`OnAusWindowStateChange`) with real iPhone model/iPhone X/
    // iOS version/orientation metadata, then passes `frame` only to our hooked no-op
    // `WXVideoRenderDisplay` and `WXAirplayPush` (never dereferencing pixel pointers or freeing).
    dec.fake_frame[0x44..0x48].copy_from_slice(&out_w.to_le_bytes());
    dec.fake_frame[0x48..0x4C].copy_from_slice(&out_h.to_le_bytes());
    dec.fake_frame.as_mut_ptr() as *mut c_void
}

unsafe extern "C" fn shim_sound_create(sample_rate: i32, channels: i32) -> *mut c_void {
    let audio_id = alloc_audio_id(&[], None, false);
    tracing::info!(audio_id, sample_rate, channels, "shim WXSoundPlayerCreate");
    let aud = Box::new(ShimAudio {
        audio_id,
        sample_rate,
        channels,
        thread_boosted: false,
    });
    Box::into_raw(aud) as *mut c_void
}

unsafe extern "C" fn shim_sound_write(h_player: *mut c_void, data: *const u8, len: i32) {
    if h_player.is_null() || data.is_null() || len <= 0 {
        return;
    }
    let aud = &mut *(h_player as *mut ShimAudio);
    if !aud.thread_boosted {
        aud.thread_boosted = true;
        boost_media_thread(false);
    }
    if !is_audible(aud.audio_id) {
        return;
    }
    let slice = std::slice::from_raw_parts(data, len as usize);
    if let Some(ipc) = IPC.get() {
        let hdr = PacketHeader {
            kind: KIND_PCM_AUDIO,
            flags: 0,
            payload_len: slice.len() as u32,
            width_or_rate: aud.sample_rate.max(0) as u32,
            height_or_ch: aud.channels.max(0) as u32,
            _reserved: aud.audio_id,
            pts_us: 0,
            capture_qpc: qpc_now(),
        };
        if let Ok(a) = ipc.audio.lock() {
            let _ = a.try_push(hdr, slice);
        }
    }
}

unsafe extern "C" fn shim_sound_destroy(h_player: *mut c_void) {
    if !h_player.is_null() {
        let aud = Box::from_raw(h_player as *mut ShimAudio);
        release_audio_id(aud.audio_id);
        tracing::info!(audio_id = aud.audio_id, "shim WXSoundPlayerDestroy");
    }
}
