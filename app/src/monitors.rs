//! 螢幕清單：設定檔 `[capsule] monitor` 選膠囊顯示在哪個螢幕。
//!
//! 0 是主螢幕；1、2、3… 是依位置由左到右（同一欄由上到下）排的第幾個螢幕，跟 Windows「顯示器」設定裡
//! 的編號不一定一樣，但插拔順序改變時不會亂跳。指定的螢幕不存在（例如拔掉了）就回到主螢幕。
//! 只在排版時（啟動、設定變更、WM_DISPLAYCHANGE）列舉一次，不常駐任何東西。

use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::core::BOOL;

/// 所有螢幕，由左到右、由上到下排好。
pub fn list() -> Vec<(HMONITOR, RECT)> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, rc: *mut RECT, data: LPARAM) -> BOOL {
        unsafe { (*(data.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *rc)) };
        true.into()
    }
    let mut all: Vec<(HMONITOR, RECT)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut all as *mut _ as isize));
    }
    all.sort_by_key(|(_, r)| (r.left, r.top));
    all
}

/// 第 `index` 個螢幕（1 起算，同 [`pick`] 的編號）的工作區域（扣掉工作列）；不存在時為 None。副螢幕儀表板用。
#[allow(dead_code)] // 設定程式也 include 這個檔案，但用不到
pub fn work_area(index: u32) -> Option<(HMONITOR, RECT)> {
    let &(m, _) = list().get((index as usize).checked_sub(1)?)?;
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(m, &mut info).ok().ok()? };
    Some((m, info.rcWork))
}

/// 設定值 `index` 對應的螢幕與它的完整範圍。
pub fn pick(index: u32) -> (HMONITOR, RECT) {
    if index > 0
        && let Some(&m) = list().get(index as usize - 1)
    {
        return m;
    }
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        (m, info.rcMonitor)
    }
}
