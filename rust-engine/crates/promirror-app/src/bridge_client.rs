use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use winit::event_loop::EventLoopProxy;

use promirror_core::placement::EndReason;

use crate::frames::AppWakeEvent;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub enum BridgeEvent {
    Exited,
    Ready {
        airplay: bool,
        usb: bool,
    },
    AirplayStatus {
        ok: bool,
        code: i32,
        name: String,
    },
    AirplayConnect {
        id: u64,
        connected: bool,
        connect_type: i32,
        name: String,
        /// The phone's address, when the receiver knows it.
        addr: Option<String>,
        /// Why the session ended, if it did.
        reason: EndReason,
    },
    AirplayWindow {
        id: u64,
        w: u32,
        h: u32,
        ipad: i32,
        model: String,
    },
    StreamOpen {
        stream_id: u32,
        via_usb: bool,
        /// AirPlay session the stream belongs to, when the receiver says so.
        session: Option<u64>,
    },
    StreamClose {
        stream_id: u32,
    },
    StreamRot {
        stream_id: u32,
        rot: i32,
    },
    UsbState {
        code: i32,
    },
    UsbDriverInfo {
        driver_ok: bool,
        trusted: bool,
    },
    UsbWindow {
        w: u32,
        h: u32,
        ipad: i32,
        model: String,
        name: String,
    },
    /// Derived 16-byte FairPlay AES-128-CTR key/iv forwarded from bridge to 64-bit `AirPlayMirrorHost`.
    MirrorKey {
        ip: String,
        key_hex: String,
        iv_hex: String,
        name: String,
        model: String,
        os_ver: String,
    },
    /// `/stop2` control close forwarded from bridge to 64-bit `AirPlayMirrorHost`.
    MirrorStop {
        ip: String,
    },
    /// Internal binding notification so `ProMirrorApp` registers `session_id -> ip` with bridge
    /// for keyframe requests & audio focus.
    ExtSessionBind {
        id: u64,
        ip: String,
    },
    ExtSessionUnbind {
        id: u64,
    },
}

/// What the bridge process is asked to do.
pub struct BridgeOptions<'a> {
    pub session: &'a str,
    pub airplay_name: &'a str,
    pub quality: i32,
    pub airplay: bool,
    pub usb: bool,
    /// When set, 64-bit `ProMirror.exe` owns the AirPlay mirror video TCP listener on this port
    /// (Zero-SHM video path) and the bridge only runs RTSP + FairPlay + RAOP audio.
    pub external_mirror_port: Option<u16>,
    /// First stream and session id. Each process gets its own range, so that nothing left over
    /// from an earlier one is mistaken for its own.
    pub id_base: u32,
}

pub struct BridgeClient {
    child: Option<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    job: HANDLE,
    pub events: mpsc::Receiver<BridgeEvent>,
}

// The job handle may be used and closed from any thread.
unsafe impl Send for BridgeClient {}

impl BridgeClient {
    pub fn spawn(
        options: &BridgeOptions,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Result<Self, String> {
        let bridge_exe = resolve_bridge_exe()?;
        let native_dir = resolve_native_dir(&bridge_exe);

        let mut cmd = Command::new(&bridge_exe);
        cmd.arg("--session")
            .arg(options.session)
            .arg("--native-dir")
            .arg(&native_dir)
            .arg("--name")
            .arg(options.airplay_name)
            .arg("--quality")
            .arg(options.quality.to_string())
            .arg("--id-base")
            .arg(options.id_base.to_string())
            .arg("--host-pid")
            .arg(std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The bridge keeps its own log file.
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if !options.airplay {
            cmd.arg("--no-airplay");
        }
        if !options.usb {
            cmd.arg("--no-usb");
        }
        if let Some(p) = options.external_mirror_port {
            cmd.arg("--external-mirror-port").arg(p.to_string());
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {e}", bridge_exe.display()))?;

        // Attach to a Kill-On-Close Job Object so the 32-bit bridge NEVER lingers if UI exits.
        let job = unsafe {
            let h_job = CreateJobObjectW(None, PCWSTR::null()).unwrap_or(HANDLE(std::ptr::null_mut()));
            if !h_job.0.is_null() {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(
                    h_job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let proc_handle = HANDLE(child.as_raw_handle());
                let _ = AssignProcessToJobObject(h_job, proc_handle);
            }
            h_job
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (tx, rx) = mpsc::channel();

        if let Some(out) = stdout {
            let _ = std::thread::Builder::new()
                .name("bridge-stdout".into())
                .spawn(move || {
                    let reader = BufReader::new(out);
                    for line in reader.lines().map_while(Result::ok) {
                        if let Some(ev) = parse_event_line(&line) {
                            if tx.send(ev).is_err() { return }
                            let _ = proxy.send_event(AppWakeEvent::Bridge);
                        }
                    }
                    let _ = tx.send(BridgeEvent::Exited);
                    let _ = proxy.send_event(AppWakeEvent::Bridge);
                });
        }

        Ok(Self {
            child: Some(child),
            stdin: Mutex::new(stdin),
            job,
            events: rx,
        })
    }

    pub fn send_cmd(&self, cmd: &str) {
        if let Ok(mut guard) = self.stdin.lock() {
            if let Some(ref mut s) = *guard {
                let _ = writeln!(s, "{cmd}");
                let _ = s.flush();
            }
        }
    }

    pub fn disconnect_id(&self, id: u64) {
        self.send_cmd(&format!("disconnect:{id}"));
    }

    /// Makes the phone behind an AirPlay session the one that is heard.
    pub fn set_audio_focus(&self, session: u64) {
        self.send_cmd(&format!("audio_focus:{session}"));
    }

    /// Asks the phone behind an AirPlay session for a keyframe.
    pub fn request_keyframe(&self, session: u64) {
        self.send_cmd(&format!("keyframe:{session}"));
    }

    pub fn bind_ext_session(&self, session: u64, ip: &str) {
        self.send_cmd(&format!("ext_session_add:{session}:{ip}"));
    }

    pub fn unbind_ext_session(&self, session: u64) {
        self.send_cmd(&format!("ext_session_del:{session}"));
    }

    pub fn set_quality(&self, quality: i32) {
        self.send_cmd(&format!("quality:{quality}"));
    }

    pub fn restart_airplay(&self, new_name: &str) {
        self.send_cmd(&format!("restart:{new_name}"));
    }

    pub fn restart_usb(&self) {
        self.send_cmd("usb_restart");
    }

    pub fn check_usb_driver(&self) {
        self.send_cmd("usb_check_driver");
    }
}

/// Launches `ProMirror-Driver.exe` with UAC Admin elevation (`runas`, hidden window)
/// and waits until it finishes.
pub fn run_wxusb_driver_installer() -> Result<u32, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let maker = exe_dir.join("ProMirror-Driver.exe");
    if !maker.is_file() {
        return Err(format!(
            "Không tìm thấy ProMirror-Driver.exe trong thư mục {}",
            exe_dir.display()
        ));
    }
    run_elevated_hidden(&maker.to_string_lossy(), "", &exe_dir)
}

/// Registers all 4 ProMirror Virtual Cameras (`ProMirror Video` .. `ProMirror Video 4`)
/// via elevated `regsvr32.exe /s promirror_vcam.dll`.
pub fn register_vcam_4slots_admin() -> Result<u32, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let dll = exe_dir.join("promirror_vcam.dll");
    if !dll.is_file() {
        return Err(format!(
            "Không tìm thấy promirror_vcam.dll trong thư mục {}",
            exe_dir.display()
        ));
    }
    let params = format!("/s \"{}\"", dll.display());
    run_elevated_hidden("regsvr32.exe", &params, &exe_dir)
}

fn run_elevated_hidden(file: &str, params: &str, work_dir: &Path) -> Result<u32, String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};

    #[repr(C)]
    struct ShellExecuteInfoW {
        cb_size: u32,
        f_mask: u32,
        hwnd: *mut c_void,
        lp_verb: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show: i32,
        h_inst_app: *mut c_void,
        lp_id_list: *mut c_void,
        lp_class: *const u16,
        hkey_class: *mut c_void,
        dw_hot_key: u32,
        h_icon_or_monitor: *mut c_void,
        h_process: *mut c_void,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteExW(p_exec_info: *mut ShellExecuteInfoW) -> i32;
    }

    let wide = |s: &str| -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    let verb_w = wide("runas");
    let file_w = wide(file);
    let params_w = wide(params);
    let dir_w = wide(&work_dir.to_string_lossy());

    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_HIDE: i32 = 0;

    let mut sei = ShellExecuteInfoW {
        cb_size: std::mem::size_of::<ShellExecuteInfoW>() as u32,
        f_mask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: std::ptr::null_mut(),
        lp_verb: verb_w.as_ptr(),
        lp_file: file_w.as_ptr(),
        lp_parameters: if params.is_empty() {
            std::ptr::null()
        } else {
            params_w.as_ptr()
        },
        lp_directory: dir_w.as_ptr(),
        n_show: SW_HIDE,
        h_inst_app: std::ptr::null_mut(),
        lp_id_list: std::ptr::null_mut(),
        lp_class: std::ptr::null(),
        hkey_class: std::ptr::null_mut(),
        dw_hot_key: 0,
        h_icon_or_monitor: std::ptr::null_mut(),
        h_process: std::ptr::null_mut(),
    };

    unsafe {
        if ShellExecuteExW(&mut sei) == 0 {
            return Err("Người dùng đã hủy quyền Admin (UAC).".into());
        }
        let mut exit_code: u32 = 0;
        if !sei.h_process.is_null() {
            let h = HANDLE(sei.h_process);
            WaitForSingleObject(h, INFINITE);
            let _ = GetExitCodeProcess(h, &mut exit_code);
            let _ = CloseHandle(h);
        }
        Ok(exit_code)
    }
}

impl Drop for BridgeClient {
    fn drop(&mut self) {
        self.send_cmd("quit");
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = None;
        }
        if let Some(mut c) = self.child.take() {
            // Give libairplay.dll a brief grace window to send Bonjour mDNS goodbye cleanly.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
            let mut exited = false;
            while std::time::Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    exited = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            if !exited {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if !self.job.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
        }
    }
}

fn resolve_bridge_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let direct = dir.join("promirror-bridge-x86.exe");
    if direct.is_file() {
        return Ok(direct);
    }
    let mut cur = Some(dir.to_path_buf());
    for _ in 0..6 {
        if let Some(d) = cur {
            let cand = d
                .join("target")
                .join("i686-pc-windows-msvc")
                .join("release")
                .join("promirror-bridge-x86.exe");
            if cand.is_file() {
                return Ok(cand);
            }
            cur = d.parent().map(|p| p.to_path_buf());
        }
    }
    Err("promirror-bridge-x86.exe not found next to app or in rust-engine/target".into())
}

fn resolve_native_dir(bridge_exe: &Path) -> PathBuf {
    let has_airplay_dll = |d: &Path| {
        d.join("libshairplay-1.dll").is_file() || d.join("libairplay.dll").is_file()
    };
    if let Some(dir) = bridge_exe.parent() {
        if has_airplay_dll(dir) {
            return dir.to_path_buf();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if has_airplay_dll(dir) {
                return dir.to_path_buf();
            }
            let mut cur = Some(dir.to_path_buf());
            for _ in 0..8 {
                if let Some(d) = cur {
                    let cand = d.join("native-core");
                    if has_airplay_dll(&cand) {
                        return cand;
                    }
                    cur = d.parent().map(|p| p.to_path_buf());
                }
            }
        }
    }
    PathBuf::from(r"D:\App\ProMirror\native-core")
}

// Zero-dependency flat JSON field extractors (our bridge emits clean flat JSON objects).
fn json_str<'a>(line: &'a str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            _ => out.push(c),
        }
    }
    None
}

fn json_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse::<u64>().ok()
}

fn json_i64(line: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end].parse::<i64>().ok()
}

fn json_bool(line: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_event_line(line: &str) -> Option<BridgeEvent> {
    let ev = json_str(line, "ev")?;
    match ev.as_str() {
        "ready" => Some(BridgeEvent::Ready {
            airplay: json_bool(line, "airplay").unwrap_or(false),
            usb: json_bool(line, "usb").unwrap_or(false),
        }),
        "airplay_status" => Some(BridgeEvent::AirplayStatus {
            ok: json_bool(line, "ok").unwrap_or(false),
            code: json_i64(line, "code").unwrap_or(-1) as i32,
            name: json_str(line, "name").unwrap_or_default(),
        }),
        "airplay_connect" => Some(BridgeEvent::AirplayConnect {
            id: json_u64(line, "id").unwrap_or(0),
            connected: json_bool(line, "connected").unwrap_or(false),
            connect_type: json_i64(line, "type").unwrap_or(1) as i32,
            name: json_str(line, "name").unwrap_or_default(),
            addr: json_str(line, "addr"),
            reason: EndReason::parse(&json_str(line, "reason").unwrap_or_default()),
        }),
        "airplay_window" => Some(BridgeEvent::AirplayWindow {
            id: json_u64(line, "id").unwrap_or(0),
            w: json_i64(line, "w").unwrap_or(0).max(0) as u32,
            h: json_i64(line, "h").unwrap_or(0).max(0) as u32,
            ipad: json_i64(line, "ipad").unwrap_or(0) as i32,
            model: json_str(line, "model").unwrap_or_default(),
        }),
        "stream_open" => Some(BridgeEvent::StreamOpen {
            stream_id: json_i64(line, "stream_id").unwrap_or(0).max(0) as u32,
            via_usb: json_str(line, "via").map(|v| v == "usb").unwrap_or(false),
            session: json_u64(line, "id"),
        }),
        "stream_close" => Some(BridgeEvent::StreamClose {
            stream_id: json_i64(line, "stream_id").unwrap_or(0).max(0) as u32,
        }),
        "stream_rot" => Some(BridgeEvent::StreamRot {
            stream_id: json_i64(line, "stream_id").unwrap_or(0).max(0) as u32,
            rot: json_i64(line, "rot").unwrap_or(0) as i32,
        }),
        "usb_state" => Some(BridgeEvent::UsbState {
            code: json_i64(line, "code").unwrap_or(0) as i32,
        }),
        "usb_driver_info" => Some(BridgeEvent::UsbDriverInfo {
            driver_ok: json_bool(line, "driver_ok").unwrap_or(false),
            trusted: json_bool(line, "trusted").unwrap_or(false),
        }),
        "usb_window" => Some(BridgeEvent::UsbWindow {
            w: json_i64(line, "w").unwrap_or(0).max(0) as u32,
            h: json_i64(line, "h").unwrap_or(0).max(0) as u32,
            ipad: json_i64(line, "ipad").unwrap_or(0) as i32,
            model: json_str(line, "model").unwrap_or_default(),
            name: json_str(line, "name").unwrap_or_default(),
        }),
        "mirror_key" => Some(BridgeEvent::MirrorKey {
            ip: json_str(line, "ip").unwrap_or_default(),
            key_hex: json_str(line, "key").unwrap_or_default(),
            iv_hex: json_str(line, "iv").unwrap_or_default(),
            name: json_str(line, "name").unwrap_or_default(),
            model: json_str(line, "model").unwrap_or_default(),
            os_ver: json_str(line, "os").unwrap_or_default(),
        }),
        "mirror_stop" => Some(BridgeEvent::MirrorStop {
            ip: json_str(line, "ip").unwrap_or_default(),
        }),
        _ => None,
    }
}
