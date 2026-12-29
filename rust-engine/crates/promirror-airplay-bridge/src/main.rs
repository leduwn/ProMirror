//! Headless 32-bit (`i686`) Protocol Sidecar for ProMirror v2.0 Pure-Rust UI.
//! Hosts `libairplay.dll` (iOS AirPlay Wi-Fi) + `libwxaus.dll` (iPhone USB QuickTime)
//! with 100% of 32-bit `WXMedia.dll` D3D9/DXVA2/FFmpeg suppressed via IAT hooks.
//! Streams zero-reorder Annex-B H.264 & PCM audio directly into lock-free Shared Memory rings,
//! and exchanges lightweight JSON-line control/status messages over stdin/stdout with `ProMirror.exe` (x64).

#![cfg(target_arch = "x86")]

mod abi;
mod iat_hook;
mod media_hooks;
mod net_hooks;
mod shairplay_host;

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use promirror_core::rotating_log::{log_dir, LogSink};
use promirror_ipc::control::SharedControlBlock;
use promirror_ipc::protocol::*;
use promirror_ipc::ring::ShmRingProducer;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Diagnostics::Debug::{
    SetErrorMode, SetUnhandledExceptionFilter, EXCEPTION_POINTERS, SEM_FAILCRITICALERRORS,
    SEM_NOGPFAULTERRORBOX,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleA, GetProcAddress, LoadLibraryW, SetDllDirectoryW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, PeekMessageW, TranslateMessage, HWND_MESSAGE, MSG,
    PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use crate::abi::*;

static LOG: OnceLock<LogSink> = OnceLock::new();
static CRASHED: AtomicBool = AtomicBool::new(false);
static CRASH_GUARD: OnceLock<thread::Thread> = OnceLock::new();
static CONTROL: OnceLock<SharedControlBlock> = OnceLock::new();
static STDOUT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TARGET_PIXEL: AtomicI32 = AtomicI32::new(WindowPixel::Type2k as i32);
static DUMMY_HWND: AtomicI32 = AtomicI32::new(0);
static ACTIVE_AIRPLAY_IDS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static AUS_TRUST_FN: OnceLock<FnAusGetDevTrustState> = OnceLock::new();
static AUS_DRIVER_FN: OnceLock<FnAusGetDriverState> = OnceLock::new();
static AUS_ROTATE_ANGLE: AtomicI32 = AtomicI32::new(0);
static AUS_LAST_STATE: AtomicI32 = AtomicI32::new(0);
static AUS_PORT: AtomicI32 = AtomicI32::new(27019);
static AUS_PORT_RETRIES: AtomicI32 = AtomicI32::new(0);
static AUS_PORT_RETRY_NEEDED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_stream_rotation(rotation: i32) {
    if let Some(ctrl) = CONTROL.get() {
        ctrl.block()
            .stream_rotation
            .store(rotation.rem_euclid(4), Ordering::Release);
    }
}

pub(crate) fn ensure_target_hwnd_if_zero(_hwnd: u64) {
    // In pure-Rust v2.0 mode, x64 UI renders directly into its own SwapChain without target_hwnd.
}

pub(crate) fn emit_stream_open(stream_id: u32, via: &str) {
    emit_event(&format!(
        r#"{{"ev":"stream_open","stream_id":{stream_id},"via":"{via}"}}"#
    ));
}

pub(crate) fn emit_stream_close(stream_id: u32) {
    emit_event(&format!(r#"{{"ev":"stream_close","stream_id":{stream_id}}}"#));
}

pub(crate) fn emit_stream_rot(stream_id: u32, rot: i32) {
    emit_event(&format!(
        r#"{{"ev":"stream_rot","stream_id":{stream_id},"rot":{rot}}}"#
    ));
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn emit_event(json_line: &str) {
    let lock = STDOUT_LOCK.get_or_init(|| Mutex::new(()));
    if let Ok(_g) = lock.lock() {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{json_line}");
        let _ = out.flush();
    }
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> windows::Win32::Foundation::BOOL {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    windows::Win32::Foundation::BOOL(1)
}

static AIRPLAY_UID: OnceLock<String> = OnceLock::new();

/// Deterministic 31-char UUID derived from PC name + AirPlay display name.
/// Keeping the same `deviceid` prefix across restarts guarantees iOS updates its
/// existing AirPlay entry in-place instead of showing a ghost duplicate from mDNS cache.
fn stable_airplay_uid(server_name: &str) -> &'static str {
    AIRPLAY_UID.get_or_init(|| deterministic_guid_31(server_name))
}

fn deterministic_guid_31(server_name: &str) -> String {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let seed = format!("ProMirror-AirPlay-v2:{host}:{server_name}");
    // Two independent 64-bit FNV-1a hashes to fill 128 bits deterministically.
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for (i, &b) in seed.as_bytes().iter().enumerate() {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= (b as u64).wrapping_add((i as u64).wrapping_mul(31));
        h2 = h2.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let a = (h1 >> 32) as u32;
    let b = ((h1 >> 16) & 0xFFFF) as u16;
    let c = ((h1 as u16) & 0x0FFF) | 0x4000;
    let d = (((h2 >> 48) as u16) & 0x3FFF) | 0x8000;
    let e = h2 & 0x0000_FFFF_FFFF_FFFF;
    let full = format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}");
    full.chars().take(31).collect()
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn resolve_native_dir(cli_dir: Option<String>) -> PathBuf {
    if let Some(d) = cli_dir {
        return PathBuf::from(d);
    }
    let has_dll = |d: &PathBuf| {
        d.join("libshairplay-1.dll").exists() || d.join("libairplay.dll").exists()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let dp = dir.to_path_buf();
            if has_dll(&dp) {
                return dp;
            }
            let mut cur = Some(dp);
            for _ in 0..8 {
                if let Some(d) = cur {
                    let cand = d.join("native-core");
                    if has_dll(&cand) {
                        return cand;
                    }
                    cur = d.parent().map(|p| p.to_path_buf());
                }
            }
        }
    }
    PathBuf::from(r"D:\App\ProMirror\native-core")
}

// --- AirPlay Callbacks ---

unsafe extern "C" fn on_airplay_window_status(wss: *mut WindowShowStruct, id: u64) {
    if wss.is_null() {
        return;
    }
    let w = &*wss;
    let dev_type = wide_buf_to_string(&w.m_wsz_type);
    emit_event(&format!(
        r#"{{"ev":"airplay_window","id":{},"status":{},"w":{},"h":{},"ipad":{},"ios_ver":{},"model":"{}"}}"#,
        id,
        w.e_window_status,
        w.i_screen_w,
        w.i_screen_h,
        w.i_ipad,
        w.i_os_version,
        json_escape(&dev_type)
    ));
}

unsafe extern "C" fn on_airplay_connect_info(css: *mut ConnectStatusStruct, id: u64) -> i32 {
    if css.is_null() {
        return 1;
    }
    let c = &*css;
    let dev_name = wide_buf_to_string(&c.wsz_dev_name);
    let connected = (c.i_connect_type == 0 && c.e_connect_status != 3)
        || (c.i_connect_type == 1 && c.e_connect_status == 2);
    let set = ACTIVE_AIRPLAY_IDS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut g) = set.lock() {
        if connected {
            g.insert(id);
        } else {
            g.remove(&id);
        }
    }
    emit_event(&format!(
        r#"{{"ev":"airplay_connect","id":{},"type":{},"status":{},"connected":{},"name":"{}"}}"#,
        id,
        c.i_connect_type,
        c.e_connect_status,
        connected,
        json_escape(&dev_name)
    ));
    1
}

unsafe extern "C" fn on_airplay_window_pixel() -> WindowPixel {
    // Always select Type2k so libshairplay-1.dll uses its 60/90 FPS high-framerate bplist
    // template; `net_hooks::hooked_send` patches the exact square resolution (720P/1080P/2K)
    // in-place so ALL quality levels run at full 60 FPS in both portrait and landscape!
    let _ = TARGET_PIXEL.load(Ordering::Relaxed);
    WindowPixel::Type2k
}

unsafe extern "C" fn on_airplay_need_convert() -> i32 {
    0
}

unsafe extern "C" fn on_airplay_get_parent_hwnd(_id: u64) -> i32 {
    DUMMY_HWND.load(Ordering::Relaxed)
}

unsafe extern "C" fn on_airplay_get_max_dev_num() -> i32 {
    4
}

unsafe extern "C" fn on_airplay_check_window_exist(id: u64) -> i32 {
    if id == 0 {
        return 0;
    }
    let set = ACTIVE_AIRPLAY_IDS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(g) = set.lock() {
        if g.contains(&id) {
            return 1;
        }
    }
    0
}

// --- iPhone USB (libwxaus.dll) Callbacks ---

unsafe extern "C" fn on_aus_get_hwnd(_id: u64) -> i32 {
    DUMMY_HWND.load(Ordering::Relaxed)
}

unsafe extern "C" fn on_aus_report_msg(code: i32) -> i32 {
    if code == -1 || code == 23 {
        return 0;
    }
    if code == -2 {
        // ERROR_PORT_ALREADY_BIND -> auto-retry next port (matches AppleMirrorContentForm.cs)
        let tries = AUS_PORT_RETRIES.fetch_add(1, Ordering::Relaxed) + 1;
        if tries <= 3 {
            AUS_PORT.fetch_add(1, Ordering::Relaxed);
            AUS_PORT_RETRY_NEEDED.store(true, Ordering::Release);
            return 0;
        }
    } else if code == 10 || code == 24 {
        AUS_PORT_RETRIES.store(0, Ordering::Relaxed);
    }
    let prev = AUS_LAST_STATE.swap(code, Ordering::Relaxed);
    if prev != code || code == 10 || code == 24 || code == -3 || code == 25 {
        emit_event(&format!(r#"{{"ev":"usb_state","code":{code}}}"#));
    }
    0
}

unsafe extern "C" fn on_aus_wnd_state(status: *mut AusWindowStatus) -> i32 {
    if status.is_null() {
        return 0;
    }
    let s = &*status;
    if s.i_screen_w > 0 && s.i_screen_h > 0 {
        let model = wide_buf_to_string(&s.m_wsz_type);
        let os = wide_buf_to_string(&s.m_wsz_os);
        let name = wide_buf_to_string(&s.m_wsz_dev_name);
        emit_event(&format!(
            r#"{{"ev":"usb_window","status":{},"w":{},"h":{},"ipad":{},"ios_ver":{},"model":"{}","os":"{}","name":"{}"}}"#,
            s.e_window_status,
            s.i_screen_w,
            s.i_screen_h,
            s.i_ipad,
            s.i_os_version,
            json_escape(&model),
            json_escape(&os),
            json_escape(&name)
        ));
    }
    if AUS_ROTATE_ANGLE.load(Ordering::Relaxed) % 2 != 0 {
        1
    } else {
        0
    }
}

unsafe extern "C" fn on_aus_get_decode_mode() -> i32 {
    0
}
unsafe extern "C" fn on_aus_get_render_mode() -> i32 {
    3
}
unsafe extern "C" fn on_aus_get_display_mode() -> i32 {
    0
}
unsafe extern "C" fn on_aus_get_rotate_angle() -> i32 {
    AUS_ROTATE_ANGLE.load(Ordering::Relaxed)
}
unsafe extern "C" fn on_aus_get_record_status() -> i32 {
    0
}
unsafe extern "C" fn on_aus_get_trust_state() -> i32 {
    if let Some(f) = AUS_TRUST_FN.get() {
        if f() == 1 {
            return 1;
        }
    }
    0
}

fn load_symbol<T>(module: HMODULE, name: &[u8]) -> Option<T> {
    unsafe {
        GetProcAddress(module, PCSTR(name.as_ptr())).map(|p| std::mem::transmute_copy(&p))
    }
}

/// Logs to a size-capped file and makes a crash end the process at once with a trace of where it
/// happened. The app restarts the bridge when it exits, so it must not linger behind an error box.
fn init_diagnostics() {
    let sink = LOG.get_or_init(|| LogSink::open(log_dir().join("bridge.log"), 4 * 1024 * 1024));
    tracing_subscriber::fmt()
        .with_writer(|| LOG.get().unwrap().clone())
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    std::panic::set_hook(Box::new(move |info| {
        sink.line(&format!("PANIC {info}"));
        sink.flush();
    }));
    // Logging a crash can itself hang if the crashed thread held the heap lock.
    if let Ok(guard) = thread::Builder::new().name("crash-guard".into()).spawn(|| {
        while !CRASHED.load(Ordering::Acquire) {
            thread::park();
        }
        thread::sleep(Duration::from_secs(1));
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), 3);
        }
    }) {
        let _ = CRASH_GUARD.set(guard.thread().clone());
    }
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
        SetUnhandledExceptionFilter(Some(on_crash));
    }
    tracing::info!(pid = std::process::id(), version = env!("CARGO_PKG_VERSION"), "bridge starting");
}

unsafe extern "system" fn on_crash(info: *const EXCEPTION_POINTERS) -> i32 {
    CRASHED.store(true, Ordering::Release);
    if let Some(guard) = CRASH_GUARD.get() {
        guard.unpark();
    }
    if let (Some(record), Some(sink)) = (
        info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()),
        LOG.get(),
    ) {
        let addr = record.ExceptionAddress as usize;
        let module = ["libshairplay-1.dll", "libairplay.dll", "libwxaus.dll", "WXMedia.dll"]
            .iter()
            .filter_map(|m| {
                let name = format!("{m}\0");
                let base = GetModuleHandleA(PCSTR(name.as_ptr())).ok()?.0 as usize;
                (addr >= base).then_some((addr - base, *m))
            })
            .min();
        sink.line(&format!(
            "CRASH code=0x{:08X} at 0x{addr:08X}, nearest module {module:X?}",
            record.ExceptionCode.0
        ));
        sink.flush();
    }
    1 // EXCEPTION_EXECUTE_HANDLER: end the process.
}

enum BridgeCmd {
    DisconnectAirplay(Option<u64>),
    RequestKeyframe(u64),
    ExtSessionAdd(u64, std::net::Ipv4Addr),
    ExtSessionDel(u64),
    SetQuality(i32),
    RestartAirplay(String),
    RestartUsb,
    CheckUsbDriver,
    /// The session whose phone should be heard.
    AudioFocus(u64),
    Quit,
}

fn main() {
    init_diagnostics();

    let mut session = String::from("pm_v2");
    let mut native_dir_arg: Option<String> = None;
    let mut server_name = format!(
        "ProMirror[{}]",
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
    );
    let mut port = 46666i32;
    let mut external_mirror_port: Option<u16> = None;
    let mut host_pid: u32 = 0;
    let mut enable_airplay = true;
    let mut enable_usb = true;
    let mut legacy_airplay = std::env::var("PROMIRROR_LEGACY_AIRPLAY")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--session" => {
                if let Some(v) = args.next() {
                    session = v;
                }
            }
            "--native-dir" => {
                native_dir_arg = args.next();
            }
            "--name" => {
                if let Some(v) = args.next() {
                    server_name = v;
                }
            }
            "--port" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<i32>().ok()) {
                    port = v;
                }
            }
            "--external-mirror-port" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u16>().ok()) {
                    if v > 0 {
                        external_mirror_port = Some(v);
                    }
                }
            }
            "--host-pid" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    host_pid = v;
                }
            }
            "--id-base" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    media_hooks::set_id_base(v);
                    shairplay_host::set_id_base(v);
                }
            }
            "--quality" => {
                if let Some(v) = args.next() {
                    let q = match v.to_ascii_lowercase().as_str() {
                        "720p" | "0" => 0,
                        "1080p" | "1" => 1,
                        "4k" | "5" => 5,
                        _ => 4,
                    };
                    TARGET_PIXEL.store(q, Ordering::Relaxed);
                    net_hooks::set_target_quality(q);
                }
            }
            "--no-airplay" => enable_airplay = false,
            "--no-usb" => enable_usb = false,
            "--legacy-airplay" => legacy_airplay = true,
            _ => {}
        }
    }

    net_hooks::preserve_timer_and_boost_priority();

    if let Ok(ctrl) = SharedControlBlock::create_or_open(&session) {
        let _ = CONTROL.set(ctrl);
    }

    let v_shm = video_shm_name(&session);
    let v_evt = video_event_name(&session);
    let a_shm = audio_shm_name(&session);
    let a_evt = audio_event_name(&session);

    let video_prod = ShmRingProducer::open(&v_shm, &v_evt, MAGIC_VIDEO_RING)
        .or_else(|_| ShmRingProducer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024))
        .expect("failed to open/create video shared ring");
    let audio_prod = ShmRingProducer::open(&a_shm, &a_evt, MAGIC_AUDIO_RING)
        .or_else(|_| ShmRingProducer::create(&a_shm, &a_evt, MAGIC_AUDIO_RING, 2 * 1024 * 1024))
        .expect("failed to open/create audio shared ring");
    media_hooks::init_ipc(video_prod, audio_prod);

    let native_dir = resolve_native_dir(native_dir_arg);
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<BridgeCmd>();

    // Spawn stdin command reader so x64 UI can control AirPlay/USB live.
    thread::Builder::new()
        .name("bridge-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines().flatten() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if t == "quit" {
                    STOP_REQUESTED.store(true, Ordering::SeqCst);
                    let _ = cmd_tx.send(BridgeCmd::Quit);
                    break;
                } else if t == "disconnect" {
                    let _ = cmd_tx.send(BridgeCmd::DisconnectAirplay(None));
                } else if let Some(id_s) = t.strip_prefix("disconnect:") {
                    let id = id_s.trim().parse::<u64>().ok();
                    let _ = cmd_tx.send(BridgeCmd::DisconnectAirplay(id));
                } else if let Some(a_s) = t.strip_prefix("audio_focus:") {
                    if let Ok(id) = a_s.trim().parse::<u64>() {
                        let _ = cmd_tx.send(BridgeCmd::AudioFocus(id));
                    }
                } else if let Some(id_s) = t.strip_prefix("keyframe:") {
                    if let Ok(id) = id_s.trim().parse::<u64>() {
                        let _ = cmd_tx.send(BridgeCmd::RequestKeyframe(id));
                    }
                } else if let Some(rest) = t.strip_prefix("ext_session_add:") {
                    if let Some((id_s, ip_s)) = rest.split_once(':') {
                        if let (Ok(id), Ok(ip)) = (
                            id_s.trim().parse::<u64>(),
                            ip_s.trim().parse::<std::net::Ipv4Addr>(),
                        ) {
                            let _ = cmd_tx.send(BridgeCmd::ExtSessionAdd(id, ip));
                        }
                    }
                } else if let Some(id_s) = t.strip_prefix("ext_session_del:") {
                    if let Ok(id) = id_s.trim().parse::<u64>() {
                        let _ = cmd_tx.send(BridgeCmd::ExtSessionDel(id));
                    }
                } else if let Some(q) = t.strip_prefix("quality:") {
                    if let Ok(v) = q.trim().parse::<i32>() {
                        let _ = cmd_tx.send(BridgeCmd::SetQuality(v));
                    }
                } else if t == "usb_restart" {
                    let _ = cmd_tx.send(BridgeCmd::RestartUsb);
                } else if t == "usb_check_driver" {
                    let _ = cmd_tx.send(BridgeCmd::CheckUsbDriver);
                } else if let Some(name) = t.strip_prefix("restart:") {
                    let _ = cmd_tx.send(BridgeCmd::RestartAirplay(name.trim().to_string()));
                }
            }
        })
        .ok();

    let host_handle = if host_pid != 0 {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, host_pid).ok() }
    } else {
        None
    };

    unsafe {
        let dir_w = to_wide_null(&native_dir.to_string_lossy());
        let _ = SetDllDirectoryW(PCWSTR(dir_w.as_ptr()));
        let _ = std::env::set_current_dir(&native_dir);

        let cls = to_wide_null("STATIC");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            1,
            1,
            HWND_MESSAGE,
            None,
            None,
            None,
        )
        .unwrap_or(HWND(std::ptr::null_mut()));
        DUMMY_HWND.store(hwnd.0 as isize as i32, Ordering::Relaxed);

        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);

        // --- 1. AirPlay Server: Pure-Rust direct `libshairplay-1.dll` host (default) ---
        // Zero `libairplay.dll` / `WXMedia.dll` / `libffmpeg.dll` / `d3dx9_43.dll` / `libcurl.dll`!
        let mut airplay_started = false;
        let mut direct_host: Option<shairplay_host::DirectShairplayHost> = None;
        let mut fn_start_airplay: Option<FnStartAirplay> = None;
        let mut fn_stop_airplay: Option<FnStopAirplay> = None;
        let mut fn_disc_airplay: Option<FnDisconnectAirplay> = None;
        let mut fn_disc_mirror: Option<FnDisconnectAirplayMirror> = None;
        let mut fn_set_high_fps: Option<FnSetDisplayHighFps> = None;
        let mut fn_set_refresh: Option<FnSetRefreshTime> = None;
        let mut fn_set_fixed: Option<FnSetVideoRenderFixed> = None;

        let use_direct = enable_airplay
            && !legacy_airplay
            && native_dir.join("libshairplay-1.dll").is_file();
        let mut last_start_attempt = Instant::now();
        if enable_airplay {
            if use_direct {
                direct_host =
                    start_direct_host(&native_dir, &server_name, port, external_mirror_port, true);
                airplay_started = direct_host.is_some();
            } else {
                let airplay_w = to_wide_null(&native_dir.join("libairplay.dll").to_string_lossy());
                if let Ok(h_airplay) = LoadLibraryW(PCWSTR(airplay_w.as_ptr())) {
                    let h_shairplay = GetModuleHandleA(PCSTR(b"libshairplay-1.dll\0".as_ptr()))
                        .ok()
                        .or_else(|| {
                            let w = to_wide_null(
                                &native_dir.join("libshairplay-1.dll").to_string_lossy(),
                            );
                            LoadLibraryW(PCWSTR(w.as_ptr())).ok()
                        });
                    let net_n =
                        net_hooks::install_network_hooks(h_airplay, h_shairplay, native_dir.clone());
                    let med_n = media_hooks::install_wxmedia_hooks(h_airplay);
                    tracing::info!(net_n, med_n, "legacy libairplay.dll IAT hooks installed");

                    fn_start_airplay = load_symbol(h_airplay, b"StartAirplay\0");
                    fn_stop_airplay = load_symbol(h_airplay, b"StopAirplay\0");
                    fn_disc_airplay = load_symbol(h_airplay, b"DisconnectAirplay\0");
                    fn_disc_mirror = load_symbol(h_airplay, b"DisconnectAirplayMirror\0");
                    fn_set_high_fps = load_symbol(h_airplay, b"SetDisplayHighFPS\0");
                    fn_set_refresh = load_symbol(h_airplay, b"WXAirplaySetRefreshTime\0");
                    fn_set_fixed = load_symbol(h_airplay, b"WXAirplaySetVideoRenderFixed\0");

                    if let Some(f) = load_symbol::<FnSetDisplayMode>(h_airplay, b"SetDisplayMode\0")
                    {
                        f(3);
                    }
                    if let Some(f) = fn_set_high_fps {
                        f(1);
                    }
                    if let Some(f) =
                        load_symbol::<FnSetH264DecodeHwMode>(h_airplay, b"SetH264DecodeHwMode\0")
                    {
                        f(0);
                    }
                    if let Some(f) =
                        load_symbol::<FnSetShowJ420>(h_airplay, b"WXAirplaySetShowJ420\0")
                    {
                        f(0);
                    }

                    let start_res = start_airplay_server(
                        &server_name,
                        port,
                        fn_start_airplay,
                        fn_stop_airplay,
                        fn_set_high_fps,
                        fn_set_refresh,
                        fn_set_fixed,
                    );
                    airplay_started = start_res == 0;
                    emit_event(&format!(
                        r#"{{"ev":"airplay_status","ok":{},"code":{},"name":"{}"}}"#,
                        airplay_started,
                        start_res,
                        json_escape(&server_name)
                    ));
                } else {
                    emit_event(r#"{"ev":"airplay_status","ok":false,"code":-10,"name":""}"#);
                }
            }
        }

        // --- 2. Load & hook libwxaus.dll (iPhone USB) ---
        let mut fn_aus_init: Option<FnAusInitUsbScreen> = None;
        let mut fn_aus_start: Option<FnAusStartUsbScreen> = None;
        let mut fn_aus_log: Option<FnAusSetLog> = None;
        let mut fn_aus_port: Option<FnAusSetPort> = None;
        let mut fn_aus_destroy: Option<FnAusDestroyUsbScreen> = None;
        let mut usb_started = false;
        if enable_usb {
            let aus_w = to_wide_null(&native_dir.join("libwxaus.dll").to_string_lossy());
            if let Ok(h_aus) = LoadLibraryW(PCWSTR(aus_w.as_ptr())) {
                let aus_n = media_hooks::install_wxmedia_hooks_on_aus(h_aus);
                tracing::info!(aus_n, "libwxaus.dll IAT hooks installed");
                if let Some(f) = load_symbol::<FnAusGetDevTrustState>(h_aus, b"getDevTrustState\0") {
                    let _ = AUS_TRUST_FN.set(f);
                }
                if let Some(f) = load_symbol::<FnAusGetDriverState>(h_aus, b"getDriverState\0") {
                    let _ = AUS_DRIVER_FN.set(f);
                }
                fn_aus_init = load_symbol(h_aus, b"initUsbScreen\0");
                fn_aus_start = load_symbol(h_aus, b"startUsbScreen\0");
                fn_aus_log = load_symbol(h_aus, b"setLog\0");
                fn_aus_port = load_symbol(h_aus, b"setPort\0");
                fn_aus_destroy = load_symbol(h_aus, b"destroyUsbScreen\0");

                let sr = start_aus_service(fn_aus_init, fn_aus_start, fn_aus_log, fn_aus_port);
                usb_started = sr == 0;
                emit_event(&format!(r#"{{"ev":"usb_service","ok":{},"code":{}}}"#, usb_started, sr));
            }
        }

        emit_event(&format!(
            r#"{{"ev":"ready","airplay":{},"usb":{},"pid":{}}}"#,
            airplay_started,
            usb_started,
            std::process::id()
        ));

        let mut msg = MSG::default();
        while !STOP_REQUESTED.load(Ordering::Relaxed) {
            if let Some(host) = direct_host.as_mut() {
                host.maintain();
            } else if use_direct && last_start_attempt.elapsed() > Duration::from_secs(5) {
                // Right after boot the Bonjour service or the network may not be up yet.
                direct_host =
                    start_direct_host(&native_dir, &server_name, port, external_mirror_port, false);
                airplay_started = direct_host.is_some();
                last_start_attempt = Instant::now();
            }
            if let Some(h) = host_handle {
                if WaitForSingleObject(h, 0) == WAIT_OBJECT_0 {
                    break;
                }
            }
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    BridgeCmd::Quit => {
                        STOP_REQUESTED.store(true, Ordering::SeqCst);
                    }
                    BridgeCmd::DisconnectAirplay(target_id) => {
                        if let Some(ref host) = direct_host {
                            host.disconnect(target_id);
                        } else {
                            let set = ACTIVE_AIRPLAY_IDS.get_or_init(|| Mutex::new(HashSet::new()));
                            let to_drop: Vec<u64> = if let Ok(mut g) = set.lock() {
                                if let Some(id) = target_id {
                                    g.remove(&id);
                                    vec![id]
                                } else {
                                    g.drain().collect()
                                }
                            } else {
                                Vec::new()
                            };
                            for id in to_drop {
                                if id != 0 {
                                    if let Some(f) = fn_disc_mirror {
                                        f(id);
                                    }
                                    if let Some(f) = fn_disc_airplay {
                                        f(id);
                                    }
                                }
                            }
                        }
                    }
                    BridgeCmd::AudioFocus(id) => {
                        // A session that has just ended leaves the earlier choice in place.
                        if let Some(ip) = direct_host.as_ref().and_then(|h| h.session_ip(id)) {
                            media_hooks::set_audio_focus(ip);
                        }
                    }
                    BridgeCmd::RequestKeyframe(id) => {
                        if let Some(host) = &direct_host {
                            host.request_keyframe(id);
                        }
                    }
                    BridgeCmd::ExtSessionAdd(id, ip) => {
                        shairplay_host::register_external_session(id, ip);
                    }
                    BridgeCmd::ExtSessionDel(id) => {
                        shairplay_host::unregister_external_session(id);
                    }
                    BridgeCmd::SetQuality(q) => {
                        TARGET_PIXEL.store(q, Ordering::Relaxed);
                        net_hooks::set_target_quality(q);
                    }
                    BridgeCmd::CheckUsbDriver => {
                        let drv_ok = AUS_DRIVER_FN.get().map(|f| f() == 1).unwrap_or(false);
                        let trusted = AUS_TRUST_FN.get().map(|f| f() == 1).unwrap_or(false);
                        emit_event(&format!(
                            r#"{{"ev":"usb_driver_info","driver_ok":{},"trusted":{}}}"#,
                            drv_ok, trusted
                        ));
                    }
                    BridgeCmd::RestartUsb => {
                        AUS_PORT.store(27019, Ordering::Relaxed);
                        AUS_PORT_RETRIES.store(0, Ordering::Relaxed);
                        AUS_LAST_STATE.store(0, Ordering::Relaxed);
                        if let Some(destroy) = fn_aus_destroy {
                            let _ = destroy();
                        }
                        thread::sleep(Duration::from_millis(200));
                        let sr = start_aus_service(fn_aus_init, fn_aus_start, fn_aus_log, fn_aus_port);
                        emit_event(&format!(r#"{{"ev":"usb_service","ok":{},"code":{}}}"#, sr == 0, sr));
                    }
                    BridgeCmd::RestartAirplay(new_name) => {
                        if !new_name.is_empty() {
                            server_name = new_name;
                        }
                        if use_direct {
                            if let Some(h) = direct_host.take() {
                                h.shutdown();
                            }
                            direct_host = start_direct_host(
                                &native_dir,
                                &server_name,
                                port,
                                external_mirror_port,
                                true,
                            );
                            airplay_started = direct_host.is_some();
                            last_start_attempt = Instant::now();
                        } else {
                            if let Some(stop) = fn_stop_airplay {
                                stop();
                            }
                            let r = start_airplay_server(
                                &server_name,
                                port,
                                fn_start_airplay,
                                fn_stop_airplay,
                                fn_set_high_fps,
                                fn_set_refresh,
                                fn_set_fixed,
                            );
                            airplay_started = r == 0;
                            emit_event(&format!(
                                r#"{{"ev":"airplay_status","ok":{},"code":{},"name":"{}"}}"#,
                                airplay_started,
                                r,
                                json_escape(&server_name)
                            ));
                        }
                    }
                }
            }
            if AUS_PORT_RETRY_NEEDED.swap(false, Ordering::AcqRel) {
                AUS_LAST_STATE.store(0, Ordering::Relaxed);
                if let Some(destroy) = fn_aus_destroy {
                    let _ = destroy();
                }
                thread::sleep(Duration::from_millis(150));
                let sr = start_aus_service(fn_aus_init, fn_aus_start, fn_aus_log, fn_aus_port);
                emit_event(&format!(r#"{{"ev":"usb_service","ok":{},"code":{}}}"#, sr == 0, sr));
            }
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            thread::sleep(Duration::from_millis(10));
        }

        if let Some(destroy) = fn_aus_destroy {
            let _ = destroy();
        }
        if let Some(h) = direct_host.take() {
            h.shutdown();
        } else if airplay_started {
            if let Some(stop) = fn_stop_airplay {
                stop();
            }
        }
        media_hooks::signal_shutdown();
        if let Some(h) = host_handle {
            let _ = CloseHandle(h);
        }
    }
    tracing::info!("bridge stopped");
    if let Some(sink) = LOG.get() {
        sink.flush();
    }
}

/// Starts the AirPlay server and reports the outcome. Repeated failures stay quiet unless
/// `report_failure` is set.
fn start_direct_host(
    native_dir: &std::path::Path,
    server_name: &str,
    port: i32,
    external_mirror_port: Option<u16>,
    report_failure: bool,
) -> Option<shairplay_host::DirectShairplayHost> {
    let result = shairplay_host::DirectShairplayHost::start(
        native_dir,
        server_name,
        port.clamp(1024, 65000) as u16,
        &deterministic_guid_31(server_name),
        external_mirror_port,
    );
    match &result {
        Ok(_) => emit_event(&format!(
            r#"{{"ev":"airplay_status","ok":true,"code":0,"name":"{}"}}"#,
            json_escape(server_name)
        )),
        Err(e) => {
            tracing::error!(%e, "AirPlay server failed to start");
            if report_failure {
                emit_event(&format!(
                    r#"{{"ev":"airplay_status","ok":false,"code":-11,"name":"{}"}}"#,
                    json_escape(server_name)
                ));
            }
        }
    }
    result.ok()
}

unsafe fn start_aus_service(
    fn_init: Option<FnAusInitUsbScreen>,
    fn_start: Option<FnAusStartUsbScreen>,
    fn_log: Option<FnAusSetLog>,
    fn_port: Option<FnAusSetPort>,
) -> i32 {
    let (Some(init), Some(start)) = (fn_init, fn_start) else {
        return -1;
    };
    let msg = UsbScreenMsg {
        cb_get_hwnd: Some(on_aus_get_hwnd),
        cb_report_msg: Some(on_aus_report_msg),
        cb_wnd_state: Some(on_aus_wnd_state),
        cb_get_decode_mode: Some(on_aus_get_decode_mode),
        cb_get_render_mode: Some(on_aus_get_render_mode),
        cb_get_display_mode: Some(on_aus_get_display_mode),
        cb_get_rotate_angle: Some(on_aus_get_rotate_angle),
        cb_get_record_status: Some(on_aus_get_record_status),
        cb_get_trust_state: Some(on_aus_get_trust_state),
        _pad: [0u8; 520],
    };
    let r = init(msg);
    if r != 0 {
        return r;
    }
    if let Some(set_log) = fn_log {
        let lp = std::env::temp_dir().join("ProMirrorRust.Aus.log");
        let lp_w = to_wide_null(&lp.to_string_lossy());
        let _ = set_log(lp_w.as_ptr());
    }
    if let Some(set_port) = fn_port {
        let _ = set_port(AUS_PORT.load(Ordering::Relaxed));
    }
    start()
}

unsafe fn start_airplay_server(
    server_name: &str,
    start_port: i32,
    fn_start: Option<FnStartAirplay>,
    fn_stop: Option<FnStopAirplay>,
    fn_high_fps: Option<FnSetDisplayHighFps>,
    fn_refresh: Option<FnSetRefreshTime>,
    fn_fixed: Option<FnSetVideoRenderFixed>,
) -> i32 {
    let Some(start) = fn_start else {
        return -1;
    };
    let log_path = std::env::temp_dir().join("ProMirrorRust.AirPlayBridge.log");
    let uid = stable_airplay_uid(server_name);
    let mut mgr: AirplayManagerStruct = std::mem::zeroed();
    copy_wide_str(&mut mgr.m_arc_app_name, server_name);
    copy_wide_str(&mut mgr.m_arc_log_name, &log_path.to_string_lossy());
    copy_wide_str(&mut mgr.m_arc_pc_version, "2.0.0");
    mgr.m_i_data_port = 36001;
    mgr.m_i_mirror_port = 36000;
    copy_wide_str(&mut mgr.m_uid, &uid);
    mgr.cb_window_status = Some(on_airplay_window_status);
    mgr.cb_connect_info = Some(on_airplay_connect_info);
    mgr.cb_window_pixel = Some(on_airplay_window_pixel);
    mgr.cb_need_convert = Some(on_airplay_need_convert);
    mgr.cb_get_parent_hwnd = Some(on_airplay_get_parent_hwnd);
    mgr.cb_get_max_dev_num = Some(on_airplay_get_max_dev_num);
    mgr.cb_check_window_exist = Some(on_airplay_check_window_exist);

    let mut ret = -1;
    let mut cur_port = start_port;
    while cur_port <= 46776 {
        mgr.m_i_port = cur_port;
        ret = start(&mut mgr);
        if ret != 2 && ret != 3 {
            break;
        }
        if let Some(stop) = fn_stop {
            stop();
        }
        cur_port += 1;
    }
    if ret == 0 {
        if let Some(f) = fn_high_fps {
            f(1);
        }
        if let Some(f) = fn_refresh {
            f(300);
        }
        if let Some(f) = fn_fixed {
            f(1);
        }
    }
    ret
}
