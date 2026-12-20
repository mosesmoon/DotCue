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

    use dotcue::overlay::{self, Rect, Style};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC,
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
        WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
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
                WS_EX_TOOLWINDOW,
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
        const N: i32 = 5;
        // SAFETY: 螢幕 DC 與記憶體 DC 只在本函式內使用，結束前全部釋放。
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, N, N);
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let _ = BitBlt(
                mem,
                0,
                0,
                N,
                N,
                Some(screen),
                x - N / 2,
                y - N / 2,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            let mut sum = [0i32; 3];
            for j in 0..N {
                for i in 0..N {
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
            sum.map(|v| v / (N * N))
        }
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

        // (b)(c) 三種雷射色：主色分量要明顯高於另外兩個，且與基準不同。
        for (name, style, dom) in [
            ("紅", Style::Red, 0),
            ("綠", Style::Green, 1),
            ("藍", Style::Blue, 2),
        ] {
            overlay::show(area, style, 0.5, 0.5);
            pump_for(300);
            let p = sample(cx, cy);
            println!("{name}光中心：{p:?}");
            let others: Vec<i32> = (0..3).filter(|&i| i != dom).map(|i| p[i]).collect();
            if !others.iter().all(|&o| p[dom] >= o + 40) {
                errors.push(format!("{name}光：主色分量不夠明顯 {p:?}"));
            }
            if (p[dom] - base_c[dom]).abs() < 30 && p == base_c {
                errors.push(format!("{name}光：與基準相同 {p:?}"));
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
