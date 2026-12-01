//! 不碰 Windows 的部分：App 名稱整理與顯示文字（可以直接測試）。

/// 正在使用麥克風、鏡頭的 App（已排序、不重複）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub mic: Vec<String>,
    pub cam: Vec<String>,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.mic.is_empty() && self.cam.is_empty()
    }
}

/// 登錄檔子機碼名稱 → 給人看的 App 名稱。
/// - 傳統桌面程式：`C:#Program Files#Google#Chrome#Application#chrome.exe` → `Chrome`
/// - 市集 App：`Microsoft.Teams_8wekyb3d8bbwe` → `Teams`
pub fn app_name(key: &str) -> String {
    let stem = if key.contains('#') {
        let file = key.rsplit('#').next().unwrap_or(key);
        file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file)
    } else {
        let pkg = key.split('_').next().unwrap_or(key);
        pkg.rsplit('.').next().unwrap_or(pkg)
    };
    let known = [
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("firefox", "Firefox"),
        ("ms-teams", "Teams"),
        ("msteams", "Teams"),
        ("teams", "Teams"),
        ("zoom", "Zoom"),
        ("discord", "Discord"),
        ("obs64", "OBS"),
        ("line", "LINE"),
        ("slack", "Slack"),
        ("webex", "Webex"),
        ("skype", "Skype"),
        ("windowscamera", "相機"),
        ("soundrecorder", "錄音機"),
    ];
    let lower = stem.to_ascii_lowercase();
    if let Some((_, n)) = known.iter().find(|(k, _)| *k == lower) {
        return (*n).to_owned();
    }
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => key.to_owned(),
    }
}

/// 收合膠囊右側標記：Segoe Fluent Icons 的麥克風（E720）、視訊（E714）。核心看到圖示字元會用圖示字型畫紅色。
pub fn badge(u: &Usage) -> &'static str {
    match (!u.mic.is_empty(), !u.cam.is_empty()) {
        (true, true) => "\u{E714}\u{E720}",
        (true, false) => "\u{E720}",
        (false, true) => "\u{E714}",
        (false, false) => "",
    }
}

/// 新開始使用的裝置與 App，給即時活動用。沒有新開始的就是 None（停止使用不提示）。
pub fn started(old: &Usage, new: &Usage) -> Option<String> {
    let fresh = |o: &[String], n: &[String]| n.iter().filter(|a| !o.contains(a)).cloned().collect::<Vec<_>>();
    let (cam, mic) = (fresh(&old.cam, &new.cam), fresh(&old.mic, &new.mic));
    let part = |what: &str, apps: &[String]| format!("{what}使用中・{}", apps.join("、"));
    match (cam.is_empty(), mic.is_empty()) {
        (true, true) => None,
        (false, true) => Some(part("鏡頭", &cam)),
        (true, false) => Some(part("麥克風", &mic)),
        (false, false) => {
            let mut apps = cam;
            for a in mic {
                if !apps.contains(&a) {
                    apps.push(a);
                }
            }
            Some(part("鏡頭與麥克風", &apps))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_registry_keys() {
        assert_eq!(app_name("C:#Program Files#Google#Chrome#Application#chrome.exe"), "Chrome");
        assert_eq!(app_name("C:#Users#x#AppData#Local#Discord#app-1.0#Discord.exe"), "Discord");
        assert_eq!(app_name("C:#Tools#myrecorder.exe"), "Myrecorder");
        assert_eq!(app_name("MSTeams_8wekyb3d8bbwe"), "Teams");
        assert_eq!(app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe"), "相機");
    }

    #[test]
    fn badge_and_start_messages() {
        let none = Usage::default();
        let mic = Usage { mic: vec!["Teams".into()], cam: vec![] };
        let both = Usage { mic: vec!["Teams".into()], cam: vec!["Teams".into()] };
        assert_eq!(badge(&none), "");
        assert_eq!(badge(&mic), "\u{E720}");
        assert_eq!(started(&none, &mic).as_deref(), Some("麥克風使用中・Teams"));
        assert_eq!(started(&mic, &both).as_deref(), Some("鏡頭使用中・Teams"));
        assert_eq!(started(&none, &both).as_deref(), Some("鏡頭與麥克風使用中・Teams"));
        assert_eq!(started(&both, &none), None, "停止使用不提示");
    }
}
