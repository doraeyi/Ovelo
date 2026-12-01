//! 把 `assets/ovelo.ico` 與 manifest 編進 ovelo.exe 與 ovelo-settings.exe（檔案總管、工作列、系統匣都用它）。
//!
//! 用 Windows SDK 的 rc.exe 編資源，不引入 embed-resource 之類的 crate。找不到 rc.exe 時只警告：
//! 程式照樣能編，圖示退回系統預設。

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    // 已經載入 MSVC 環境（scripts/dev-env.ps1）時 PATH 上就有
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<_> = std::fs::read_dir(kits).ok()?.flatten().map(|e| e.path()).collect();
    versions.sort();
    versions.into_iter().rev().map(|v| v.join(r"x64\rc.exe")).find(|p| p.exists())
}

fn main() {
    println!("cargo:rerun-if-changed=assets/ovelo.rc");
    println!("cargo:rerun-if-changed=assets/ovelo.ico");
    println!("cargo:rerun-if-changed=assets/ovelo.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=找不到 rc.exe，執行檔不會有 Ovelo 圖示");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ovelo.res");
    let ok = Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("assets/ovelo.rc")
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        println!("cargo:rustc-link-arg-bins={}", out.display());
    } else {
        println!("cargo:warning=rc.exe 編譯資源失敗，執行檔不會有 Ovelo 圖示");
    }
}
