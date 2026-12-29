//! Native Windows (WinHTTP) GitHub Releases auto-updater for ProMirror.
//!
//! Zero external HTTP/TLS crate bloat: uses Windows' built-in `winhttp.dll` (TLS 1.2/1.3,
//! system proxy, automatic 302 redirect handling) to query
//! `https://api.github.com/repos/leduwn/ProMirror/releases/latest`, ask the user before updating,
//! stream `ProMirror_Setup_v*.exe` with live progress, validate PE header integrity, and launch
//! the installer cleanly with UAC elevation.

use std::ffi::{c_void, OsStr};
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use winit::event_loop::EventLoopProxy;

use crate::frames::AppWakeEvent;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_LATEST_API_URL: &str =
    "https://api.github.com/repos/leduwn/ProMirror/releases/latest";
pub const GITHUB_RELEASES_WEB_URL: &str = "https://github.com/leduwn/ProMirror/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub setup_url: Option<String>,
    pub setup_name: Option<String>,
    pub setup_size: u64,
}

#[derive(Clone, Debug)]
pub enum UpdateCheckResult {
    UpToDate(String),
    Available(ReleaseInfo),
    Error(String),
}

pub struct DownloadProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub result: Mutex<Option<Result<PathBuf, String>>>,
}

impl DownloadProgress {
    pub fn new(expected_total: u64) -> Arc<Self> {
        Arc::new(Self {
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(expected_total),
            result: Mutex::new(None),
        })
    }
}

/// Parses a semver string like `"v2.5.9"`, `"2.5.10"`, or `"2.6.0-beta.1"` into `(major, minor, patch)`.
pub fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let clean = s.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` strictly when `latest` is a higher semantic version than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// Spawns a non-blocking background thread to query GitHub Releases `/latest`.
pub fn spawn_update_check(
    manual: bool,
    tx: mpsc::Sender<(bool, UpdateCheckResult)>,
    proxy: EventLoopProxy<AppWakeEvent>,
) {
    let _ = thread::Builder::new()
        .name("pm-update-check".into())
        .spawn(move || {
            let outcome = match fetch_latest_release() {
                Ok(info) => {
                    if is_newer_version(CURRENT_VERSION, &info.version) {
                        UpdateCheckResult::Available(info)
                    } else {
                        UpdateCheckResult::UpToDate(info.version)
                    }
                }
                Err(e) => UpdateCheckResult::Error(e),
            };
            let _ = tx.send((manual, outcome));
            let _ = proxy.send_event(AppWakeEvent::Bridge);
        });
}

/// Downloads the Setup `.exe` from GitHub Releases into `%TEMP%\ProMirror_Update\<name>`
/// on a background thread while updating `progress` atomically.
pub fn spawn_download_installer(
    info: ReleaseInfo,
    progress: Arc<DownloadProgress>,
    proxy: EventLoopProxy<AppWakeEvent>,
) {
    let _ = thread::Builder::new()
        .name("pm-update-dl".into())
        .spawn(move || {
            let res = download_installer_blocking(&info, &progress, &proxy);
            if let Ok(mut slot) = progress.result.lock() {
                *slot = Some(res);
            }
            let _ = proxy.send_event(AppWakeEvent::Bridge);
        });
}

fn download_installer_blocking(
    info: &ReleaseInfo,
    progress: &DownloadProgress,
    proxy: &EventLoopProxy<AppWakeEvent>,
) -> Result<PathBuf, String> {
    let url = info
        .setup_url
        .as_deref()
        .ok_or_else(|| "Bản phát hành trên GitHub chưa đính kèm file cài đặt (.exe)".to_string())?;
    let fname = info
        .setup_name
        .as_deref()
        .unwrap_or("ProMirror_Setup_Update.exe");
    // Sanitize filename to prevent path traversal
    let safe_name: String = fname
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if safe_name.is_empty() || !safe_name.to_ascii_lowercase().ends_with(".exe") {
        return Err("Tên file cài đặt không hợp lệ".into());
    }

    let dir = std::env::temp_dir().join("ProMirror_Update");
    fs::create_dir_all(&dir).map_err(|e| format!("Không tạo được thư mục tạm: {e}"))?;
    let part_path = dir.join(format!("{safe_name}.part"));
    let final_path = dir.join(&safe_name);
    let _ = fs::remove_file(&part_path);

    let mut file = File::create(&part_path)
        .map_err(|e| format!("Không tạo được file tải về: {e}"))?;
    let mut header_check = [0u8; 2];
    let mut header_len = 0usize;
    let mut written = 0u64;
    let mut last_wake = 0u64;

    let dl_res = winhttp_get_stream(url, "application/octet-stream", 60_000, |total_opt| {
        if let Some(t) = total_opt {
            if t > 0 {
                progress.total.store(t, Ordering::Relaxed);
            }
        }
    }, |chunk| {
        if header_len < 2 {
            let take = (2 - header_len).min(chunk.len());
            header_check[header_len..header_len + take].copy_from_slice(&chunk[..take]);
            header_len += take;
        }
        file.write_all(chunk)
            .map_err(|e| format!("Lỗi ghi đĩa khi tải bản cập nhật: {e}"))?;
        written += chunk.len() as u64;
        progress.downloaded.store(written, Ordering::Relaxed);
        if written.saturating_sub(last_wake) >= 128 * 1024 {
            last_wake = written;
            let _ = proxy.send_event(AppWakeEvent::Bridge);
        }
        Ok(())
    });

    drop(file);
    if let Err(e) = dl_res {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }
    if written < 1_024 * 1024 || &header_check != b"MZ" {
        let _ = fs::remove_file(&part_path);
        return Err("File tải về không hợp lệ hoặc bị gián đoạn (không phải bộ cài Windows .exe)".into());
    }
    if info.setup_size > 0 && written != info.setup_size {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "Kích thước file tải về không khớp ({written} / {} byte)",
            info.setup_size
        ));
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Không thể hoàn tất lưu file cài đặt: {e}"))?;
    Ok(final_path)
}

/// Launches the downloaded Inno Setup installer with UAC elevation (`runas`).
pub fn launch_installer_elevated(exe_path: &Path) -> Result<(), String> {
    let verb = wide_null("runas");
    let file = wide_null_os(exe_path.as_os_str());
    let params = wide_null("/CLOSEAPPLICATIONS /RESTARTAPPLICATIONS");
    let h = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (h.0 as isize) <= 32 {
        return Err(format!(
            "Không thể khởi chạy bộ cài đặt (mã Windows {}). Bạn có thể mở trực tiếp trên GitHub.",
            h.0 as isize
        ));
    }
    Ok(())
}

/// Opens a web URL (such as the GitHub Release page) in the user's default browser.
pub fn open_url_in_browser(url: &str) {
    let verb = wide_null("open");
    let target = wide_null(url);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Queries `https://api.github.com/repos/leduwn/ProMirror/releases/latest` over WinHTTP HTTPS.
pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let mut body = Vec::with_capacity(16 * 1024);
    winhttp_get_stream(
        GITHUB_LATEST_API_URL,
        "application/vnd.github+json",
        10_000,
        |_| {},
        |chunk| {
            if body.len() + chunk.len() > 512 * 1024 {
                return Err("Phản hồi từ GitHub quá lớn".into());
            }
            body.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    let text = String::from_utf8(body).map_err(|_| "Phản hồi UTF-8 không hợp lệ từ GitHub".to_string())?;
    parse_github_release_json(&text)
}

// ============================================================================
// Native WinHTTP HTTPS Client (zero third-party TLS/HTTP crates!)
// ============================================================================

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_null_os(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn winhttp_get_stream(
    url: &str,
    accept: &str,
    recv_timeout_ms: i32,
    mut on_total: impl FnMut(Option<u64>),
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    unsafe {
        let ua = wide_null(&format!("ProMirror/{CURRENT_VERSION}"));
        let h_sess = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_sess.is_null() {
            return Err("Không khởi tạo được WinHTTP".into());
        }
        let _sess = WinHttpHandle(h_sess);
        let _ = WinHttpSetTimeouts(h_sess, 8_000, 10_000, 10_000, recv_timeout_ms);

        // Parse URL into host + port + path+query via WinHttpCrackUrl
        let url_w = wide_null(url);
        let mut host_buf = vec![0u16; 256];
        let mut path_buf = vec![0u16; 2048];
        let mut extra_buf = vec![0u16; 1024];
        let mut comps = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
            dwHostNameLength: host_buf.len() as u32,
            lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
            dwUrlPathLength: path_buf.len() as u32,
            lpszExtraInfo: windows::core::PWSTR(extra_buf.as_mut_ptr()),
            dwExtraInfoLength: extra_buf.len() as u32,
            ..Default::default()
        };
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|e| format!("URL không hợp lệ: {e}"))?;

        let host_len = comps.dwHostNameLength as usize;
        let path_len = comps.dwUrlPathLength as usize;
        let extra_len = comps.dwExtraInfoLength as usize;
        let mut host_w = host_buf[..host_len].to_vec();
        host_w.push(0);
        let mut full_path_w = Vec::with_capacity(path_len + extra_len + 1);
        full_path_w.extend_from_slice(&path_buf[..path_len]);
        full_path_w.extend_from_slice(&extra_buf[..extra_len]);
        if full_path_w.is_empty() {
            full_path_w.push(b'/' as u16);
        }
        full_path_w.push(0);

        let port = if comps.nPort != 0 { comps.nPort } else { 443 };
        let h_conn = WinHttpConnect(h_sess, PCWSTR(host_w.as_ptr()), port, 0);
        if h_conn.is_null() {
            return Err("Không thể kết nối tới máy chủ GitHub".into());
        }
        let _conn = WinHttpHandle(h_conn);

        let verb = wide_null("GET");
        let flags = if port == 443 { WINHTTP_FLAG_SECURE } else { Default::default() };
        let h_req = WinHttpOpenRequest(
            h_conn,
            PCWSTR(verb.as_ptr()),
            PCWSTR(full_path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if h_req.is_null() {
            return Err("Không thể tạo yêu cầu HTTPS tới GitHub".into());
        }
        let _req = WinHttpHandle(h_req);

        // Allow redirects (required for GitHub release asset 302 -> objects.githubusercontent.com)
        let redir = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(h_req),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(std::slice::from_raw_parts(
                (&redir as *const u32).cast::<u8>(),
                std::mem::size_of::<u32>(),
            )),
        );

        let hdrs = wide_null(&format!(
            "Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
        ));
        let _ = windows::Win32::Networking::WinHttp::WinHttpAddRequestHeaders(
            h_req,
            &hdrs[..hdrs.len() - 1],
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );

        WinHttpSendRequest(h_req, None, None, 0, 0, 0)
            .map_err(|_| "Không có kết nối mạng hoặc không thể truy cập GitHub".to_string())?;
        WinHttpReceiveResponse(h_req, std::ptr::null_mut())
            .map_err(|_| "Hết thời gian chờ phản hồi từ GitHub".to_string())?;

        // Check HTTP status code
        let mut status: u32 = 0;
        let mut status_sz = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast::<c_void>()),
            &mut status_sz,
            std::ptr::null_mut(),
        );
        if status != 200 {
            return Err(format!("GitHub trả về mã lỗi HTTP {status}"));
        }

        // Read Content-Length if provided
        let mut cl_buf = [0u16; 32];
        let mut cl_bytes = (cl_buf.len() * 2) as u32;
        if WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr().cast::<c_void>()),
            &mut cl_bytes,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let cl_len = (cl_bytes as usize) / 2;
            let cl_str = String::from_utf16_lossy(&cl_buf[..cl_len]);
            if let Ok(total) = cl_str.trim().parse::<u64>() {
                on_total(Some(total));
            }
        }

        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(h_req, &mut avail)
                .map_err(|e| format!("Lỗi đọc dữ liệu từ GitHub: {e}"))?;
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut read = 0u32;
            WinHttpReadData(h_req, buf.as_mut_ptr().cast::<c_void>(), want, &mut read)
                .map_err(|e| format!("Lỗi nhận dữ liệu tải về: {e}"))?;
            if read == 0 {
                break;
            }
            on_chunk(&buf[..read as usize])?;
        }
        Ok(())
    }
}

// ============================================================================
// Lightweight Zero-Dependency GitHub Release JSON Parser
// ============================================================================

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        if let JsonVal::Obj(pairs) = self {
            pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }
    fn as_str(&self) -> Option<&str> {
        if let JsonVal::Str(s) = self { Some(s.as_str()) } else { None }
    }
    fn as_bool(&self) -> Option<bool> {
        if let JsonVal::Bool(b) = self { Some(*b) } else { None }
    }
    fn as_u64(&self) -> Option<u64> {
        if let JsonVal::Num(n) = self { Some(*n) } else { None }
    }
    fn as_arr(&self) -> Option<&[JsonVal]> {
        if let JsonVal::Arr(a) = self { Some(a.as_slice()) } else { None }
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn parse_val(&mut self, depth: u8) -> Result<JsonVal, String> {
        if depth > 32 {
            return Err("JSON quá sâu".into());
        }
        self.skip_ws();
        let ch = *self.b.get(self.i).ok_or("JSON kết thúc đột ngột")?;
        match ch {
            b'"' => Ok(JsonVal::Str(self.parse_str()?)),
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b't' if self.b[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(JsonVal::Bool(true))
            }
            b'f' if self.b[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(JsonVal::Bool(false))
            }
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(JsonVal::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_num(),
            _ => Err(format!("Ký tự JSON không hợp lệ tại vị trí {}", self.i)),
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.b.get(self.i) != Some(&b'"') {
            return Err("Thiếu dấu ngoặc kép JSON".into());
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'"' {
                self.i += 1;
                return Ok(out);
            }
            if c == b'\\' {
                self.i += 1;
                let esc = *self.b.get(self.i).ok_or("Chuỗi escape JSON bị cắt")?;
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0C'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(
                            self.b.get(self.i..self.i + 4).ok_or("Unicode escape bị cắt")?,
                        )
                        .map_err(|_| "Unicode escape không hợp lệ")?;
                        self.i += 4;
                        let code = u16::from_str_radix(hex, 16)
                            .map_err(|_| "Mã hex Unicode không hợp lệ")?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.b.get(self.i..self.i + 2) == Some(b"\\u")
                        {
                            self.i += 2;
                            let hex2 = std::str::from_utf8(
                                self.b.get(self.i..self.i + 4).ok_or("Surrogate escape bị cắt")?,
                            )
                            .map_err(|_| "Surrogate không hợp lệ")?;
                            self.i += 4;
                            if let Ok(low) = u16::from_str_radix(hex2, 16) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => out.push(esc as char),
                }
            } else {
                // Copy UTF-8 chunk cleanly
                let start = self.i;
                while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                    self.i += 1;
                }
                let seg = std::str::from_utf8(&self.b[start..self.i])
                    .map_err(|_| "UTF-8 JSON không hợp lệ")?;
                out.push_str(seg);
            }
        }
        Err("Chuỗi JSON chưa đóng".into())
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < self.b.len()
            && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).unwrap_or("0");
        Ok(JsonVal::Num(s.parse::<u64>().unwrap_or(0)))
    }

    fn parse_arr(&mut self, depth: u8) -> Result<JsonVal, String> {
        self.i += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b']') {
                self.i += 1;
                return Ok(JsonVal::Arr(items));
            }
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.b.get(self.i) {
                Some(&b',') => self.i += 1,
                Some(&b']') => {
                    self.i += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err("Mảng JSON thiếu dấu phẩy hoặc đóng ngoặc".into()),
            }
        }
    }

    fn parse_obj(&mut self, depth: u8) -> Result<JsonVal, String> {
        self.i += 1; // '{'
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b'}') {
                self.i += 1;
                return Ok(JsonVal::Obj(pairs));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.b.get(self.i) != Some(&b':') {
                return Err("Object JSON thiếu dấu hai chấm".into());
            }
            self.i += 1;
            let val = self.parse_val(depth)?;
            pairs.push((key, val));
            self.skip_ws();
            match self.b.get(self.i) {
                Some(&b',') => self.i += 1,
                Some(&b'}') => {
                    self.i += 1;
                    return Ok(JsonVal::Obj(pairs));
                }
                _ => return Err("Object JSON thiếu dấu phẩy hoặc đóng ngoặc".into()),
            }
        }
    }
}

pub fn parse_github_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let root = JsonParser::new(json).parse_val(0)?;
    if root.get("draft").and_then(JsonVal::as_bool) == Some(true) {
        return Err("Bản phát hành đang ở trạng thái nháp".into());
    }
    if root.get("prerelease").and_then(JsonVal::as_bool) == Some(true) {
        return Err("Bỏ qua bản thử nghiệm (prerelease)".into());
    }
    let tag_name = root
        .get("tag_name")
        .and_then(JsonVal::as_str)
        .ok_or("Thiếu tag_name từ GitHub Release")?
        .to_string();
    let version = tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let title = root
        .get("name")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("ProMirror v{version}"));
    let notes = root
        .get("body")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .replace("\r\n", "\n")
        .trim()
        .to_string();
    let html_url = root
        .get("html_url")
        .and_then(JsonVal::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| GITHUB_RELEASES_WEB_URL.to_string());

    let mut setup_url = None;
    let mut setup_name = None;
    let mut setup_size = 0u64;

    if let Some(assets) = root.get("assets").and_then(JsonVal::as_arr) {
        for asset in assets {
            let name = asset.get("name").and_then(JsonVal::as_str).unwrap_or("");
            let url = asset
                .get("browser_download_url")
                .and_then(JsonVal::as_str)
                .unwrap_or("");
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".exe") && lower.contains("setup") && !url.is_empty() {
                setup_name = Some(name.to_string());
                setup_url = Some(url.to_string());
                setup_size = asset.get("size").and_then(JsonVal::as_u64).unwrap_or(0);
                break;
            }
        }
    }

    Ok(ReleaseInfo {
        tag_name,
        version,
        title,
        notes,
        html_url,
        setup_url,
        setup_name,
        setup_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_multidigit() {
        assert!(is_newer_version("2.5.8", "v2.5.9"));
        assert!(is_newer_version("2.5.9", "2.5.10"));
        assert!(is_newer_version("2.5.99", "v2.6.0"));
        assert!(is_newer_version("2.9.9", "3.0.0"));
        assert!(!is_newer_version("2.5.9", "v2.5.9"));
        assert!(!is_newer_version("2.5.9", "v2.5.8"));
        assert!(!is_newer_version("2.5.9", "invalid"));
    }

    #[test]
    fn parses_github_release_json_with_assets_and_escapes() {
        let sample = r###"{
            "tag_name": "v2.6.0",
            "name": "ProMirror v2.6.0",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/leduwn/ProMirror/releases/tag/v2.6.0",
            "body": "## C\u1eadp nh\u1eadt m\u1edbi\r\n- T\u1ed1i \u01b0u \"Output\" & \u00e2m thanh",
            "assets": [
                {
                    "name": "ProMirror-Portable-v2.6.0.zip",
                    "size": 28740744,
                    "browser_download_url": "https://github.com/leduwn/ProMirror/releases/download/v2.6.0/ProMirror-Portable-v2.6.0.zip"
                },
                {
                    "name": "ProMirror_Setup_v2.6.0.exe",
                    "size": 31724825,
                    "browser_download_url": "https://github.com/leduwn/ProMirror/releases/download/v2.6.0/ProMirror_Setup_v2.6.0.exe"
                }
            ]
        }"###;
        let info = parse_github_release_json(sample).expect("parse failed");
        assert_eq!(info.tag_name, "v2.6.0");
        assert_eq!(info.version, "2.6.0");
        assert_eq!(info.setup_name.as_deref(), Some("ProMirror_Setup_v2.6.0.exe"));
        assert_eq!(info.setup_size, 31724825);
        assert!(info.notes.contains("Cập nhật mới"));
        assert!(info.notes.contains("\"Output\""));

        let draft = r#"{"tag_name":"v9.0.0","draft":true,"prerelease":false,"assets":[]}"#;
        assert!(parse_github_release_json(draft).is_err());
    }

    #[test]
    #[ignore]
    fn live_winhttp_fetches_github_latest_release() {
        let info = fetch_latest_release().expect("live GitHub Release fetch via WinHTTP failed");
        println!("LIVE GITHUB RELEASE: tag={} ver={} setup={:?} size={}", info.tag_name, info.version, info.setup_name, info.setup_size);
        assert!(parse_semver(&info.version).is_some());
        assert!(info.setup_url.as_deref().is_some_and(|u| u.starts_with("https://")));
        assert!(info.setup_size > 10_000_000);
    }
}
