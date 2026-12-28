#![allow(non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::mem::{offset_of, size_of};

#[repr(i32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WindowPixel {
    Type720p = 0,
    Type1080p = 1,
    TypeIphone6 = 2,
    TypeIphone6Plus = 3,
    Type2k = 4,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WindowShowStruct {
    pub e_window_status: i32,
    pub i_screen_w: i32,
    pub i_screen_h: i32,
    pub i_ipad: i32,
    pub i_pro: i32,
    pub i_os_version: i32,
    pub m_wsz_type: [u16; 20],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ConnectStatusStruct {
    pub e_connect_status: i32,
    pub i_connect_type: i32,
    pub wsz_dev_name: [u16; 256],
}

pub type CallBackReportWindowChange = unsafe extern "C" fn(*mut WindowShowStruct, u64);
pub type CallBackReportBmpData = unsafe extern "C" fn(*const u8, i32);
pub type CallBackReportConnectInfo = unsafe extern "C" fn(*mut ConnectStatusStruct, u64) -> i32;
pub type CallBackWindowPixel = unsafe extern "C" fn() -> WindowPixel;
pub type CallBackReportFrameData = unsafe extern "C" fn(*const u8, i32, i32, u64) -> i32;
pub type CallBackNeedConvertVideoData = unsafe extern "C" fn() -> i32;
pub type CallBackGetParentWindow = unsafe extern "C" fn(u64) -> i32;
pub type CallBackGetMaxDevNum = unsafe extern "C" fn() -> i32;
pub type CallBackCheckWindowExist = unsafe extern "C" fn(u64) -> i32;

#[repr(C)]
pub struct AirplayManagerStruct {
    pub m_arc_app_name: [u16; 64],
    pub m_arc_log_name: [u16; 256],
    pub m_arc_pc_version: [u16; 64],
    pub m_i_port: i32,
    pub m_i_data_port: i32,
    pub m_i_mirror_port: i32,
    pub m_uid: [u16; 32],
    pub cb_window_status: Option<CallBackReportWindowChange>,
    pub cb_bmp_data: Option<CallBackReportBmpData>,
    pub cb_connect_info: Option<CallBackReportConnectInfo>,
    pub cb_window_pixel: Option<CallBackWindowPixel>,
    pub cb_report_frame: Option<CallBackReportFrameData>,
    pub cb_need_convert: Option<CallBackNeedConvertVideoData>,
    pub cb_get_parent_hwnd: Option<CallBackGetParentWindow>,
    pub cb_get_max_dev_num: Option<CallBackGetMaxDevNum>,
    pub cb_check_window_exist: Option<CallBackCheckWindowExist>,
}

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<WindowShowStruct>() == 64);
    assert!(size_of::<ConnectStatusStruct>() == 520);
    assert!(size_of::<AirplayManagerStruct>() == 880);
    assert!(offset_of!(AirplayManagerStruct, m_uid) == 0x30C);
    assert!(offset_of!(AirplayManagerStruct, cb_window_status) == 0x34C);
    assert!(offset_of!(AirplayManagerStruct, cb_check_window_exist) == 0x36C);
};

// Dynamic function pointer types exported by libairplay.dll (all __cdecl).
pub type FnStartAirplay = unsafe extern "C" fn(*mut AirplayManagerStruct) -> i32;
pub type FnStopAirplay = unsafe extern "C" fn();
pub type FnDisconnectAirplay = unsafe extern "C" fn(u64);
pub type FnDisconnectAirplayMirror = unsafe extern "C" fn(u64);
pub type FnSetDisplayHighFps = unsafe extern "C" fn(i32);
pub type FnSetDisplayMode = unsafe extern "C" fn(i32);
pub type FnSetH264DecodeHwMode = unsafe extern "C" fn(i32);
pub type FnSetShowJ420 = unsafe extern "C" fn(i32);
pub type FnSetRefreshTime = unsafe extern "C" fn(i32);
pub type FnSetVideoRenderFixed = unsafe extern "C" fn(i32);

// --- libwxaus.dll (iPhone USB QuickTime CoreMedia) ABI ---

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AusWindowStatus {
    pub e_window_status: i32,
    pub i_screen_w: i32,
    pub i_screen_h: i32,
    pub i_ipad: i32,
    pub i_pro: i32,
    pub i_os_version: i32,
    pub m_wsz_type: [u16; 20],
    pub m_wsz_os: [u16; 20],
    pub m_wsz_dev_name: [u16; 64],
}

pub type AusCbGetHwnd = unsafe extern "C" fn(u64) -> i32;
pub type AusCbReportMsg = unsafe extern "C" fn(i32) -> i32;
pub type AusCbWndState = unsafe extern "C" fn(*mut AusWindowStatus) -> i32;
pub type AusCbGetInt = unsafe extern "C" fn() -> i32;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct UsbScreenMsg {
    pub cb_get_hwnd: Option<AusCbGetHwnd>,
    pub cb_report_msg: Option<AusCbReportMsg>,
    pub cb_wnd_state: Option<AusCbWndState>,
    pub cb_get_decode_mode: Option<AusCbGetInt>,
    pub cb_get_render_mode: Option<AusCbGetInt>,
    pub cb_get_display_mode: Option<AusCbGetInt>,
    pub cb_get_rotate_angle: Option<AusCbGetInt>,
    pub cb_get_record_status: Option<AusCbGetInt>,
    pub cb_get_trust_state: Option<AusCbGetInt>,
    pub _pad: [u8; 520],
}

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<UsbScreenMsg>() == 556);
    assert!(size_of::<AusWindowStatus>() == 232);
};

pub type FnAusInitUsbScreen = unsafe extern "C" fn(UsbScreenMsg) -> i32;
pub type FnAusStartUsbScreen = unsafe extern "C" fn() -> i32;
pub type FnAusDestroyUsbScreen = unsafe extern "C" fn() -> i32;
pub type FnAusSetPort = unsafe extern "C" fn(i32) -> i32;
pub type FnAusSetLog = unsafe extern "C" fn(*const u16) -> i32;
pub type FnAusGetDevTrustState = unsafe extern "C" fn() -> i32;
pub type FnAusGetDriverState = unsafe extern "C" fn() -> i32;

// Verified WXMedia.dll __cdecl signatures (from disassembly of libairplay.dll & WXMedia.dll).
pub type FnWxH264DecSetHw = unsafe extern "C" fn(i32);
pub type FnWxH264DecCreate = unsafe extern "C" fn(*const u8, i32) -> *mut c_void;
pub type FnWxH264DecDestroy = unsafe extern "C" fn(*mut c_void);
pub type FnWxH264DecSendPacket = unsafe extern "C" fn(*mut c_void, *const u8, i32, i64) -> i32;
pub type FnWxH264DecGetWidth = unsafe extern "C" fn(*mut c_void) -> i32;
pub type FnWxH264DecGetHeight = unsafe extern "C" fn(*mut c_void) -> i32;
pub type FnWxH264DecGetFrame = unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void;
pub type FnWxSoundPlayerCreate = unsafe extern "C" fn(i32, i32) -> *mut c_void;
pub type FnWxSoundPlayerWriteData = unsafe extern "C" fn(*mut c_void, *const u8, i32);
pub type FnWxSoundPlayerDestroy = unsafe extern "C" fn(*mut c_void);

pub fn copy_wide_str<const N: usize>(dst: &mut [u16; N], s: &str) {
    dst.fill(0);
    for (i, ch) in s.encode_utf16().take(N.saturating_sub(1)).enumerate() {
        dst[i] = ch;
    }
}

pub fn wide_buf_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
