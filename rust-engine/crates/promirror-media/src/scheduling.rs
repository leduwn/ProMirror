use std::ffi::c_void;

use promirror_ipc::ring::{qpc_freq, qpc_now};
use windows::core::{Result, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, GetCurrentProcess, GetProcessInformation,
    ProcessPowerThrottling, SetEvent, SetPriorityClass, SetProcessInformation,
    SetProcessPriorityBoost, SetWaitableTimer, WaitForMultipleObjects, ABOVE_NORMAL_PRIORITY_CLASS,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    TIMER_ALL_ACCESS,
};

/// Nanoseconds on the performance counter, the clock display timing is reported in.
pub fn now_ns() -> i64 {
    qpc_to_ns(qpc_now())
}

pub fn qpc_to_ns(ticks: i64) -> i64 {
    (i128::from(ticks) * 1_000_000_000 / i128::from(qpc_freq())) as i64
}

/// Keeps the PC and its screen awake while `active`. Belongs to the calling thread.
pub fn keep_awake(active: bool) {
    let flags = if active {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    unsafe { SetThreadExecutionState(flags) };
}

/// Wakes one waiting thread. Setting it while nobody waits is remembered.
pub struct WakeEvent(HANDLE);

unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}

impl WakeEvent {
    pub fn new() -> Result<Self> {
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }

    pub fn set(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Sleeps to within about half a millisecond, which ordinary waits cannot do.
pub struct PreciseTimer(Option<HANDLE>);

impl PreciseTimer {
    pub fn new() -> Self {
        // Windows 10 1803 and later. Older systems use the 1 ms wait timeout below.
        Self(
            unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
            }
            .ok(),
        )
    }

    /// Returns when `wake` is set or at `deadline`, a [`now_ns`] time.
    pub fn wait(&self, wake: &WakeEvent, deadline: i64) {
        let left = deadline - now_ns();
        if left <= 0 {
            return;
        }
        let ms = (left as u64).div_ceil(1_000_000).min(60_000) as u32;
        unsafe {
            if let Some(timer) = self.0 {
                let due = -(left / 100).max(1);
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    WaitForMultipleObjects(&[wake.0, timer], false, ms + 1);
                    return;
                }
            }
            WaitForMultipleObjects(&[wake.0], false, ms);
        }
    }
}

impl Default for PreciseTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PreciseTimer {
    fn drop(&mut self) {
        if let Some(timer) = self.0 {
            let _ = unsafe { CloseHandle(timer) };
        }
    }
}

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
