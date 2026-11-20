//! 繪圖工具：模組只用這裡提供的顏色與文字樣式，整個 Ovelo 的外觀才會一致，主題也能統一切換。
//!
//! 所有 brush 與 text format 由核心預先建立（[`Resources`]），繪製時不建立任何物件；
//! 文字轉成 UTF-16 時重用同一塊緩衝區，緩衝區長到夠大之後就不再配置記憶體。

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory, IDWriteTextFormat,
};
use windows::core::{HSTRING, Result, w};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// 主題顏色（0xRRGGBB）。由設定檔 `[appearance]` 決定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub background: u32,
    pub surface: u32,
    pub text: u32,
    pub text_dim: u32,
    pub accent: u32,
    pub danger: u32,
    /// 膠囊外圈的細邊框，讓膠囊在深色背景上也看得清楚。設成和 background 一樣即可關閉。
    pub border: u32,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            background: 0x0E0E12,
            surface: 0x1C1C22,
            text: 0xF4F4F6,
            text_dim: 0x9A9AA6,
            accent: 0x34D399,
            danger: 0xF87171,
            border: 0x34343E,
        }
    }
}

/// 語意化的顏色，對應到 [`Theme`] 的欄位。模組不直接寫死 RGB。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Background,
    /// 比背景亮一階，用於卡片、按鈕底色。
    Surface,
    Text,
    TextDim,
    Accent,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStyle {
    /// 大數字，例如時鐘（40 DIP）。
    Display,
    /// 標題（16 DIP，半粗體）。
    Title,
    /// 內文（13 DIP）。
    Body,
    /// 標籤、按鈕文字（13 DIP，半粗體）。
    Label,
    /// 輔助說明（11.5 DIP）。
    Small,
    /// Segoe Fluent Icons 圖示字（16 DIP）。
    Icon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Leading,
    Center,
    Trailing,
}

pub const fn rgb(c: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((c >> 16) & 0xFF) as f32 / 255.0,
        g: ((c >> 8) & 0xFF) as f32 / 255.0,
        b: (c & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

/// 核心預先建立的繪圖資源。文字樣式以 DIP 定義，與 DPI 無關，只建一次；brush 隨主題重建。
pub struct Resources {
    brushes: [ID2D1SolidColorBrush; 6],
    formats: [IDWriteTextFormat; 6],
}

fn text_format(dwrite: &IDWriteFactory, family: &HSTRING, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<IDWriteTextFormat> {
    unsafe {
        let f = dwrite.CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-TW"),
        )?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        // 超出範圍時以「…」結尾，而不是硬切在半個字上
        let ellipsis = dwrite.CreateEllipsisTrimmingSign(&f)?;
        let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
        f.SetTrimming(&trimming, &ellipsis)?;
        Ok(f)
    }
}

impl Resources {
    /// 由核心呼叫。`dc` 只用來建立 brush（同一個 D2D 裝置的所有 context 都能共用）。
    #[doc(hidden)]
    pub fn new(dc: &ID2D1DeviceContext, dwrite: &IDWriteFactory, theme: &Theme) -> Result<Self> {
        let text = HSTRING::from("Segoe UI Variable Text");
        let display = HSTRING::from("Segoe UI Variable Display");
        let icons = HSTRING::from("Segoe Fluent Icons");
        Ok(Resources {
            brushes: Self::make_brushes(dc, theme)?,
            formats: [
                text_format(dwrite, &display, 40.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                text_format(dwrite, &text, 16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                text_format(dwrite, &text, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                text_format(dwrite, &text, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                text_format(dwrite, &text, 11.5, DWRITE_FONT_WEIGHT_NORMAL)?,
                text_format(dwrite, &icons, 16.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            ],
        })
    }

    /// 主題改變時由核心呼叫。
    #[doc(hidden)]
    pub fn set_theme(&mut self, dc: &ID2D1DeviceContext, theme: &Theme) -> Result<()> {
        self.brushes = Self::make_brushes(dc, theme)?;
        Ok(())
    }

    fn make_brushes(dc: &ID2D1DeviceContext, t: &Theme) -> Result<[ID2D1SolidColorBrush; 6]> {
        let b = |c: u32| unsafe { dc.CreateSolidColorBrush(&rgb(c), None) };
        Ok([b(t.background)?, b(t.surface)?, b(t.text)?, b(t.text_dim)?, b(t.accent)?, b(t.danger)?])
    }

    pub fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        &self.brushes[c as usize]
    }

    fn format(&self, s: TextStyle) -> &IDWriteTextFormat {
        &self.formats[s as usize]
    }
}

/// 模組的畫布。座標原點是模組左上角，單位 DIP。
pub struct Canvas<'a> {
    dc: &'a ID2D1DeviceContext,
    res: &'a Resources,
    origin_x: f32,
    origin_y: f32,
    size: Size,
    scratch: &'a mut Vec<u16>,
}

impl<'a> Canvas<'a> {
    /// 由核心呼叫。`dc` 的 DPI 必須已設定好，`origin` 為模組在 surface 上的位置（DIP）。
    #[doc(hidden)]
    pub fn new(
        dc: &'a ID2D1DeviceContext,
        res: &'a Resources,
        origin_x: f32,
        origin_y: f32,
        size: Size,
        scratch: &'a mut Vec<u16>,
    ) -> Self {
        Canvas { dc, res, origin_x, origin_y, size, scratch }
    }

    pub fn size(&self) -> Size {
        self.size
    }

    fn d2d_rect(&self, r: Rect) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.origin_x + r.x,
            top: self.origin_y + r.y,
            right: self.origin_x + r.x + r.w,
            bottom: self.origin_y + r.y + r.h,
        }
    }

    /// 填滿矩形，`radius` > 0 時為圓角矩形。
    pub fn fill(&mut self, r: Rect, color: Color, radius: f32) {
        let rect = self.d2d_rect(r);
        let brush = self.res.brush(color);
        unsafe {
            if radius > 0.0 {
                self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, brush);
            } else {
                self.dc.FillRectangle(&rect, brush);
            }
        }
    }

    /// 在矩形內畫一行文字（垂直置中，超出範圍會被裁掉）。
    pub fn text(&mut self, s: &str, r: Rect, style: TextStyle, color: Color, align: Align) {
        self.scratch.clear();
        self.scratch.extend(s.encode_utf16());
        let format = self.res.format(style);
        let rect = self.d2d_rect(r);
        unsafe {
            let _ = format.SetTextAlignment(match align {
                Align::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            self.dc.DrawText(
                self.scratch.as_slice(),
                format,
                &rect,
                self.res.brush(color),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 進階用途：直接使用 Direct2D。座標要自己加上 [`Canvas::origin`]，單位 DIP。
    pub fn d2d(&self) -> &ID2D1DeviceContext {
        self.dc
    }

    pub fn origin(&self) -> (f32, f32) {
        (self.origin_x, self.origin_y)
    }

    pub fn resources(&self) -> &Resources {
        self.res
    }
}
