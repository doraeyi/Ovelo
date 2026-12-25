//! 背景執行緒：讀寫系統剪貼簿、加密存檔。平常停在 `recv()`，不會自己醒來。
//!
//! 剪貼簿一次只能有一個程式打開，而且 `GetClipboardData` 可能要等來源程式現場產生內容，
//! 所以全部不在主執行緒做。打不開時最多重試 [`TRIES`] 次就放棄這一次。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use ovelo_api::Waker;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HLOCAL, HWND, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};
use windows::core::{PCWSTR, w};

use crate::logic::{self, Flags};

/// 打開剪貼簿最多試幾次。間隔 15、30、45… ms，全部失敗約花 0.4 秒。
const TRIES: u32 = 8;
/// windows crate 把它放在 Win32_System_Ole；為了一個常數開整個 feature 不划算，直接定義（winuser.h）。
const CF_UNICODETEXT: u32 = 13;

pub enum Cmd {
    /// 剪貼簿變了，讀目前的內容。
    Read,
    /// 把文字放回剪貼簿。
    Write(String),
    Load,
    /// 加密後存檔（內容是 `History::encode`）。
    Save(Vec<u8>),
    /// 刪除存檔。
    Delete,
}

pub enum Out {
    Text(String),
    Wrote(bool),
    Loaded(Vec<(bool, String)>),
    /// 存檔在，但現在讀不到（例如被防毒或備份軟體鎖住）。讀到之前不能存，會蓋掉它。
    LoadFailed,
    /// 存檔或刪檔失敗，要告訴使用者的話。連續失敗只送第一次。
    DiskError(&'static str),
}

/// 存檔位置（內容用 DPAPI 加密）。
fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("Ovelo").join("clipboard.dat")
}

/// 解不開的存檔搬到這裡。
fn set_aside(p: &Path) -> PathBuf {
    p.with_extension("bad")
}

/// 讀存檔。沒有檔案是空的；檔案在卻打不開是錯誤，呼叫的人不可以當成空的。
fn load(p: &Path) -> std::io::Result<Vec<(bool, String)>> {
    let data = match std::fs::read(p) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    if let Some(plain) = unprotect(&data) {
        return Ok(logic::decode(&plain));
    }
    // 換了電腦或重設過 Windows 密碼，之後也解不開：搬到旁邊留著，重新開始記錄
    std::fs::rename(p, set_aside(p))?;
    Ok(Vec::new())
}

/// 刪除存檔，回傳是不是真的都不在了。
fn delete(p: &Path) -> bool {
    [p.to_owned(), set_aside(p)].iter().fold(true, |ok, p| {
        ok & std::fs::remove_file(p).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) }).is_ok()
    })
}

pub fn spawn(waker: Waker) -> std::io::Result<(Sender<Cmd>, Receiver<Out>)> {
    let (tx, cmds) = channel();
    let (out, rx) = channel();
    std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
        let mut clip = Clip::new();
        // 上一次存檔失敗過：每複製一次就存一次，不要每次都提醒
        let mut save_failed = false;
        // 模組被移除時 Sender 消失，recv 失敗，執行緒結束
        while let Ok(cmd) = cmds.recv() {
            let result = match cmd {
                Cmd::Read => clip.read().map(Out::Text),
                Cmd::Write(text) => Some(Out::Wrote(clip.write(&text))),
                Cmd::Load => Some(load(&path()).map_or(Out::LoadFailed, Out::Loaded)),
                Cmd::Save(plain) => {
                    let first = !std::mem::replace(&mut save_failed, !save(&path(), &plain));
                    (save_failed && first).then_some(Out::DiskError("剪貼簿歷史存不了，檔案可能正被使用"))
                }
                Cmd::Delete => {
                    (!delete(&path())).then_some(Out::DiskError("剪貼簿歷史的檔案刪不掉，下次啟動再試"))
                }
            };
            if let Some(r) = result {
                if out.send(r).is_err() {
                    break;
                }
                waker.wake();
            }
        }
    })?;
    Ok((tx, rx))
}

/// 已註冊的格式編號，和上次讀到的剪貼簿序號。
pub struct Clip {
    exclude: u32,
    can_include: u32,
    viewer_ignore: u32,
    /// Ovelo 自己寫回去時附上的標記，看到就不重複記錄。
    own: u32,
    last_seq: u32,
    /// 讀取時用來打開剪貼簿的視窗。用 NULL 打開的話，剛好有別人也用 NULL 開著時會「共用」成功，
    /// 然後把對方的關掉（examples/clipprobe.rs 實測）。只讀不清空，所以它不會變成擁有者、不會收到訊息。
    reader: Option<HWND>,
}

/// 只收訊息、看不見的視窗。
fn message_window() -> Option<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .ok()
    }
}

/// 開著的剪貼簿，離開範圍時一定會關。
struct Opened;

impl Opened {
    fn new(owner: HWND) -> Option<Self> {
        for i in 1..=TRIES {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Some(Opened);
            }
            if i < TRIES {
                std::thread::sleep(Duration::from_millis(u64::from(i) * 15));
            }
        }
        None
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        if let Some(h) = self.reader {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

impl Default for Clip {
    fn default() -> Self {
        Self::new()
    }
}

impl Clip {
    pub fn new() -> Self {
        let reg = |name: PCWSTR| unsafe { RegisterClipboardFormatW(name) };
        Clip {
            exclude: reg(w!("ExcludeClipboardContentFromMonitorProcessing")),
            can_include: reg(w!("CanIncludeInClipboardHistory")),
            viewer_ignore: reg(w!("Clipboard Viewer Ignore")),
            own: reg(w!("Ovelo Clipboard History")),
            last_seq: 0,
            reader: message_window(),
        }
    }

    /// 讀目前的文字。沒有文字、不該記錄、太長、一直被占用時回傳 None。
    pub fn read(&mut self) -> Option<String> {
        unsafe {
            // 連續複製時會排好幾個 Read：內容沒再變就不重讀
            if GetClipboardSequenceNumber() == self.last_seq && self.last_seq != 0 {
                return None;
            }
            let _open = Opened::new(self.reader?)?;
            self.last_seq = GetClipboardSequenceNumber();
            // 先確認可以記錄，才去碰內容
            if !logic::may_record(self.flags()) || !has(CF_UNICODETEXT) {
                return None;
            }
            with_data(CF_UNICODETEXT, |bytes| {
                let units = std::slice::from_raw_parts(bytes.as_ptr().cast::<u16>(), bytes.len() / 2);
                logic::from_utf16(units)
            })?
        }
    }

    /// 剪貼簿要先打開。
    fn flags(&self) -> Flags {
        let can_include = has(self.can_include).then(|| {
            with_data(self.can_include, |b| b.first_chunk::<4>().map(|v| u32::from_ne_bytes(*v))).flatten()
        });
        Flags { exclude: has(self.exclude), viewer_ignore: has(self.viewer_ignore), own: has(self.own), can_include }
    }

    pub fn write(&self, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2) };
        unsafe {
            // EmptyClipboard 之後擁有者要是一個視窗，SetClipboardData 才保證成功；只需要存在這一下
            // （不能沿用 reader：擁有者會收到別人送來的訊息，而這條執行緒平常不處理訊息，會卡住對方）
            let Some(owner) = message_window() else { return false };
            let ok = Opened::new(owner).is_some_and(|_open| {
                // 先放標記：就算後面失敗，也不會把自己的內容當成新的記錄
                EmptyClipboard().is_ok() && put(self.own, &[1]) && put(CF_UNICODETEXT, bytes)
            });
            let _ = DestroyWindow(owner);
            ok
        }
    }
}

fn has(format: u32) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// 把某個格式的內容借給 `f`。剪貼簿要先打開。
fn with_data<R>(format: u32, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    unsafe {
        let h = HGLOBAL(GetClipboardData(format).ok()?.0);
        let p = GlobalLock(h);
        if p.is_null() {
            return None;
        }
        let r = f(std::slice::from_raw_parts(p.cast::<u8>(), GlobalSize(h)));
        let _ = GlobalUnlock(h);
        Some(r)
    }
}

/// 放一個格式進剪貼簿。成功後記憶體歸系統，失敗要自己釋放。
fn put(format: u32, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else { return false };
        let p = GlobalLock(h);
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(h);
            if SetClipboardData(format, Some(HANDLE(h.0))).is_ok() {
                return true;
            }
        }
        let _ = GlobalFree(Some(h));
        false
    }
}

// ── 存檔 ────────────────────────────────────────────────

/// 加密後存檔，回傳有沒有存成功。
fn save(p: &Path, plain: &[u8]) -> bool {
    let Some(data) = protect(plain) else { return false };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 先寫到旁邊再換過去：寫到一半當掉也不會弄壞原本的檔案。旁邊那份也是加密過的
    let tmp = p.with_extension("tmp");
    let ok = std::fs::write(&tmp, data).and_then(|()| std::fs::rename(&tmp, p)).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
}

/// 取出 DPAPI 配置的結果並釋放。
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        v
    }
}

/// DPAPI 加密：只有同一個 Windows 帳號解得開。
fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&blob(plain), PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
    }
    Some(take(out))
}

fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&blob(data), None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
    }
    Some(take(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trips_and_hides_content() {
        let plain = "機密內容 secret-1234".as_bytes();
        let enc = protect(plain).expect("DPAPI 加密");
        assert!(!enc.windows(6).any(|w| w == b"secret"), "檔案裡看不到原文");
        assert!(unprotect(&enc).as_deref() == Some(plain));
        assert!(unprotect(b"garbage").is_none());
    }

    #[test]
    fn unreadable_history_is_never_treated_as_empty() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("ovelo-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("clipboard.dat");
        assert!(load(&p).unwrap().is_empty(), "還沒有存檔");

        let mut h = logic::History::default();
        h.add("舊的內容".into());
        std::fs::write(&p, protect(&h.encode()).unwrap()).unwrap();
        {
            // 別的程式獨占檔案
            let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
            assert!(load(&p).is_err());
            assert!(!save(&p, b"new") && !delete(&p), "失敗要說得出來，不能當成成功");
        }
        assert_eq!(load(&p).unwrap(), [(false, "舊的內容".to_owned())]);

        // 解不開的留在旁邊；使用者關掉存檔時兩份都刪
        std::fs::write(&p, b"garbage").unwrap();
        assert!(load(&p).unwrap().is_empty());
        assert_eq!(std::fs::read(set_aside(&p)).unwrap(), b"garbage");
        std::fs::write(&p, b"x").unwrap();
        assert!(delete(&p));
        assert!(delete(&p), "本來就沒有檔案不算失敗");
        assert!(!p.exists() && !set_aside(&p).exists());
        std::fs::remove_dir(&dir).unwrap();
    }
}
