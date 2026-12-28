//! 繪圖工具：模組只用這裡提供的顏色與文字樣式，整個 Ovelo 的外觀才會一致，主題也能統一切換。
//!
//! 所有 brush 與 text format 由核心預先建立（[`Resources`]），繪製時不建立任何物件；
//! 文字轉成 UTF-16 時重用同一塊緩衝區，緩衝區長到夠大之後就不再配置記憶體。

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, ID2D1BitmapBrush1, ID2D1DeviceContext, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows_numerics::Vector2;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::Matrix3x2;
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

/// WCAG 的相對亮度（0–1）。
fn luminance(c: u32) -> f32 {
    let channel = |shift: u32| {
        let v = ((c >> shift) & 0xFF) as f32 / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// 兩個顏色的對比（1–21）。小字要 4.5 以上才清楚。
pub fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Theme {
    /// 是不是淺色底（文字比背景暗）。
    pub fn is_light(&self) -> bool {
        luminance(self.background) > luminance(self.text)
    }

    /// 強調色、警示色、模式顏色是照深色底挑的亮色，放在淺色底上會看不清楚：
    /// 淺色主題時把同一個色相調暗到小字也讀得到。深色主題原封不動，畫的就是設定檔寫的顏色。
    pub fn readable(&self, color: u32) -> u32 {
        if !self.is_light() {
            return color;
        }
        let mut c = color;
        while c != 0 && contrast(c, self.background).min(contrast(c, self.surface)) < 4.5 {
            let scale = |shift: u32| (((c >> shift) & 0xFF) * 24 / 25) << shift;
            c = scale(16) | scale(8) | scale(0);
        }
        c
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

/// [`Canvas::ring`] 一整圈分成幾段。64 段在 40 DIP 的圓環上看不出折角。
pub const RING_SEGMENTS: u32 = 64;

/// 一行文字最多畫前面幾個 UTF-16 單元；最寬的面板用最小的字也放不下這麼多。
const MAX_TEXT: usize = 1024;

/// 核心預先建立的繪圖資源。文字樣式以 DIP 定義，與 DPI 無關，只建一次；brush 隨主題重建。
pub struct Resources {
    brushes: [ID2D1SolidColorBrush; 6],
    formats: [IDWriteTextFormat; 6],
    /// 圓頭線條（[`Canvas::ring`] 的弧線用），建立一次重複使用。
    round: ID2D1StrokeStyle,
    /// 每次建立（也就是每個繪圖裝置）都不同。[`Image`] 用它判斷快取的 D2D 點陣圖是否還屬於目前的裝置。
    generation: u64,
}

/// 每建立一組 [`Resources`] 就加一；從 1 開始，0 代表「還沒上傳過」。
static GENERATION: AtomicU64 = AtomicU64::new(1);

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
            round: unsafe {
                let props = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    ..Default::default()
                };
                dc.GetFactory()?.CreateStrokeStyle(&props, None)?
            },
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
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
        Ok([b(t.background)?, b(t.surface)?, b(t.text)?, b(t.text_dim)?, b(t.readable(t.accent))?, b(t.readable(t.danger))?])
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

    /// 在矩形內畫一行文字（垂直置中，超出範圍會被裁掉）。表情符號用彩色字型；
    /// 文字裡有 U+FE0E（文字樣式選擇符）時整行用單色，介面自己的圖示（例如計時器的 ⏱）才會和其他圖示一致。
    pub fn text(&mut self, s: &str, r: Rect, style: TextStyle, color: Color, align: Align) {
        self.scratch.clear();
        // 只有一行，後面的看不到；整段都排版的話，貼上一萬字就要十幾毫秒
        self.scratch.extend(s.encode_utf16().take(MAX_TEXT));
        // 字型本身不理會 U+FE0E，要自己關掉彩色
        let options = if self.scratch.contains(&0xFE0E) {
            D2D1_DRAW_TEXT_OPTIONS_CLIP
        } else {
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
        };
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
                options,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 之後畫的東西都位移 (`dx`, `dy`)，直到這次 `draw` 結束。`size` 不變。
    pub fn shift(&mut self, dx: f32, dy: f32) {
        self.origin_x += dx;
        self.origin_y += dy;
    }

    /// 畫點陣圖，縮放填滿 `r`；`radius` > 0 時裁成圓角。
    ///
    /// 第一次畫（或繪圖裝置重建後第一次畫）時才把像素上傳成 D2D 點陣圖並快取在 `img` 裡，
    /// 之後每次只是設定 brush 的變換再填色，不建立任何物件。上傳失敗時什麼都不畫。
    pub fn image(&mut self, img: &mut Image, r: Rect, radius: f32) {
        let scale = (r.w / img.width as f32, r.h / img.height as f32);
        self.draw_image(img, r, radius, scale, (0.0, 0.0));
    }

    /// 和 [`Canvas::image`] 一樣，但維持圖片的比例：放大到蓋滿 `r`，置中、裁掉多出來的部分。
    pub fn image_cover(&mut self, img: &mut Image, r: Rect, radius: f32) {
        let (s, dx, dy) = cover(img.width as f32, img.height as f32, r.w, r.h);
        self.draw_image(img, r, radius, (s, s), (dx, dy));
    }

    fn draw_image(&mut self, img: &mut Image, r: Rect, radius: f32, (sx, sy): (f32, f32), (dx, dy): (f32, f32)) {
        let generation = self.res.generation;
        if img.cache.as_ref().is_none_or(|(g, _)| *g != generation) {
            // 舊裝置的 brush 先放掉，再建新的
            img.cache = None;
            match img.upload(self.dc) {
                Ok(brush) => img.cache = Some((generation, brush)),
                Err(_) => return,
            }
        }
        let Some((_, brush)) = img.cache.as_ref() else { return };
        let rect = self.d2d_rect(r);
        // 點陣圖以 96 DPI 建立，1 像素 = 1 DIP；縮放到目標矩形
        let m = Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: rect.left + dx, M32: rect.top + dy };
        unsafe {
            brush.SetTransform(&m);
            if radius > 0.0 {
                self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, brush);
            } else {
                self.dc.FillRectangle(&rect, brush);
            }
        }
    }

    /// 圓環進度（例如電量）：以 `center`（模組座標）為圓心、`radius` 為半徑，先畫一整圈 `track` 色的底環，
    /// 再從 12 點鐘方向順時針畫 `fraction`（0–1）的 `color` 弧線，線寬 `thickness`。
    ///
    /// 弧線用固定段數（一圈 [`RING_SEGMENTS`] 段）的圓頭短線組成，不建立 path geometry，繪製時不配置任何物件。
    pub fn ring(&mut self, center: (f32, f32), radius: f32, thickness: f32, fraction: f32, color: Color, track: Color) {
        let (ox, oy) = (self.origin_x + center.0, self.origin_y + center.1);
        let ellipse = D2D1_ELLIPSE { point: Vector2 { X: ox, Y: oy }, radiusX: radius, radiusY: radius };
        unsafe {
            self.dc.DrawEllipse(&ellipse, self.res.brush(track), thickness, None);
        }
        let f = fraction.clamp(0.0, 1.0);
        let n = (f * RING_SEGMENTS as f32).ceil() as u32;
        if n == 0 {
            return;
        }
        let brush = self.res.brush(color);
        let end = f * std::f32::consts::TAU;
        let point = |a: f32| Vector2 { X: ox + radius * a.sin(), Y: oy - radius * a.cos() };
        let mut prev = point(0.0);
        for i in 1..=n {
            let a = (i as f32 / n as f32) * end;
            let next = point(a);
            unsafe {
                self.dc.DrawLine(prev, next, brush, thickness, &self.res.round);
            }
            prev = next;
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

/// 模組持有的點陣圖（例如專輯封面）。
///
/// 像素留在 CPU 記憶體（premultiplied BGRA），由 [`Canvas::image`] 在第一次畫時上傳成 D2D 點陣圖並快取。
/// 顯示卡驅動重置、核心重建繪圖裝置後，下次畫時會自動用保留的像素重新上傳，模組不需要處理。
///
/// `Image` 不能跨執行緒傳遞（裡面快取了 D2D 物件）：背景執行緒解碼後請傳像素 `Vec<u8>`，
/// 回到主執行緒再用 [`Image::from_bgra`] 建立。解碼請用 WIC，並先縮到顯示所需的像素大小，
/// 例如 `GUID_WICPixelFormat32bppPBGRA`。
pub struct Image {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    cache: Option<(u64, ID2D1BitmapBrush1)>,
}

impl Image {
    /// `pixels` 為 premultiplied BGRA、每列 `width * 4` 位元組。長度不符或大小為 0 時回傳 `None`。
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return None;
        }
        Some(Image { width, height, pixels, cache: None })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    fn upload(&self, dc: &ID2D1DeviceContext) -> Result<ID2D1BitmapBrush1> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        };
        unsafe {
            let bitmap = dc.CreateBitmap(
                D2D_SIZE_U { width: self.width, height: self.height },
                Some(self.pixels.as_ptr().cast()),
                self.width * 4,
                &props,
            )?;
            dc.CreateBitmapBrush(&bitmap, Some(&brush_props), None)
        }
    }
}

/// `iw × ih` 的圖等比例放大到剛好蓋滿 `w × h`：回傳（倍率, 左上角的位移 x, y）。
fn cover(iw: f32, ih: f32, w: f32, h: f32) -> (f32, f32, f32) {
    let s = (w / iw).max(h / ih);
    (s, (w - iw * s) / 2.0, (h - ih * s) / 2.0)
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image").field("width", &self.width).field("height", &self.height).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_keep_their_ratio() {
        assert_eq!(cover(64.0, 64.0, 32.0, 32.0), (0.5, 0.0, 0.0), "比例相同時剛好填滿");
        assert_eq!(cover(640.0, 256.0, 320.0, 256.0), (1.0, -160.0, 0.0), "太寬：左右各裁一半");
        assert_eq!(cover(640.0, 256.0, 320.0, 84.0), (0.5, 0.0, -22.0), "太高：上下各裁一半");
    }

    #[test]
    fn image_validates_pixel_length() {
        assert!(Image::from_bgra(2, 2, vec![0; 16]).is_some());
        assert!(Image::from_bgra(2, 2, vec![0; 15]).is_none());
        assert!(Image::from_bgra(0, 2, Vec::new()).is_none());
        assert!(Image::from_bgra(u32::MAX, u32::MAX, Vec::new()).is_none());
    }
}
