//! 純邏輯：Apple proximity pairing 解析、裝置狀態合併、提示文字。不碰系統 API，全部可以單元測試。

use std::fmt::Write as _;

/// Apple 的藍牙 SIG 公司代碼。
pub const APPLE: u16 = 0x004C;
/// proximity pairing 訊息類型（AirPods 開盒、戴上時廣播的電量訊息）。
pub const PROXIMITY_PAIRING: u8 = 0x07;

/// AirPods 單一部位：電量（0–100，None＝不知道，例如放在盒子外太遠或沒裝）與是否充電中。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub level: Option<u8>,
    pub charging: bool,
}

/// 一則 proximity pairing 解析出來的電量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pods {
    /// 型號（與 PnP 硬體 ID 的 PID 相同，例如 AirPods Pro 2 USB-C 是 0x2024）。
    pub model: u16,
    pub left: Part,
    pub right: Part,
    pub case: Part,
}

/// 解析 Apple 製造商資料（不含公司代碼的 2 bytes）。不是 proximity pairing 或長度不夠時回傳 None。
///
/// 格式（社群逆向，AirPodsDesktop、OpenPods 相同）：
/// `[0]=0x07 [1]=長度 [2]=0x01 [3..5]=型號(小端) [5]=狀態 [6]=左右電量 nibble [7]=充電旗標(高) | 盒電量(低)`
/// 狀態 bit5（0x20）為 0 時「發出廣播的是左耳」，電量高低 nibble 要對調。電量 0–10 代表 0–100%，15 代表未知。
/// 充電盒蓋子打開時回傳蓋子位元組（d[8]），蓋著或看不出來時回傳 None。
/// 第 3 位元 = 1 表示蓋著（實測：開盒 0x11、0x31、0x51，關盒 0x39、0x59、0x5A）。
/// 注意：耳機戴在耳上時也是「開」（0x11），要搭配「有充電盒電量」才代表盒子真的打開。
pub fn lid_open(d: &[u8]) -> Option<u8> {
    let lid = *d.get(8)?;
    (d.first() == Some(&PROXIMITY_PAIRING) && lid & 0x08 == 0).then_some(lid)
}

/// 有沒有任何一耳戴在耳上：狀態位元組 d[5] 的 bit1（發廣播的那耳）與 bit3（另一耳）。
/// 實測：單耳戴著 0x02，拿下 0x00，收在盒裡 0x11／0x14／0x15／0x34／0x71／0x75。
pub fn in_ear(d: &[u8]) -> Option<bool> {
    (d.len() > 5 && d[0] == PROXIMITY_PAIRING).then(|| d[5] & 0x0A != 0)
}

pub fn parse_proximity(d: &[u8]) -> Option<Pods> {
    if d.len() < 8 || d[0] != PROXIMITY_PAIRING || d[2] != 0x01 {
        return None;
    }
    // 實機（AirPods Pro 2 USB-C）送 `24 20`，對應硬體 ID 的 PID 0x2024：小端序
    let model = u16::from_le_bytes([d[3], d[4]]);
    let flip = d[5] & 0x20 == 0;
    let (hi, lo) = (d[6] >> 4, d[6] & 0x0f);
    let (l, r) = if flip { (hi, lo) } else { (lo, hi) };
    let flags = d[7] >> 4;
    let (lbit, rbit) = if flip { (0b0010, 0b0001) } else { (0b0001, 0b0010) };
    let level = |n: u8| (n <= 10).then_some(n * 10);
    Some(Pods {
        model,
        left: Part { level: level(l), charging: flags & lbit != 0 },
        right: Part { level: level(r), charging: flags & rbit != 0 },
        case: Part { level: level(d[7] & 0x0f), charging: flags & 0b0100 != 0 },
    })
}

/// 從 PnP 裝置 ID（例如 `BTHENUM\{...}_VID&0001004C_PID&2024\...`）取出 Apple 的 PID。不是 Apple 裝置時回傳 None。
pub fn apple_pid(instance_id: &str) -> Option<u16> {
    let upper = instance_id.as_bytes();
    let pos = find_ci(upper, b"_VID&0001004C_PID&")?;
    let hex = instance_id.get(pos + 18..pos + 22)?;
    u16::from_str_radix(hex, 16).ok()
}

fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle))
}

/// 裝置種類，決定圖示與能不能從 Ovelo 連線。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Other,
    Audio,
    Keyboard,
    Mouse,
    Phone,
}

impl Kind {
    /// 由傳統藍牙的 Class of Device（主類別、次類別）或 BLE 外觀類別判斷。
    pub fn from_class(major: Option<u32>, minor: Option<u32>, le_category: Option<u32>) -> Kind {
        match (major, le_category) {
            (Some(4), _) => Kind::Audio,
            (Some(2), _) => Kind::Phone,
            // 周邊：次類別 bit4–5 = 鍵盤（01）、指標裝置（10）
            (Some(5), _) => match minor.unwrap_or(0) & 0x30 {
                0x10 | 0x30 => Kind::Keyboard,
                0x20 => Kind::Mouse,
                _ => Kind::Other,
            },
            // BLE Appearance 類別：0x01 手機、0x0F HID（再細分不到，當滑鼠）、0x25/0x26 耳機與音訊
            (_, Some(0x01)) => Kind::Phone,
            (_, Some(0x0F)) => Kind::Mouse,
            (_, Some(0x25 | 0x26 | 0x21)) => Kind::Audio,
            _ => Kind::Other,
        }
    }

    /// Segoe Fluent Icons 字碼。
    pub fn glyph(self) -> &'static str {
        match self {
            Kind::Audio => "\u{E7F6}",
            Kind::Keyboard => "\u{E765}",
            Kind::Mouse => "\u{E962}",
            Kind::Phone => "\u{E8EA}",
            Kind::Other => "\u{E702}",
        }
    }
}

/// 把電量寫成「左 80% 右 75% 盒 40%」。不知道的部位略過；充電中加「⚡」。
pub fn write_pods(out: &mut String, p: &Pods) {
    for (name, part) in [("左", p.left), ("右", p.right), ("盒", p.case)] {
        if let Some(l) = part.level {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            let _ = write!(out, "{name} {l}%");
            if part.charging {
                // U+FE0E：單色顯示，不用彩色表情符號
                out.push_str("⚡\u{FE0E}");
            }
        }
    }
}

/// 即時活動文字：「AirPods 已連線 · 左 80% 右 75% 盒 40%」或「滑鼠 已連線 · 60%」。
pub fn activity(out: &mut String, name: &str, what: &str, battery: Option<u8>, pods: Option<&Pods>) {
    out.clear();
    let _ = write!(out, "{name} {what}");
    match (pods, battery) {
        (Some(p), _) if p.left.level.is_some() || p.right.level.is_some() || p.case.level.is_some() => {
            out.push_str(" · ");
            write_pods(out, p);
        }
        (_, Some(b)) => {
            let _ = write!(out, " · {b}%");
        }
        _ => {}
    }
}

/// 電量從「不低」掉到 `threshold` 以下時回傳 true（每次跌破只提示一次，回升到門檻以上才會再提示）。
/// 之前不知道電量（剛啟動、剛連上）不算跌破：剛連上的電量已經寫在「已連線」提示裡，重開 Ovelo 也不會重複提示。
pub fn crossed_low(before: Option<u8>, after: Option<u8>, threshold: u8) -> bool {
    matches!((before, after), (Some(b), Some(a)) if b > threshold && a <= threshold)
}

/// AirPods 兩耳中較低的電量（用來判斷電量偏低）。充電中的部位不算。
pub fn pods_low(p: &Pods) -> Option<u8> {
    [p.left, p.right].iter().filter(|x| !x.charging).filter_map(|x| x.level).min()
}

/// 畫面上用的裝置名稱。蘋果耳機支援「尋找」時，Windows 讀到的名稱後面會多一段「 - Find My」，對使用者沒有意義。
pub fn display_name(name: &str) -> &str {
    name.strip_suffix(" - Find My").filter(|n| !n.trim().is_empty()).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 實際格式範例：AirPods Pro 2（0x2024），右耳廣播（狀態 0x2B，bit5=1 不對調），
    // 電量位元組 0x88 → 左 80% 右 80%，0x54 → 充電旗標 0101（盒充電 + 左耳充電）、盒 40%
    const SAMPLE: [u8; 27] = [
        0x07, 0x19, 0x01, 0x24, 0x20, 0x2B, 0x87, 0x54, 0x00, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    #[test]
    fn names_drop_the_find_my_suffix() {
        assert_eq!(display_name("小明的 AirPods Pro - Find My"), "小明的 AirPods Pro");
        assert_eq!(display_name("AirPods Pro"), "AirPods Pro");
        assert_eq!(display_name("Find My Buds"), "Find My Buds");
        assert_eq!(display_name(" - Find My"), " - Find My", "不能變成空的");
    }

    #[test]
    fn parses_proximity_pairing() {
        let p = parse_proximity(&SAMPLE).unwrap();
        assert_eq!(p.model, 0x2024);
        // 不對調：低 nibble 是左（7 → 70%），高 nibble 是右（8 → 80%）
        assert_eq!(p.left, Part { level: Some(70), charging: true });
        assert_eq!(p.right, Part { level: Some(80), charging: false });
        assert_eq!(p.case, Part { level: Some(40), charging: true });
    }

    #[test]
    fn flips_when_broadcast_from_the_other_bud() {
        let mut d = SAMPLE;
        d[5] = 0x0B; // bit5 = 0 → 對調
        let p = parse_proximity(&d).unwrap();
        assert_eq!(p.left.level, Some(80));
        assert_eq!(p.right.level, Some(70));
        // 旗標 0101：對調時 bit0 是右耳、bit1 是左耳
        assert!(p.right.charging);
        assert!(!p.left.charging);
    }

    #[test]
    fn unknown_levels_and_bad_input() {
        let mut d = SAMPLE;
        d[6] = 0xF8; // 右耳不明
        d[7] = 0x0F; // 盒不明、都沒充電
        let p = parse_proximity(&d).unwrap();
        assert_eq!(p.right.level, None);
        assert_eq!(p.case, Part::default());
        assert!(parse_proximity(&SAMPLE[..5]).is_none());
        let mut other = SAMPLE;
        other[0] = 0x10; // nearby info，不是 proximity pairing
        assert!(parse_proximity(&other).is_none());
    }

    #[test]
    fn parses_real_capture() {
        // 2026-11-25 實機擷取：AirPods Pro 2 USB-C 兩耳都在盒內充電、盒 70%
        let d = [0x07, 0x19, 0x01, 0x24, 0x20, 0x75, 0xAA, 0xB7, 0x32, 0x00, 0x04];
        let p = parse_proximity(&d).unwrap();
        assert_eq!(p.model, 0x2024);
        assert_eq!(p.left, Part { level: Some(100), charging: true });
        assert_eq!(p.right, Part { level: Some(100), charging: true });
        assert_eq!(p.case, Part { level: Some(70), charging: false });
        // 子類型不是 0x01 的另一種 0x07 訊息（附近別的 Apple 裝置）不採用
        assert!(parse_proximity(&[0x07, 0x11, 0x06, 0x0C, 0x1D, 0x6A, 0xDC, 0x0C, 0x09]).is_none());
    }

    #[test]
    fn reads_apple_pid_from_instance_id() {
        let id = r"BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}_VID&0001004c_PID&2024\7&21fa2d13&0&AC0775E5BD0D_C00000000";
        assert_eq!(apple_pid(id), Some(0x2024));
        assert_eq!(apple_pid(r"BTHENUM\{0000111e}_LOCALMFG&005d\7&21fa2d13"), None);
    }

    #[test]
    fn activity_text() {
        let mut s = String::new();
        let p = parse_proximity(&SAMPLE).unwrap();
        activity(&mut s, "AirPods Pro", "已連線", Some(90), Some(&p));
        assert_eq!(s, "AirPods Pro 已連線 · 左 70%⚡\u{FE0E} 右 80% 盒 40%⚡\u{FE0E}");
        activity(&mut s, "滑鼠", "電量低", Some(15), None);
        assert_eq!(s, "滑鼠 電量低 · 15%");
        activity(&mut s, "鍵盤", "已中斷", None, None);
        assert_eq!(s, "鍵盤 已中斷");
    }

    #[test]
    fn low_battery_fires_once_per_crossing() {
        assert!(crossed_low(Some(25), Some(20), 20));
        assert!(!crossed_low(Some(20), Some(15), 20), "已經低過了不再提示");
        assert!(!crossed_low(None, Some(10), 20));
        assert!(!crossed_low(Some(30), None, 20));
    }

    #[test]
    fn device_kind_from_class() {
        assert_eq!(Kind::from_class(Some(4), Some(6), None), Kind::Audio);
        assert_eq!(Kind::from_class(Some(5), Some(0x40 | 0x20), None), Kind::Mouse);
        assert_eq!(Kind::from_class(Some(5), Some(0x10), None), Kind::Keyboard);
        assert_eq!(Kind::from_class(None, None, Some(0x0F)), Kind::Mouse);
        assert_eq!(Kind::from_class(None, None, None), Kind::Other);
    }

    #[test]
    fn lid() {
        let mut d = [0u8; 27];
        d[0] = PROXIMITY_PAIRING;
        for (byte, open) in [(0x11, true), (0x51, true), (0x58, false), (0x31, true)] {
            d[8] = byte;
            assert_eq!(lid_open(&d).is_some(), open, "{byte:02X}");
        }
        assert_eq!(lid_open(&d[..8]), None);
    }

    #[test]
    fn ear() {
        let mut d = [0u8; 27];
        d[0] = PROXIMITY_PAIRING;
        for (status, worn) in [(0x02, true), (0x00, false), (0x14, false), (0x75, false), (0x22, true)] {
            d[5] = status;
            assert_eq!(in_ear(&d), Some(worn), "{status:02X}");
        }
    }
}
