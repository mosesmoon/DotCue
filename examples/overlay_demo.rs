//! 覆蓋層示範與自我檢查（僅 Windows）。
//!
//! - 不帶參數：在主螢幕依序展示四種樣式各 3 秒，指標繞圈移動。
//! - `--check`：自動檢查覆蓋層是否真的畫在螢幕上（會短暫用灰色視窗蓋住主螢幕）。

#[cfg(not(windows))]
fn main() {
    println!("只支援 Windows");
}

#[cfg(windows)]
fn main() {
    win::main();
}

#[cfg(windows)]
mod win {
    use std::time::{Duration, Instant};

    use dotcue::overlay::{self, Rect, Style, dot_color, dot_diameter, spotlight_radius};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT,
        CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, EndPaint, FillRect, GRAY_BRUSH, GetDC, GetPixel, GetStockObject, HBRUSH,
        HGDIOBJ, PAINTSTRUCT, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WM_PAINT,
        WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::w;

    pub fn main() {
        // SAFETY: 讓本行程（含擷取用的執行緒）使用實體像素座標。
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let monitors = overlay::monitors();
        println!("偵測到 {} 個螢幕：", monitors.len());
        for m in &monitors {
            println!(
                "  {}{}：{}×{} @ ({}, {})",
                m.name,
                if m.primary { "（主）" } else { "" },
                m.rect.w,
                m.rect.h,
                m.rect.x,
                m.rect.y
            );
        }
        let Some(primary) = monitors.first() else {
            println!("找不到螢幕，或覆蓋層不可用");
            std::process::exit(1);
        };
        if !overlay::available() {
            println!("覆蓋層不可用");
            std::process::exit(1);
        }
        let area = primary.rect;
        if std::env::args().any(|a| a == "--check") {
            std::process::exit(if check(area) { 0 } else { 1 });
        }
        demo(area);
    }

    fn demo(area: Rect) {
        for (name, style) in [
            ("紅光", Style::Red),
            ("綠光", Style::Green),
            ("藍光", Style::Blue),
            ("spotlight", Style::Spotlight),
        ] {
            println!("展示：{name}");
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(3) {
                let a = t0.elapsed().as_secs_f64() * 2.0;
                overlay::show(area, style, 0.5 + 0.3 * a.cos(), 0.5 + 0.3 * a.sin());
                std::thread::sleep(Duration::from_millis(16));
            }
        }
        overlay::hide();
        overlay::flush();
    }

    // ───────────── --check ─────────────

    unsafe extern "system" fn bg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: 標準的 BeginPaint／EndPaint 配對；GRAY_BRUSH 即 #808080 的庫存筆刷。
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                FillRect(hdc, &ps.rcPaint, HBRUSH(GetStockObject(GRAY_BRUSH).0));
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        // SAFETY: 轉交預設處理。
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// 開一個中灰色（#808080）、不置頂的無邊框視窗蓋住 `area`。
    fn open_background(area: Rect) -> Option<HWND> {
        // SAFETY: 註冊類別並建立視窗，皆在主執行緒；視窗由 check 結束時銷毀。
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(bg_proc),
                hInstance: hinst,
                hbrBackground: HBRUSH(GetStockObject(GRAY_BRUSH).0),
                lpszClassName: w!("DotCueOverlayDemoBg"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("DotCueOverlayDemoBg"),
                w!("DotCue overlay check"),
                WS_POPUP,
                area.x,
                area.y,
                area.w,
                area.h,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(hwnd);
            Some(hwnd)
        }
    }

    /// 抽訊息並等待 `ms` 毫秒（背景視窗需要抽訊息才會畫出來）。
    fn pump_for(ms: u64) {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(ms) {
            // SAFETY: 標準的非阻塞訊息處理。
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 擷取 (`x`, `y`) 周圍 5×5 的平均顏色，回傳 `[R, G, B]`。
    fn sample(x: i32, y: i32) -> [i32; 3] {
        sample_n(x, y, 5)
    }

    /// 擷取 (`x`, `y`) 周圍 `n`×`n`（`n` 為奇數）的平均顏色，回傳 `[R, G, B]`。
    fn sample_n(x: i32, y: i32, n: i32) -> [i32; 3] {
        let n_px = n;
        // SAFETY: 螢幕 DC 與記憶體 DC 只在本函式內使用，結束前全部釋放。
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, n_px, n_px);
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let _ = BitBlt(
                mem,
                0,
                0,
                n_px,
                n_px,
                Some(screen),
                x - n_px / 2,
                y - n_px / 2,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            let mut sum = [0i32; 3];
            for j in 0..n_px {
                for i in 0..n_px {
                    let c = GetPixel(mem, i, j).0;
                    sum[0] += (c & 0xFF) as i32;
                    sum[1] += ((c >> 8) & 0xFF) as i32;
                    sum[2] += ((c >> 16) & 0xFF) as i32;
                }
            }
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            sum.map(|v| v / (n_px * n_px))
        }
    }

    /// 整個 `area` 的螢幕擷取（BGRA，由上而下）。
    struct Shot {
        w: i32,
        h: i32,
        data: Vec<u8>,
    }

    impl Shot {
        /// 取 `area` 內相對座標 (`x`, `y`) 的 `[R, G, B]`。
        fn px(&self, x: i32, y: i32) -> [i32; 3] {
            let i = ((y * self.w + x) * 4) as usize;
            [
                i32::from(self.data[i + 2]),
                i32::from(self.data[i + 1]),
                i32::from(self.data[i]),
            ]
        }
    }

    /// 擷取整個 `area`（含分層視窗）；失敗回 `None`。
    fn capture(area: Rect) -> Option<Shot> {
        // SAFETY: 螢幕 DC、記憶體 DC 與 DIB 只在本函式內使用，結束前全部釋放；
        // bits 指向 w*h*4 位元組的 DIB 記憶體，複製完才釋放。
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: area.w,
                    biHeight: -area.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let result = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    let ok = BitBlt(
                        mem,
                        0,
                        0,
                        area.w,
                        area.h,
                        Some(screen),
                        area.x,
                        area.y,
                        ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
                    )
                    .is_ok();
                    let shot = ok.then(|| Shot {
                        w: area.w,
                        h: area.h,
                        data: std::slice::from_raw_parts(
                            bits as *const u8,
                            (area.w * area.h * 4) as usize,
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
            result
        }
    }

    /// 與覆蓋層相同的規則，把相對位置換算成螢幕上的指標座標。
    fn target(area: Rect, x: f64, y: f64) -> (i32, i32) {
        let px = area.x + (x * f64::from(area.w)).round() as i32;
        let py = area.y + (y * f64::from(area.h)).round() as i32;
        (
            px.clamp(area.x, area.x + area.w - 1),
            py.clamp(area.y, area.y + area.h - 1),
        )
    }

    fn check(area: Rect) -> bool {
        let Some(bg) = open_background(area) else {
            println!("無法建立背景視窗");
            return false;
        };
        pump_for(500);
        let (cx, cy) = (area.x + area.w / 2, area.y + area.h / 2);
        let (kx, ky) = (
            area.x + (f64::from(area.w) * 0.05) as i32,
            area.y + (f64::from(area.h) * 0.05) as i32,
        );
        println!(
            "螢幕 {}×{}，中心 ({cx}, {cy})，角落 ({kx}, {ky})",
            area.w, area.h
        );
        let base_c = sample(cx, cy);
        let base_k = sample(kx, ky);
        println!("基準：中心 {base_c:?}，角落 {base_k:?}");

        let mut errors: Vec<String> = Vec::new();
        if base_c.iter().any(|&v| (v - 0x80).abs() > 12) {
            errors.push(format!(
                "基準中心不是中灰色：{base_c:?}（桌面可能不可擷取）"
            ));
        }

        // (b)(c) 三種雷射色：中心是過曝核心，半徑 60% 處（不透明實心區）是高飽和純色。
        let core_r = f64::from(dot_diameter(area.h)) / 2.0;
        let off = (core_r * 0.6).round() as i32;
        for (name, style, dom, limits) in [
            ("紅", Style::Red, 0, [255, 70, 70]),
            ("綠", Style::Green, 1, [70, 255, 70]),
            ("藍", Style::Blue, 2, [70, 110, 255]),
        ] {
            overlay::show(area, style, 0.5, 0.5);
            pump_for(300);
            let (hot, solid) = (sample_n(cx, cy, 1), sample_n(cx + off, cy, 1));
            println!(
                "{name}光 {:?}：中心（過曝核心）{hot:?}，半徑 60% 處 {solid:?}",
                dot_color(style)
            );
            if solid[dom] < 240 {
                errors.push(format!("{name}光：實心區主色分量 < 240 {solid:?}"));
            }
            for i in (0..3).filter(|&i| i != dom) {
                if solid[i] > limits[i] {
                    errors.push(format!(
                        "{name}光：實心區分量 {i} 超過 {} {solid:?}",
                        limits[i]
                    ));
                }
                if hot[i] < solid[i] + 20 {
                    errors.push(format!(
                        "{name}光：中心沒有比實心區更白 {hot:?} vs {solid:?}"
                    ));
                }
            }
            if hot[dom] < 250 {
                errors.push(format!("{name}光：中心主色分量不是滿值 {hot:?}"));
            }
            if solid == base_c {
                errors.push(format!("{name}光：與基準相同 {solid:?}"));
            }
        }

        // (d) spotlight：角落明顯變暗，中心維持基準亮度。
        overlay::show(area, Style::Spotlight, 0.5, 0.5);
        pump_for(300);
        let (pc, pk) = (sample(cx, cy), sample(kx, ky));
        println!("spotlight：中心 {pc:?}，角落 {pk:?}");
        if (0..3).any(|i| (pc[i] - base_c[i]).abs() > 12) {
            errors.push(format!("spotlight 中心不應變暗：{pc:?} vs 基準 {base_c:?}"));
        }
        if (0..3).any(|i| pk[i] > base_k[i] * 3 / 4) {
            errors.push(format!("spotlight 角落不夠暗：{pk:?} vs 基準 {base_k:?}"));
        }

        // (d2) spotlight 接縫：亮圈半徑以外的每個像素都必須是暗色；移動到多個位置逐一檢查。
        let r = spotlight_radius(area.h);
        let dark = (f64::from(base_c[0]) * (1.0 - f64::from(overlay::SPOT_DARK_ALPHA) / 255.0))
            .round() as i32;
        println!("spotlight 半徑 {r}，預期暗色 ≈ {dark}（±2）");
        let stops: [(f64, f64); 18] = [
            (0.5, 0.5),
            (0.0, 0.0),
            (1.0, 0.0),
            (1.0, 1.0),
            (0.0, 1.0),
            (0.5, 0.0),
            (0.5, 1.0),
            (0.0, 0.5),
            (1.0, 0.5),
            (0.5, 0.5),
            (0.501, 0.5),
            (0.503, 0.502),
            (0.52, 0.51),
            (0.53, 0.53),
            (0.1, 0.9),
            (0.9, 0.1),
            (0.3, 0.3),
            (0.31, 0.3),
        ];
        let mut prev: Option<(i32, i32)> = None;
        let mut bad_total = 0;
        for &(fx, fy) in &stops {
            let (tx, ty) = target(area, fx, fy);
            overlay::show(area, Style::Spotlight, fx, fy);
            overlay::flush();
            pump_for(250);
            let Some(shot) = capture(area) else {
                errors.push("無法擷取螢幕".to_string());
                break;
            };
            let (lx, ly) = (tx - area.x, ty - area.y);
            let mut bad: Vec<String> = Vec::new();
            let mut checked = 0u64;
            for y in 0..shot.h {
                let dy = f64::from(y) + 0.5 - f64::from(ly);
                for x in 0..shot.w {
                    let dx = f64::from(x) + 0.5 - f64::from(lx);
                    if dx * dx + dy * dy > f64::from(r) * f64::from(r) {
                        checked += 1;
                        let p = shot.px(x, y);
                        if p.iter().any(|&v| (v - dark).abs() > 2) {
                            if bad.len() < 5 {
                                bad.push(format!("({x},{y})={p:?}"));
                            }
                            bad_total += 1;
                        }
                    }
                }
            }
            let centre = shot.px(lx, ly);
            let mut note = String::new();
            if let Some((px, py)) = prev {
                let (px, py) = (px - area.x, py - area.y);
                // 前一個位置若落在新亮圈之外，必須已經恢復成暗色（沒有殘影）。
                let far = (f64::from(px - lx)).hypot(f64::from(py - ly)) > f64::from(r) + 1.0;
                if far {
                    let p = shot.px(px, py);
                    if p.iter().any(|&v| (v - dark).abs() > 2) {
                        errors.push(format!("({fx},{fy})：前一位置 ({px},{py}) 殘影 {p:?}"));
                    }
                    note = format!("，前位置已恢復 {p:?}");
                }
            }
            println!(
                "  spotlight ({fx:.3},{fy:.3}) → ({lx},{ly})：檢查 {checked} 像素，異常 {}，亮圈中心 {centre:?}{note}",
                bad.len()
            );
            if !bad.is_empty() {
                errors.push(format!(
                    "spotlight ({fx},{fy}) 亮圈外有非暗色像素：{}",
                    bad.join(" ")
                ));
            }
            if (0..3).any(|i| (centre[i] - base_c[i]).abs() > 12) {
                errors.push(format!("spotlight ({fx},{fy}) 亮圈中心被壓暗 {centre:?}"));
            }
            prev = Some((tx, ty));
        }
        println!("spotlight 接縫掃描：異常像素共 {bad_total}");

        // (e) hide 之後回到基準。
        overlay::hide();
        pump_for(300);
        let (hc, hk) = (sample(cx, cy), sample(kx, ky));
        println!("hide 之後：中心 {hc:?}，角落 {hk:?}");
        if (0..3).any(|i| (hc[i] - base_c[i]).abs() > 6 || (hk[i] - base_k[i]).abs() > 6) {
            errors.push(format!("hide 之後沒有回到基準：中心 {hc:?}、角落 {hk:?}"));
        }

        // (f) 連續 200 次 spotlight show（位置不同）的平均耗時。
        let n = 200;
        let t0 = Instant::now();
        let mut call_total = Duration::ZERO;
        for i in 0..n {
            let a = f64::from(i) * 0.15;
            let c0 = Instant::now();
            overlay::show(
                area,
                Style::Spotlight,
                0.5 + 0.4 * a.cos(),
                0.5 + 0.4 * a.sin(),
            );
            call_total += c0.elapsed();
            overlay::flush(); // 等覆蓋層執行緒真的更新完，才是完整的單次耗時
        }
        let total = t0.elapsed();
        println!(
            "200 次 spotlight show：平均 {:.3} ms（含等待覆蓋層更新完成），show 呼叫本身平均 {:.4} ms",
            total.as_secs_f64() * 1000.0 / f64::from(n),
            call_total.as_secs_f64() * 1000.0 / f64::from(n)
        );
        overlay::hide();
        overlay::flush();

        // SAFETY: bg 是本函式建立的視窗。
        unsafe {
            let _ = DestroyWindow(bg);
        }
        pump_for(50);

        if errors.is_empty() {
            println!("CHECK 通過");
            true
        } else {
            for e in &errors {
                println!("差異：{e}");
            }
            println!("CHECK 失敗");
            false
        }
    }
}
