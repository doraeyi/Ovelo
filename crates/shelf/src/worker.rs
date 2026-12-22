//! 會碰到檔案系統或 Shell 的工作，全部在短命的背景執行緒做：網路路徑可能卡好幾十秒。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use ovelo_api::Waker;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::logic::{Status, classify};

/// winbase.h；在 windows crate 裡屬於另一個 feature。
const DRIVE_REMOTE: u32 = 4;

pub enum Out {
    Status(u32, Status),
    /// 整份清單檢查完了。
    AllChecked,
    /// 檔案總管打不開那個位置。
    RevealFailed,
}

/// 檢查原檔還在不在。本機的先查、一次回報；網路的可能很久，一個一個回報。
/// `all`：這是整份清單的檢查，結束時送 [`Out::AllChecked`]。回傳執行緒有沒有開成。
pub fn check(items: Vec<(u32, PathBuf)>, all: bool, tx: Sender<Out>, waker: Waker) -> bool {
    let work = move || {
        let (remote, local): (Vec<_>, Vec<_>) = items.into_iter().partition(|(_, p)| is_remote(p));
        for (id, p) in local {
            let _ = tx.send(Out::Status(id, status(&p)));
        }
        waker.wake();
        for (id, p) in remote {
            let _ = tx.send(Out::Status(id, status(&p)));
            waker.wake();
        }
        if all {
            let _ = tx.send(Out::AllChecked);
            waker.wake();
        }
    };
    std::thread::Builder::new().stack_size(64 * 1024).spawn(work).is_ok()
}

fn status(p: &Path) -> Status {
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => Status::Folder,
        Ok(_) => Status::File,
        Err(e) => classify(&e),
    }
}

fn is_remote(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = p.components().next() else { return false };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
            let root = [u16::from(d), u16::from(b':'), u16::from(b'\\'), 0];
            unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
        }
        _ => false,
    }
}

/// Shell 的函式要在 STA 執行緒呼叫，可能載入各種 Shell 擴充，堆疊給大一點。
fn shell(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        work();
        if com {
            CoUninitialize();
        }
    });
}

/// 以 NUL 結尾的 UTF-16 路徑（`HSTRING::from(&OsStr)` 要 windows-strings 的 std feature，單獨編譯會失敗）。
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// 用預設程式開啟，等同在檔案總管按兩下。打不開時由系統顯示原因。
pub fn open(path: PathBuf) {
    shell(move || unsafe {
        let file = wide(&path);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // 執行緒做完就結束，要等系統把開啟的動作交辦完
            fMask: SEE_MASK_NOASYNC,
            lpVerb: PCWSTR::null(),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
    });
}

/// 在檔案總管開啟所在資料夾並選取它。
pub fn reveal(path: PathBuf, tx: Sender<Out>, waker: Waker) {
    shell(move || unsafe {
        let pidl = ILCreateFromPathW(PCWSTR(wide(&path).as_ptr()));
        let ok = !pidl.is_null() && SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
        if !pidl.is_null() {
            ILFree(Some(pidl));
        }
        if !ok {
            let _ = tx.send(Out::RevealFailed);
            waker.wake();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_of_real_paths() {
        let dir = std::env::temp_dir();
        assert_eq!(status(&dir), Status::Folder);
        assert_eq!(status(&std::env::current_exe().unwrap()), Status::File);
        assert_eq!(status(&dir.join("ovelo-這個檔案不存在.txt")), Status::Missing);
    }

    #[test]
    fn unc_is_remote_and_system_drive_is_not() {
        assert!(is_remote(Path::new(r"\\server\share\a.txt")));
        assert!(is_remote(Path::new(r"\\?\UNC\server\share\a.txt")));
        assert!(!is_remote(&std::env::temp_dir()));
    }
}
