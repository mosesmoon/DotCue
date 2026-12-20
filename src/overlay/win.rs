//! Windows 覆蓋層：一條專用執行緒、自己的訊息迴圈，擁有所有覆蓋層視窗。
//!
//! - 視窗皆為 `WS_POPUP` 加 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST |
//!   WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`：置頂、滑鼠穿透、不搶焦點、不進工作列與 Alt‑Tab。
//! - 光點：一個視窗，貼圖用 `UpdateLayeredWindow` 設一次，之後移動只改視窗位置。
//! - spotlight：單一視窗覆蓋整個 `area`，背後是一塊只配置一次的 32 位元 DIB section
//!   （預乘 alpha）。第一次顯示整塊填暗色並畫上亮圈；之後移動只重畫「舊亮圈 ∪ 新亮圈」
//!   那一小塊，再用 `UpdateLayeredWindowIndirect` 的 `prcDirty` 只更新該髒矩形。
//!   整個畫面只有一個視窗，不存在多視窗之間的接縫。隱藏或換成光點樣式時釋放 DIB。
//! - `show` 只把最新的目標放進共享欄位再喚醒覆蓋層執行緒，不排隊、不阻塞。

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HTTRANSPARENT, HWND_MESSAGE,
    HWND_TOPMOST, KillTimer, MA_NOACTIVATE, MSG, PostMessageW, RegisterClassExW,
    SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetTimer, SetWindowPos, TranslateMessage, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
    UpdateLayeredWindow, UpdateLayeredWindowIndirect, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::{
    Bitmap, Monitor, Rect, Span, Style, dot_bitmap, spot_clip, spot_paint, spotlight_bitmap,
    spotlight_radius,
};

/// 超過這段時間沒有新的 `show` 就自動隱藏。
const AUTO_HIDE: Duration = Duration::from_millis(1500);
/// 檢查自動隱藏的計時器間隔（毫秒）。
const TIMER_MS: u32 = 100;
/// 計時器編號。
const TIMER_ID: usize = 1;

/// 交給覆蓋層執行緒的目標；只保留最後一筆。
#[derive(Clone, Copy)]
enum Cmd {
    Show {
        area: Rect,
        style: Style,
        x: f64,
        y: f64,
    },
    Hide,
}

/// 呼叫端與覆蓋層執行緒共用的狀態。
struct Shared {
    slot: Mutex<Option<Cmd>>,
    /// 控制視窗的 HWND（以整數保存，0 表示尚未建立）。
    hwnd: AtomicIsize,
    /// 已有一個尚未處理的喚醒訊息在途中。
    pending: AtomicBool,
    /// 已送出的更新次數（在 `slot` 的鎖內遞增）。
    submitted: AtomicU64,
    /// 覆蓋層執行緒已處理到第幾次。
    processed: AtomicU64,
}

static SHARED: Shared = Shared {
    slot: Mutex::new(None),
    hwnd: AtomicIsize::new(0),
    pending: AtomicBool::new(false),
    submitted: AtomicU64::new(0),
    processed: AtomicU64::new(0),
};

/// 覆蓋層執行緒是否成功啟動（行程內只啟動一次）。
static START: OnceLock<bool> = OnceLock::new();

/// 確保覆蓋層執行緒已啟動；回傳是否可用。
fn ensure() -> bool {
    *START.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("dotcue-overlay".into())
            .spawn(move || thread_main(tx))
            .is_ok();
        spawned && rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
    })
}

pub fn available() -> bool {
    ensure()
}

pub fn show(area: Rect, style: Style, x: f64, y: f64) {
    if !ensure() {
        return;
    }
    submit(Cmd::Show { area, style, x, y });
}

pub fn hide() {
    // 從沒啟動過就沒有東西要隱藏，也不必為此啟動執行緒。
    if START.get() != Some(&true) {
        return;
    }
    submit(Cmd::Hide);
}

/// 等到覆蓋層執行緒處理完目前已送出的所有更新（最多約 2 秒）。
pub fn flush() {
    if START.get() != Some(&true) {
        return;
    }
    let target = SHARED.submitted.load(Ordering::SeqCst);
    let t0 = Instant::now();
    while SHARED.processed.load(Ordering::SeqCst) < target && t0.elapsed() < Duration::from_secs(2)
    {
        std::thread::yield_now();
    }
}

fn submit(cmd: Cmd) {
    {
        let mut g = SHARED.slot.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(cmd);
        SHARED.submitted.fetch_add(1, Ordering::SeqCst);
    }
    if SHARED.pending.swap(true, Ordering::SeqCst) {
        return; // 已有喚醒訊息在途中，它會取走最新的一筆。
    }
    let h = SHARED.hwnd.load(Ordering::SeqCst);
    // SAFETY: h 是覆蓋層執行緒建立的控制視窗；PostMessageW 可跨執行緒呼叫，失敗時視窗已不存在。
    let ok = h != 0
        && unsafe { PostMessageW(Some(HWND(h as *mut c_void)), WM_APP, WPARAM(0), LPARAM(0)) }
            .is_ok();
    if !ok {
        SHARED.pending.store(false, Ordering::SeqCst);
    }
}

// ───────────────────────── 螢幕列舉 ─────────────────────────

pub fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: 暫時把本執行緒切成 Per‑Monitor DPI 感知 V2 以取得實體像素，列舉完立即還原；
    // 回呼只透過 LPARAM 取得 list 的可變參照，且 EnumDisplayMonitors 是同步呼叫。
    unsafe {
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut list as *mut Vec<Monitor> as isize),
        );
        if !old.0.is_null() {
            SetThreadDpiAwarenessContext(old);
        }
    }
    list.sort_by_key(|m| !m.primary); // 穩定排序：主螢幕排第一，其餘維持列舉順序。
    list
}

unsafe extern "system" fn enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: lparam 是 monitors() 傳入、仍然有效的 Vec<Monitor> 指標。
    let list = unsafe { &mut *(lparam.0 as *mut Vec<Monitor>) };
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW 以 MONITORINFO 開頭，cbSize 已設為擴充結構大小。
    let ok = unsafe { GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) };
    if ok.as_bool() {
        let r = mi.monitorInfo.rcMonitor;
        let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
        let device = String::from_utf16_lossy(&mi.szDevice[..len]);
        list.push(Monitor {
            name: device.trim_start_matches(r"\\.\").to_string(),
            rect: Rect {
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
            },
            primary: mi.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
        });
    }
    true.into()
}

// ───────────────────────── 貼圖資源 ─────────────────────────

/// 一張選進記憶體 DC 的 32 位元 DIB，供 `UpdateLayeredWindow` 當來源。
struct Tex {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    /// DIB 像素記憶體（由上而下的 BGRA），生命週期與本物件相同。
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Tex {
    /// 建立 `w`×`h`、內容全為 0 的 DIB。
    fn blank(w: i32, h: i32) -> Option<Tex> {
        if w <= 0 || h <= 0 {
            return None;
        }
        // SAFETY: 建立記憶體 DC 與 DIB section；失敗時釋放已建立的資源。
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // 負值＝由上而下
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            Some(Tex {
                dc,
                bmp,
                old,
                bits: bits as *mut u8,
                w,
                h,
            })
        }
    }

    /// 由預乘 alpha 的 BGRA 貼圖建立。
    fn new(b: &Bitmap) -> Option<Tex> {
        let tex = Tex::blank(b.w, b.h)?;
        // SAFETY: bits 指向 w*h*4 位元組的 DIB 記憶體，b.bgra 長度正好相同，兩者不重疊。
        unsafe { std::ptr::copy_nonoverlapping(b.bgra.as_ptr(), tex.bits, b.bgra.len()) };
        Some(tex)
    }

    /// 以 32 位元字（B、G、R、A 由低位到高位）檢視整塊 DIB。
    fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: DIB section 的記憶體至少 4 位元組對齊、大小為 w*h*4，且只由本物件擁有；
        // 回傳的可變參照受 &mut self 約束，不會與其他參照重疊。
        unsafe { std::slice::from_raw_parts_mut(self.bits as *mut u32, (self.w * self.h) as usize) }
    }
}

impl Drop for Tex {
    fn drop(&mut self) {
        // SAFETY: 這些控制代碼都是 Tex::blank 建立、只由本物件擁有。
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// 用 `tex` 的 (`src`, `size`) 區塊更新分層視窗的內容、位置與大小。
fn update_layered(hwnd: HWND, tex: &Tex, dst: POINT, src: POINT, size: SIZE) {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: hwnd 為本執行緒建立的分層視窗，tex.dc 在呼叫期間有效。
    let _ = unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(tex.dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    };
}

/// 只把 `tex` 中視窗內座標 `dirty` 這一塊更新到分層視窗（位置與大小維持 `area`）。
///
/// 必須明確帶入 `pptDst`／`psize`：實測在 Windows 11 上兩者為 NULL 時，髒矩形更新會被 DWM 忽略。
fn update_dirty(hwnd: HWND, tex: &Tex, area: Rect, dirty: Span) {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let src = POINT { x: 0, y: 0 };
    let dst = POINT {
        x: area.x,
        y: area.y,
    };
    let sz = SIZE {
        cx: area.w,
        cy: area.h,
    };
    let rc = RECT {
        left: dirty.0,
        top: dirty.1,
        right: dirty.2,
        bottom: dirty.3,
    };
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcDst: HDC::default(),
        pptDst: &dst,
        psize: &sz,
        hdcSrc: tex.dc,
        pptSrc: &src,
        crKey: COLORREF(0),
        pblend: &blend,
        dwFlags: ULW_ALPHA,
        prcDirty: &rc,
    };
    // SAFETY: info 內的指標都指向本函式的區域變數，呼叫期間有效；hwnd 為本執行緒建立的分層視窗。
    let _ = unsafe { UpdateLayeredWindowIndirect(hwnd, &info) };
}

// ───────────────────────── 覆蓋層狀態 ─────────────────────────

/// spotlight 的畫面緩衝：一塊涵蓋整個 `area` 的 DIB 與目前亮圈位置。
struct SpotBuf {
    tex: Tex,
    area: Rect,
    /// 亮圈貼圖左上角在 `area` 內的座標（可為負，代表超出 `area`）。
    origin: (i32, i32),
}

struct Ui {
    ctl: HWND,
    dot: HWND,
    /// spotlight 的單一覆蓋視窗。
    spot: HWND,
    /// 光點貼圖與其對應的 (樣式, area 高度)。
    dot_tex: Option<((Style, i32), Tex)>,
    /// spotlight 亮圈貼圖與其對應的 area 高度。
    hole_bmp: Option<(i32, Bitmap)>,
    /// spotlight 顯示期間才存在的畫面緩衝。
    spot_buf: Option<SpotBuf>,
    dot_visible: bool,
    spot_visible: bool,
    deadline: Instant,
    timer_on: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOOLWINDOW.0,
);

/// 覆蓋層視窗的共同訊息處理：永遠不取得焦點，滑鼠穿透。
fn common_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: 轉交預設處理。
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn tex_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    common_proc(hwnd, msg, wp, lp)
}

unsafe extern "system" fn ctl_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP => {
            drain();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ID => {
            UI.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut()
                    && let Some(ui) = g.as_mut()
                    && Instant::now() >= ui.deadline
                {
                    ui.hide_all();
                }
            });
            LRESULT(0)
        }
        // SAFETY: 轉交預設處理。
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// 取走最新的一筆目標並套用。
fn drain() {
    SHARED.pending.store(false, Ordering::SeqCst);
    let (cmd, snapshot) = {
        let mut g = SHARED.slot.lock().unwrap_or_else(|e| e.into_inner());
        (g.take(), SHARED.submitted.load(Ordering::SeqCst))
    };
    UI.with(|cell| {
        if let Ok(mut g) = cell.try_borrow_mut()
            && let Some(ui) = g.as_mut()
        {
            match cmd {
                Some(Cmd::Show { area, style, x, y }) => ui.show(area, style, x, y),
                Some(Cmd::Hide) => ui.hide_all(),
                None => {}
            }
        }
    });
    SHARED.processed.store(snapshot, Ordering::SeqCst);
}

const NO_MOVE_SIZE_Z: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOZORDER.0 | SWP_NOACTIVATE.0);

impl Ui {
    fn hide_window(hwnd: HWND) {
        // SAFETY: hwnd 為本執行緒建立的視窗。
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SET_WINDOW_POS_FLAGS(NO_MOVE_SIZE_Z.0 | SWP_HIDEWINDOW.0),
            )
        };
    }

    fn hide_dot(&mut self) {
        if self.dot_visible {
            Self::hide_window(self.dot);
            self.dot_visible = false;
        }
    }

    fn hide_spot(&mut self) {
        if self.spot_visible {
            Self::hide_window(self.spot);
            self.spot_visible = false;
        }
        // 釋放（4K 約 33 MB 的）畫面緩衝。
        self.spot_buf = None;
    }

    fn hide_all(&mut self) {
        self.hide_dot();
        self.hide_spot();
        if self.timer_on {
            // SAFETY: 計時器掛在本執行緒的控制視窗上。
            let _ = unsafe { KillTimer(Some(self.ctl), TIMER_ID) };
            self.timer_on = false;
        }
    }

    fn show(&mut self, area: Rect, style: Style, x: f64, y: f64) {
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        // 以 i64 計算再夾回區域內，避免極端值溢位。
        let cx = (i64::from(area.x) + (x.clamp(0.0, 1.0) * f64::from(area.w)).round() as i64)
            .clamp(i64::from(area.x), i64::from(area.x) + i64::from(area.w) - 1)
            as i32;
        let cy = (i64::from(area.y) + (y.clamp(0.0, 1.0) * f64::from(area.h)).round() as i64)
            .clamp(i64::from(area.y), i64::from(area.y) + i64::from(area.h) - 1)
            as i32;
        if style == Style::Spotlight {
            self.hide_dot();
            self.show_spot(area, cx, cy);
        } else {
            self.hide_spot();
            self.show_dot(area, style, cx, cy);
        }
        self.deadline = Instant::now() + AUTO_HIDE;
        if !self.timer_on {
            // SAFETY: 計時器掛在本執行緒的控制視窗上。
            self.timer_on = unsafe { SetTimer(Some(self.ctl), TIMER_ID, TIMER_MS, None) } != 0;
        }
    }

    fn show_dot(&mut self, area: Rect, style: Style, cx: i32, cy: i32) {
        let key = (style, area.h);
        if self.dot_tex.as_ref().map(|(k, _)| *k) != Some(key) {
            self.dot_tex = Tex::new(&dot_bitmap(style, area.h)).map(|t| (key, t));
            let Some((_, tex)) = &self.dot_tex else {
                return;
            };
            update_layered(
                self.dot,
                tex,
                POINT {
                    x: cx - tex.w / 2,
                    y: cy - tex.h / 2,
                },
                POINT { x: 0, y: 0 },
                SIZE {
                    cx: tex.w,
                    cy: tex.h,
                },
            );
        }
        let Some((_, tex)) = &self.dot_tex else {
            return;
        };
        // SAFETY: self.dot 為本執行緒建立的視窗；不啟動、只移動並維持置頂。
        let _ = unsafe {
            SetWindowPos(
                self.dot,
                Some(HWND_TOPMOST),
                cx - tex.w / 2,
                cy - tex.h / 2,
                0,
                0,
                SET_WINDOW_POS_FLAGS(SWP_NOSIZE.0 | SWP_NOACTIVATE.0 | SWP_SHOWWINDOW.0),
            )
        };
        self.dot_visible = true;
    }

    fn show_spot(&mut self, area: Rect, cx: i32, cy: i32) {
        let r = spotlight_radius(area.h);
        if self.hole_bmp.as_ref().map(|(h, _)| *h) != Some(area.h) {
            self.hole_bmp = Some((area.h, spotlight_bitmap(area.h)));
        }
        let Some((_, hole)) = &self.hole_bmp else {
            return;
        };
        let origin = (cx - area.x - r, cy - area.y - r);
        let full: Span = (0, 0, area.w, area.h);
        let reuse = self.spot_buf.as_ref().is_some_and(|b| b.area == area);
        if !reuse {
            // 第一次顯示或 area 改變：重新配置，整塊填暗色、畫上亮圈，整面更新一次。
            self.spot_buf = None;
            let Some(mut tex) = Tex::blank(area.w, area.h) else {
                return;
            };
            spot_paint(tex.pixels_mut(), area.w, area.h, hole, origin, full);
            update_layered(
                self.spot,
                &tex,
                POINT {
                    x: area.x,
                    y: area.y,
                },
                POINT { x: 0, y: 0 },
                SIZE {
                    cx: area.w,
                    cy: area.h,
                },
            );
            self.spot_buf = Some(SpotBuf { tex, area, origin });
            // SAFETY: self.spot 為本執行緒建立的視窗；顯示但不啟動，並維持置頂。
            let _ = unsafe {
                SetWindowPos(
                    self.spot,
                    Some(HWND_TOPMOST),
                    area.x,
                    area.y,
                    area.w,
                    area.h,
                    SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0 | SWP_SHOWWINDOW.0),
                )
            };
            self.spot_visible = true;
            return;
        }
        let Some(buf) = self.spot_buf.as_mut() else {
            return;
        };
        if buf.origin != origin {
            // 舊、新亮圈外接矩形；相交時合成一塊，否則分兩塊各自更新，避免重畫中間的大片區域。
            let sq = |o: (i32, i32)| -> Span { (o.0, o.1, o.0 + 2 * r, o.1 + 2 * r) };
            let (a, b) = (sq(buf.origin), sq(origin));
            let overlap = a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
            let regions: Vec<Span> = if overlap {
                vec![(a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))]
            } else {
                vec![a, b]
            };
            let regions: Vec<Span> = regions
                .into_iter()
                .filter_map(|s| spot_clip(s, area.w, area.h))
                .collect();
            for &s in &regions {
                spot_paint(buf.tex.pixels_mut(), area.w, area.h, hole, origin, s);
            }
            for &s in &regions {
                update_dirty(self.spot, &buf.tex, area, s);
            }
            buf.origin = origin;
        }
        // SAFETY: self.spot 為本執行緒建立的視窗；只重新確認顯示與置頂，不移動、不改大小、不啟動。
        let _ = unsafe {
            SetWindowPos(
                self.spot,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SET_WINDOW_POS_FLAGS(
                    SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0 | SWP_SHOWWINDOW.0,
                ),
            )
        };
        self.spot_visible = true;
    }
}

// ───────────────────────── 執行緒 ─────────────────────────

fn thread_main(tx: mpsc::Sender<bool>) {
    // SAFETY: 讓本執行緒建立的視窗與座標一律使用實體像素，不依賴 exe 的 manifest。
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Some(ui) = create_ui() else {
        let _ = tx.send(false);
        return;
    };
    SHARED.hwnd.store(ui.ctl.0 as isize, Ordering::SeqCst);
    UI.with(|cell| *cell.borrow_mut() = Some(ui));
    let _ = tx.send(true);

    let mut msg = MSG::default();
    // SAFETY: 標準訊息迴圈；GetMessageW 回傳 0（WM_QUIT）或 -1（錯誤）時結束。
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn register(
    hinst: HINSTANCE,
    name: PCWSTR,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> bool {
    // SAFETY: 註冊視窗類別；lpszClassName 為靜態寬字串。
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinst,
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    }
}

fn create_window(
    hinst: HINSTANCE,
    class: PCWSTR,
    ex: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    parent: Option<HWND>,
) -> Option<HWND> {
    // SAFETY: 建立視窗；大小先設 0×0，之後由 SetWindowPos／UpdateLayeredWindow 決定。
    unsafe {
        CreateWindowExW(
            ex,
            class,
            w!(""),
            style,
            0,
            0,
            0,
            0,
            parent,
            None,
            Some(hinst),
            None,
        )
        .ok()
    }
}

fn create_ui() -> Option<Ui> {
    // SAFETY: 取得本模組的 HINSTANCE。
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
    let tex_class = w!("DotCueOverlayTex");
    let ctl_class = w!("DotCueOverlayCtl");
    if !(register(hinst, tex_class, tex_proc) && register(hinst, ctl_class, ctl_proc)) {
        return None;
    }
    let ctl = create_window(
        hinst,
        ctl_class,
        WINDOW_EX_STYLE(0),
        WINDOW_STYLE(0),
        Some(HWND_MESSAGE),
    )?;
    let dot = create_window(hinst, tex_class, EX_STYLE, WS_POPUP, None)?;
    let spot = create_window(hinst, tex_class, EX_STYLE, WS_POPUP, None)?;
    Some(Ui {
        ctl,
        dot,
        spot,
        dot_tex: None,
        hole_bmp: None,
        spot_buf: None,
        dot_visible: false,
        spot_visible: false,
        deadline: Instant::now(),
        timer_on: false,
    })
}
