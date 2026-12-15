//! 显示器工作区查询，候选窗口与状态条共用。

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MONITOR_FROM_FLAGS, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

/// `point` 所在（最近）显示器的工作区。
pub(super) fn work_area_near(point: POINT) -> RECT {
    work_area(point, MONITOR_DEFAULTTONEAREST)
}

/// 主显示器的工作区。
pub(super) fn primary_work_area() -> RECT {
    work_area(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
}

/// 活动前台窗口所在显示器的工作区与有效 DPI；没有有效前台窗口时按鼠标所在显示器回退。
pub(super) fn foreground_work_area_and_dpi() -> (RECT, Option<u32>) {
    let hwnd = unsafe { GetForegroundWindow() };
    let monitor = if !hwnd.is_invalid() {
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
    } else {
        let mut cursor = POINT::default();
        let point = if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
            cursor
        } else {
            POINT::default()
        };
        unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) }
    };
    (monitor_work_area(monitor), monitor_dpi(monitor))
}

/// 拿不到时给个大范围，至少别把窗口夹没。
fn work_area(point: POINT, flags: MONITOR_FROM_FLAGS) -> RECT {
    let monitor = unsafe { MonitorFromPoint(point, flags) };
    monitor_work_area(monitor)
}

fn monitor_work_area(monitor: HMONITOR) -> RECT {
    let mut info = MONITORINFO {
        cbSize: core::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let found = unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() };
    if found {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: i32::MAX,
            bottom: i32::MAX,
        }
    }
}

/// `point` 所在（最近）显示器的有效 DPI；取不到为 `None`。
pub(super) fn dpi_near(point: POINT) -> Option<u32> {
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    monitor_dpi(monitor)
}

fn monitor_dpi(monitor: HMONITOR) -> Option<u32> {
    let (mut x, mut y) = (0, 0);
    unsafe {
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).ok()?;
    }
    Some(x)
}
