//! PowerPoint 診斷：依序試一遍 [`ShowApi`] 的每個操作，逐行印出通過或失敗，
//! 讓「哪一步壞掉」一目了然。一步失敗不會中斷後面的步驟。
//!
//! 在 Windows 上另外擷取螢幕像素，確認雷射光點（覆蓋層）真的出現在投影片上對應的位置、
//! 不搶焦點、滑鼠點得穿；也確認投影片範圍（黑邊）與畫線、清除筆跡的結果（見 `screen` 子模組）。
//! 設定環境變數 `DOTCUE_PPT_SOAK=秒數` 時，最後再連續反覆操作那麼多秒（長時間操作會不會卡住）。

use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use super::{Screen, ShowApi, THUMB_WIDTH};
use crate::overlay::Style;

/// 每一步之間留給 PowerPoint 更新狀態的時間。
const GAP: Duration = Duration::from_millis(300);
/// 連續操作測試的秒數從這個環境變數讀（沒設定就不做）。
const SOAK_ENV: &str = "DOTCUE_PPT_SOAK";
/// 連續操作測試中，單一操作超過這麼久就算卡住。
const SOAK_SLOW: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub passed: u32,
    pub failed: u32,
}

impl Report {
    /// 沒有任何失敗。
    pub fn ok(&self) -> bool {
        self.failed == 0
    }
}

/// 執行全部檢查，輸出寫到 `out`，縮圖暫存在 `thumbs`。不會結束放映。
pub fn run(api: &mut dyn ShowApi, out: &mut dyn Write, thumbs: &Path) -> Report {
    run_with_gap(api, out, thumbs, GAP, false, true)
}

/// 和 [`run`] 一樣，最後再結束放映（[`ShowApi::end`]），結果也算一個步驟。
pub fn run_and_end(api: &mut dyn ShowApi, out: &mut dyn Write, thumbs: &Path) -> Report {
    run_with_gap(api, out, thumbs, GAP, true, true)
}

struct Runner<'a> {
    out: &'a mut dyn Write,
    report: Report,
    gap: Duration,
}

impl Runner<'_> {
    fn step(&mut self, name: &str, result: Result<(), String>) {
        self.step_with(name, result.map(|()| String::new()));
    }

    /// 和 [`Runner::step`] 一樣，通過時在步驟名稱後面附上 `detail`（量測值等）。
    fn step_with(&mut self, name: &str, result: Result<String, String>) {
        match result {
            Ok(detail) if detail.is_empty() => {
                self.report.passed += 1;
                let _ = writeln!(self.out, "PASS {name}");
            }
            Ok(detail) => {
                self.report.passed += 1;
                let _ = writeln!(self.out, "PASS {name}（{detail}）");
            }
            Err(e) => {
                self.report.failed += 1;
                let _ = writeln!(self.out, "FAIL {name}：{e}");
            }
        }
        if !self.gap.is_zero() {
            std::thread::sleep(self.gap);
        }
    }

    /// 印一行補充資訊（不算步驟）。
    #[cfg(windows)]
    fn note(&mut self, text: &str) {
        let _ = writeln!(self.out, "  {text}");
    }
}

fn head(text: &str) -> String {
    let flat = text.replace(['\r', '\n'], " ");
    let mut it = flat.chars();
    let short: String = it.by_ref().take(20).collect();
    if it.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn page(api: &mut dyn ShowApi) -> Result<u32, String> {
    match api.status()? {
        Some(s) => Ok(s.page),
        None => Err("放映已經結束".into()),
    }
}

fn expect_page(api: &mut dyn ShowApi, want: u32) -> Result<(), String> {
    let got = page(api)?;
    if got == want {
        Ok(())
    } else {
        Err(format!("預期第 {want} 頁，實際第 {got} 頁"))
    }
}

fn expect_screen(api: &mut dyn ShowApi, want: Screen) -> Result<(), String> {
    match api.status()? {
        Some(s) if s.screen == want => Ok(()),
        Some(s) => Err(format!("預期畫面 {want:?}，實際 {:?}", s.screen)),
        None => Err("放映已經結束".into()),
    }
}

fn check_thumb(api: &mut dyn ShowApi, thumbs: &Path) -> Result<(), String> {
    std::fs::create_dir_all(thumbs).map_err(|e| format!("無法建立暫存資料夾：{e}"))?;
    let path = thumbs.join("1.png");
    api.export_thumb(1, &path, THUMB_WIDTH)?;
    let mut magic = [0u8; 4];
    std::fs::File::open(&path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| format!("讀不到縮圖檔：{e}"))?;
    if magic == [0x89, 0x50, 0x4E, 0x47] {
        Ok(())
    } else {
        Err("縮圖檔不是 PNG".into())
    }
}

/// 「畫線」步驟畫的線：投影片上 (0.2, 0.2) 到 (0.8, 0.8)。
const LINE: ((f64, f64), (f64, f64)) = ((0.2, 0.2), (0.8, 0.8));

/// 環境變數 [`SOAK_ENV`] 設定的連續操作秒數；沒設定、不是正整數就是 `None`。
fn soak_seconds() -> Option<u64> {
    std::env::var(SOAK_ENV)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&s| s > 0)
}

/// 連續反覆操作 `secs` 秒：換頁、讀狀態、畫線、清除筆跡、匯出縮圖，
/// 模擬遙控時的使用方式（同一個執行緒、不抽訊息）。雷射筆不經過 PowerPoint，
/// 這裡不測，免得光點在螢幕上閃好幾分鐘。
/// 任何操作失敗、放映中途結束，或單一操作超過 [`SOAK_SLOW`] 都算失敗。
fn soak(r: &mut Runner, api: &mut dyn ShowApi, pages: u32, thumbs: &Path, secs: u64) {
    let mut run = || -> Result<String, String> {
        std::fs::create_dir_all(thumbs).map_err(|e| format!("無法建立暫存資料夾：{e}"))?;
        let thumb = thumbs.join("soak.png");
        api.first()?;
        let deadline = Instant::now() + Duration::from_secs(secs);
        let (mut ops, mut rounds) = (0u32, 0u32);
        let (mut total, mut worst, mut worst_name) = (Duration::ZERO, Duration::ZERO, "");
        while Instant::now() < deadline {
            let t = f64::from(rounds % 20) / 20.0;
            let page = 1 + rounds % pages.max(1);
            for k in 0..7 {
                let started = Instant::now();
                let (name, result) = match k {
                    0 => ("next", api.next()),
                    1 | 6 => (
                        "status",
                        api.status()
                            .and_then(|s| s.map(drop).ok_or_else(|| "放映已經結束".to_owned())),
                    ),
                    2 => (
                        "draw",
                        api.draw((0.1, 0.1 + 0.8 * t), (0.3, 0.1 + 0.8 * t), 0xFF0000),
                    ),
                    3 => ("erase", api.erase()),
                    4 => ("previous", api.previous()),
                    _ => ("export_thumb", api.export_thumb(page, &thumb, THUMB_WIDTH)),
                };
                let took = started.elapsed();
                ops += 1;
                total += took;
                if took > worst {
                    (worst, worst_name) = (took, name);
                }
                result.map_err(|e| format!("第 {ops} 次操作（{name}）失敗：{e}"))?;
                if took > SOAK_SLOW {
                    return Err(format!(
                        "第 {ops} 次操作（{name}）花了 {} ms",
                        took.as_millis()
                    ));
                }
            }
            rounds += 1;
        }
        let average = total.as_secs_f64() * 1000.0 / f64::from(ops.max(1));
        Ok(format!(
            "{ops} 次操作，平均 {average:.1} ms，最慢的是 {worst_name} {} ms",
            worst.as_millis()
        ))
    };
    let result = run();
    // 不論成功與否都收拾乾淨，回到第 1 頁
    let _ = api.erase();
    let _ = api.first();
    r.step_with(&format!("連續操作 {secs} 秒"), result);
}

#[cfg(windows)]
mod screen {
    //! 螢幕像素檢查（僅 Windows）。用 `BitBlt` 加 `CAPTUREBLT`（含分層視窗）擷取螢幕，
    //! 和「投影片在螢幕上的範圍」比對。投影片範圍由這裡自己算：找放映視窗（`screenClass`）、
    //! 取客戶區，再依投影片長寬比扣掉黑邊——不經過 `com.rs` 給覆蓋層的那條路。

    use std::time::Duration;

    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, ClientToScreen,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        HGDIOBJ, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetClientRect, GetForegroundWindow, GetWindowThreadProcessId,
        WindowFromPoint,
    };

    use super::super::com::{
        SHOW_CLASS, per_monitor_dpi, top_level_windows, visible_windows, window_class, window_text,
    };
    use super::super::{ShowApi, slide_rect};
    use super::{LINE, Runner};
    use crate::overlay::{self, Rect, Style, dot_color, dot_diameter};

    /// 光點中心位置容許的誤差（像素）。
    const TOLERANCE: f64 = 4.0;
    /// 認定為光點實心區顏色時，每個色彩分量容許的差。
    const DOT_COLOR_SLACK: u8 = 24;
    /// 檢查光點的位置（投影片上的比例）：正中央與四個角落附近。
    const SPOTS: [(f64, f64); 5] = [(0.5, 0.5), (0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)];
    /// 顯示或隱藏光點後等多久再擷取（讓 DWM 合成到畫面上）。
    const SETTLE: Duration = Duration::from_millis(150);
    /// 畫線檢查的取樣點（線上的比例位置）。
    const LINE_SAMPLES: [f64; 3] = [0.25, 0.5, 0.75];
    /// 畫線檢查每個取樣點擷取的方塊半徑（像素）。
    const LINE_BOX: i32 = 6;
    /// 「黑色」的門檻：R、G、B 都不超過這個值。
    const BLACK: u8 = 24;
    /// 覆蓋層光點視窗的類別。
    const OVERLAY_CLASS: &str = "DotCueOverlayTex";

    /// 這場放映在螢幕上的位置，以及畫線前在取樣點擷取的畫面（之後比對用）。
    pub(super) struct Stage {
        show: HWND,
        client: Rect,
        slide: Rect,
        line_before: Vec<Shot>,
    }

    /// 螢幕上一塊矩形的像素（BGRA，由上而下）。
    struct Shot {
        rect: Rect,
        data: Vec<u8>,
    }

    impl Shot {
        /// 所有像素的螢幕座標與顏色。
        fn pixels(&self) -> impl Iterator<Item = (i32, i32, [u8; 3])> + '_ {
            let r = self.rect;
            (0..r.h).flat_map(move |j| {
                (0..r.w).map(move |i| {
                    let k = ((j * r.w + i) * 4) as usize;
                    let c = [self.data[k + 2], self.data[k + 1], self.data[k]];
                    (r.x + i, r.y + j, c)
                })
            })
        }

        /// 最暗的像素（亮度、顏色）。
        fn darkest(&self) -> (u32, [u8; 3]) {
            self.pixels()
                .map(|(_, _, c)| (luma(c), c))
                .min_by_key(|&(l, _)| l)
                .unwrap_or((255, [255; 3]))
        }
    }

    fn luma([r, g, b]: [u8; 3]) -> u32 {
        (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000
    }

    fn is_black(c: [u8; 3]) -> bool {
        c.iter().all(|&v| v <= BLACK)
    }

    /// 擷取螢幕上的 `rect`（實體像素、虛擬桌面座標，含分層視窗）；失敗回 `None`。
    fn capture(rect: Rect) -> Option<Shot> {
        if rect.w <= 0 || rect.h <= 0 {
            return None;
        }
        per_monitor_dpi(|| {
            // SAFETY: 螢幕 DC、記憶體 DC 與 DIB 只在這裡使用，結束前全部釋放；
            // bits 指向 w*h*4 位元組的 DIB 記憶體，複製完才釋放。
            unsafe {
                let screen = GetDC(None);
                let mem = CreateCompatibleDC(Some(screen));
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: rect.w,
                        biHeight: -rect.h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                let shot =
                    match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                        Ok(bmp) if !bits.is_null() => {
                            let old = SelectObject(mem, HGDIOBJ(bmp.0));
                            let ok = BitBlt(
                                mem,
                                0,
                                0,
                                rect.w,
                                rect.h,
                                Some(screen),
                                rect.x,
                                rect.y,
                                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
                            )
                            .is_ok();
                            let shot = ok.then(|| Shot {
                                rect,
                                data: std::slice::from_raw_parts(
                                    bits as *const u8,
                                    (rect.w * rect.h * 4) as usize,
                                )
                                .to_vec(),
                            });
                            SelectObject(mem, old);
                            let _ = DeleteObject(HGDIOBJ(bmp.0));
                            shot
                        }
                        _ => None,
                    };
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                shot
            }
        })
    }

    /// 和覆蓋層相同的規則：`area` 內相對位置 (`x`, `y`) 對應的螢幕像素。
    fn target(area: Rect, x: f64, y: f64) -> (i32, i32) {
        let px = area.x + (x * f64::from(area.w)).round() as i32;
        let py = area.y + (y * f64::from(area.h)).round() as i32;
        (
            px.clamp(area.x, area.x + area.w - 1),
            py.clamp(area.y, area.y + area.h - 1),
        )
    }

    /// 以 (`x`, `y`) 為中心、半徑 `half` 的正方形。
    fn square((x, y): (i32, i32), half: i32) -> Rect {
        Rect {
            x: x - half,
            y: y - half,
            w: 2 * half + 1,
            h: 2 * half + 1,
        }
    }

    fn contains(r: Rect, x: f64, y: f64) -> bool {
        x >= f64::from(r.x)
            && y >= f64::from(r.y)
            && x < f64::from(r.x + r.w)
            && y < f64::from(r.y + r.h)
    }

    fn fmt_rect(r: Rect) -> String {
        format!("{}×{} @ ({}, {})", r.w, r.h, r.x, r.y)
    }

    /// 視窗的說明文字：「標題 [類別]」。
    fn describe(h: HWND) -> String {
        if h.0.is_null() {
            return "（沒有）".into();
        }
        let title: String = window_text(h).chars().take(40).collect();
        format!("「{title}」[{}]", window_class(h))
    }

    fn foreground() -> HWND {
        // SAFETY: 沒有參數的查詢。
        unsafe { GetForegroundWindow() }
    }

    /// 螢幕上 `p` 這一點最上層、會接收滑鼠的頂層視窗（滑鼠穿透的視窗會被跳過）。
    fn window_at((x, y): (i32, i32)) -> HWND {
        per_monitor_dpi(|| {
            // SAFETY: 純查詢；找不到時回傳空代碼。
            unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
        })
    }

    /// 這個行程裡看得見的覆蓋層光點視窗。
    fn overlay_windows() -> Vec<HWND> {
        let me = std::process::id();
        visible_windows(OVERLAY_CLASS)
            .into_iter()
            .filter(|&h| {
                let mut pid = 0;
                // SAFETY: pid 是呼叫期間有效的區域變數。
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid as *mut u32)) };
                pid == me
            })
            .collect()
    }

    /// 找這場放映的視窗並算出投影片範圍。
    ///
    /// 和 `com.rs` 刻意用不同的挑法：只認標題含有簡報檔名的放映視窗，而且必須剛好一個。
    /// （標題例如「PowerPoint 投影片放映  -  檔名.pptx」，唯讀時後面還會加「  -  唯讀」。）
    fn find_stage(title: &str, size: (f64, f64)) -> Result<Stage, String> {
        let all = per_monitor_dpi(|| visible_windows(SHOW_CLASS));
        let mine: Vec<HWND> = all
            .iter()
            .copied()
            .filter(|&h| !title.is_empty() && window_text(h).contains(title))
            .collect();
        let show = match mine.as_slice() {
            [one] => *one,
            [] => {
                return Err(format!(
                    "找不到標題含有「{title}」的放映視窗（共有 {} 個放映視窗）",
                    all.len()
                ));
            }
            _ => {
                return Err(format!(
                    "有 {} 個「{title}」的放映視窗，無法判斷",
                    mine.len()
                ));
            }
        };
        let client = per_monitor_dpi(|| {
            let mut rc = RECT::default();
            let mut origin = POINT { x: 0, y: 0 };
            // SAFETY: show 是剛列舉到的視窗；rc、origin 是呼叫期間有效的區域變數。
            unsafe {
                GetClientRect(show, &mut rc).map_err(|e| e.message().to_string())?;
                ClientToScreen(show, &mut origin)
                    .ok()
                    .map_err(|e| e.message().to_string())?;
            }
            Ok::<_, String>(Rect {
                x: origin.x,
                y: origin.y,
                w: rc.right - rc.left,
                h: rc.bottom - rc.top,
            })
        })?;
        let slide = slide_rect(client, size.0 / size.1)?;
        Ok(Stage {
            show,
            client,
            slide,
            line_before: Vec::new(),
        })
    }

    /// 畫線檢查的取樣點（螢幕像素）。
    fn line_points(slide: Rect) -> Vec<(i32, i32)> {
        let ((x0, y0), (x1, y1)) = LINE;
        LINE_SAMPLES
            .iter()
            .map(|&t| target(slide, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t))
            .collect()
    }

    /// 放映視窗是否就在螢幕上 `p` 這一點的最上層（沒被其他視窗遮住）。
    fn show_on_top(stage: &Stage, p: (i32, i32)) -> Result<(), String> {
        let top = window_at(p);
        if top == stage.show {
            Ok(())
        } else {
            Err(format!(
                "放映視窗被 {} 遮住了，無法從螢幕像素確認（請讓放映畫面在最上層再跑一次）",
                describe(top)
            ))
        }
    }

    /// 覆蓋層相關的螢幕像素檢查。回傳的 [`Stage`] 給之後的畫線檢查用；找不到放映視窗時回 `None`。
    pub(super) fn laser_steps(
        r: &mut Runner,
        api: &mut dyn ShowApi,
        title: &str,
        size: (f64, f64),
    ) -> Option<Stage> {
        let mut stage = match find_stage(title, size) {
            Ok(s) => s,
            Err(e) => {
                r.step("找放映視窗（螢幕像素檢查）", Err(e));
                return None;
            }
        };
        // SAFETY: 純查詢。
        let dpi = unsafe { GetDpiForWindow(stage.show) };
        r.note(&format!(
            "放映視窗客戶區 {}；投影片範圍 {}；縮放比例 {}%",
            fmt_rect(stage.client),
            fmt_rect(stage.slide),
            dpi * 100 / 96
        ));
        for (x, y) in SPOTS {
            r.step_with(
                &format!("覆蓋層光點位置 ({x}, {y})"),
                dot_at(api, &stage, x, y),
            );
        }
        r.step_with(
            "覆蓋層不搶焦點、滑鼠穿透",
            focus_and_click_through(api, &stage),
        );
        r.step_with("投影片範圍與黑邊（螢幕像素）", slide_edges(&stage));
        // 畫線前先記下取樣點的畫面（覆蓋層已隱藏）
        let _ = api.laser(None, Style::Red);
        overlay::flush();
        std::thread::sleep(SETTLE);
        stage.line_before = line_points(stage.slide)
            .into_iter()
            .filter_map(|p| capture(square(p, LINE_BOX)))
            .collect();
        Some(stage)
    }

    /// 在 (`x`, `y`) 顯示紅色光點，從螢幕像素找出光點中心，和投影片上的預期位置比對；
    /// 也確認光點在投影片內（不在黑邊上），而且顯示光點前後前景視窗沒變。
    fn dot_at(api: &mut dyn ShowApi, stage: &Stage, x: f64, y: f64) -> Result<String, String> {
        let want = target(stage.slide, x, y);
        let core = dot_diameter(stage.slide.h);
        let region = square(want, core * 3);
        let fg = foreground();
        let (before, after) = flash(api, region, x, y)?;
        let fg_after = foreground();
        let core_px = (core * core / 4) as usize;
        let Some((n, cx, cy)) = red_blob(&before, &after).filter(|b| b.0 >= core_px) else {
            // 附近找不到：擷取整個客戶區找找看實際畫在哪裡
            let hint = flash(api, stage.client, x, y)
                .ok()
                .and_then(|(b, a)| red_blob(&b, &a))
                .map_or(
                    "整個放映視窗內也找不到".to_owned(),
                    |(n, cx, cy)| format!("實際在 ({cx:.0}, {cy:.0})，{n} 個紅色像素"),
                );
            return Err(format!(
                "預期位置 ({}, {}) 附近找不到紅色光點；{hint}",
                want.0, want.1
            ));
        };
        let (dx, dy) = (cx - f64::from(want.0), cy - f64::from(want.1));
        if dx.abs() > TOLERANCE || dy.abs() > TOLERANCE {
            return Err(format!(
                "光點中心在 ({cx:.1}, {cy:.1})，預期 ({}, {})，偏差 ({dx:+.1}, {dy:+.1}) 像素",
                want.0, want.1
            ));
        }
        if !contains(stage.slide, cx, cy) {
            return Err(format!(
                "光點中心 ({cx:.1}, {cy:.1}) 落在投影片範圍外（黑邊上）"
            ));
        }
        if fg_after != fg {
            return Err(format!(
                "顯示光點後前景視窗從 {} 變成 {}",
                describe(fg),
                describe(fg_after)
            ));
        }
        Ok(format!(
            "中心 ({cx:.1}, {cy:.1})，偏差 ({dx:+.1}, {dy:+.1}) 像素，{n} 個紅色像素"
        ))
    }

    /// 先隱藏光點擷取 `region`，再在 (`x`, `y`) 顯示紅色光點擷取一次，最後隱藏。
    fn flash(api: &mut dyn ShowApi, region: Rect, x: f64, y: f64) -> Result<(Shot, Shot), String> {
        api.laser(None, Style::Red)?;
        overlay::flush();
        std::thread::sleep(SETTLE);
        let before = capture(region).ok_or("無法擷取螢幕")?;
        api.laser(Some((x, y)), Style::Red)?;
        overlay::flush();
        std::thread::sleep(SETTLE);
        let after = capture(region);
        api.laser(None, Style::Red)?;
        overlay::flush();
        Ok((before, after.ok_or("無法擷取螢幕")?))
    }

    /// 比對前後兩張擷取，找出「變了、而且變成光點實心區顏色」的像素，回傳（數量、中心 x、中心 y）。
    ///
    /// 只認不透明的實心環（顏色就是 [`dot_color`]，±[`DOT_COLOR_SLACK`]）：
    /// 半透明的光暈會混到底下的畫面、偏白的中心也不算，兩者都對稱，不影響中心位置；
    /// 底下的畫面在變（例如影片）時也不會被誤認成光點。
    fn red_blob(before: &Shot, after: &Shot) -> Option<(usize, f64, f64)> {
        let want = dot_color(Style::Red);
        let (mut n, mut sx, mut sy) = (0usize, 0f64, 0f64);
        for ((x, y, now), (_, _, old)) in after.pixels().zip(before.pixels()) {
            let changed = now
                .iter()
                .zip(old)
                .map(|(&a, o)| u32::from(a.abs_diff(o)))
                .sum::<u32>()
                > 48;
            let solid = now
                .iter()
                .zip(want)
                .all(|(&a, w)| a.abs_diff(w) <= DOT_COLOR_SLACK);
            if changed && solid {
                n += 1;
                sx += f64::from(x);
                sy += f64::from(y);
            }
        }
        (n > 0).then(|| (n, sx / n as f64, sy / n as f64))
    }

    /// 光點顯示時：前景視窗不變（不搶焦點）、光點下方的點擊會落到覆蓋層以外的視窗（滑鼠穿透）。
    fn focus_and_click_through(api: &mut dyn ShowApi, stage: &Stage) -> Result<String, String> {
        let center = target(stage.slide, 0.5, 0.5);
        let fg = foreground();
        api.laser(Some((0.5, 0.5)), Style::Red)?;
        overlay::flush();
        std::thread::sleep(SETTLE);
        let overlays = overlay_windows();
        let z = per_monitor_dpi(top_level_windows);
        let under = window_at(center);
        let fg_after = foreground();
        api.laser(None, Style::Red)?;
        overlay::flush();
        if overlays.is_empty() {
            return Err("光點顯示時找不到覆蓋層視窗".into());
        }
        // Z 順序：覆蓋層必須排在放映視窗前面（上面）
        let rank = |h: HWND| z.iter().position(|&w| w == h);
        let (Some(dot), Some(show)) = (
            overlays.iter().filter_map(|&h| rank(h)).min(),
            rank(stage.show),
        ) else {
            return Err("在視窗 Z 順序裡找不到覆蓋層或放映視窗".into());
        };
        if dot > show {
            return Err("覆蓋層在放映視窗下面（Z 順序）".into());
        }
        if overlays.contains(&under) {
            return Err("點在光點上會點到覆蓋層（沒有滑鼠穿透）".into());
        }
        if fg_after != fg {
            return Err(format!(
                "顯示光點後前景視窗從 {} 變成 {}",
                describe(fg),
                describe(fg_after)
            ));
        }
        let below = if under == stage.show {
            "放映視窗".to_owned()
        } else {
            format!("{}，不是放映視窗", describe(under))
        };
        Ok(format!(
            "Z 順序：覆蓋層第 {dot}、放映視窗第 {show}；光點下方的點擊會落到{below}；前景視窗是 {}",
            describe(fg)
        ))
    }

    /// 從螢幕像素確認投影片範圍：沿著客戶區中線往內找第一個不是黑色的像素，
    /// 應該剛好落在算出來的投影片邊緣（±2 像素）；黑邊上不能有投影片內容。
    fn slide_edges(stage: &Stage) -> Result<String, String> {
        let (c, s) = (stage.client, stage.slide);
        show_on_top(stage, target(c, 0.5, 0.5))?;
        let row = capture(Rect {
            x: c.x,
            y: c.y + c.h / 2,
            w: c.w,
            h: 1,
        })
        .ok_or("無法擷取螢幕")?;
        let col = capture(Rect {
            x: c.x + c.w / 2,
            y: c.y,
            w: 1,
            h: c.h,
        })
        .ok_or("無法擷取螢幕")?;
        let lit_x: Vec<i32> = row
            .pixels()
            .filter(|&(_, _, p)| !is_black(p))
            .map(|(x, _, _)| x)
            .collect();
        let lit_y: Vec<i32> = col
            .pixels()
            .filter(|&(_, _, p)| !is_black(p))
            .map(|(_, y, _)| y)
            .collect();
        let (Some(&l), Some(&rr), Some(&t), Some(&b)) =
            (lit_x.first(), lit_x.last(), lit_y.first(), lit_y.last())
        else {
            return Err("放映畫面中線上全是黑色，無法判斷".into());
        };
        // 實際看到的內容範圍和計算結果的差（正值＝內容比計算的範圍更往內）
        let diff = [l - s.x, (s.x + s.w - 1) - rr, t - s.y, (s.y + s.h - 1) - b];
        let detail = format!(
            "內容範圍 x {l}～{rr}、y {t}～{b}；和計算的投影片邊緣相差 左 {} 右 {} 上 {} 下 {} 像素",
            diff[0], diff[1], diff[2], diff[3]
        );
        if diff.iter().any(|&d| d < -2) {
            return Err(format!("黑邊上有投影片內容：{detail}"));
        }
        if diff.iter().all(|&d| d <= 2) {
            Ok(detail)
        } else {
            Ok(format!(
                "{detail}（投影片邊緣附近是黑色，只能確認黑邊上沒有內容）"
            ))
        }
    }

    /// 畫線（`drawn`）或清除筆跡（`!drawn`）之後，比對線上取樣點和畫線前的畫面：
    /// 畫線後每個取樣點附近都要明顯變暗；清除後要恢復原狀。另外印出線的顏色。
    pub(super) fn line_step(r: &mut Runner, stage: &Stage, drawn: bool) {
        let name = if drawn {
            "畫線位置（螢幕像素）"
        } else {
            "erase（螢幕像素）"
        };
        let points = line_points(stage.slide);
        let result = (|| -> Result<String, String> {
            if stage.line_before.len() != points.len() {
                return Err("畫線前沒能擷取畫面".into());
            }
            for &p in &points {
                show_on_top(stage, p)?;
            }
            std::thread::sleep(SETTLE);
            let mut colors = Vec::new();
            for (before, &p) in stage.line_before.iter().zip(&points) {
                let now = capture(square(p, LINE_BOX)).ok_or("無法擷取螢幕")?;
                let (old, _) = before.darkest();
                let (new, color) = now.darkest();
                if drawn && new + 100 > old {
                    return Err(format!(
                        "({}, {}) 附近沒有畫出線（最暗亮度 {old} → {new}）",
                        p.0, p.1
                    ));
                }
                if !drawn && new.abs_diff(old) > 40 {
                    return Err(format!(
                        "({}, {}) 附近的筆跡沒有清掉（最暗亮度 {old} → {new}）",
                        p.0, p.1
                    ));
                }
                colors.push(color);
            }
            if drawn {
                let [cr, cg, cb] = colors[colors.len() / 2];
                r.note(&format!(
                    "畫線顏色：指定 #FF0000，畫面上最暗的像素是 #{cr:02X}{cg:02X}{cb:02X}"
                ));
            }
            Ok(format!("{} 個取樣點", points.len()))
        })();
        r.step_with(name, result);
    }
}

/// `probe`：是否做螢幕像素檢查與連續操作測試（只有對真的 PowerPoint 才有意義；
/// 單元測試用假的 [`ShowApi`]，傳 `false`）。
fn run_with_gap(
    api: &mut dyn ShowApi,
    out: &mut dyn Write,
    thumbs: &Path,
    gap: Duration,
    end: bool,
    probe: bool,
) -> Report {
    let mut r = Runner {
        out,
        report: Report::default(),
        gap,
    };

    // info：另外印出標題、頁數與每頁的標題和備註
    let mut pages = 0u32;
    let info = api.info();
    let deck = info.as_ref().ok().map(|i| (i.title.clone(), i.size));
    if let Ok(i) = &info {
        pages = i.notes.len().max(i.titles.len()) as u32;
        let _ = writeln!(r.out, "  標題：{}　頁數：{pages}", i.title);
        for n in 0..pages as usize {
            let title = i.titles.get(n).map_or("", String::as_str);
            let note = i.notes.get(n).map_or("", String::as_str);
            let _ = writeln!(r.out, "  {}. {}｜備註：{}", n + 1, head(title), head(note));
        }
    }
    r.step("info", info.map(|_| ()));

    r.step("status", page(api).map(|_| ()));
    r.step("first", api.first());

    let before = page(api).unwrap_or(1);
    r.step(
        "next",
        api.next().and_then(|_| {
            std::thread::sleep(r.gap);
            expect_page(api, before + 1)
        }),
    );

    if pages >= 3 {
        r.step(
            "goto 3",
            api.goto(3).and_then(|_| {
                std::thread::sleep(r.gap);
                expect_page(api, 3)
            }),
        );
    }

    r.step(
        "last",
        api.last().and_then(|_| {
            std::thread::sleep(r.gap);
            if pages > 0 {
                expect_page(api, pages)
            } else {
                Ok(())
            }
        }),
    );
    r.step(
        "previous",
        api.previous().and_then(|_| {
            std::thread::sleep(r.gap);
            if pages > 1 {
                expect_page(api, pages - 1)
            } else {
                Ok(())
            }
        }),
    );
    r.step(
        "first（回到第 1 頁）",
        api.first().and_then(|_| {
            std::thread::sleep(r.gap);
            expect_page(api, 1)
        }),
    );

    r.step(
        "黑屏",
        api.set_screen(Screen::Black).and_then(|_| {
            std::thread::sleep(r.gap);
            expect_screen(api, Screen::Black)
        }),
    );
    r.step("白屏", api.set_screen(Screen::White));
    r.step(
        "恢復畫面",
        api.set_screen(Screen::Normal).and_then(|_| {
            std::thread::sleep(r.gap);
            expect_screen(api, Screen::Normal)
        }),
    );

    r.step("export_thumb 1", check_thumb(api, thumbs));

    for (name, style) in [
        ("紅", Style::Red),
        ("綠", Style::Green),
        ("藍", Style::Blue),
        ("聚光", Style::Spotlight),
    ] {
        r.step(
            &format!("雷射筆 {name}（開 (0.5, 0.5)、移到 (0.25, 0.75)）"),
            api.laser(Some((0.5, 0.5)), style)
                .and_then(|_| api.laser(Some((0.25, 0.75)), style)),
        );
    }
    r.step("雷射筆關", api.laser(None, Style::Red));

    // 螢幕像素檢查（僅 Windows）：覆蓋層位置、焦點與滑鼠穿透、投影片範圍
    #[cfg(windows)]
    let shot = if probe {
        let (title, size) = deck.clone().unwrap_or_default();
        screen::laser_steps(&mut r, api, &title, size)
    } else {
        None
    };
    #[cfg(not(windows))]
    let _ = &deck;

    r.step("畫線", api.draw(LINE.0, LINE.1, 0xFF0000));
    #[cfg(windows)]
    if let Some(s) = &shot {
        screen::line_step(&mut r, s, true);
    }
    r.step("erase", api.erase());
    #[cfg(windows)]
    if let Some(s) = &shot {
        screen::line_step(&mut r, s, false);
    }

    if probe && let Some(secs) = soak_seconds() {
        soak(&mut r, api, pages, thumbs, secs);
    }
    #[cfg(windows)]
    if probe {
        let n = super::com::busy_retries();
        r.note(&format!("PowerPoint 忙碌而重試的次數：{n}"));
    }
    if end {
        r.step("結束放映", api.end());
    }

    let report = r.report;
    let _ = writeln!(
        out,
        "RESULT：通過 {} 項，失敗 {} 項",
        report.passed, report.failed
    );
    report
}

#[cfg(test)]
mod tests {
    use super::super::{DeckInfo, Status};
    use super::*;

    struct Fake {
        page: u32,
        pages: u32,
        screen: Screen,
        fail: Vec<&'static str>,
        ended: bool,
        /// 雷射筆「開」時收到的樣式（依序）。
        styles: Vec<Style>,
    }

    impl Fake {
        fn new(fail: &[&'static str]) -> Fake {
            Fake {
                page: 1,
                pages: 5,
                screen: Screen::Normal,
                fail: fail.to_vec(),
                ended: false,
                styles: Vec::new(),
            }
        }
        fn gate(&self, what: &str) -> Result<(), String> {
            if self.fail.contains(&what) {
                Err(format!("{what} 壞了"))
            } else {
                Ok(())
            }
        }
    }

    impl ShowApi for Fake {
        fn info(&mut self) -> Result<DeckInfo, String> {
            self.gate("info")?;
            Ok(DeckInfo {
                title: "測試".into(),
                notes: (1..=self.pages)
                    .map(|n| format!("備註 {n}\n第二行"))
                    .collect(),
                titles: (1..=self.pages).map(|n| format!("第 {n} 頁")).collect(),
                size: (960.0, 540.0),
            })
        }
        fn status(&mut self) -> Result<Option<Status>, String> {
            self.gate("status")?;
            Ok(Some(Status {
                page: self.page,
                screen: self.screen,
            }))
        }
        fn next(&mut self) -> Result<(), String> {
            self.gate("next")?;
            self.page = (self.page + 1).min(self.pages);
            Ok(())
        }
        fn previous(&mut self) -> Result<(), String> {
            self.page = self.page.saturating_sub(1).max(1);
            Ok(())
        }
        fn first(&mut self) -> Result<(), String> {
            self.page = 1;
            Ok(())
        }
        fn last(&mut self) -> Result<(), String> {
            self.page = self.pages;
            Ok(())
        }
        fn goto(&mut self, page: u32) -> Result<(), String> {
            self.page = page;
            Ok(())
        }
        fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
            self.screen = screen;
            Ok(())
        }
        fn export_thumb(&mut self, _: u32, path: &Path, _: u32) -> Result<(), String> {
            self.gate("thumb")?;
            std::fs::write(path, [0x89, 0x50, 0x4E, 0x47, 0, 0]).map_err(|e| e.to_string())
        }
        fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String> {
            if at.is_some() {
                self.styles.push(style);
            }
            self.gate("laser")
        }
        fn draw(&mut self, _: (f64, f64), _: (f64, f64), _: u32) -> Result<(), String> {
            Ok(())
        }
        fn erase(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn end(&mut self) -> Result<(), String> {
            self.gate("end")?;
            self.ended = true;
            Ok(())
        }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dotcue-check-{name}-{}", std::process::id()))
    }

    fn go_with(fake: &mut Fake, name: &str, end: bool) -> (Report, String) {
        let d = dir(name);
        let mut out = Vec::new();
        // 假的 ShowApi 沒有放映畫面，不做螢幕像素檢查與連續操作測試
        let report = run_with_gap(fake, &mut out, &d, Duration::ZERO, end, false);
        let _ = std::fs::remove_dir_all(&d);
        (report, String::from_utf8(out).unwrap())
    }

    fn go(fake: &mut Fake, name: &str) -> (Report, String) {
        go_with(fake, name, false)
    }

    #[test]
    fn all_pass() {
        let mut fake = Fake::new(&[]);
        let (report, text) = go(&mut fake, "pass");
        assert!(!fake.ended, "run 不結束放映");
        assert!(!text.contains("結束放映"));
        assert!(report.ok(), "{text}");
        assert_eq!(report.passed, 19);
        assert!(text.lines().filter(|l| l.starts_with("PASS ")).count() == 19);
        for name in ["紅", "綠", "藍", "聚光"] {
            assert!(text.contains(&format!("PASS 雷射筆 {name}")), "{text}");
        }
        let (r, g, b, spot) = (Style::Red, Style::Green, Style::Blue, Style::Spotlight);
        assert_eq!(fake.styles, [r, r, g, g, b, b, spot, spot]);
        assert!(!text.contains("FAIL"));
        assert!(text.contains("備註 1 第二行"));
        assert!(text.trim_end().ends_with("RESULT：通過 19 項，失敗 0 項"));
    }

    #[test]
    fn failures_do_not_stop_later_steps() {
        let (report, text) = go(&mut Fake::new(&["laser", "thumb"]), "fail");
        assert!(!report.ok());
        assert_eq!(report.failed, 6);
        assert!(text.contains("FAIL export_thumb 1：thumb 壞了"));
        assert!(text.contains("FAIL 雷射筆關：laser 壞了"));
        assert!(text.contains("PASS erase"));
        assert!(text.trim_end().ends_with("RESULT：通過 13 項，失敗 6 項"));
    }

    #[test]
    fn wrong_page_is_reported() {
        // next 沒有真的翻頁
        let (report, text) = go(&mut Fake::new(&["next"]), "next");
        assert_eq!(report.failed, 1, "{text}");
        assert!(text.contains("FAIL next：next 壞了"));
    }

    #[test]
    fn run_and_end_ends_the_show_as_last_step() {
        let mut fake = Fake::new(&[]);
        let (report, text) = go_with(&mut fake, "end", true);
        assert!(fake.ended);
        assert!(report.ok(), "{text}");
        assert_eq!(report.passed, 20);
        let steps: Vec<&str> = text.lines().filter(|l| l.starts_with("PASS ")).collect();
        assert_eq!(steps.last(), Some(&"PASS 結束放映"));
        assert!(text.trim_end().ends_with("RESULT：通過 20 項，失敗 0 項"));
    }

    #[test]
    fn failed_end_is_reported() {
        let mut fake = Fake::new(&["end"]);
        let (report, text) = go_with(&mut fake, "end-fail", true);
        assert!(!fake.ended);
        assert_eq!(report.failed, 1, "{text}");
        assert!(text.contains("FAIL 結束放映：end 壞了"));
        assert!(text.trim_end().ends_with("RESULT：通過 19 項，失敗 1 項"));
    }

    #[test]
    fn head_truncates_and_flattens() {
        assert_eq!(head("a\nb"), "a b");
        assert_eq!(head(&"字".repeat(25)), format!("{}…", "字".repeat(20)));
    }
}
