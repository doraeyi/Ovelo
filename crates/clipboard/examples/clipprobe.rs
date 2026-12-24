//! 驗證剪貼簿讀寫，**不碰使用者的剪貼簿**：先把這個行程搬到自己新建的 window station
//! （每個 window station 有自己的剪貼簿），搬不過去就直接結束。
//!
//! `cargo run -p ovelo-clipboard --example clipprobe`

use std::time::Instant;

use ovelo_clipboard::worker::Clip;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

unsafe fn set(format: u32, bytes: &[u8]) {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), GlobalLock(h).cast(), bytes.len());
        let _ = GlobalUnlock(h);
        SetClipboardData(format, Some(HANDLE(h.0))).unwrap();
    }
}

fn main() {
    unsafe {
        const ALL: u32 = 0x37F; // WINSTA_ALL_ACCESS
        let station = CreateWindowStationW(PCWSTR::null(), 0, ALL, None).expect("建立 window station");
        SetProcessWindowStation(station).expect("切換 window station（失敗就不能往下測）");
        let desk = CreateDesktopW(w!("Default"), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), 0x1FF, None).expect("建立桌面");
        SetThreadDesktop(desk).expect("切換桌面");
        // 不具名的 window station 在同一個登入工作階段是共用的：只接受空的，或這支探針／模組自己留下的內容
        let ours = [w!("Ovelo clipprobe"), w!("Ovelo Clipboard History")];
        let left = ours.iter().any(|n| IsClipboardFormatAvailable(RegisterClipboardFormatW(*n)).is_ok());
        assert!(CountClipboardFormats() == 0 || left, "別的程式在用這個 window station，不測");

        let owner = CreateWindowExW(Default::default(), w!("STATIC"), None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
            .expect("建立視窗");
        AddClipboardFormatListener(owner).expect("註冊監聽");
        let mut clip = Clip::new();
        let put = |text: &str, extra: Option<(PCWSTR, &[u8])>| {
            OpenClipboard(Some(owner)).unwrap();
            EmptyClipboard().unwrap();
            let u: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            set(13, &u);
            set(RegisterClipboardFormatW(ours[0]), &[1]);
            if let Some((name, data)) = extra {
                set(RegisterClipboardFormatW(name), data);
            }
            CloseClipboard().unwrap();
        };
        put("一般文字", None);
        assert!(clip.read().as_deref() == Some("一般文字"));
        assert!(clip.read().is_none(), "內容沒變就不重讀");
        println!("一般文字：OK");
        for (name, data, ok) in [
            (w!("ExcludeClipboardContentFromMonitorProcessing"), &[1u8][..], false),
            (w!("Clipboard Viewer Ignore"), &[1][..], false),
            (w!("CanIncludeInClipboardHistory"), &[0, 0, 0, 0][..], false),
            (w!("CanIncludeInClipboardHistory"), &[1, 0, 0, 0][..], true),
        ] {
            put("敏感", Some((name, data)));
            assert_eq!(clip.read().is_some(), ok);
            println!("{} {data:?}：{}", name.display(), if ok { "記錄" } else { "略過" });
        }
        assert!(clip.write("寫回"));
        assert!(clip.read().is_none(), "自己寫回的不記錄");
        OpenClipboard(None).unwrap();
        assert!(IsClipboardFormatAvailable(13).is_ok());
        CloseClipboard().unwrap();
        println!("寫回、不重複記錄：OK");

        // 剪貼簿被占用（對方用自己的視窗或 NULL 打開）：要在次數上限內放棄，而且不能把對方的關掉
        put("占用測試", None);
        for holder in [Some(owner), None] {
            OpenClipboard(holder).unwrap();
            let t = Instant::now();
            let got = std::thread::spawn(|| Clip::new().read().is_some()).join().unwrap();
            println!("被占用（{}）：{} ms 後{}", if holder.is_some() { "視窗" } else { "NULL" }, t.elapsed().as_millis(), if got { "讀到" } else { "放棄" });
            println!("  對方還開著：{}", CloseClipboard().is_ok());
        }

        OpenClipboard(Some(owner)).unwrap();
        EmptyClipboard().unwrap();
        CloseClipboard().unwrap();
        let mut msg = MSG::default();
        let mut n = 0;
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            n += u32::from(msg.message == WM_CLIPBOARDUPDATE);
        }
        println!("WM_CLIPBOARDUPDATE 收到 {n} 次（改了 8 次）");
    }
}
