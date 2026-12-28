//! 背景執行緒：透過 COM（IDispatch 晚期繫結）向執行中的傳統版 Outlook 讀今天的行事曆。
//!
//! - 只用 `GetActiveObject` 連上**已經開著**的 Outlook，不會替使用者啟動 Outlook。
//! - 只讀主旨、開始／結束時間、地點、是否全天；這些不會觸發 Outlook 的「程式存取」安全提示
//!   （收件人、寄件者之類的欄位才會）。
//! - 新版 Outlook（olk.exe）沒有 COM 介面，讀不到。電腦上只有新版時回報 `NotInstalled`，傳統版沒開時回報 `NotRunning`。

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS};
use windows::Win32::System::Com::{
    CLSIDFromProgID, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD,
    DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, IDispatch,
};
use windows::Win32::System::Ole::GetActiveObject;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Variant::{SystemTimeToVariantTime, VARIANT, VT_BSTR, VT_DATE, VT_DISPATCH};
use windows::core::{GUID, IUnknown, Interface, PCWSTR, Result, w};

use crate::logic::Meeting;

/// 最多讀幾個會議（重複性會議展開後可能很多，今天之內這樣就夠了）。
const MAX_ITEMS: usize = 12;
/// olFolderCalendar
const CALENDAR: i32 = 9;
const DISPID_PROPERTYPUT: i32 = -3;

#[derive(Debug)]
pub enum Fetch {
    Ok { meetings: Vec<Meeting>, now: f64 },
    /// 電腦上沒有傳統版 Outlook（可能只有新版）。
    NotInstalled,
    NotRunning,
    Failed(String),
}

/// 現在的本地時間（OLE 日期：從 1899/12/30 起算的天數，小數是一天中的時間）。
pub fn now_ole() -> f64 {
    let st = unsafe { GetLocalTime() };
    let mut v = 0.0;
    unsafe { SystemTimeToVariantTime(&st, &mut v) };
    v
}

pub fn fetch() -> Fetch {
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = read_today();
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

unsafe fn read_today() -> Fetch {
    let Ok(clsid) = (unsafe { CLSIDFromProgID(w!("Outlook.Application")) }) else {
        return Fetch::NotInstalled;
    };
    let mut unk: Option<IUnknown> = None;
    if unsafe { GetActiveObject(&clsid, None, &mut unk) }.is_err() {
        return Fetch::NotRunning;
    }
    let Some(app) = unk.and_then(|u| u.cast::<IDispatch>().ok()) else {
        return Fetch::NotRunning;
    };
    match unsafe { calendar_today(&app) } {
        Ok(f) => f,
        Err(e) => Fetch::Failed(e.message()),
    }
}

unsafe fn calendar_today(app: &IDispatch) -> Result<Fetch> {
    let ns = dispatch(&call(app, "GetNamespace", DISPATCH_METHOD, vec![VARIANT::from("MAPI")])?)?;
    let folder = dispatch(&call(&ns, "GetDefaultFolder", DISPATCH_METHOD, vec![VARIANT::from(CALENDAR)])?)?;
    let items = dispatch(&call(&folder, "Items", DISPATCH_PROPERTYGET, vec![])?)?;
    // 要展開重複性會議：先依開始時間排序，再設 IncludeRecurrences，最後用 Restrict 限定範圍（Outlook 規定的順序）
    call(&items, "Sort", DISPATCH_METHOD, vec![VARIANT::from("[Start]")])?;
    put(&items, "IncludeRecurrences", VARIANT::from(true))?;
    let now = now_ole();
    let today = now.floor();
    // 今天還沒結束的會議：結束時間在現在之後、開始時間在明天 0 點之前
    let filter = format!("[End] > '{}' AND [Start] < '{}'", ole_text(now), ole_text(today + 1.0));
    let found = dispatch(&call(&items, "Restrict", DISPATCH_METHOD, vec![VARIANT::from(filter.as_str())])?)?;
    let mut meetings = Vec::new();
    let mut next = call(&found, "GetFirst", DISPATCH_METHOD, vec![])?;
    while meetings.len() < MAX_ITEMS {
        let Ok(item) = dispatch(&next) else { break };
        let subject = string(&call(&item, "Subject", DISPATCH_PROPERTYGET, vec![])?);
        let location = string(&call(&item, "Location", DISPATCH_PROPERTYGET, vec![])?);
        let start = date(&call(&item, "Start", DISPATCH_PROPERTYGET, vec![])?);
        let end = date(&call(&item, "End", DISPATCH_PROPERTYGET, vec![])?);
        let all_day = bool::try_from(&call(&item, "AllDayEvent", DISPATCH_PROPERTYGET, vec![])?).unwrap_or(false);
        meetings.push(Meeting { subject, location, start, end, all_day });
        next = call(&found, "GetNext", DISPATCH_METHOD, vec![])?;
    }
    Ok(Fetch::Ok { meetings, now })
}

/// OLE 日期 → Restrict 篩選用的文字。Outlook 依使用者的地區設定解析日期，所以用系統的簡短日期格式，
/// 時間固定用 24 小時制 HH:mm（各地區都解析得了）。
fn ole_text(v: f64) -> String {
    let mut st = SYSTEMTIME::default();
    unsafe { windows::Win32::System::Variant::VariantTimeToSystemTime(v, &mut st) };
    let mut date = [0u16; 64];
    let mut time = [0u16; 32];
    let dn = unsafe { GetDateFormatEx(PCWSTR::null(), windows::Win32::Globalization::DATE_SHORTDATE, Some(&st), PCWSTR::null(), Some(&mut date), PCWSTR::null()) };
    let tn = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_FORMAT_FLAGS(0), Some(&st), w!("HH:mm"), Some(&mut time)) };
    let d = String::from_utf16_lossy(&date[..(dn.max(1) - 1) as usize]);
    let t = String::from_utf16_lossy(&time[..(tn.max(1) - 1) as usize]);
    format!("{d} {t}")
}

/// VT_DATE（OLE 日期）。不是日期就回傳 0。
fn date(v: &VARIANT) -> f64 {
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt == VT_DATE { inner.Anonymous.date } else { 0.0 }
    }
}

fn string(v: &VARIANT) -> String {
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt == VT_BSTR { inner.Anonymous.bstrVal.to_string() } else { String::new() }
    }
}

fn dispatch(v: &VARIANT) -> Result<IDispatch> {
    if unsafe { v.Anonymous.Anonymous.vt } != VT_DISPATCH {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_NOINTERFACE));
    }
    IDispatch::try_from(v)
}

fn id_of(obj: &IDispatch, name: &str) -> Result<i32> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let names = [PCWSTR(wide.as_ptr())];
    let mut id = 0;
    unsafe { obj.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, 0, &mut id)? };
    Ok(id)
}

/// 呼叫方法或讀屬性。`args` 依正常順序傳入（IDispatch 要倒過來放）。
fn call(obj: &IDispatch, name: &str, flags: DISPATCH_FLAGS, mut args: Vec<VARIANT>) -> Result<VARIANT> {
    let id = id_of(obj, name)?;
    args.reverse();
    let params = DISPPARAMS { rgvarg: args.as_mut_ptr(), rgdispidNamedArgs: std::ptr::null_mut(), cArgs: args.len() as u32, cNamedArgs: 0 };
    let mut result = VARIANT::default();
    unsafe { obj.Invoke(id, &GUID::zeroed(), 0, flags, &params, Some(&mut result), None, None)? };
    Ok(result)
}

fn put(obj: &IDispatch, name: &str, value: VARIANT) -> Result<()> {
    let id = id_of(obj, name)?;
    let mut args = [value];
    let mut named = [DISPID_PROPERTYPUT];
    let params = DISPPARAMS { rgvarg: args.as_mut_ptr(), rgdispidNamedArgs: named.as_mut_ptr(), cArgs: 1, cNamedArgs: 1 };
    unsafe { obj.Invoke(id, &GUID::zeroed(), 0, DISPATCH_PROPERTYPUT, &params, None, None, None) }
}
