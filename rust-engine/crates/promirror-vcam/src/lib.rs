pub mod activate;
pub mod frame_gen;
pub mod guids;
pub mod source;
pub mod stream;

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::core::{implement, Error, HRESULT, IUnknown, Interface, PCWSTR, Result, GUID};
use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, HMODULE, S_FALSE,
    S_OK,
};
use windows::Win32::Media::MediaFoundation::{
    IMFVirtualCamera, MFCreateVirtualCamera, MFVirtualCameraAccess_CurrentUser,
    MFVirtualCameraLifetime_Session, MFVirtualCameraType_SoftwareCameraSource,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

use crate::activate::ProMirrorActivate;
use crate::guids::{
    clsid_to_slot, CLSID_PROMIRROR_VCAM_STRS, VCAM_FRIENDLY_NAMES, VCAM_SLOT_COUNT,
};

static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
static DLL_HINST: AtomicIsize = AtomicIsize::new(0);

/// Lightweight diagnostic trace written to `C:\ProgramData\ProMirror\vcam_debug.log`
/// (writable by Windows FrameServer LOCAL SERVICE) to inspect live COM lifecycle calls.
pub(crate) fn vcam_log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(r"C:\ProgramData\ProMirror\vcam_debug.log")
    {
        let _ = writeln!(f, "[pid={}] {}", std::process::id(), msg);
    }
}

#[implement(IClassFactory)]
struct ProMirrorClassFactory {
    slot: usize,
}

impl IClassFactory_Impl for ProMirrorClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
        }
        if punkouter.is_some() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        unsafe {
            let activate = ProMirrorActivate::create_for_slot(self.slot)?;
            activate.query(riid, ppvobject).ok()
        }
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::AcqRel);
        } else {
            SERVER_LOCKS.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        DLL_HINST.store(hinst.0 as isize, Ordering::Release);
        let _ = DisableThreadLibraryCalls(hinst);
    }
    BOOL(1)
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let Some(slot) = clsid_to_slot(&*rclsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = ProMirrorClassFactory { slot }.into();
    factory.query(riid, ppv)
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if SERVER_LOCKS.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

unsafe fn reg_set_sz(hkey: HKEY, name: Option<&str>, val: &str) -> bool {
    let val_w = to_wide(val);
    let bytes = std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2);
    let name_w = name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or(PCWSTR::null());
    RegSetValueExW(hkey, name_ptr, 0, REG_SZ, Some(bytes)).is_ok()
}

/// Registers all 4 ProMirror Virtual Camera COM CLSIDs (`ProMirror Video` .. `ProMirror Video 4`)
/// so `regsvr32 /s promirror_vcam.dll` works cleanly out of the box for Windows 11 FrameServer!
#[no_mangle]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    let hinst = HMODULE(DLL_HINST.load(Ordering::Acquire) as *mut c_void);
    let mut path_buf = [0u16; 1024];
    let len = GetModuleFileNameW(hinst, &mut path_buf) as usize;
    if len == 0 {
        return E_FAIL;
    }
    let dll_src = std::ffi::OsString::from_wide(&path_buf[..len]);
    let dll_src_path = std::path::PathBuf::from(&dll_src);

    // Stage into C:\ProgramData\ProMirror\promirror_vcam.dll so Windows FrameServer (LOCAL SERVICE)
    // and AppContainer apps ALWAYS have RX permission even if ProMirror was unpacked in user Downloads!
    let install_dir = std::path::Path::new(r"C:\ProgramData\ProMirror");
    let _ = std::fs::create_dir_all(install_dir);
    let installed_dll = install_dir.join("promirror_vcam.dll");
    let copy_ok = if dll_src_path
        .to_string_lossy()
        .eq_ignore_ascii_case(&installed_dll.to_string_lossy())
    {
        true
    } else if std::fs::copy(&dll_src_path, &installed_dll).is_ok() {
        true
    } else {
        // Windows allows renaming an in-use DLL held by FrameServer, then copying the new version in place!
        let old_dll = install_dir.join("promirror_vcam.old");
        let _ = std::fs::remove_file(&old_dll);
        let _ = std::fs::rename(&installed_dll, &old_dll);
        std::fs::copy(&dll_src_path, &installed_dll).is_ok()
    };
    let final_dll = if copy_ok {
        installed_dll
    } else {
        dll_src_path
    };

    // Grant FrameServer (LOCAL SERVICE), AppContainer, and Authenticated Users permissions cleanly
    let _ = std::process::Command::new("icacls.exe")
        .args([
            r"C:\ProgramData\ProMirror",
            "/grant",
            "*S-1-5-19:(OI)(CI)(M)",
            "*S-1-15-2-1:(OI)(CI)(RX)",
            "*S-1-5-11:(OI)(CI)(M)",
            "/T",
        ])
        .output();

    let dll_str = final_dll.to_string_lossy();
    for slot in 0..VCAM_SLOT_COUNT {
        let clsid = CLSID_PROMIRROR_VCAM_STRS[slot];
        let label = format!("{} Source", VCAM_FRIENDLY_NAMES[slot]);
        let key_path = to_wide(&format!(r"SOFTWARE\Classes\CLSID\{clsid}"));
        let inproc_path = to_wide(&format!(r"SOFTWARE\Classes\CLSID\{clsid}\InprocServer32"));

        let mut hk_base = HKEY::default();
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_path.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hk_base,
            None,
        )
        .is_err()
        {
            return E_FAIL;
        }
        let ok1 = reg_set_sz(hk_base, None, &label);
        let _ = RegCloseKey(hk_base);
        if !ok1 {
            return E_FAIL;
        }

        let mut hk_inproc = HKEY::default();
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(inproc_path.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hk_inproc,
            None,
        )
        .is_err()
        {
            return E_FAIL;
        }
        let ok2 = reg_set_sz(hk_inproc, None, &dll_str)
            && reg_set_sz(hk_inproc, Some("ThreadingModel"), "Both");
        let _ = RegCloseKey(hk_inproc);
        if !ok2 {
            return E_FAIL;
        }
    }
    S_OK
}

#[no_mangle]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    for slot in 0..VCAM_SLOT_COUNT {
        let clsid = CLSID_PROMIRROR_VCAM_STRS[slot];
        let key_path = to_wide(&format!(r"SOFTWARE\Classes\CLSID\{clsid}"));
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key_path.as_ptr()));
    }
    S_OK
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// High-level Rust controller used by `promirror-app` / `promirror-vcam-host` to expose
/// up to 4 independent Windows 11 Virtual Cameras (`ProMirror Video` .. `ProMirror Video 4`)
/// simultaneously visible to OBS Studio, TikTok LIVE Studio, and Windows Camera!
pub struct VirtualCameraSession {
    vcam: IMFVirtualCamera,
    slot: usize,
    friendly_name: String,
}

impl VirtualCameraSession {
    pub fn start_default() -> Result<Self> {
        Self::start_slot(0)
    }

    pub fn start_slot(slot: usize) -> Result<Self> {
        let idx = slot.min(VCAM_SLOT_COUNT - 1);
        Self::start_with_clsid(idx, VCAM_FRIENDLY_NAMES[idx], CLSID_PROMIRROR_VCAM_STRS[idx])
    }

    pub fn start(friendly_name: &str) -> Result<Self> {
        Self::start_with_clsid(0, friendly_name, CLSID_PROMIRROR_VCAM_STRS[0])
    }

    fn start_with_clsid(slot: usize, friendly_name: &str, clsid_str: &str) -> Result<Self> {
        let name_w = to_wide(friendly_name);
        let clsid_w = to_wide(clsid_str);
        unsafe {
            let vcam = MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                PCWSTR(name_w.as_ptr()),
                PCWSTR(clsid_w.as_ptr()),
                None,
            )?;
            vcam.Start(None)?;
            Ok(Self {
                vcam,
                slot,
                friendly_name: friendly_name.to_string(),
            })
        }
    }

    pub fn slot(&self) -> usize {
        self.slot
    }

    pub fn friendly_name(&self) -> &str {
        &self.friendly_name
    }

    pub fn stop(&self) {
        unsafe {
            let _ = self.vcam.Stop();
            let _ = self.vcam.Remove();
            let _ = self.vcam.Shutdown();
        }
    }
}

impl Drop for VirtualCameraSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{
        IMF2DBuffer2, IMFMediaSource, IMFMediaSourceEx, IMFMediaStream2, IMFSample,
        MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFShutdown, MFStartup, MFSTARTUP_NOSOCKET,
        MF_DEVICESTREAM_FRAMESERVER_SHARED, MF_DEVICESTREAM_STREAM_CATEGORY,
        MF_DEVICESTREAM_STREAM_ID, MF_VERSION, MEMediaSample, MENewStream, MESourceStarted,
    };

    #[test]
    fn vcam_activate_source_stream_delivers_2d_sample_cleanly() {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).expect("MFStartup");

            let activate = ProMirrorActivate::create().expect("ProMirrorActivate::create");
            let src_ex: IMFMediaSourceEx = activate.ActivateObject().expect("ActivateObject");

            // Verify FrameServer required attributes exist on both source and stream.
            let s_attrs = src_ex.GetSourceAttributes().expect("GetSourceAttributes");
            assert!(s_attrs.GetCount().unwrap() >= 3);
            let st_attrs = src_ex.GetStreamAttributes(0).expect("GetStreamAttributes(0)");
            assert_eq!(st_attrs.GetUINT32(&MF_DEVICESTREAM_STREAM_ID).unwrap(), 0);
            assert_eq!(
                st_attrs
                    .GetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY)
                    .unwrap(),
                crate::guids::PINNAME_VIDEO_CAPTURE
            );
            assert_eq!(
                st_attrs
                    .GetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED)
                    .unwrap(),
                1
            );

            // Start media source -> verify MENewStream + MESourceStarted and immediate RequestSample!
            let src: IMFMediaSource = src_ex.cast().expect("cast IMFMediaSource");
            let pd = src
                .CreatePresentationDescriptor()
                .expect("CreatePresentationDescriptor");
            src.Start(
                &pd,
                std::ptr::null(),
                &windows::core::PROPVARIANT::default(),
            )
            .expect("Start");

            let ev1 = src
                .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                .expect("GetEvent MENewStream");
            assert_eq!(ev1.GetType().unwrap(), MENewStream.0 as u32);
            let st_unk = ev1.GetValue().unwrap();
            let stream_unk: IUnknown = IUnknown::try_from(&st_unk).expect("stream IUnknown");
            let stream: IMFMediaStream2 = stream_unk.cast().expect("cast IMFMediaStream2");

            let ev2 = src
                .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                .expect("GetEvent MESourceStarted");
            assert_eq!(ev2.GetType().unwrap(), MESourceStarted.0 as u32);

            // Request a sample IMMEDIATELY (tests our Start/RequestSample race-condition fix!)
            stream.RequestSample(None).expect("RequestSample");

            // Drain until MEMediaSample (skipping MEStreamStarted).
            let mut got_sample = None;
            for _ in 0..4 {
                let sev = stream
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .expect("stream GetEvent");
                if sev.GetType().unwrap() == MEMediaSample.0 as u32 {
                    let pv = sev.GetValue().unwrap();
                    let su: IUnknown = IUnknown::try_from(&pv).expect("sample IUnknown");
                    got_sample = Some(su.cast::<IMFSample>().expect("cast IMFSample"));
                    break;
                }
            }
            let sample = got_sample.expect("must receive MEMediaSample");
            let buf = sample.GetBufferByIndex(0).expect("GetBufferByIndex(0)");
            // Verify genuine IMF2DBuffer2 is exposed for Windows 11 FrameServer + OBS DirectShow!
            let _buf2d: IMF2DBuffer2 = buf.cast().expect("buffer must implement IMF2DBuffer2");
            assert!(buf.GetCurrentLength().unwrap() > 1_000_000);

            src.Shutdown().expect("Shutdown");
            let _ = MFShutdown();
        }
    }
}
