//! OLE 檔案拖放：只處理系統介面，狀態與流程在 drag.rs。
//!
//! - 拖進來：`IDropTarget`。只看有沒有檔案清單（`CF_HDROP`），放下時取出路徑，其他格式一律不接受。
//!   在自己的 COM 呼叫都做完之後，才用 SendMessage 通知主視窗，不會在持有 App 的時候重入。
//! - 拖出去：`DoDragDrop`，只提供複製與連結。**不提供搬移**，目的程式就沒有理由移走或刪除原檔。
//! - 有模組要用才 `OleInitialize` 與 `RegisterDragDrop`。初始化後就不反初始化：主執行緒的 COM 狀態不要來回切換。

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, GlobalFree, HGLOBAL, HWND, LPARAM, POINTL, S_OK,
    WPARAM,
};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl,
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP, SHCreateDataObject};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::{BOOL, HRESULT, Ref, Result, implement};

/// 通知訊息的 wParam。
pub const LEAVE: usize = 0;
pub const ENTER: usize = 1;
pub const DROP: usize = 2;

/// winuser.h；在 windows crate 裡是另一種型別（CLIPBOARD_FORMAT），直接定義比較單純。
const CF_HDROP: u16 = 15;

thread_local! {
    static DROPPED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    static OLE_READY: Cell<bool> = const { Cell::new(false) };
    /// 正在從 Ovelo 拖出去：自己的東西不要再收回來。
    static DRAGGING_OUT: Cell<bool> = const { Cell::new(false) };
}

/// 取走剛放下的檔案。
pub fn take_dropped() -> Vec<PathBuf> {
    DROPPED.take()
}

/// 讓 `hwnd` 接受拖進來的檔案，用 `msg` 通知它。
pub fn register(hwnd: HWND, msg: u32) -> Result<()> {
    unsafe {
        if !OLE_READY.get() {
            OleInitialize(None)?;
            OLE_READY.set(true);
        }
        let target: IDropTarget = Target { hwnd, msg, accepted: Cell::new(false) }.into();
        RegisterDragDrop(hwnd, &target)
    }
}

pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

/// 從來源允許的效果裡挑一個。只記住位置，所以優先「連結」；**絕不回報搬移**，否則來源會刪掉原檔。
fn pick(allowed: DROPEFFECT) -> DROPEFFECT {
    if allowed.contains(DROPEFFECT_LINK) {
        DROPEFFECT_LINK
    } else if allowed.contains(DROPEFFECT_COPY) {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}

fn file_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    msg: u32,
    accepted: Cell<bool>,
}

impl Target_Impl {
    fn notify(&self, what: usize) -> bool {
        unsafe { SendMessageW(self.hwnd, self.msg, Some(WPARAM(what)), Some(LPARAM(0))).0 != 0 }
    }

    /// 回報這次會做什麼。
    fn answer(&self, effect: *mut DROPEFFECT) {
        unsafe {
            if let Some(e) = effect.as_mut() {
                *e = if self.accepted.get() { pick(*e) } else { DROPEFFECT_NONE };
            }
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let allowed = unsafe { effect.as_ref().copied().unwrap_or(DROPEFFECT_NONE) };
        let has_files = data.as_ref().is_some_and(|d| unsafe { d.QueryGetData(&file_format()) } == S_OK);
        let ok = has_files && !DRAGGING_OUT.get() && pick(allowed) != DROPEFFECT_NONE;
        self.accepted.set(ok && self.notify(ENTER));
        self.answer(effect);
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.answer(effect);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if self.accepted.replace(false) {
            self.notify(LEAVE);
        }
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.answer(effect);
        if self.accepted.replace(false) {
            let files = data.as_ref().map(read_files).unwrap_or_default();
            if files.is_empty() {
                self.notify(LEAVE);
            } else {
                DROPPED.set(files);
                self.notify(DROP);
            }
        }
        Ok(())
    }
}

/// 取出檔案清單的路徑。只讀清單，不碰檔案本身。
fn read_files(data: &IDataObject) -> Vec<PathBuf> {
    unsafe {
        let Ok(mut medium) = data.GetData(&file_format()) else { return Vec::new() };
        let drop = HDROP(medium.u.hGlobal.0);
        let mut files = Vec::new();
        for i in 0..DragQueryFileW(drop, u32::MAX, None) {
            let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            if n > 0 {
                files.push(PathBuf::from(OsString::from_wide(&buf[..n])));
            }
        }
        ReleaseStgMedium(&mut medium);
        files
    }
}

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 裝著檔案清單的資料物件。只放路徑字串，不查檔案，網路路徑也不會卡住。
fn data_object(files: &[PathBuf]) -> Result<IDataObject> {
    let mut list: Vec<u16> = Vec::new();
    for f in files {
        list.extend(f.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    unsafe {
        // 系統提供的空資料物件，可以放任何格式，不必自己實作 IDataObject
        let data: IDataObject = SHCreateDataObject(None, None, None)?;
        let head = size_of::<DROPFILES>();
        let h = GlobalAlloc(GMEM_MOVEABLE, head + list.len() * 2)?;
        let p = GlobalLock(h).cast::<u8>();
        if !p.is_null() {
            let info = DROPFILES { pFiles: head as u32, fWide: true.into(), ..Default::default() };
            p.cast::<DROPFILES>().write_unaligned(info);
            std::ptr::copy_nonoverlapping(list.as_ptr().cast::<u8>(), p.add(head), list.len() * 2);
            let _ = GlobalUnlock(h);
        }
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: HGLOBAL(h.0) },
            pUnkForRelease: ManuallyDrop::new(None),
        };
        // 成功後記憶體歸資料物件
        if let Err(e) = data.SetData(&file_format(), &medium, true) {
            let _ = GlobalFree(Some(h));
            return Err(e);
        }
        Ok(data)
    }
}

/// 把檔案拖出去，直到使用者放開或取消才返回。期間 OLE 會照常分派視窗訊息，呼叫端不可以持有 App 的借用。
pub fn drag_out(files: &[PathBuf]) {
    let Ok(data) = data_object(files) else { return };
    let source: IDropSource = Source.into();
    let mut effect = DROPEFFECT_NONE;
    DRAGGING_OUT.set(true);
    unsafe {
        let _ = DoDragDrop(&data, &source, DROPEFFECT_COPY | DROPEFFECT_LINK, &mut effect);
    }
    DRAGGING_OUT.set(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    thread_local! {
        static NOTICES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if m == WM_APP {
            NOTICES.with_borrow_mut(|n| n.push(wp.0));
            return LRESULT(1);
        }
        unsafe { DefWindowProcW(h, m, wp, lp) }
    }

    /// 註冊到和膠囊相同樣式（不顯示）的視窗，再直接呼叫 IDropTarget 走一遍流程。
    /// 真正用滑鼠拖曳的部分要手動測試：DoDragDrop 需要使用者的游標。
    #[test]
    fn target_accepts_files_and_never_moves_them() {
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: w!("OveloDropTest"), ..Default::default() };
            RegisterClassW(&class);
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd =
                CreateWindowExW(ex, class.lpszClassName, None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            register(hwnd, WM_APP).unwrap();
            assert!(register(hwnd, WM_APP).is_err(), "已經註冊了");

            let target: IDropTarget = Target { hwnd, msg: WM_APP, accepted: Cell::new(false) }.into();
            let files = vec![PathBuf::from(r"C:\資料\a.txt"), PathBuf::from(r"\\server\share\b.txt")];
            let data = data_object(&files).unwrap();
            let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
            let (keys, pt) = (MK_LBUTTON, POINTL::default());

            let mut e = all;
            target.DragEnter(&data, keys, pt, &mut e).unwrap();
            assert_eq!(e, DROPEFFECT_LINK);
            e = all;
            target.DragOver(keys, pt, &mut e).unwrap();
            assert_eq!(e, DROPEFFECT_LINK);
            e = all;
            target.Drop(&data, keys, pt, &mut e).unwrap();
            assert_eq!(e, DROPEFFECT_LINK);
            assert_eq!(take_dropped(), files);
            assert_eq!(NOTICES.take(), [ENTER, DROP]);

            // 只能搬移、沒有檔案、自己拖出去的：不接受，也不通知核心
            let empty: IDataObject = SHCreateDataObject(None, None, None).unwrap();
            for (data, allowed, own) in [(&data, DROPEFFECT_MOVE, false), (&empty, all, false), (&data, all, true)] {
                DRAGGING_OUT.set(own);
                e = allowed;
                target.DragEnter(data, keys, pt, &mut e).unwrap();
                assert_eq!(e, DROPEFFECT_NONE);
                target.DragLeave().unwrap();
            }
            DRAGGING_OUT.set(false);
            assert!(NOTICES.take().is_empty());

            e = all;
            target.DragEnter(&data, keys, pt, &mut e).unwrap();
            target.DragLeave().unwrap();
            assert_eq!(NOTICES.take(), [ENTER, LEAVE]);
            revoke(hwnd);
            register(hwnd, WM_APP).expect("取消後可以再註冊");
            revoke(hwnd);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn source_drops_on_release_and_cancels_on_escape() {
        let s: IDropSource = Source.into();
        unsafe {
            assert_eq!(s.QueryContinueDrag(false, MK_LBUTTON), S_OK);
            assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
            assert_eq!(s.QueryContinueDrag(true, MK_LBUTTON), DRAGDROP_S_CANCEL);
        }
    }

    #[test]
    fn never_answers_move() {
        assert_eq!(pick(DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK), DROPEFFECT_LINK);
        assert_eq!(pick(DROPEFFECT_COPY | DROPEFFECT_MOVE), DROPEFFECT_COPY);
        assert_eq!(pick(DROPEFFECT_MOVE), DROPEFFECT_NONE, "只能搬移的來源不接受");
    }

    #[test]
    fn file_list_round_trips() {
        unsafe { OleInitialize(None).unwrap() };
        let files: Vec<PathBuf> =
            [r"C:\資料\報告 1.docx", r"\\server\share\很長的名字.txt", r"D:\a"].iter().map(PathBuf::from).collect();
        let data = data_object(&files).unwrap();
        assert_eq!(unsafe { data.QueryGetData(&file_format()) }, S_OK);
        assert_eq!(read_files(&data), files);
    }
}
