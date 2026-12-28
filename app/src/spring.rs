//! 彈簧動畫：把阻尼彈簧曲線預先算成數段三次曲線，交給 DirectComposition 在 DWM 裡執行。
//!
//! 我們的執行緒只在「動畫開始」那一刻算一次（約幾微秒），之後每一幀都由系統合成器計算，
//! 不佔用 Ovelo 的 CPU。

use windows::Win32::Graphics::DirectComposition::IDCompositionAnimation;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::{BOOL, Result};

/// 每段動畫切成幾段三次曲線。用 Hermite 插值（位置與速度都連續），24 段肉眼看不出誤差。
const SEGMENTS: usize = 24;

/// 視為「已停止」的誤差門檻（相對於總位移）。
const SETTLE_EPS: f32 = 0.001;

/// Windows 的「動畫效果」有沒有開（設定 → 協助工具 → 視覺效果）。有些人看到動畫會頭暈，關掉時我們也不動。
/// 每次動畫開始時問一次：只是讀一個系統旗標，不用監聽設定改變，改了之後下一次動畫就照新的做。
pub fn motion_on() -> bool {
    let mut on = BOOL(1);
    // 讀不到時照常播動畫
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

/// 正規化的阻尼彈簧：t = 0 時位置 0、速度 0，最後停在 1。
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    zeta: f32,
    omega: f32,
    settle: f32,
}

impl Spring {
    /// `response`：彈簧週期（秒），越小越快。`damping`：阻尼比，1.0 為不回彈，越小回彈越明顯。
    pub fn new(response: f32, damping: f32) -> Self {
        let mut s = Spring {
            zeta: damping.clamp(0.05, 1.0),
            omega: std::f32::consts::TAU / response,
            settle: 0.0,
        };
        s.settle = s.compute_settle();
        s
    }

    /// 一步到位（1 毫秒內走完）：系統關掉動畫效果時用。照樣走一般的動畫流程，中途打斷、結束計時器都不必另外處理。
    pub const fn jump() -> Self {
        Spring { zeta: 1.0, omega: 10_000.0, settle: 0.001 }
    }

    pub fn settle_time(&self) -> f32 {
        self.settle
    }

    /// 位置（0 → 1）
    pub fn pos(&self, t: f32) -> f32 {
        let (z, w) = (self.zeta, self.omega);
        if z >= 1.0 {
            1.0 - (-w * t).exp() * (1.0 + w * t)
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * t).exp();
            1.0 - e * ((wd * t).cos() + (z * w / wd) * (wd * t).sin())
        }
    }

    /// 速度（位置對時間的導數，單位：每秒）
    pub fn vel(&self, t: f32) -> f32 {
        let (z, w) = (self.zeta, self.omega);
        if z >= 1.0 {
            w * w * t * (-w * t).exp()
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            (-z * w * t).exp() * (w * w / wd) * (wd * t).sin()
        }
    }

    /// 找出彈簧「停下來」的時間：之後位置和速度都在誤差內。只在建立彈簧時算一次。
    fn compute_settle(&self) -> f32 {
        const DT: f32 = 0.001;
        let mut last_moving = 0.0;
        let mut t = 0.0;
        while t < 3.0 {
            if (1.0 - self.pos(t)).abs() > SETTLE_EPS || self.vel(t).abs() > SETTLE_EPS * self.omega {
                last_moving = t;
            }
            t += DT;
        }
        last_moving + DT
    }
}

/// 一個屬性的一次動畫：從 `from` 走到 `to`，延遲 `delay` 秒後開始。
#[derive(Clone, Copy, Debug)]
pub struct Track {
    pub from: f32,
    pub to: f32,
    pub delay: f32,
    pub spring: Spring,
}

impl Track {
    /// 靜止在某個值的軌道（初始狀態用）。
    pub fn still(value: f32, spring: Spring) -> Self {
        Track { from: value, to: value, delay: 0.0, spring }
    }

    /// 動畫開始後第 `t` 秒的值。用來在動畫被中途打斷時，從目前位置接續。
    pub fn value_at(&self, t: f32) -> f32 {
        let t = t - self.delay;
        if t <= 0.0 {
            self.from
        } else if t >= self.spring.settle_time() {
            self.to
        } else {
            self.from + (self.to - self.from) * self.spring.pos(t)
        }
    }

    /// 動畫完全結束的時間（秒）。
    pub fn end_time(&self) -> f32 {
        self.delay + self.spring.settle_time()
    }

    /// 把這條軌道寫進 DirectComposition 動畫物件，所有值再加上 `offset`
    /// （內層裁切比外層內縮一個邊框寬度，用同一條軌道加位移即可）。物件會先 Reset，可重複使用。
    pub fn write_to(&self, anim: &IDCompositionAnimation, offset: f32) -> Result<()> {
        let shifted = Track { from: self.from + offset, to: self.to + offset, ..*self };
        shifted.write_unshifted(anim)
    }

    fn write_unshifted(&self, anim: &IDCompositionAnimation) -> Result<()> {
        unsafe {
            anim.Reset()?;
            if self.delay > 0.0 {
                anim.AddCubic(0.0, self.from, 0.0, 0.0, 0.0)?;
            }
            let span = self.to - self.from;
            let total = self.spring.settle_time();
            let h = total / SEGMENTS as f32;
            for i in 0..SEGMENTS {
                let t0 = h * i as f32;
                let t1 = t0 + h;
                let p0 = self.from + span * self.spring.pos(t0);
                let p1 = self.from + span * self.spring.pos(t1);
                let m0 = span * self.spring.vel(t0);
                let m1 = span * self.spring.vel(t1);
                // Hermite 轉成 a + b·s + c·s² + d·s³（s 為該段內經過的秒數）
                let c = (3.0 * (p1 - p0) / h - 2.0 * m0 - m1) / h;
                let d = (2.0 * (p0 - p1) / h + m0 + m1) / (h * h);
                anim.AddCubic(f64::from(self.delay + t0), p0, m0, c, d)?;
            }
            anim.End(f64::from(self.delay + total), self.to)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_is_at_the_end_within_one_frame() {
        let t = Track { from: 10.0, to: 200.0, delay: 0.0, spring: Spring::jump() };
        assert_eq!(t.value_at(0.002), 200.0);
        assert!(t.end_time() < 0.002);
        assert!((Spring::jump().pos(0.001) - 1.0).abs() < SETTLE_EPS);
    }

    #[test]
    fn spring_starts_at_zero_and_settles_at_one() {
        for &(resp, damp) in &[(0.45, 0.75), (0.35, 1.0), (0.3, 0.5)] {
            let s = Spring::new(resp, damp);
            assert!(s.pos(0.0).abs() < 1e-6);
            assert!(s.vel(0.0).abs() < 1e-3);
            let end = s.settle_time();
            assert!(end > 0.05 && end < 3.0, "settle {end}");
            assert!((s.pos(end) - 1.0).abs() <= SETTLE_EPS * 1.5);
        }
    }

    #[test]
    fn velocity_matches_numeric_derivative() {
        let s = Spring::new(0.45, 0.75);
        for i in 1..50 {
            let t = i as f32 * 0.01;
            let numeric = (s.pos(t + 1e-4) - s.pos(t - 1e-4)) / 2e-4;
            assert!((numeric - s.vel(t)).abs() < 0.05, "t={t} {numeric} vs {}", s.vel(t));
        }
    }

    #[test]
    fn track_interrupt_continues_from_current_value() {
        let s = Spring::new(0.45, 0.75);
        let t = Track { from: 10.0, to: 110.0, delay: 0.05, spring: s };
        assert_eq!(t.value_at(0.0), 10.0);
        assert_eq!(t.value_at(0.04), 10.0);
        assert_eq!(t.value_at(10.0), 110.0);
        let mid = t.value_at(0.2);
        assert!(mid > 10.0 && mid < 130.0);
    }
}
