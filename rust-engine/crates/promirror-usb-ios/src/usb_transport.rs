//! 64-bit Windows USB transport for Apple iOS QuickTime CMIO devices.
//!
//! Dynamically loads 64-bit `libusb-1.0.dll` at runtime (zero C build-time dependency),
//! discovers Apple iOS devices (`VID = 0x05AC`, `PID = 0x1290..=0x12AF`), sends the
//! verified hidden QuickTime configuration activation control transfer
//! (`bmRequestType=0x40, bRequest=0x52, wValue=0, wIndex=2`, `FUN_10034e10`),
//! locates the QuickTime CMIO interface (`bInterfaceClass=0xFF, bInterfaceSubClass=0x2A`),
//! and implements [`UsbTransport`] over its Bulk IN / Bulk OUT endpoints.

use std::ffi::c_void;
use std::time::Duration;

use crate::session::UsbTransport;
use crate::{Result, UsbIosError};

/// Apple Inc. USB Vendor ID.
pub const APPLE_VID: u16 = 0x05AC;
/// Verified iOS USB Product ID inclusive range (`FUN_10031520` line 38022).
pub const IOS_PID_MIN: u16 = 0x1290;
pub const IOS_PID_MAX: u16 = 0x12AF;

/// QuickTime CoreMedia USB interface class & subclass.
pub const QT_INTERFACE_CLASS: u8 = 0xFF;
pub const QT_INTERFACE_SUBCLASS: u8 = 0x2A;

/// Hidden QuickTime USB configuration activation control transfer parameters (`FUN_10034e10`).
pub const QT_ENABLE_REQ_TYPE: u8 = 0x40;
pub const QT_ENABLE_REQUEST: u8 = 0x52;
pub const QT_ENABLE_VALUE: u16 = 0x0000;
pub const QT_ENABLE_INDEX: u16 = 0x0002;
pub const QT_ENABLE_TIMEOUT_MS: u32 = 1000;

/// Metadata for a discovered Apple iOS USB device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosUsbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub bus_number: u8,
    pub device_address: u8,
    pub serial_number: String,
    pub has_qt_interface: bool,
    pub qt_interface_number: Option<u8>,
    pub bulk_in_ep: Option<u8>,
    pub bulk_out_ep: Option<u8>,
}

/// Check if `(vid, pid)` belongs to an Apple iOS device (`FUN_10031520`).
pub const fn is_apple_ios_vid_pid(vid: u16, pid: u16) -> bool {
    vid == APPLE_VID && pid >= IOS_PID_MIN && pid <= IOS_PID_MAX
}

// -----------------------------------------------------------------------------
// libusb-1.0 ABI C structs & dynamic loader (Windows x64)
// -----------------------------------------------------------------------------

#[repr(C)]
struct LibusbDeviceDescriptor {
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

#[repr(C)]
struct LibusbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *const u8,
    extra_length: i32,
}

#[repr(C)]
struct LibusbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const LibusbEndpointDescriptor,
    extra: *const u8,
    extra_length: i32,
}

#[repr(C)]
struct LibusbInterface {
    altsetting: *const LibusbInterfaceDescriptor,
    num_altsetting: i32,
}

#[repr(C)]
struct LibusbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const LibusbInterface,
    extra: *const u8,
    extra_length: i32,
}

const LIBUSB_ERROR_TIMEOUT: i32 = -7;

#[cfg(windows)]
mod win_libusb {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type FnInit = unsafe extern "C" fn(*mut *mut c_void) -> i32;
    type FnExit = unsafe extern "C" fn(*mut c_void);
    type FnGetDeviceList = unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_void) -> isize;
    type FnFreeDeviceList = unsafe extern "C" fn(*mut *mut c_void, i32);
    type FnGetDeviceDescriptor =
        unsafe extern "C" fn(*mut c_void, *mut LibusbDeviceDescriptor) -> i32;
    type FnGetActiveConfigDescriptor =
        unsafe extern "C" fn(*mut c_void, *mut *mut LibusbConfigDescriptor) -> i32;
    type FnFreeConfigDescriptor = unsafe extern "C" fn(*mut LibusbConfigDescriptor);
    type FnGetBusNumber = unsafe extern "C" fn(*mut c_void) -> u8;
    type FnGetDeviceAddress = unsafe extern "C" fn(*mut c_void) -> u8;
    type FnOpen = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
    type FnClose = unsafe extern "C" fn(*mut c_void);
    type FnGetStringDescriptorAscii =
        unsafe extern "C" fn(*mut c_void, u8, *mut u8, i32) -> i32;
    type FnClaimInterface = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type FnReleaseInterface = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type FnClearHalt = unsafe extern "C" fn(*mut c_void, u8) -> i32;
    type FnControlTransfer =
        unsafe extern "C" fn(*mut c_void, u8, u8, u16, u16, *mut u8, u16, u32) -> i32;
    type FnBulkTransfer =
        unsafe extern "C" fn(*mut c_void, u8, *mut u8, i32, *mut i32, u32) -> i32;

    struct LibusbApi {
        module: HMODULE,
        init: FnInit,
        exit: FnExit,
        get_device_list: FnGetDeviceList,
        free_device_list: FnFreeDeviceList,
        get_device_descriptor: FnGetDeviceDescriptor,
        get_active_config_descriptor: FnGetActiveConfigDescriptor,
        free_config_descriptor: FnFreeConfigDescriptor,
        get_bus_number: FnGetBusNumber,
        get_device_address: FnGetDeviceAddress,
        open: FnOpen,
        close: FnClose,
        get_string_descriptor_ascii: FnGetStringDescriptorAscii,
        claim_interface: FnClaimInterface,
        release_interface: FnReleaseInterface,
        clear_halt: FnClearHalt,
        control_transfer: FnControlTransfer,
        bulk_transfer: FnBulkTransfer,
    }

    impl Drop for LibusbApi {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }

    unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T> {
        let ptr = GetProcAddress(module, PCSTR(name.as_ptr())).ok_or_else(|| {
            let sym = String::from_utf8_lossy(&name[..name.len().saturating_sub(1)]);
            UsbIosError::Transport(format!("libusb-1.0.dll missing symbol '{sym}'"))
        })?;
        Ok(std::mem::transmute_copy(&ptr))
    }

    impl LibusbApi {
        fn load(dll_path: Option<&str>) -> Result<Self> {
            let candidates: Vec<String> = match dll_path {
                Some(p) => vec![p.to_string()],
                None => vec!["libusb-1.0.dll".to_string()],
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
                    "failed to load 64-bit libusb-1.0.dll (place x64 libusb-1.0.dll next to executable)"
                        .into(),
                )
            })?;

            unsafe {
                Ok(Self {
                    module,
                    init: load_sym(module, b"libusb_init\0")?,
                    exit: load_sym(module, b"libusb_exit\0")?,
                    get_device_list: load_sym(module, b"libusb_get_device_list\0")?,
                    free_device_list: load_sym(module, b"libusb_free_device_list\0")?,
                    get_device_descriptor: load_sym(module, b"libusb_get_device_descriptor\0")?,
                    get_active_config_descriptor: load_sym(
                        module,
                        b"libusb_get_active_config_descriptor\0",
                    )?,
                    free_config_descriptor: load_sym(module, b"libusb_free_config_descriptor\0")?,
                    get_bus_number: load_sym(module, b"libusb_get_bus_number\0")?,
                    get_device_address: load_sym(module, b"libusb_get_device_address\0")?,
                    open: load_sym(module, b"libusb_open\0")?,
                    close: load_sym(module, b"libusb_close\0")?,
                    get_string_descriptor_ascii: load_sym(
                        module,
                        b"libusb_get_string_descriptor_ascii\0",
                    )?,
                    claim_interface: load_sym(module, b"libusb_claim_interface\0")?,
                    release_interface: load_sym(module, b"libusb_release_interface\0")?,
                    clear_halt: load_sym(module, b"libusb_clear_halt\0")?,
                    control_transfer: load_sym(module, b"libusb_control_transfer\0")?,
                    bulk_transfer: load_sym(module, b"libusb_bulk_transfer\0")?,
                })
            }
        }
    }

    unsafe fn find_qt_endpoints(
        api: &LibusbApi,
        dev: *mut c_void,
    ) -> Option<(u8, u8, u8)> {
        let mut cfg_ptr: *mut LibusbConfigDescriptor = std::ptr::null_mut();
        if (api.get_active_config_descriptor)(dev, &mut cfg_ptr) != 0 || cfg_ptr.is_null() {
            return None;
        }
        let cfg = &*cfg_ptr;
        let mut found = None;
        let ifaces = std::slice::from_raw_parts(cfg.interface, cfg.b_num_interfaces as usize);
        'outer: for iface in ifaces {
            if iface.altsetting.is_null() || iface.num_altsetting <= 0 {
                continue;
            }
            let alts = std::slice::from_raw_parts(iface.altsetting, iface.num_altsetting as usize);
            for alt in alts {
                if alt.b_interface_class == QT_INTERFACE_CLASS
                    && alt.b_interface_sub_class == QT_INTERFACE_SUBCLASS
                    && alt.b_num_endpoints >= 2
                    && !alt.endpoint.is_null()
                {
                    let eps =
                        std::slice::from_raw_parts(alt.endpoint, alt.b_num_endpoints as usize);
                    let mut ep_in = None;
                    let mut ep_out = None;
                    for ep in eps {
                        // Bulk transfer type = bits 0..2 == 2
                        if (ep.bm_attributes & 0x03) == 0x02 {
                            if (ep.b_endpoint_address & 0x80) != 0 {
                                ep_in = Some(ep.b_endpoint_address);
                            } else {
                                ep_out = Some(ep.b_endpoint_address);
                            }
                        }
                    }
                    if let (Some(in_ep), Some(out_ep)) = (ep_in, ep_out) {
                        found = Some((alt.b_interface_number, in_ep, out_ep));
                        break 'outer;
                    }
                }
            }
        }
        (api.free_config_descriptor)(cfg_ptr);
        found
    }

    /// Live 64-bit `libusb-1.0` transport bound to a claimed iOS QuickTime CMIO interface.
    pub struct LibusbDynamicTransport {
        api: LibusbApi,
        ctx: *mut c_void,
        handle: *mut c_void,
        interface_num: i32,
        ep_in: u8,
        ep_out: u8,
        info: IosUsbDeviceInfo,
    }

    unsafe impl Send for LibusbDynamicTransport {}

    impl Drop for LibusbDynamicTransport {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.api.release_interface)(self.handle, self.interface_num);
                (self.api.close)(self.handle);
                (self.api.exit)(self.ctx);
            }
        }
    }

    impl LibusbDynamicTransport {
        /// Enumerate all connected Apple iOS USB devices (`VID=0x05AC, PID=0x1290..=0x12AF`).
        pub fn enumerate_ios_devices(dll_path: Option<&str>) -> Result<Vec<IosUsbDeviceInfo>> {
            let api = LibusbApi::load(dll_path)?;
            let mut ctx: *mut c_void = std::ptr::null_mut();
            let rc = unsafe { (api.init)(&mut ctx) };
            if rc != 0 || ctx.is_null() {
                return Err(UsbIosError::Transport(format!("libusb_init failed: {rc}")));
            }

            let mut list: *mut *mut c_void = std::ptr::null_mut();
            let count = unsafe { (api.get_device_list)(ctx, &mut list) };
            let mut devices = Vec::new();
            if count > 0 && !list.is_null() {
                for i in 0..count as usize {
                    let dev = unsafe { *list.add(i) };
                    let mut desc = std::mem::MaybeUninit::<LibusbDeviceDescriptor>::zeroed();
                    if unsafe { (api.get_device_descriptor)(dev, desc.as_mut_ptr()) } != 0 {
                        continue;
                    }
                    let desc = unsafe { desc.assume_init() };
                    if !is_apple_ios_vid_pid(desc.id_vendor, desc.id_product) {
                        continue;
                    }
                    let qt = unsafe { find_qt_endpoints(&api, dev) };
                    let mut serial = String::new();
                    let mut handle: *mut c_void = std::ptr::null_mut();
                    if unsafe { (api.open)(dev, &mut handle) } == 0 && !handle.is_null() {
                        if desc.i_serial_number != 0 {
                            let mut sbuf = [0u8; 128];
                            let n = unsafe {
                                (api.get_string_descriptor_ascii)(
                                    handle,
                                    desc.i_serial_number,
                                    sbuf.as_mut_ptr(),
                                    sbuf.len() as i32,
                                )
                            };
                            if n > 0 {
                                serial = String::from_utf8_lossy(&sbuf[..n as usize]).into_owned();
                            }
                        }
                        unsafe { (api.close)(handle) };
                    }

                    devices.push(IosUsbDeviceInfo {
                        vendor_id: desc.id_vendor,
                        product_id: desc.id_product,
                        bus_number: unsafe { (api.get_bus_number)(dev) },
                        device_address: unsafe { (api.get_device_address)(dev) },
                        serial_number: serial,
                        has_qt_interface: qt.is_some(),
                        qt_interface_number: qt.map(|v| v.0),
                        bulk_in_ep: qt.map(|v| v.1),
                        bulk_out_ep: qt.map(|v| v.2),
                    });
                }
                unsafe { (api.free_device_list)(list, 1) };
            }
            unsafe { (api.exit)(ctx) };
            Ok(devices)
        }

        /// Send the hidden QuickTime USB activation control transfer (`0x40/0x52, wValue=0, wIndex=2`)
        /// to the first matching iOS device so iOS re-enumerates with SubClass `0x2A` enabled.
        pub fn activate_quicktime_config(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
        ) -> Result<()> {
            let api = LibusbApi::load(dll_path)?;
            let mut ctx: *mut c_void = std::ptr::null_mut();
            let rc = unsafe { (api.init)(&mut ctx) };
            if rc != 0 || ctx.is_null() {
                return Err(UsbIosError::Transport(format!("libusb_init failed: {rc}")));
            }
            let mut list: *mut *mut c_void = std::ptr::null_mut();
            let count = unsafe { (api.get_device_list)(ctx, &mut list) };
            let mut activated = false;

            if count > 0 && !list.is_null() {
                for i in 0..count as usize {
                    let dev = unsafe { *list.add(i) };
                    let mut desc = std::mem::MaybeUninit::<LibusbDeviceDescriptor>::zeroed();
                    if unsafe { (api.get_device_descriptor)(dev, desc.as_mut_ptr()) } != 0 {
                        continue;
                    }
                    let desc = unsafe { desc.assume_init() };
                    if !is_apple_ios_vid_pid(desc.id_vendor, desc.id_product) {
                        continue;
                    }
                    let mut handle: *mut c_void = std::ptr::null_mut();
                    if unsafe { (api.open)(dev, &mut handle) } != 0 || handle.is_null() {
                        continue;
                    }

                    let mut matches = true;
                    if let Some(want) = serial_filter {
                        let mut sbuf = [0u8; 128];
                        let n = unsafe {
                            (api.get_string_descriptor_ascii)(
                                handle,
                                desc.i_serial_number,
                                sbuf.as_mut_ptr(),
                                sbuf.len() as i32,
                            )
                        };
                        let serial = if n > 0 {
                            String::from_utf8_lossy(&sbuf[..n as usize]).into_owned()
                        } else {
                            String::new()
                        };
                        matches = serial == want;
                    }

                    if matches {
                        let xfer = unsafe {
                            (api.control_transfer)(
                                handle,
                                QT_ENABLE_REQ_TYPE,
                                QT_ENABLE_REQUEST,
                                QT_ENABLE_VALUE,
                                QT_ENABLE_INDEX,
                                std::ptr::null_mut(),
                                0,
                                QT_ENABLE_TIMEOUT_MS,
                            )
                        };
                        unsafe { (api.close)(handle) };
                        if xfer >= 0 {
                            activated = true;
                            break;
                        }
                    } else {
                        unsafe { (api.close)(handle) };
                    }
                }
                unsafe { (api.free_device_list)(list, 1) };
            }
            unsafe { (api.exit)(ctx) };

            if activated {
                Ok(())
            } else {
                Err(UsbIosError::Transport(
                    "no accessible Apple iOS USB device accepted QuickTime activation control transfer"
                        .into(),
                ))
            }
        }

        /// Open and claim the QuickTime CMIO interface (`0xFF/0x2A`) on the first ready iOS device.
        pub fn open_first_ready(
            dll_path: Option<&str>,
            serial_filter: Option<&str>,
        ) -> Result<Self> {
            let api = LibusbApi::load(dll_path)?;
            let mut ctx: *mut c_void = std::ptr::null_mut();
            let rc = unsafe { (api.init)(&mut ctx) };
            if rc != 0 || ctx.is_null() {
                return Err(UsbIosError::Transport(format!("libusb_init failed: {rc}")));
            }
            let mut list: *mut *mut c_void = std::ptr::null_mut();
            let count = unsafe { (api.get_device_list)(ctx, &mut list) };
            if count <= 0 || list.is_null() {
                unsafe { (api.exit)(ctx) };
                return Err(UsbIosError::Transport("no USB devices found".into()));
            }

            let mut result = Err(UsbIosError::Transport(
                "no iOS device with QuickTime CMIO interface (SubClass 0x2A) found".into(),
            ));

            for i in 0..count as usize {
                let dev = unsafe { *list.add(i) };
                let mut desc = std::mem::MaybeUninit::<LibusbDeviceDescriptor>::zeroed();
                if unsafe { (api.get_device_descriptor)(dev, desc.as_mut_ptr()) } != 0 {
                    continue;
                }
                let desc = unsafe { desc.assume_init() };
                if !is_apple_ios_vid_pid(desc.id_vendor, desc.id_product) {
                    continue;
                }
                let Some((iface_num, ep_in, ep_out)) = (unsafe { find_qt_endpoints(&api, dev) })
                else {
                    continue;
                };

                let mut handle: *mut c_void = std::ptr::null_mut();
                if unsafe { (api.open)(dev, &mut handle) } != 0 || handle.is_null() {
                    continue;
                }

                let mut serial = String::new();
                if desc.i_serial_number != 0 {
                    let mut sbuf = [0u8; 128];
                    let n = unsafe {
                        (api.get_string_descriptor_ascii)(
                            handle,
                            desc.i_serial_number,
                            sbuf.as_mut_ptr(),
                            sbuf.len() as i32,
                        )
                    };
                    if n > 0 {
                        serial = String::from_utf8_lossy(&sbuf[..n as usize]).into_owned();
                    }
                }
                if let Some(want) = serial_filter {
                    if serial != want {
                        unsafe { (api.close)(handle) };
                        continue;
                    }
                }

                let claim_rc = unsafe { (api.claim_interface)(handle, iface_num as i32) };
                if claim_rc != 0 {
                    unsafe { (api.close)(handle) };
                    result = Err(UsbIosError::Transport(format!(
                        "libusb_claim_interface({iface_num}) failed: {claim_rc}"
                    )));
                    continue;
                }

                unsafe {
                    let _ = (api.clear_halt)(handle, ep_in);
                    let _ = (api.clear_halt)(handle, ep_out);
                }

                let info = IosUsbDeviceInfo {
                    vendor_id: desc.id_vendor,
                    product_id: desc.id_product,
                    bus_number: unsafe { (api.get_bus_number)(dev) },
                    device_address: unsafe { (api.get_device_address)(dev) },
                    serial_number: serial,
                    has_qt_interface: true,
                    qt_interface_number: Some(iface_num),
                    bulk_in_ep: Some(ep_in),
                    bulk_out_ep: Some(ep_out),
                };

                unsafe { (api.free_device_list)(list, 1) };
                return Ok(Self {
                    api,
                    ctx,
                    handle,
                    interface_num: iface_num as i32,
                    ep_in,
                    ep_out,
                    info,
                });
            }

            unsafe {
                (api.free_device_list)(list, 1);
                (api.exit)(ctx);
            }
            result
        }

        pub fn device_info(&self) -> &IosUsbDeviceInfo {
            &self.info
        }
    }

    impl UsbTransport for LibusbDynamicTransport {
        fn bulk_read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
            let mut transferred = 0i32;
            let rc = unsafe {
                (self.api.bulk_transfer)(
                    self.handle,
                    self.ep_in,
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    &mut transferred,
                    timeout.as_millis().min(u32::MAX as u128) as u32,
                )
            };
            if rc == 0 || rc == LIBUSB_ERROR_TIMEOUT {
                Ok(transferred.max(0) as usize)
            } else {
                Err(UsbIosError::Transport(format!(
                    "libusb bulk IN failed (ep=0x{:02X}): {rc}",
                    self.ep_in
                )))
            }
        }

        fn bulk_write(&mut self, data: &[u8], timeout: Duration) -> Result<()> {
            let mut sent = 0usize;
            while sent < data.len() {
                let mut transferred = 0i32;
                let rc = unsafe {
                    (self.api.bulk_transfer)(
                        self.handle,
                        self.ep_out,
                        data[sent..].as_ptr() as *mut u8,
                        (data.len() - sent) as i32,
                        &mut transferred,
                        timeout.as_millis().min(u32::MAX as u128) as u32,
                    )
                };
                if rc != 0 {
                    return Err(UsbIosError::Transport(format!(
                        "libusb bulk OUT failed (ep=0x{:02X}): {rc}",
                        self.ep_out
                    )));
                }
                if transferred <= 0 {
                    return Err(UsbIosError::Transport(
                        "libusb bulk OUT transferred 0 bytes".into(),
                    ));
                }
                sent += transferred as usize;
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win_libusb::LibusbDynamicTransport;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_ios_vid_pid_filter_matches_fun_10031520() {
        assert!(is_apple_ios_vid_pid(0x05AC, 0x12A8)); // iPhone
        assert!(is_apple_ios_vid_pid(0x05AC, 0x1290));
        assert!(is_apple_ios_vid_pid(0x05AC, 0x12AF));
        assert!(!is_apple_ios_vid_pid(0x05AC, 0x128F));
        assert!(!is_apple_ios_vid_pid(0x05AC, 0x12B0));
        assert!(!is_apple_ios_vid_pid(0x1234, 0x12A8));
    }
}
