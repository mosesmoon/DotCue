//! 覆蓋層：透明、置頂、滑鼠穿透的視窗，用來畫雷射光點與 spotlight（僅 Windows）。
//!
//! 平台無關的部分（貼圖產生、非 Windows 的空實作）在這裡；Windows 的視窗與訊息迴圈在 `win` 子模組。
//! 貼圖產生函式皆為純函式，可在任何平台測試。

/// 光點樣式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// 紅光雷射。
    Red,
    /// 綠光雷射。
    Green,
    /// 藍光雷射。
    Blue,
    /// 聚光燈（spotlight）。
    Spotlight,
}

impl Style {
    /// 由指令字串解析樣式：`"r"`／`"g"`／`"b"`／`"spot"`，其他或 `None` 一律當紅光。
    pub fn parse(s: Option<&str>) -> Style {
        match s {
            Some("g") => Style::Green,
            Some("b") => Style::Blue,
            Some("spot") => Style::Spotlight,
            _ => Style::Red,
        }
    }
}

/// 矩形，單位為實體像素，座標為虛擬桌面座標。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 一個螢幕。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// 顯示用名稱。
    pub name: String,
    /// 螢幕範圍。
    pub rect: Rect,
    /// 是否為主螢幕。
    pub primary: bool,
}

/// 預乘 alpha 的 BGRA 貼圖（由上而下、每像素 4 位元組）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    /// 寬（像素）。
    pub w: i32,
    /// 高（像素）。
    pub h: i32,
    /// 像素資料，長度為 `w * h * 4`，順序為 B、G、R、A，且 B、G、R 已乘上 alpha。
    pub bgra: Vec<u8>,
}

impl Bitmap {
    /// 取得 (`x`, `y`) 的像素，回傳 `[B, G, R, A]`。
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [
            self.bgra[i],
            self.bgra[i + 1],
            self.bgra[i + 2],
            self.bgra[i + 3],
        ]
    }
}

/// spotlight 暗部的不透明度（約 60%）。
pub const SPOT_DARK_ALPHA: u8 = 153;

/// 光點核心直徑（像素）：約為 `area_h` 的 1.6%，下限 12。
pub fn dot_diameter(area_h: i32) -> i32 {
    ((f64::from(area_h) * 0.016).round() as i32).max(12)
}

/// 光點的基準顏色 `[R, G, B]`；`Spotlight` 沒有光點顏色，視同紅光。
pub fn dot_color(style: Style) -> [u8; 3] {
    match style {
        Style::Red | Style::Spotlight => [0xFF, 0x20, 0x20],
        Style::Green => [0x20, 0xFF, 0x40],
        Style::Blue => [0x30, 0x60, 0xFF],
    }
}

/// 光點貼圖：實心亮核（中央略偏白）加上同色柔邊光暈。
///
/// 貼圖為正方形，邊長約為核心直徑的 2.5 倍；最外圈一律全透明。`Spotlight` 視同紅光。
pub fn dot_bitmap(style: Style, area_h: i32) -> Bitmap {
    let d = dot_diameter(area_h);
    // 邊長取奇數，讓中心剛好落在一個像素上。
    let size = ((f64::from(d) * 2.5).ceil() as i32) | 1;
    let [cr, cg, cb] = dot_color(style).map(f64::from);
    let center = f64::from(size - 1) / 2.0;
    let core_r = f64::from(d) / 2.0;
    // 光暈外緣留 1 像素邊界，確保最外圈全透明。
    let glow_r = f64::from(size) / 2.0 - 1.0;
    let mut bgra = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let r = (f64::from(x) - center).hypot(f64::from(y) - center);
            let (alpha, white) = if r <= core_r - 1.0 {
                (1.0, 0.3 * (1.0 - r / core_r))
            } else if r <= core_r {
                // 核心邊緣 1 像素的抗鋸齒，與光暈起點銜接。
                let t = core_r - r;
                (0.85 + 0.15 * t, 0.0)
            } else if r < glow_r {
                let t = (r - core_r) / (glow_r - core_r);
                let k = 1.0 - t;
                (0.85 * k * k, 0.0)
            } else {
                (0.0, 0.0)
            };
            let mix = |c: f64| c + (255.0 - c) * white;
            let a = (alpha * 255.0).round().clamp(0.0, 255.0);
            let pm = |c: f64| (mix(c) * a / 255.0).round().clamp(0.0, 255.0) as u8;
            bgra.extend_from_slice(&[pm(cb), pm(cg), pm(cr), a as u8]);
        }
    }
    Bitmap {
        w: size,
        h: size,
        bgra,
    }
}

/// spotlight 亮圈半徑（像素）：約為 `area_h` 的 12%，下限 8。
pub fn spotlight_radius(area_h: i32) -> i32 {
    ((f64::from(area_h) * 0.12).round() as i32).max(8)
}

/// spotlight 貼圖：邊長 `2 * 半徑` 的正方形，中心全透明，往外柔邊漸暗，
/// 到邊緣為 [`SPOT_DARK_ALPHA`] 的黑色（與外圍純色暗區同樣暗度）。
pub fn spotlight_bitmap(area_h: i32) -> Bitmap {
    let r = spotlight_radius(area_h);
    let size = r * 2;
    let outer = f64::from(r) - 1.0;
    let inner = outer * 0.72;
    let mut bgra = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = (f64::from(x) + 0.5 - f64::from(r)).hypot(f64::from(y) + 0.5 - f64::from(r));
            let t = ((d - inner) / (outer - inner)).clamp(0.0, 1.0);
            let s = t * t * (3.0 - 2.0 * t);
            let a = (f64::from(SPOT_DARK_ALPHA) * s).round() as u8;
            // 黑色預乘後 B、G、R 皆為 0。
            bgra.extend_from_slice(&[0, 0, 0, a]);
        }
    }
    Bitmap {
        w: size,
        h: size,
        bgra,
    }
}

#[cfg(windows)]
mod win;

/// 此平台是否支援覆蓋層（Windows 且覆蓋層視窗建立成功）。
pub fn available() -> bool {
    #[cfg(windows)]
    {
        win::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 列出所有螢幕（主螢幕排第一）；非 Windows 回空。
pub fn monitors() -> Vec<Monitor> {
    #[cfg(windows)]
    {
        win::monitors()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 在 `area` 內的相對位置 (`x`, `y`)（皆為 0～1）顯示光點。
///
/// 不阻塞；只保留最後一筆更新。1.5 秒沒有新的呼叫就自動隱藏。
/// `area` 寬或高 ≤ 0 時忽略。
pub fn show(area: Rect, style: Style, x: f64, y: f64) {
    if area.w <= 0 || area.h <= 0 {
        return;
    }
    let norm = |v: f64| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    let (x, y) = (norm(x), norm(y));
    #[cfg(windows)]
    win::show(area, style, x, y);
    #[cfg(not(windows))]
    let _ = (area, style, x, y);
}

/// 立即隱藏覆蓋層。
pub fn hide() {
    #[cfg(windows)]
    win::hide();
}

/// 等到覆蓋層執行緒處理完所有已送出的更新（最多等約 2 秒）；測試與示範用。
#[doc(hidden)]
pub fn flush() {
    #[cfg(windows)]
    win::flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_parse() {
        assert_eq!(Style::parse(Some("r")), Style::Red);
        assert_eq!(Style::parse(Some("g")), Style::Green);
        assert_eq!(Style::parse(Some("b")), Style::Blue);
        assert_eq!(Style::parse(Some("spot")), Style::Spotlight);
        assert_eq!(Style::parse(Some("x")), Style::Red);
        assert_eq!(Style::parse(None), Style::Red);
    }

    #[test]
    fn dot_bitmap_shape() {
        for style in [Style::Red, Style::Green, Style::Blue] {
            for h in [300, 1080, 2160] {
                let bmp = dot_bitmap(style, h);
                let d = dot_diameter(h);
                assert_eq!(bmp.w, bmp.h);
                assert_eq!(bmp.bgra.len(), (bmp.w * bmp.h * 4) as usize);
                assert!(bmp.w >= (f64::from(d) * 2.5) as i32 && bmp.w <= d * 3);
                let c = bmp.w / 2;
                let [b, g, r, a] = bmp.pixel(c, c);
                assert_eq!(a, 255, "中心要不透明");
                let rgb = [r, g, b];
                let dom = dot_color(style)
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, v)| **v)
                    .unwrap()
                    .0;
                for (i, v) in rgb.iter().enumerate() {
                    if i != dom {
                        assert!(rgb[dom] >= v + 60, "{style:?} 中心顏色 {rgb:?} 主色不明顯");
                    }
                }
                // 最外圈全透明。
                let n = bmp.w;
                for i in 0..n {
                    for (x, y) in [(i, 0), (i, n - 1), (0, i), (n - 1, i)] {
                        assert_eq!(bmp.pixel(x, y)[3], 0, "({x},{y}) 應全透明");
                    }
                }
                // 預乘：B、G、R 不超過 alpha。
                for p in bmp.bgra.as_chunks::<4>().0.iter() {
                    assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
                }
            }
        }
    }

    #[test]
    fn dot_diameter_scales_with_height() {
        assert_eq!(dot_diameter(100), 12);
        assert_eq!(dot_diameter(1080), 17);
        assert_eq!(dot_diameter(2160), 35);
    }

    #[test]
    fn spotlight_bitmap_gradient() {
        for h in [100, 1080, 2160] {
            let bmp = spotlight_bitmap(h);
            let r = spotlight_radius(h);
            assert_eq!(bmp.w, r * 2);
            assert_eq!(bmp.h, r * 2);
            assert_eq!(bmp.bgra.len(), (bmp.w * bmp.h * 4) as usize);
            // 中心全透明。
            for (x, y) in [(r - 1, r - 1), (r, r - 1), (r - 1, r), (r, r)] {
                assert_eq!(bmp.pixel(x, y), [0, 0, 0, 0]);
            }
            // 邊緣與四角達到設定的暗度。
            let n = bmp.w;
            for i in 0..n {
                for (x, y) in [(i, 0), (i, n - 1), (0, i), (n - 1, i)] {
                    assert_eq!(bmp.pixel(x, y)[3], SPOT_DARK_ALPHA, "({x},{y})");
                }
            }
            // 由中心往外（沿列、沿行、沿對角）alpha 單調不減。
            let mut prev = 0;
            for x in r..n {
                let a = bmp.pixel(x, r)[3];
                assert!(a >= prev);
                prev = a;
            }
            let mut prev = 0;
            for i in 0..r {
                let a = bmp.pixel(r + i, r + i)[3];
                assert!(a >= prev);
                prev = a;
            }
            assert!(
                bmp.bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3] == [0, 0, 0])
            );
        }
    }

    #[test]
    fn show_ignores_empty_area() {
        // 非法或空區域不得 panic。
        show(
            Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 100,
            },
            Style::Red,
            0.5,
            0.5,
        );
        show(
            Rect {
                x: 0,
                y: 0,
                w: 100,
                h: -1,
            },
            Style::Spotlight,
            f64::NAN,
            2.0,
        );
        hide();
    }
}
