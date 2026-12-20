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
///
/// 皆為高飽和的純色：紅光雷射、532 nm 綠光雷射、藍紫光雷射的觀感；偏白只發生在正中央的過曝核心。
pub fn dot_color(style: Style) -> [u8; 3] {
    match style {
        Style::Red | Style::Spotlight => [0xFF, 0x10, 0x10],
        Style::Green => [0x39, 0xFF, 0x14], // 「Laser Green」#39FF14：532 nm 綠光在螢幕上的近似色，略帶黃
        Style::Blue => [0x10, 0x40, 0xFF],
    }
}

/// 過曝核心正中央的混白比例。
const HOT_WHITE: f64 = 0.85;
/// 混白比例維持最大值的半徑（佔實心半徑的比例）。
const HOT_FULL: f64 = 0.15;
/// 混白消失（回到純色）的半徑（佔實心半徑的比例）；中央偏白區約為光點直徑的 30%。
const HOT_END: f64 = 0.45;
/// 光暈起點（實心區邊緣外）的不透明度。
const GLOW_ALPHA: f64 = 0.75;

/// 光點貼圖：不混白的純色實心圓，正中央一小塊過曝偏白，外圍同色光暈逐漸淡出。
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
                let t = ((r / core_r - HOT_FULL) / (HOT_END - HOT_FULL)).clamp(0.0, 1.0);
                (1.0, HOT_WHITE * (1.0 - t * t * (3.0 - 2.0 * t)))
            } else if r <= core_r {
                // 核心邊緣 1 像素的抗鋸齒，與光暈起點銜接。
                let t = core_r - r;
                (GLOW_ALPHA + (1.0 - GLOW_ALPHA) * t, 0.0)
            } else if r < glow_r {
                let t = (r - core_r) / (glow_r - core_r);
                let k = 1.0 - t;
                (GLOW_ALPHA * k * k, 0.0)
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

/// 半開區間矩形 `(x0, y0, x1, y1)`，涵蓋 `x0 <= x < x1`、`y0 <= y < y1`。
#[cfg(any(windows, test))]
pub(crate) type Span = (i32, i32, i32, i32);

/// 把 `s` 裁到 `0..w`×`0..h` 內；沒有交集時回 `None`。
#[cfg(any(windows, test))]
pub(crate) fn spot_clip(s: Span, w: i32, h: i32) -> Option<Span> {
    let c = (s.0.max(0), s.1.max(0), s.2.min(w), s.3.min(h));
    (c.0 < c.2 && c.1 < c.3).then_some(c)
}

/// 重畫 spotlight 畫面緩衝（`w`×`h`、每像素一個 `u32`，位元組順序 B、G、R、A）的 `region` 區塊：
/// 先整塊填暗色（黑、alpha = [`SPOT_DARK_ALPHA`]），再把亮圈貼圖（左上角在 `origin`）覆寫上去，
/// 超出緩衝或 `region` 的部分裁掉。`region` 必須已經在緩衝範圍內。
///
/// 亮圈貼圖是覆寫而不是混合：它的外緣與四角本來就等於暗色，混合會讓柔邊變得過暗。
#[cfg(any(windows, test))]
pub(crate) fn spot_paint(
    buf: &mut [u32],
    w: i32,
    h: i32,
    hole: &Bitmap,
    origin: (i32, i32),
    region: Span,
) {
    debug_assert!(buf.len() == (w * h) as usize);
    debug_assert!(region.0 >= 0 && region.1 >= 0 && region.2 <= w && region.3 <= h);
    let dark = u32::from_le_bytes([0, 0, 0, SPOT_DARK_ALPHA]);
    for y in region.1..region.3 {
        let row = (y * w) as usize;
        buf[row + region.0 as usize..row + region.2 as usize].fill(dark);
    }
    let (x0, y0) = (region.0.max(origin.0), region.1.max(origin.1));
    let (x1, y1) = (
        region.2.min(origin.0 + hole.w),
        region.3.min(origin.1 + hole.h),
    );
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let src = (((y - origin.1) * hole.w + (x0 - origin.0)) * 4) as usize;
        let n = (x1 - x0) as usize;
        let dst = (y * w + x0) as usize;
        for (d, p) in buf[dst..dst + n]
            .iter_mut()
            .zip(hole.bgra[src..src + n * 4].as_chunks::<4>().0)
        {
            *d = u32::from_le_bytes(*p);
        }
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

    /// 取 `style` 的主色分量索引（R=0、G=1、B=2）。
    fn dominant(style: Style) -> usize {
        dot_color(style)
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| **v)
            .unwrap()
            .0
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
                let [_, _, _, a] = bmp.pixel(c, c);
                assert_eq!(a, 255, "中心要不透明");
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
    fn dot_colors_are_saturated_with_hot_core() {
        for style in [Style::Red, Style::Green, Style::Blue] {
            // 另外兩個分量的上限（R、G、B 順序）。
            let limits = match style {
                Style::Green => [70, 255, 70],
                Style::Blue => [70, 110, 255],
                _ => [255, 70, 70],
            };
            let dom = dominant(style);
            for h in [300, 1080, 2160] {
                let bmp = dot_bitmap(style, h);
                let c = bmp.w / 2;
                let core_r = f64::from(dot_diameter(h)) / 2.0;
                let off = (core_r * 0.6).round() as i32;
                let rgb = |x: i32, y: i32| {
                    let [b, g, r, a] = bmp.pixel(x, y);
                    assert_eq!(a, 255, "{style:?} h={h} ({x},{y}) 應不透明");
                    [r, g, b]
                };
                // 半徑 60% 處（實心區、核心之外）：高飽和純色。
                let solid = rgb(c + off, c);
                assert!(solid[dom] >= 240, "{style:?} h={h} 實心區 {solid:?}");
                for i in 0..3 {
                    if i != dom {
                        assert!(solid[i] <= limits[i], "{style:?} h={h} 實心區 {solid:?}");
                    }
                }
                // 沿各方向實心區都不混白：與基準色一致。
                for (x, y) in [(c - off, c), (c, c + off), (c, c - off)] {
                    assert_eq!(rgb(x, y), solid, "{style:?} h={h} ({x},{y})");
                }
                // 正中心：主色全亮，且比實心區更白。
                let hot = rgb(c, c);
                assert_eq!(hot[dom], 255, "{style:?} h={h} 中心 {hot:?}");
                for i in 0..3 {
                    if i != dom {
                        assert!(
                            hot[i] > solid[i],
                            "{style:?} h={h} 中心 {hot:?} vs {solid:?}"
                        );
                    }
                }
                // 過曝核心很小：直徑 30% 以外就回到純色。
                let edge = rgb(c + (core_r * 0.5).ceil() as i32, c);
                assert_eq!(edge, solid, "{style:?} h={h} 核心外 {edge:?}");
            }
        }
    }

    #[test]
    fn dot_glow_fades_smoothly() {
        for style in [Style::Red, Style::Green, Style::Blue] {
            let bmp = dot_bitmap(style, 2160);
            let c = bmp.w / 2;
            let core_r = (f64::from(dot_diameter(2160)) / 2.0).ceil() as i32;
            let mut prev = 255;
            for x in c + core_r..bmp.w {
                let a = bmp.pixel(x, c)[3];
                assert!(a <= prev, "光暈 alpha 應往外遞減");
                prev = a;
            }
            assert_eq!(prev, 0);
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

    /// 把亮圈貼圖畫在 `origin` 的整塊緩衝。
    fn paint_full(w: i32, h: i32, hole: &Bitmap, origin: (i32, i32)) -> Vec<u32> {
        let mut buf = vec![0u32; (w * h) as usize];
        spot_paint(&mut buf, w, h, hole, origin, (0, 0, w, h));
        buf
    }

    #[test]
    fn spot_paint_incremental_matches_full_repaint() {
        let (w, h) = (500, 400);
        let hole = spotlight_bitmap(h);
        let r = hole.w / 2;
        // 含靠近四邊、四角、超出邊界與連續小幅移動、遠距離跳躍。
        let centers = [
            (250, 200),
            (251, 200),
            (255, 203),
            (0, 0),
            (w - 1, 0),
            (w - 1, h - 1),
            (0, h - 1),
            (250, 0),
            (250, h - 1),
            (0, 200),
            (w - 1, 200),
            (100, 300),
            (400, 80),
            (401, 81),
        ];
        let mut buf = paint_full(w, h, &hole, (centers[0].0 - r, centers[0].1 - r));
        let mut prev = (centers[0].0 - r, centers[0].1 - r);
        for &(cx, cy) in &centers[1..] {
            let origin = (cx - r, cy - r);
            let sq = |o: (i32, i32)| (o.0, o.1, o.0 + 2 * r, o.1 + 2 * r);
            let (a, b) = (sq(prev), sq(origin));
            let overlap = a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
            let regions = if overlap {
                vec![(a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))]
            } else {
                vec![a, b]
            };
            for s in regions.into_iter().filter_map(|s| spot_clip(s, w, h)) {
                spot_paint(&mut buf, w, h, &hole, origin, s);
            }
            assert!(
                buf == paint_full(w, h, &hole, origin),
                "移到 ({cx},{cy}) 後與整面重畫不一致"
            );
            prev = origin;
        }
    }

    #[test]
    fn spot_paint_has_no_seams() {
        let (w, h) = (500, 400);
        let hole = spotlight_bitmap(h);
        let r = hole.w / 2;
        let dark = u32::from_le_bytes([0, 0, 0, SPOT_DARK_ALPHA]);
        let (cx, cy) = (250, 200);
        let buf = paint_full(w, h, &hole, (cx - r, cy - r));
        for y in 0..h {
            for x in 0..w {
                let d =
                    (f64::from(x) + 0.5 - f64::from(cx)).hypot(f64::from(y) + 0.5 - f64::from(cy));
                if d > f64::from(r) {
                    assert_eq!(buf[(y * w + x) as usize], dark, "({x},{y}) 應為暗色");
                }
            }
        }
        assert_eq!(buf[(cy * w + cx) as usize], 0, "亮圈中心應全透明");
    }

    #[test]
    fn spot_clip_cases() {
        assert_eq!(spot_clip((-5, -5, 10, 10), 8, 8), Some((0, 0, 8, 8)));
        assert_eq!(spot_clip((8, 0, 12, 4), 8, 8), None);
        assert_eq!(spot_clip((2, 3, 4, 5), 8, 8), Some((2, 3, 4, 5)));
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
