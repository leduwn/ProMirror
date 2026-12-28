//! 64-bit Windows `libusb-win32` (`libusb0.dll`) USB transport for Apple iOS QuickTime CMIO.
//!
//! Works **out-of-the-box** with the `ProMirror-Driver` (`libusb-win32` / `libusb0.sys`)
//! driver already installed on Windows (`C:\Windows\System32\libusb0.dll`, 64-bit v1.2.6.0),
//! requiring zero driver changes and zero extra C build dependencies.
//!
//! Struct packing (`#[repr(C, packed(1))]`) matches `lusb0_usb.h` (`#include <pshpack1.h>`)
//! and is verified directly against `FUN_10034930` / `FUN_10034c60` / `FUN_10034e10`.

use std::ffi::{c_char, c_int, c_void};
use std::time::Duration;

use crate::session::UsbTransport;
use crate::usb_transport::{
    is_apple_ios_vid_pid, IosUsbDeviceInfo, QT_ENABLE_INDEX, QT_ENABLE_REQUEST,
    QT_ENABLE_REQ_TYPE, QT_ENABLE_TIMEOUT_MS, QT_ENABLE_VALUE, QT_INTERFACE_CLASS,
    QT_INTERFACE_SUBCLASS,
};
use crate::{Result, UsbIosError};

/// `LIBUSB_PATH_MAX` from `lusb0_usb.h` (verified against `0x200` offset in `FUN_10034930`).
const LIBUSB_PATH_MAX: usize = 512;

/// `ETIMEDOUT` returned by `libusb-win32` (`libusb0.dll`) on bulk read timeout.
const LIBUSB0_ETIMEDOUT: i32 = -116;

/// `usbmux` interface class/subclass/protocol (`FUN_10031520` line 38108: `0xFF / 0xFE / 0x02`).
const USBMUX_CLASS: u8 = 0xFF;
const USBMUX_SUBCLASS: u8 = 0xFE;
const USBMUX_PROTOCOL: u8 = 0x02;

#[repr(C, packed(1))]
struct UsbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
struct UsbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *mut UsbEndpointDescriptor,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
struct UsbInterface {
    altsetting: *mut UsbInterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C, packed(1))]
struct UsbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *mut UsbInterface,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
struct UsbDeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C, packed(1))]
struct UsbDevice {
    next: *mut UsbDevice,
    prev: *mut UsbDevice,
    filename: [u8; LIBUSB_PATH_MAX],
    bus: *mut UsbBus,
    descriptor: UsbDeviceDescriptor,
    config: *mut UsbConfigDescriptor,
    dev: *mut c_void,
    devnum: u8,
    num_children: u8,
    children: *mut *mut UsbDevice,
}

#[repr(C, packed(1))]
struct UsbBus {
    next: *mut UsbBus,
    prev: *mut UsbBus,
    dirname: [u8; LIBUSB_PATH_MAX],
    devices: *mut UsbDevice,
    location: u32, // Windows LLP64: `unsigned long` is 32-bit
    root_dev: *mut UsbDevice,
}

/// Extended device snapshot reported by [`Libusb0DynamicTransport::enumerate_ios_devices`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Libusb0IosDevice {
    pub info: IosUsbDeviceInfo,
    pub num_configurations: u8,
    pub active_configuration: Option<u8>,
    pub qt_config_value: Option<u8>,
}

#[cfg(windows)]
mod win_libusb0 {
    use super::*;
    use std::ffi::{CStr, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type FnInit = unsafe extern "C" fn();
    type FnFindBusses = unsafe extern "C" fn() -> c_int;
    type FnFindDevices = unsafe extern "C" fn() -> c_int;
    type FnGetBusses = unsafe extern "C" fn() -> *mut UsbBus;
    type FnOpen = unsafe extern "C" fn(*mut UsbDevice) -> *mut c_void;
    type FnClose = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnGetStringSimple =
        unsafe extern "C" fn(*mut c_void, c_int, *mut c_char, usize) -> c_int;
    type FnSetConfiguration = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnClaimInterface = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnReleaseInterface = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnClearHalt = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
    type FnReset = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnControlMsg =
        unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, *mut c_char, c_int, c_int)
            -> c_int;
    type FnBulkRead =
        unsafe extern "C" fn(*mut c_void, c_int, *mut c_char, c_int, c_int) -> c_int;
    type FnBulkWrite =
        unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int) -> c_int;
    type FnStrerror = unsafe extern "C" fn() -> *const c_char;

    struct Libusb0Api {
        module: HMODULE,
        init: FnInit,
        find_busses: FnFindBusses,
        find_devices: FnFindDevices,
        get_busses: FnGetBusses,
        open: FnOpen,
        close: FnClose,
        get_string_simple: FnGetStringSimple,
        set_configuration: FnSetConfiguration,
        claim_interface: FnClaimInterface,
        release_interface: FnReleaseInterface,
        clear_halt: FnClearHalt,
        reset: FnReset,
        control_msg: FnControlMsg,
        bulk_read: FnBulkRead,
        bulk_write: FnBulkWrite,
        strerror: FnStrerror,
    }

    impl Drop for Libusb0Api {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }

    unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T> {
        let ptr = GetProcAddress(module, PCSTR(name.as_ptr())).ok_or_else(|| {
            let sym = String::from_utf8_lossy(&name[..name.len().saturating_sub(1)]);
            UsbIosError::Transport(format!("libusb0.dll missing symbol '{sym}'"))
        })?;
        Ok(std::mem::transmute_copy(&ptr))
    }

    impl Libusb0Api {
        fn load(dll_path: Option<&str>) -> Result<Self> {
            let candidates: Vec<String> = match dll_path {
                Some(p) => vec![p.to_string()],
                None => vec![
                    r"C:\Windows\System32\libusb0.dll".to_string(),
                    "libusb0.dll".to_string(),
                ],
            };

            let mut loaded = None;
            for path in &candidates {
                let wide: Vec<u16> = OsStr::new(path)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(h) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                    loaded = Some(h);
                    break;
                }
            }

            let module = loaded.ok_or_else(|| {
                UsbIosError::Transport(
                    "failed to load 64-bit libusb0.dll (install ProMirror-Driver / libusb-win32)"
                        .into(),
                )
            })?;

            unsafe {
                let api = Self {
                    module,
                    init: load_sym(module, b"usb_init\0")?,
                    find_busses: load_sym(module, b"usb_find_busses\0")?,
                    find_devices: load_sym(module, b"usb_find_devices\0")?,
                    get_busses: load_sym(module, b"usb_get_busses\0")?,
                    open: load_sym(module, b"usb_open\0")?,
                    close: load_sym(module, b"usb_close\0")?,
                    get_string_simple: load_sym(module, b"usb_get_string_simple\0")?,
                    set_configuration: load_sym(module, b"usb_set_configuration\0")?,
                    claim_interface: load_sym(module, b"usb_claim_interface\0")?,
                    release_interface: load_sym(module, b"usb_release_interface\0")?,
                    clear_halt: load_sym(module, b"usb_clear_halt\0")?,
                    reset: load_sym(module, b"usb_reset\0")?,
                    control_msg: load_sym(module, b"usb_control_msg\0")?,
                    bulk_read: load_sym(module, b"usb_bulk_read\0")?,
                    bulk_write: load_sym(module, b"usb_bulk_write\0")?,
                    strerror: load_sym(module, b"usb_strerror\0")?,
                };
                (api.init)();
                Ok(api)
            }
        }

        fn last_error(&self) -> String {
            unsafe {
                let ptr = (self.strerror)();
                if ptr.is_null() {
                    "unknown libusb0 error".into()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            }
        }

        unsafe fn get_active_config(&self, handle: *mut c_void) -> Option<u8> {
            // Standard USB GET_CONFIGURATION (FUN_10034c60: 0x80, 8, 0, 0, 1 byte, 5000ms)
            let mut cfg: u8 = 0xFF;
            let rc = (self.control_msg)(
                handle,
                0x80,
                0x08,
                0,
                0,
                (&mut cfg as *mut u8).cast::<c_char>(),
                1,
                5000,
            );
            if rc >= 0 {
                Some(cfg)
            } else {
                None
            }
        }

        unsafe fn read_serial(&self, handle: *mut c_void, idx: u8) -> String {
            if idx == 0 {
                return String::new();
            }
            let mut buf = [0u8; 128];
            let n = (self.get_string_simple)(
                handle,
                idx as c_int,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            );
            if n > 0 {
                String::from_utf8_lossy(&buf[..n as usize])
                    .trim_matches(|c: char| c == '\0' || c.is_whitespace())
                    .to_string()
            } else {
                String::new()
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct QtConfigMatch {
        config_value: u8,
        interface_number: u8,
        ep_in: u8,
        ep_out: u8,
        usbmux_interface: Option<u8>,
        usbmux_in: Option<u8>,
        usbmux_out: Option<u8>,
    }

    /// Scan all USB configurations of `dev` for the QuickTime CMIO interface (`0xFF/0x2A`)
    /// alongside the `usbmux` interface (`0xFF/0xFE/0x02`) in the same configuration.
    unsafe fn scan_qt_config(dev: *const UsbDevice) -> Option<QtConfigMatch> {
        let num_cfg = (*dev).descriptor.b_num_configurations as usize;
        let cfg_base = (*dev).config;
        if cfg_base.is_null() || num_cfg == 0 {
            return None;
        }

        let mut usbmux_fallback: Option<QtConfigMatch> = None;

        for ci in 0..num_cfg {
            let cfg = cfg_base.add(ci);
            let cfg_val = (*cfg).b_configuration_value;
            let num_if = (*cfg).b_num_interfaces as usize;
            let if_base = (*cfg).interface;
            if if_base.is_null() || num_if == 0 {
                continue;
            }

            let mut qt_in_cfg: Option<(u8, u8, u8)> = None;
            let mut mux_in_cfg: Option<(u8, u8, u8)> = None;

            for ii in 0..num_if {
                let iface = if_base.add(ii);
                let num_alt = (*iface).num_altsetting;
                let alt_base = (*iface).altsetting;
                if alt_base.is_null() || num_alt <= 0 {
                    continue;
                }
                for ai in 0..num_alt as usize {
                    let alt = alt_base.add(ai);
                    let cls = (*alt).b_interface_class;
                    let sub = (*alt).b_interface_sub_class;
                    let proto = (*alt).b_interface_protocol;
                    let num_ep = (*alt).b_num_endpoints as usize;
                    let ep_base = (*alt).endpoint;
                    if ep_base.is_null() || num_ep < 2 {
                        continue;
                    }

                    let mut ep_in = None;
                    let mut ep_out = None;
                    for ei in 0..num_ep {
                        let ep = ep_base.add(ei);
                        if ((*ep).bm_attributes & 0x03) == 0x02 {
                            let addr = (*ep).b_endpoint_address;
                            if (addr & 0x80) != 0 {
                                ep_in = Some(addr);
                            } else {
                                ep_out = Some(addr);
                            }
                        }
                    }

                    if let (Some(in_ep), Some(out_ep)) = (ep_in, ep_out) {
                        if cls == QT_INTERFACE_CLASS && sub == QT_INTERFACE_SUBCLASS {
                            qt_in_cfg = Some(((*alt).b_interface_number, in_ep, out_ep));
                        } else if cls == USBMUX_CLASS
                            && sub == USBMUX_SUBCLASS
                            && proto == USBMUX_PROTOCOL
                        {
                            mux_in_cfg = Some(((*alt).b_interface_number, in_ep, out_ep));
                        }
                    }
                }
            }

            if let Some((qt_if, qt_in, qt_out)) = qt_in_cfg {
                return Some(QtConfigMatch {
                    config_value: cfg_val,
                    interface_number: qt_if,
                    ep_in: qt_in,
                    ep_out: qt_out,
                    usbmux_interface: mux_in_cfg.map(|m| m.0),
                    usbmux_in: mux_in_cfg.map(|m| m.1),
                    usbmux_out: mux_in_cfg.map(|m| m.2),
                });
            }

            if let Some((mux_if, mux_in, mux_out)) = mux_in_cfg {
                usbmux_fallback = Some(QtConfigMatch {
                    config_value: cfg_val,
                    interface_number: mux_if,
                    ep_in: mux_in.wrapping_add(1),
                    ep_out: mux_out.wrapping_add(1),
                    usbmux_interface: Some(mux_if),
                    usbmux_in: Some(mux_in),
                    usbmux_out: Some(mux_out),
                });
            }
        }

        if num_cfg >= 5 {
            usbmux_fallback
        } else {
            None
        }
    }

    struct RawEpTransport<'a> {
        api: &'a Libusb0Api,
        handle: *mut c_void,
        ep_in: c_int,
        ep_out: c_int,
    }

    impl<'a> UsbTransport for RawEpTransport<'a> {
        fn bulk_read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
            let rc = unsafe {
                (self.api.bulk_read)(
                    self.handle,
                    self.ep_in,
                    buf.as_mut_ptr().cast::<c_char>(),
                    buf.len() as c_int,
                    timeout.as_millis().min(c_int::MAX as u128) as c_int,
                )
            };
            if rc >= 0 {
                Ok(rc as usize)
            } else if rc == LIBUSB0_ETIMEDOUT {
                Ok(0)
            } else {
                Err(UsbIosError::Transport(format!(
                    "libusb0 usbmux bulk_read(ep=0x{:02X}) failed ({rc}): {}",
                    self.ep_in,
                    self.api.last_error()
                )))
            }
        }

        fn bulk_write(&mut self, data: &[u8], timeout: Duration) -> Result<()> {
            let rc = unsafe {
                (self.api.bulk_write)(
                    self.handle,
                    self.ep_out,
                    data.as_ptr().cast::<c_char>(),
                    data.len() as c_int,
                    timeout.as_millis().min(c_int::MAX as u128) as c_int,
                )
            };
            if rc < 0 {
                Err(UsbIosError::Transport(format!(
                    "libusb0 usbmux bulk_write(ep=0x{:02X}) failed ({rc}): {}",
                    self.ep_out,
                    self.api.last_error()
                )))
            } else {
                Ok(())
            }
        }
    }

    /// Live 64-bit `libusb0.dll` (`libusb-win32`) transport for Apple iOS QuickTime CMIO.
    pub struct Libusb0DynamicTransport {
        api: Libusb0Api,
        handle: *mut c_void,
        interface_num: c_int,
        ep_in: c_int,
        ep_out: c_int,
        usbmux_interface: Option<c_int>,
        usbmux_in: Option<c_int>,
        usbmux_out: Option<c_int>,
        info: IosUsbDeviceInfo,
    }

    unsafe impl Send for Libusb0DynamicTransport {}

    impl Drop for Libusb0DynamicTransport {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.api.release_interface)(self.handle, self.interface_num);
                let _ = (self.api.close)(self.handle);
            }
        }
    }

    impl Libusb0DynamicTransport {
        /// Enumerate all connected Apple iOS USB devices currently bound to `libusb0.sys`.
        pub fn enumerate_ios_devices(dll_path: Option<&str>) -> Result<Vec<Libusb0IosDevice>> {
            let api = Libusb0Api::load(dll_path)?;
            unsafe {
                (api.find_busses)();
                (api.find_devices)();
                let mut bus = (api.get_busses)();
                let mut results = Vec::new();
                let mut bus_idx = 0u8;

                while !bus.is_null() {
                    let mut dev = (*bus).devices;
                    while !dev.is_null() {
                        let vid = (*dev).descriptor.id_vendor;
                        let pid = (*dev).descriptor.id_product;
                        if is_apple_ios_vid_pid(vid, pid) {
                            let num_cfg = (*dev).descriptor.b_num_configurations;
                            let devnum = (*dev).devnum;
                            let i_serial = (*dev).descriptor.i_serial_number;
                            let qt_match = scan_qt_config(dev);

                            let mut serial = String::new();
                            let mut active_cfg = None;
                            let handle = (api.open)(dev);
                            if !handle.is_null() {
                                serial = api.read_serial(handle, i_serial);
                                active_cfg = api.get_active_config(handle);
                                (api.close)(handle);
                            }

                            results.push(Libusb0IosDevice {
                                info: IosUsbDeviceInfo {
                                    vendor_id: vid,
                                    product_id: pid,
                                    bus_number: bus_idx,
                                    device_address: devnum,
                                    serial_number: serial,
                                    has_qt_interface: qt_match.is_some(),
                                    qt_interface_number: qt_match.map(|m| m.interface_number),
                                    bulk_in_ep: qt_match.map(|m| m.ep_in),
                                    bulk_out_ep: qt_match.map(|m| m.ep_out),
                                },
                                num_configurations: num_cfg,
                                active_configuration: active_cfg,
                                qt_config_value: qt_match.map(|m| m.config_value),
                            });
                        }
                        dev = (*dev).next;
                    }
                    bus = (*bus).next;
                    bus_idx = bus_idx.wrapping_add(1);
                }
                Ok(results)
            }
        }

        /// Dump all configurations, interfaces, altsettings, and endpoints of the first Apple iOS device.
        pub fn dump_descriptors(dll_path: Option<&str>) -> Result<String> {
            let api = Libusb0Api::load(dll_path)?;
            let mut out = String::new();
            unsafe {
                (api.find_busses)();
                (api.find_devices)();
                let mut bus = (api.get_busses)();
                while !bus.is_null() {
                    let mut dev = (*bus).devices;
                    while !dev.is_null() {
                        let vid = (*dev).descriptor.id_vendor;
                        let pid = (*dev).descriptor.id_product;
                        if is_apple_ios_vid_pid(vid, pid) {
                            let num_cfg = (*dev).descriptor.b_num_configurations as usize;
                            out.push_str(&format!(
                                "Device VID=0x{vid:04X} PID=0x{pid:04X} bNumConfigurations={num_cfg}\n"
                            ));
                            let cfg_base = (*dev).config;
                            if !cfg_base.is_null() {
                                for ci in 0..num_cfg {
                                    let cfg = cfg_base.add(ci);
                                    let cfg_val = (*cfg).b_configuration_value;
                                    let num_if = (*cfg).b_num_interfaces as usize;
                                    out.push_str(&format!(
                                        "  Config #{ci} (bConfigurationValue={cfg_val}, interfaces={num_if}):\n"
                                    ));
                                    let if_base = (*cfg).interface;
                                    if !if_base.is_null() {
                                        for ii in 0..num_if {
                                            let iface = if_base.add(ii);
                                            let num_alt = (*iface).num_altsetting;
                                            let alt_base = (*iface).altsetting;
                                            if !alt_base.is_null() && num_alt > 0 {
                                                for ai in 0..num_alt as usize {
                                                    let alt = alt_base.add(ai);
                                                    let if_num = (*alt).b_interface_number;
                                                    let alt_num = (*alt).b_alternate_setting;
                                                    let cls = (*alt).b_interface_class;
                                                    let sub = (*alt).b_interface_sub_class;
                                                    let proto = (*alt).b_interface_protocol;
                                                    let num_ep = (*alt).b_num_endpoints as usize;
                                                    out.push_str(&format!(
                                                        "    IF {if_num} alt={alt_num} class=0x{cls:02X} sub=0x{sub:02X} proto=0x{proto:02X} eps={num_ep}:"
                                                    ));
                                                    let ep_base = (*alt).endpoint;
                                                    if !ep_base.is_null() {
                                                        for ei in 0..num_ep {
                                                            let ep = ep_base.add(ei);
                                                            let addr = (*ep).b_endpoint_address;
                                                            let attr = (*ep).bm_attributes;
                                                            let mps = (*ep).w_max_packet_size;
                                                            out.push_str(&format!(
                                                                " [ep=0x{addr:02X} attr=0x{attr:02X} mps={mps}]"
                                                            ));
                                                        }
                                                    }
                                                    out.push('\n');
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        dev = (*dev).next;
                    }
                    bus = (*bus).next;
                }
            }
            Ok(out)
        }

        /// Reset QuickTime hidden config (`0x40/0x52 wIndex=0` -> wait -> `wIndex=2`) so iOS
        /// restarts a fresh QuickTime CMIO USB listener even if a previous session sent `hpd0`.
        pub fn reset_quicktime_config(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
        ) -> Result<()> {
            let api = Libusb0Api::load(dll_path)?;
            unsafe {
                (api.find_busses)();
                (api.find_devices)();
                let mut bus = (api.get_busses)();
                while !bus.is_null() {
                    let mut dev = (*bus).devices;
                    while !dev.is_null() {
                        let vid = (*dev).descriptor.id_vendor;
                        let pid = (*dev).descriptor.id_product;
                        if is_apple_ios_vid_pid(vid, pid) {
                            let i_serial = (*dev).descriptor.i_serial_number;
                            let handle = (api.open)(dev);
                            if handle.is_null() {
                                dev = (*dev).next;
                                continue;
                            }
                            let serial = api.read_serial(handle, i_serial);
                            if let Some(want) = serial_filter {
                                if serial != want {
                                    (api.close)(handle);
                                    dev = (*dev).next;
                                    continue;
                                }
                            }
                            // Disable hidden QT config (wIndex=0), trigger USB bus reset so iOS
                            // clears any stale CMIO endpoint FIFO, wait for re-enumeration, then re-enable.
                            let _ = (api.control_msg)(
                                handle,
                                QT_ENABLE_REQ_TYPE as c_int,
                                QT_ENABLE_REQUEST as c_int,
                                0,
                                0,
                                std::ptr::null_mut(),
                                0,
                                QT_ENABLE_TIMEOUT_MS as c_int,
                            );
                            let _ = (api.reset)(handle);
                            (api.close)(handle);
                            std::thread::sleep(Duration::from_millis(1500));
                            return Self::activate_quicktime_config(dll_path, serial_filter);
                        }
                        dev = (*dev).next;
                    }
                    bus = (*bus).next;
                }
            }
            Err(UsbIosError::Transport("no Apple iOS device found to reset".into()))
        }

        /// Send the verified QuickTime hidden configuration activation sequence
        /// (`FUN_10031520` lines 38324–38332: `set_configuration(min(bNumCfg, 5))` +
        /// `control_msg(0x40, 0x52, 0, 2, NULL, 0, 1000)`).
        pub fn activate_quicktime_config(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
        ) -> Result<()> {
            let api = Libusb0Api::load(dll_path)?;
            unsafe {
                (api.find_busses)();
                (api.find_devices)();
                let mut bus = (api.get_busses)();

                while !bus.is_null() {
                    let mut dev = (*bus).devices;
                    while !dev.is_null() {
                        let vid = (*dev).descriptor.id_vendor;
                        let pid = (*dev).descriptor.id_product;
                        if is_apple_ios_vid_pid(vid, pid) {
                            let num_cfg = (*dev).descriptor.b_num_configurations;
                            let i_serial = (*dev).descriptor.i_serial_number;
                            let handle = (api.open)(dev);
                            if handle.is_null() {
                                dev = (*dev).next;
                                continue;
                            }
                            let serial = api.read_serial(handle, i_serial);
                            if let Some(want) = serial_filter {
                                if serial != want {
                                    (api.close)(handle);
                                    dev = (*dev).next;
                                    continue;
                                }
                            }

                            let desired = (num_cfg.min(5)).max(1) as c_int;
                            let _ = (api.set_configuration)(handle, desired);
                            let rc = (api.control_msg)(
                                handle,
                                QT_ENABLE_REQ_TYPE as c_int,
                                QT_ENABLE_REQUEST as c_int,
                                QT_ENABLE_VALUE as c_int,
                                QT_ENABLE_INDEX as c_int,
                                std::ptr::null_mut(),
                                0,
                                QT_ENABLE_TIMEOUT_MS as c_int,
                            );
                            (api.close)(handle);
                            if rc >= 0 {
                                return Ok(());
                            }
                            return Err(UsbIosError::Transport(format!(
                                "QuickTime control_msg 0x40/0x52 failed ({rc}): {}",
                                api.last_error()
                            )));
                        }
                        dev = (*dev).next;
                    }
                    bus = (*bus).next;
                }
            }
            Err(UsbIosError::Transport(
                "no Apple iOS USB device found on libusb0 bus".into(),
            ))
        }

        /// Open, configure, and claim the QuickTime CMIO interface on the first ready iOS device.
        /// If `auto_activate` is true and QuickTime config is not yet exposed, sends `0x40/0x52`
        /// and waits up to 5 seconds for re-enumeration.
        pub fn open_first_ready(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
            auto_activate: bool,
        ) -> Result<Self> {
            match Self::try_open_ready_once(dll_path, serial_filter) {
                Ok(t) => return Ok(t),
                Err(e) if !auto_activate => return Err(e),
                Err(_) => {}
            }

            Self::activate_quicktime_config(dll_path, serial_filter)?;
            for _ in 0..25 {
                std::thread::sleep(Duration::from_millis(200));
                if let Ok(t) = Self::try_open_ready_once(dll_path, serial_filter) {
                    return Ok(t);
                }
            }

            Self::try_open_ready_once(dll_path, serial_filter)
        }

        fn try_open_ready_once(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
        ) -> Result<Self> {
            let api = Libusb0Api::load(dll_path)?;
            unsafe {
                (api.find_busses)();
                (api.find_devices)();
                let mut bus = (api.get_busses)();
                let mut bus_idx = 0u8;

                while !bus.is_null() {
                    let mut dev = (*bus).devices;
                    while !dev.is_null() {
                        let vid = (*dev).descriptor.id_vendor;
                        let pid = (*dev).descriptor.id_product;
                        if is_apple_ios_vid_pid(vid, pid) {
                            let Some(qt) = scan_qt_config(dev) else {
                                dev = (*dev).next;
                                continue;
                            };
                            let devnum = (*dev).devnum;
                            let i_serial = (*dev).descriptor.i_serial_number;
                            let handle = (api.open)(dev);
                            if handle.is_null() {
                                dev = (*dev).next;
                                continue;
                            }
                            let serial = api.read_serial(handle, i_serial);
                            if let Some(want) = serial_filter {
                                if serial != want {
                                    (api.close)(handle);
                                    dev = (*dev).next;
                                    continue;
                                }
                            }

                            let active = api.get_active_config(handle);
                            if active != Some(qt.config_value) {
                                let rc = (api.set_configuration)(handle, qt.config_value as c_int);
                                if rc < 0 {
                                    let err = api.last_error();
                                    (api.close)(handle);
                                    return Err(UsbIosError::Transport(format!(
                                        "usb_set_configuration({}) failed ({rc}): {err}",
                                        qt.config_value
                                    )));
                                }
                                std::thread::sleep(Duration::from_millis(300));
                            }

                            let claim_rc =
                                (api.claim_interface)(handle, qt.interface_number as c_int);
                            if claim_rc < 0 {
                                let err = api.last_error();
                                (api.close)(handle);
                                return Err(UsbIosError::Transport(format!(
                                    "usb_claim_interface({}) failed ({claim_rc}): {err}",
                                    qt.interface_number
                                )));
                            }

                            let _ = (api.clear_halt)(handle, qt.ep_in as u32);
                            let _ = (api.clear_halt)(handle, qt.ep_out as u32);

                            let info = IosUsbDeviceInfo {
                                vendor_id: vid,
                                product_id: pid,
                                bus_number: bus_idx,
                                device_address: devnum,
                                serial_number: serial,
                                has_qt_interface: true,
                                qt_interface_number: Some(qt.interface_number),
                                bulk_in_ep: Some(qt.ep_in),
                                bulk_out_ep: Some(qt.ep_out),
                            };

                            return Ok(Self {
                                api,
                                handle,
                                interface_num: qt.interface_number as c_int,
                                ep_in: qt.ep_in as c_int,
                                ep_out: qt.ep_out as c_int,
                                usbmux_interface: qt.usbmux_interface.map(|v| v as c_int),
                                usbmux_in: qt.usbmux_in.map(|v| v as c_int),
                                usbmux_out: qt.usbmux_out.map(|v| v as c_int),
                                info,
                            });
                        }
                        dev = (*dev).next;
                    }
                    bus = (*bus).next;
                    bus_idx = bus_idx.wrapping_add(1);
                }
            }

            Err(UsbIosError::Transport(
                "no iOS device with QuickTime CMIO configuration ready on libusb0".into(),
            ))
        }

        /// Perform a full `usbmux` v2 + `lockdownd StartSession` + TLS mutual-auth
        /// handshake on Interface 1 (`0xFF/0xFE/0x02`) using the pair record in
        /// `C:\ProgramData\Apple\Lockdown`, then re-claim Interface 2 and clear halt on
        /// the QuickTime CMIO endpoints (`FUN_10034c10`).
        pub fn unlock_cmio_via_lockdown(
            &mut self,
        ) -> Result<crate::usbmux_lockdown::LockdownSessionInfo> {
            use crate::usbmux_lockdown::{LockdownPairRecord, UsbMuxClient, LOCKDOWN_PORT};

            let (mux_if, mux_in, mux_out) = match (
                self.usbmux_interface,
                self.usbmux_in,
                self.usbmux_out,
            ) {
                (Some(i), Some(ep_i), Some(ep_o)) => (i, ep_i, ep_o),
                _ => {
                    return Err(UsbIosError::Transport(
                        "usbmux interface (0xFF/0xFE/0x02) not found in active configuration"
                            .into(),
                    ));
                }
            };

            let pairs = LockdownPairRecord::load_all_for_udid(&self.info.serial_number)?;

            unsafe {
                let _ = (self.api.release_interface)(self.handle, self.interface_num);
                let rc_claim_mux = (self.api.claim_interface)(self.handle, mux_if);
                if rc_claim_mux < 0 {
                    return Err(UsbIosError::Transport(format!(
                        "claim usbmux interface {mux_if} failed ({rc_claim_mux}): {}",
                        self.api.last_error()
                    )));
                }
                let _ = (self.api.clear_halt)(self.handle, mux_in as u32);
                let _ = (self.api.clear_halt)(self.handle, mux_out as u32);
            }

            let mut last_err: Option<UsbIosError> = None;
            let mut authed: Option<crate::usbmux_lockdown::LockdownSessionInfo> = None;
            for pair in &pairs {
                let raw = RawEpTransport {
                    api: &self.api,
                    handle: self.handle,
                    ep_in: mux_in,
                    ep_out: mux_out,
                };
                let mut mux = UsbMuxClient::new(raw);
                if let Err(e) = mux.handshake_version() {
                    last_err = Some(e);
                    continue;
                }
                if let Err(e) = mux.tcp_connect(LOCKDOWN_PORT) {
                    last_err = Some(e);
                    continue;
                }
                match mux.lockdown_authenticate(pair) {
                    Ok(info) => {
                        authed = Some(info);
                        break;
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
            let info = match authed {
                Some(i) => i,
                None => {
                    return Err(last_err.unwrap_or_else(|| {
                        UsbIosError::Transport("lockdownd authentication failed".into())
                    }));
                }
            };

            // Match libwxaus.dll (FUN_10031520 + FUN_10034c10): keep ONLY Interface 1 claimed,
            // then clear halt on 0x86 & 0x05 and transfer directly like FUN_10034850.
            unsafe {
                let _ = (self.api.clear_halt)(self.handle, self.ep_in as u32);
                let _ = (self.api.clear_halt)(self.handle, self.ep_out as u32);
                self.interface_num = mux_if;
            }
            Ok(info)
        }

        /// Force USB configuration switch (`3` -> `5`) to kick iOS's QuickTime gadget driver.
        pub fn cycle_usb_config(&self) -> Result<()> {
            unsafe {
                let _ = (self.api.release_interface)(self.handle, self.interface_num);
                let rc3 = (self.api.set_configuration)(self.handle, 3);
                std::thread::sleep(Duration::from_millis(400));
                let rc5 = (self.api.set_configuration)(self.handle, 5);
                std::thread::sleep(Duration::from_millis(400));
                let rc_ctrl = (self.api.control_msg)(
                    self.handle,
                    QT_ENABLE_REQ_TYPE as c_int,
                    QT_ENABLE_REQUEST as c_int,
                    QT_ENABLE_VALUE as c_int,
                    QT_ENABLE_INDEX as c_int,
                    std::ptr::null_mut(),
                    0,
                    QT_ENABLE_TIMEOUT_MS as c_int,
                );
                std::thread::sleep(Duration::from_millis(400));
                let _ = (self.api.claim_interface)(self.handle, self.interface_num);
                let _ = (self.api.clear_halt)(self.handle, self.ep_in as u32);
                let _ = (self.api.clear_halt)(self.handle, self.ep_out as u32);
                if rc5 < 0 {
                    return Err(UsbIosError::Transport(format!(
                        "cycle_usb_config rc3={rc3} rc5={rc5} rc_ctrl={rc_ctrl}: {}",
                        self.api.last_error()
                    )));
                }
            }
            Ok(())
        }

        pub fn device_info(&self) -> &IosUsbDeviceInfo {
            &self.info
        }

        /// Re-send `0x40/0x52 (0, 2)` on the open handle (used after `lockdownd` auth).
        pub fn send_qt_enable_on_open(&self) -> Result<()> {
            let rc = unsafe {
                (self.api.control_msg)(
                    self.handle,
                    QT_ENABLE_REQ_TYPE as c_int,
                    QT_ENABLE_REQUEST as c_int,
                    QT_ENABLE_VALUE as c_int,
                    QT_ENABLE_INDEX as c_int,
                    std::ptr::null_mut(),
                    0,
                    QT_ENABLE_TIMEOUT_MS as c_int,
                )
            };
            if rc >= 0 {
                Ok(())
            } else {
                Err(UsbIosError::Transport(format!(
                    "post-lockdown 0x40/0x52 failed ({rc}): {}",
                    self.api.last_error()
                )))
            }
        }

        /// Explicitly claim the QuickTime interface (`0xFF/0x2A`) after `lockdownd` auth.
        pub fn claim_qt_interface_after_lockdown(&mut self) -> Result<()> {
            let qt_if = self.info.qt_interface_number.unwrap_or(2) as c_int;
            unsafe {
                let rc = (self.api.claim_interface)(self.handle, qt_if);
                if rc < 0 {
                    return Err(UsbIosError::Transport(format!(
                        "claim_interface({qt_if}) failed ({rc}): {}",
                        self.api.last_error()
                    )));
                }
                let _ = (self.api.clear_halt)(self.handle, self.ep_in as u32);
                let _ = (self.api.clear_halt)(self.handle, self.ep_out as u32);
            }
            Ok(())
        }
    }

    impl UsbTransport for Libusb0DynamicTransport {
        fn bulk_read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
            let rc = unsafe {
                (self.api.bulk_read)(
                    self.handle,
                    self.ep_in,
                    buf.as_mut_ptr().cast::<c_char>(),
                    buf.len() as c_int,
                    timeout.as_millis().min(c_int::MAX as u128) as c_int,
                )
            };
            if rc >= 0 {
                Ok(rc as usize)
            } else if rc == LIBUSB0_ETIMEDOUT {
                Ok(0)
            } else {
                Err(UsbIosError::Transport(format!(
                    "libusb0 bulk_read(ep=0x{:02X}) failed ({rc}): {}",
                    self.ep_in,
                    self.api.last_error()
                )))
            }
        }

        fn bulk_write(&mut self, data: &[u8], timeout: Duration) -> Result<()> {
            let mut sent = 0usize;
            let timeout_ms = timeout.as_millis().min(c_int::MAX as u128) as c_int;
            while sent < data.len() {
                let rc = unsafe {
                    (self.api.bulk_write)(
                        self.handle,
                        self.ep_out,
                        data[sent..].as_ptr().cast::<c_char>(),
                        (data.len() - sent) as c_int,
                        timeout_ms,
                    )
                };
                if rc < 0 {
                    return Err(UsbIosError::Transport(format!(
                        "libusb0 bulk_write(ep=0x{:02X}) failed ({rc}): {}",
                        self.ep_out,
                        self.api.last_error()
                    )));
                }
                if rc == 0 {
                    return Err(UsbIosError::Transport(
                        "libusb0 bulk_write transferred 0 bytes".into(),
                    ));
                }
                sent += rc as usize;
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win_libusb0::Libusb0DynamicTransport;

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn libusb0_packed_struct_offsets_match_lusb0_usb_h_x64() {
        // Verified directly against lusb0_usb.h (#include <pshpack1.h>) & FUN_10034930:
        // On 64-bit Windows: ptr = 8 bytes, unsigned long = 4 bytes, LIBUSB_PATH_MAX = 512.
        assert_eq!(size_of::<UsbDeviceDescriptor>(), 18);
        assert_eq!(offset_of!(UsbBus, dirname), 16);
        assert_eq!(offset_of!(UsbBus, devices), 16 + 512);
        assert_eq!(offset_of!(UsbBus, location), 16 + 512 + 8);
        assert_eq!(offset_of!(UsbBus, root_dev), 16 + 512 + 8 + 4);

        assert_eq!(offset_of!(UsbDevice, filename), 16);
        assert_eq!(offset_of!(UsbDevice, bus), 16 + 512);
        assert_eq!(offset_of!(UsbDevice, descriptor), 16 + 512 + 8);
        assert_eq!(offset_of!(UsbDevice, config), 16 + 512 + 8 + 18);
    }
}
