//! Refresh timing of the monitor a window is on.

use promirror_core::pacer::Refresh;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};

use crate::scheduling::qpc_to_ns;

const MS: i64 = 1_000_000;

/// Follows the compositor's vertical blank for one window.
#[derive(Default)]
pub struct DisplayClock {
    refresh: Option<Refresh>,
    next_reading: i64,
    monitor_hz: Option<u32>,
    next_monitor_check: i64,
}

impl DisplayClock {
    /// `None` when the window is on a monitor whose timing the compositor does not report.
    pub fn refresh(&mut self, window: HWND, now: i64) -> Option<Refresh> {
        if now >= self.next_monitor_check {
            self.next_monitor_check = now + 1_000 * MS;
            self.monitor_hz = unsafe { monitor_hz(window) };
        }
        if now >= self.next_reading {
            self.next_reading = now + 200 * MS;
            // The compositor describes one monitor only. Its phase says nothing about another
            // one that runs at a different rate.
            self.refresh = unsafe { compositor_refresh() }.filter(|refresh| {
                let hz = 1e9 / refresh.period as f64;
                self.monitor_hz.is_none_or(|monitor| (hz - f64::from(monitor)).abs() < 1.5)
            });
        }
        self.refresh
    }
}

unsafe fn compositor_refresh() -> Option<Refresh> {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    DwmGetCompositionTimingInfo(HWND::default(), &mut info).ok()?;
    let (vblank, period) = (info.qpcVBlank, info.qpcRefreshPeriod);
    let period = qpc_to_ns(period as i64);
    (2 * MS..50 * MS)
        .contains(&period)
        .then(|| Refresh { vblank: qpc_to_ns(vblank as i64), period })
}

unsafe fn monitor_hz(window: HWND) -> Option<u32> {
    let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
        return None;
    }
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    if !EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
        return None;
    }
    // 0 and 1 stand for "the hardware default".
    Some(mode.dmDisplayFrequency).filter(|hz| *hz > 1)
}
