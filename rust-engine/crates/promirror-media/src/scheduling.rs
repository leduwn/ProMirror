use std::ffi::c_void;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessInformation, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetProcessPriorityBoost, ABOVE_NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE,
};

type FnAvSetMmThreadCharacteristicsW = unsafe extern "system" fn(PCWSTR, *mut u32) -> HANDLE;
type FnAvRevertMmThreadCharacteristics = unsafe extern "system" fn(HANDLE) -> i32;

pub fn preserve_timer_and_boost_process() {
    unsafe {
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
            &mut state as *mut _ as *mut c_void,
            sz,
        )
        .is_ok()
        {
            state.ControlMask |= PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
            state.StateMask &= !PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
            let _ = SetProcessInformation(
                proc,
                ProcessPowerThrottling,
                &state as *const _ as *const c_void,
                sz,
            );
        }
        let _ = SetPriorityClass(proc, ABOVE_NORMAL_PRIORITY_CLASS);
        let _ = SetProcessPriorityBoost(proc, false);
        // Request 1ms per-process timer resolution so WaitForSingleObject / Sleep in engine
        // never suffer 15.6ms default Windows timer jitter.
        if let Ok(winmm) = LoadLibraryA(PCSTR(b"winmm.dll\0".as_ptr())) {
            if let Some(p) = GetProcAddress(winmm, PCSTR(b"timeBeginPeriod\0".as_ptr())) {
                let f: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(p);
                let _ = f(1);
            }
        }
    }
}

pub struct MmcssGuard {
    handle: HANDLE,
    revert: Option<FnAvRevertMmThreadCharacteristics>,
}

impl MmcssGuard {
    /// Registers the current thread with Windows MMCSS (e.g., "Games" or "Pro Audio").
    /// Safe no-op if avrt.dll is unavailable.
    pub fn enter(task_name: &str) -> Self {
        unsafe {
            let Ok(avrt) = LoadLibraryA(PCSTR(b"avrt.dll\0".as_ptr())) else {
                return Self {
                    handle: HANDLE(std::ptr::null_mut()),
                    revert: None,
                };
            };
            let set_fn: Option<FnAvSetMmThreadCharacteristicsW> =
                GetProcAddress(avrt, PCSTR(b"AvSetMmThreadCharacteristicsW\0".as_ptr()))
                    .map(|p| std::mem::transmute(p));
            let rev_fn: Option<FnAvRevertMmThreadCharacteristics> =
                GetProcAddress(avrt, PCSTR(b"AvRevertMmThreadCharacteristics\0".as_ptr()))
                    .map(|p| std::mem::transmute(p));

            if let Some(f) = set_fn {
                let mut wide: Vec<u16> = task_name.encode_utf16().chain(std::iter::once(0)).collect();
                let mut task_idx = 0u32;
                let h = f(PCWSTR(wide.as_mut_ptr()), &mut task_idx);
                if !h.0.is_null() {
                    tracing::debug!(task_name, task_idx, "registered thread with MMCSS");
                    return Self {
                        handle: h,
                        revert: rev_fn,
                    };
                }
            }
            Self {
                handle: HANDLE(std::ptr::null_mut()),
                revert: None,
            }
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if !self.handle.0.is_null() {
            if let Some(rev) = self.revert {
                unsafe {
                    let _ = rev(self.handle);
                }
            }
        }
    }
}
