//! 用 Windows 的 COM 自動化（IDispatch 晚期繫結）操作 PowerPoint。
//!
//! 只用到 PowerPoint 物件模型裡很穩定的部分：
//! `Application.Presentations.Open`、`SlideShowSettings.Run`、`SlideShowWindow.View`
//! 的 `Next/Previous/First/Last/GotoSlide/State/Exit`、`Slide.Export`、`DrawLine`、`EraseDrawing`。
//! 雷射筆不經過 PowerPoint：只取放映視窗的位置，光點由 [`crate::overlay`] 的覆蓋層畫。
//!
//! 實機驗證（Microsoft 365 PowerPoint 16.0 x64，見 `docs/VERIFY.md`）得到的幾個事實：
//! - `SlideShowWindow` 沒有 `HWND` 屬性（`DISP_E_MEMBERNOTFOUND`），放映視窗要自己用視窗類別
//!   `screenClass` 找。
//! - `DrawLine` 的座標是投影片左上角起算的點（pt），不必先設 `PointerType`；
//!   線一律是黑色，`PointerColor` 影響不了它。
//! - 換頁後筆跡不會消失（回到該頁還在）；`EraseDrawing` 會清掉這場放映所有投影片的筆跡。
//! - 放映中有筆跡時 `Exit` 會跳出「是否要保留筆跡標註?」的強制回應對話框，`Exit` 卡到有人按下按鈕為止。

use std::fmt;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CO_E_OBJNOTCONNECTED, DISP_E_EXCEPTION, E_FAIL, HWND, LPARAM, POINT, RECT, RPC_E_CALL_REJECTED,
    RPC_E_DISCONNECTED, RPC_E_SERVERCALL_RETRYLATER,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CLSIDFromProgID, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
    DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO, IDispatch,
};
use windows::Win32::System::Ole::{DISPID_PROPERTYPUT, GetActiveObject};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VT_BSTR, VT_DISPATCH, VT_I4, VT_R4, VT_R8, VariantChangeType, VariantClear,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetClientRect, GetWindowRect, GetWindowTextW, IsWindow,
    IsWindowVisible,
};
use windows::core::{BOOL, BSTR, GUID, HRESULT, Interface, PCWSTR, w};

use super::{DeckInfo, Screen, ShowApi, Source, Status, slide_rect};
use crate::overlay::{self, Style};

const LOCALE_USER_DEFAULT: u32 = 0x0400;
const MSO_TRUE: i32 = -1;
const MSO_FALSE: i32 = 0;
// PpSlideShowState
const PP_RUNNING: i32 = 1;
const PP_BLACK: i32 = 3;
const PP_WHITE: i32 = 4;
/// 放映到最後一頁之後的「放映結束，按一下即可離開」黑畫面；這時沒有目前投影片。
const PP_DONE: i32 = 5;
// PpPlaceholderType
const PP_PLACEHOLDER_BODY: i32 = 2;
/// PowerPoint 全螢幕放映視窗的視窗類別。
pub(super) const SHOW_CLASS: &str = "screenClass";

/// 這個行程裡 [`Disp::invoke`] 因為 PowerPoint 忙碌而重試的累計次數（診斷用）。
static BUSY_RETRIES: AtomicU32 = AtomicU32::new(0);

/// 到目前為止因為 PowerPoint 忙碌而重試的次數；`--ppt-check` 用來確認正常操作下不會誤觸發。
pub(super) fn busy_retries() -> u32 {
    BUSY_RETRIES.load(Ordering::Relaxed)
}

/// `RPC_S_SERVER_UNAVAILABLE`（Win32 錯誤 1722）包成 HRESULT 的值；`windows` 沒有現成的 HRESULT 常數。
const RPC_S_SERVER_UNAVAILABLE: HRESULT = HRESULT(0x800706BA_u32 as i32);
/// PowerPoint 忙碌（對話框開著、正在存檔）時重試的間隔。
const RETRY_GAP: Duration = Duration::from_millis(50);
/// 忙碌時最多重試多久，之後才回報錯誤。
const RETRY_FOR: Duration = Duration::from_secs(1);

/// 保留 HRESULT 的 COM 錯誤。`com.rs` 內部用它判斷「忙碌」「物件已失效」；
/// 對外（[`ShowApi`]）在邊界轉成字串。
#[derive(Clone, Debug)]
struct ComError {
    hresult: i32,
    message: String,
}

impl ComError {
    fn new(hresult: HRESULT, message: impl Into<String>) -> ComError {
        ComError {
            hresult: hresult.0,
            message: message.into(),
        }
    }

    /// 不是 COM 回傳的錯誤（例如型別不對），一律用 `E_FAIL`。
    fn other(message: impl Into<String>) -> ComError {
        ComError::new(E_FAIL, message)
    }

    fn from_win(e: &windows::core::Error, prefix: &str) -> ComError {
        let message = if prefix.is_empty() {
            e.message()
        } else {
            format!("{prefix}：{}", e.message())
        };
        ComError::new(e.code(), message)
    }

    fn is(&self, code: HRESULT) -> bool {
        self.hresult == code.0
    }

    /// PowerPoint 暫時忙碌，稍後再試可能會成功。
    fn busy(&self) -> bool {
        self.is(RPC_E_CALL_REJECTED) || self.is(RPC_E_SERVERCALL_RETRYLATER)
    }

    /// 遠端物件已經不存在（PowerPoint 關掉了、物件被釋放）。
    fn gone(&self) -> bool {
        self.is(RPC_E_DISCONNECTED)
            || self.is(RPC_S_SERVER_UNAVAILABLE)
            || self.is(CO_E_OBJNOTCONNECTED)
    }
}

impl fmt::Display for ComError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}（0x{:08X}）", self.message, self.hresult as u32)
    }
}

impl From<ComError> for String {
    fn from(e: ComError) -> String {
        e.to_string()
    }
}

/// 自動釋放的 VARIANT。
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: self.0 是由本模組初始化、或由 COM 呼叫填入的合法 VARIANT；
        // VariantClear 釋放它擁有的 BSTR／介面，之後 self.0 變成 VT_EMPTY。
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl Var {
    fn empty() -> Var {
        Var(VARIANT::default())
    }

    fn with(
        vt: VARENUM,
        fill: impl FnOnce(&mut windows::Win32::System::Variant::VARIANT_0_0_0),
    ) -> Var {
        let mut v = VARIANT::default();
        // SAFETY: 寫入全新、全為零的 VARIANT 的型別標記和對應的值欄位。
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = vt;
            fill(&mut inner.Anonymous);
        }
        Var(v)
    }

    fn i32(n: i32) -> Var {
        Var::with(VT_I4, |u| u.lVal = n)
    }

    fn f32(n: f32) -> Var {
        Var::with(VT_R4, |u| u.fltVal = n)
    }

    fn str(s: &str) -> Var {
        // BSTR 交給 VARIANT 擁有，由 Var 的 Drop（VariantClear）釋放一次。
        Var::with(VT_BSTR, |u| u.bstrVal = ManuallyDrop::new(BSTR::from(s)))
    }

    fn vt(&self) -> VARENUM {
        // SAFETY: vt 永遠可以讀。
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn convert(&self, vt: VARENUM) -> Result<Var, ComError> {
        let mut out = Var::empty();
        // SAFETY: 兩個都是合法的 VARIANT；out 由 Var 負責釋放。
        unsafe { VariantChangeType(&mut out.0, &self.0, Default::default(), vt) }
            .map_err(|e| ComError::from_win(&e, ""))?;
        Ok(out)
    }

    fn to_i32(&self) -> Result<i32, ComError> {
        let v = self.convert(VT_I4)?;
        // SAFETY: 轉換成 VT_I4 之後 lVal 有效。
        Ok(unsafe { v.0.Anonymous.Anonymous.Anonymous.lVal })
    }

    fn to_f64(&self) -> Result<f64, ComError> {
        let v = self.convert(VT_R8)?;
        // SAFETY: 轉換成 VT_R8 之後 dblVal 有效。
        Ok(unsafe { v.0.Anonymous.Anonymous.Anonymous.dblVal })
    }

    fn to_string(&self) -> Result<String, ComError> {
        let v = self.convert(VT_BSTR)?;
        // SAFETY: 轉換成 VT_BSTR 之後 bstrVal 有效（由 v 擁有，這裡只讀）。
        Ok(unsafe { String::from_utf16_lossy(&v.0.Anonymous.Anonymous.Anonymous.bstrVal) })
    }

    fn to_dispatch(&self) -> Result<Disp, ComError> {
        if self.vt() != VT_DISPATCH {
            return Err(ComError::other("PowerPoint 回傳的不是物件"));
        }
        // SAFETY: vt 是 VT_DISPATCH，pdispVal 有效；clone 會 AddRef，
        // 得到的 Disp 在 drop 時 Release，原本那份參考仍由 self（VariantClear）釋放。
        let d = unsafe { (*self.0.Anonymous.Anonymous.Anonymous.pdispVal).clone() };
        d.map(Disp)
            .ok_or_else(|| ComError::other("PowerPoint 回傳空物件"))
    }
}

/// IDispatch 的簡單包裝：用名稱呼叫屬性和方法。
#[derive(Clone)]
struct Disp(IDispatch);

impl Disp {
    fn id(&self, name: &str) -> Result<i32, ComError> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let names = [PCWSTR(wide.as_ptr())];
        let mut id = 0;
        // SAFETY: names 指向以 0 結尾的 UTF-16 字串，在呼叫期間有效。
        unsafe {
            self.0.GetIDsOfNames(
                &GUID::zeroed(),
                names.as_ptr(),
                1,
                LOCALE_USER_DEFAULT,
                &mut id,
            )
        }
        .map_err(|e| ComError::from_win(&e, name))?;
        Ok(id)
    }

    /// 呼叫屬性或方法。PowerPoint 忙碌（`RPC_E_CALL_REJECTED`、`RPC_E_SERVERCALL_RETRYLATER`）
    /// 時每 50 ms 重試一次，最多約 1 秒。
    fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, args: &[Var]) -> Result<Var, ComError> {
        // COM 的參數要倒過來放。raw 只是 args 的位元拷貝（不增加參考計數）：
        // VARIANT 沒有 Drop，Vec 釋放時只會釋放陣列本身，BSTR／介面仍由 args 的 Var 釋放一次。
        let mut raw: Vec<VARIANT> = args.iter().rev().map(|v| clone_shallow(&v.0)).collect();
        let deadline = Instant::now() + RETRY_FOR;
        loop {
            match self.invoke_once(name, flags, &mut raw) {
                Err(e) if e.busy() && Instant::now() < deadline => {
                    BUSY_RETRIES.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(RETRY_GAP);
                }
                r => return r,
            }
        }
    }

    fn invoke_once(
        &self,
        name: &str,
        flags: DISPATCH_FLAGS,
        raw: &mut [VARIANT],
    ) -> Result<Var, ComError> {
        // GetIDsOfNames 也是跨行程呼叫，忙碌或失效時一樣要保留 HRESULT、一起重試。
        let id = self.id(name)?;
        let mut named = DISPID_PROPERTYPUT;
        let put = flags == DISPATCH_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: if raw.is_empty() {
                std::ptr::null_mut()
            } else {
                raw.as_mut_ptr()
            },
            rgdispidNamedArgs: if put {
                &mut named
            } else {
                std::ptr::null_mut()
            },
            cArgs: raw.len() as u32,
            cNamedArgs: u32::from(put),
        };
        // 每次嘗試都用全新的 result 和 excep，重試時不會漏掉上一輪的內容。
        let mut result = Var::empty();
        let mut excep = EXCEPINFO::default();
        // SAFETY: params 裡的指標在呼叫期間有效；result 和 excep 由這裡擁有。
        let r = unsafe {
            self.0.Invoke(
                id,
                &GUID::zeroed(),
                LOCALE_USER_DEFAULT,
                flags,
                &params,
                Some(&mut result.0),
                Some(&mut excep),
                None,
            )
        };
        // SAFETY: EXCEPINFO 的三個 BSTR 不是空的就是 COM 配置給呼叫端的；
        // 各取出一次交給 BSTR 的 Drop 釋放（空指標的 BSTR 釋放時什麼都不做），
        // excep 本身的欄位是 ManuallyDrop，不會再釋放第二次。
        let description = unsafe {
            drop(ManuallyDrop::into_inner(std::ptr::read(&excep.bstrSource)));
            drop(ManuallyDrop::into_inner(std::ptr::read(
                &excep.bstrHelpFile,
            )));
            let description = ManuallyDrop::into_inner(std::ptr::read(&excep.bstrDescription));
            String::from_utf16_lossy(&description)
        };
        match r {
            Ok(()) => Ok(result),
            Err(e) if !description.is_empty() => {
                Err(ComError::new(e.code(), format!("{name}：{description}")))
            }
            Err(e) => Err(ComError::from_win(&e, name)),
        }
    }

    fn get(&self, name: &str) -> Result<Var, ComError> {
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            &[],
        )
    }

    fn call(&self, name: &str, args: Vec<Var>) -> Result<Var, ComError> {
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            &args,
        )
    }

    fn put(&self, name: &str, value: Var) -> Result<(), ComError> {
        self.invoke(name, DISPATCH_PROPERTYPUT, &[value]).map(drop)
    }

    fn obj(&self, name: &str) -> Result<Disp, ComError> {
        self.get(name)?.to_dispatch()
    }

    fn item(&self, index: i32) -> Result<Disp, ComError> {
        self.call("Item", vec![Var::i32(index)])?.to_dispatch()
    }

    fn int(&self, name: &str) -> Result<i32, ComError> {
        self.get(name)?.to_i32()
    }

    fn text(&self, name: &str) -> Result<String, ComError> {
        self.get(name)?.to_string()
    }
}

/// 不增加參考計數的位元拷貝，只給 Invoke 的參數陣列用。
fn clone_shallow(v: &VARIANT) -> VARIANT {
    // SAFETY: VARIANT 是 POD 結構（沒有 Drop）；拷貝只在 Invoke 期間借用，
    // 擁有權仍在原本的 Var，不會重複釋放。
    unsafe { std::ptr::read(v) }
}

/// PowerPoint 的文字用 \r 換行，\x0b 是軟換行。
fn clean_text(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace(['\r', '\x0b'], "\n")
        .trim()
        .to_owned()
}

/// 在本執行緒暫時切成 Per‑Monitor DPI 感知 V2 執行 `f`（取得實體像素座標），結束後還原。
///
/// `dotcue.exe` 的資訊清單已宣告 PerMonitorV2；這裡再保險一次，
/// 免得沒有資訊清單的執行檔（例如測試）在縮放比例不是 100% 時拿到虛擬化的座標。
pub(super) fn per_monitor_dpi<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: 只改本執行緒的 DPI 感知設定，執行完立即還原成原本的值。
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let r = f();
    if !old.0.is_null() {
        // SAFETY: 同上，還原成呼叫前的設定。
        unsafe { SetThreadDpiAwarenessContext(old) };
    }
    r
}

/// 視窗類別名稱。
pub(super) fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buf 是呼叫期間有效的緩衝區，長度由切片提供。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// 視窗標題。
pub(super) fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: 同上。
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// 列出所有看得見的頂層視窗中，類別是 `class` 的那些（依 Z 順序，最上面的排第一）。
pub(super) fn visible_windows(class: &str) -> Vec<HWND> {
    top_level_windows()
        .into_iter()
        .filter(|&h| window_class(h) == class)
        .collect()
}

/// 列出所有看得見的頂層視窗（依 Z 順序，最上面的排第一）。
pub(super) fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 是下面傳進來的 &mut Vec<HWND>，EnumWindows 是同步呼叫，回傳前一直有效。
        let all = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        all.push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: 回呼只透過 LPARAM 取得 all 的可變參照。
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
    }
    all.into_iter()
        // SAFETY: hwnd 來自 EnumWindows；視窗在這之間關掉也只會回傳 false。
        .filter(|&h| unsafe { IsWindowVisible(h) }.as_bool())
        .collect()
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

pub struct Show {
    presentation: Disp,
    window: Disp,
    view: Disp,
    app: Disp,
    size: (f64, f64),
    /// 上一次找到的放映視窗代碼（`SlideShowWindow` 沒有 `HWND` 屬性，要自己找）。
    show_hwnd: Option<isize>,
    /// 上一次成功設定的畫筆顏色（0xBBGGRR）；沒變就不重設，省兩次跨行程呼叫。
    pen_color: Option<i32>,
    // 一定要放最後：欄位依宣告順序釋放，所有 COM 物件都要在 CoUninitialize 之前釋放。
    _com: ComGuard,
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: 和 CoInitializeEx 成對，在同一個執行緒上。
        unsafe { CoUninitialize() };
    }
}

fn application() -> Result<Disp, String> {
    // SAFETY: 以字串常數查 CLSID；GetActiveObject / CoCreateInstance 是標準 COM 呼叫。
    unsafe {
        let clsid = CLSIDFromProgID(w!("PowerPoint.Application"))
            .map_err(|_| "找不到 PowerPoint，請確認已安裝 Microsoft PowerPoint".to_owned())?;
        let mut unknown = None;
        if GetActiveObject(&clsid, None, &mut unknown).is_ok()
            && let Some(unknown) = unknown
            && let Ok(d) = unknown.cast::<IDispatch>()
        {
            return Ok(Disp(d));
        }
        let d: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
            .map_err(|e| format!("無法啟動 PowerPoint：{}", e.message()))?;
        let app = Disp(d);
        let _ = app.put("Visible", Var::i32(MSO_TRUE));
        Ok(app)
    }
}

fn same_file(a: &str, b: &Path) -> bool {
    let b = b.to_string_lossy();
    a.eq_ignore_ascii_case(&b)
        || a.replace('/', "\\").to_lowercase() == b.replace('/', "\\").to_lowercase()
}

impl Show {
    pub fn connect(source: &Source) -> Result<Show, String> {
        // SAFETY: 這個執行緒專門用來操作 PowerPoint，用單執行緒 apartment。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            return Err(format!("COM 初始化失敗：{}", hr.message()));
        }
        // com 比下面所有 COM 物件先宣告，提早返回時會最後才釋放。
        let com = ComGuard;
        let app = application()?;
        let (presentation, window) = match source {
            Source::Attach => {
                let windows = app.obj("SlideShowWindows")?;
                if windows.int("Count")? < 1 {
                    return Err("PowerPoint 目前沒有在放映。請先在 PowerPoint 裡開始放映。".into());
                }
                let window = windows.item(1)?;
                (window.obj("Presentation")?, window)
            }
            Source::Open(path) => {
                let path = std::path::absolute(path).map_err(|e| e.to_string())?;
                let presentations = app.obj("Presentations")?;
                let mut found = None;
                for i in 1..=presentations.int("Count")? {
                    let p = presentations.item(i)?;
                    if p.text("FullName").is_ok_and(|n| same_file(&n, &path)) {
                        found = Some(p);
                        break;
                    }
                }
                let presentation = match found {
                    Some(p) => p,
                    None => presentations
                        .call(
                            "Open",
                            vec![
                                Var::str(&path.to_string_lossy()),
                                Var::i32(MSO_FALSE), // ReadOnly
                                Var::i32(MSO_FALSE), // Untitled
                                Var::i32(MSO_TRUE),  // WithWindow
                            ],
                        )
                        .map_err(|e| format!("無法打開簡報：{e}"))?
                        .to_dispatch()?,
                };
                let window = presentation
                    .obj("SlideShowSettings")?
                    .call("Run", vec![])
                    .map_err(|e| format!("無法開始放映：{e}"))?
                    .to_dispatch()?;
                (presentation, window)
            }
        };
        let view = window.obj("View")?;
        let setup = presentation.obj("PageSetup")?;
        let size = (
            setup.get("SlideWidth")?.to_f64()?,
            setup.get("SlideHeight")?.to_f64()?,
        );
        Ok(Show {
            presentation,
            window,
            view,
            app,
            size,
            show_hwnd: None,
            pen_color: None,
            _com: com,
        })
    }

    fn slide(&self, index: u32) -> Result<Disp, ComError> {
        self.presentation.obj("Slides")?.item(index as i32)
    }

    fn notes_of(slide: &Disp) -> String {
        let read = || -> Result<String, ComError> {
            let placeholders = slide.obj("NotesPage")?.obj("Shapes")?.obj("Placeholders")?;
            for i in 1..=placeholders.int("Count")? {
                let shape = placeholders.item(i)?;
                if shape.obj("PlaceholderFormat")?.int("Type")? == PP_PLACEHOLDER_BODY
                    && shape.int("HasTextFrame")? == MSO_TRUE
                {
                    return Ok(clean_text(
                        &shape.obj("TextFrame")?.obj("TextRange")?.text("Text")?,
                    ));
                }
            }
            Ok(String::new())
        };
        read().unwrap_or_default()
    }

    fn title_of(slide: &Disp) -> String {
        let read = || -> Result<String, ComError> {
            let shapes = slide.obj("Shapes")?;
            if shapes.int("HasTitle")? != MSO_TRUE {
                return Ok(String::new());
            }
            Ok(clean_text(
                &shapes
                    .obj("Title")?
                    .obj("TextFrame")?
                    .obj("TextRange")?
                    .text("Text")?,
            ))
        };
        read().unwrap_or_default()
    }

    /// 這場放映的視窗代碼。
    ///
    /// `SlideShowWindow` 沒有 `HWND` 屬性，所以列出所有看得見的 `screenClass` 視窗來挑：
    /// 只有一個就是它；有好幾個（同時放映多份簡報）時，挑標題含有簡報檔名
    /// （例如「PowerPoint 投影片放映  -  檔名.pptx」，唯讀時後面再加「  -  唯讀」）、
    /// 且位置大小最接近 `SlideShowWindow.Left/Top/Width/Height`（點）的那一個。
    /// 找到後記下來，視窗還在就直接用。
    fn show_window(&mut self) -> Result<HWND, String> {
        if let Some(h) = self.show_hwnd.map(hwnd_of)
            // SAFETY: IsWindow／IsWindowVisible 對已經關掉的代碼只會回傳 false。
            && unsafe { IsWindow(Some(h)) }.as_bool()
            && unsafe { IsWindowVisible(h) }.as_bool()
            && window_class(h) == SHOW_CLASS
        {
            return Ok(h);
        }
        let found = per_monitor_dpi(|| visible_windows(SHOW_CLASS));
        let hwnd = match found.as_slice() {
            [] => return Err("找不到 PowerPoint 的放映視窗".into()),
            [only] => *only,
            many => self.pick_show_window(many),
        };
        self.show_hwnd = Some(hwnd.0 as isize);
        Ok(hwnd)
    }

    /// 從好幾個放映視窗裡挑出這場放映的那一個（見 [`Show::show_window`]）。
    fn pick_show_window(&self, candidates: &[HWND]) -> HWND {
        let name = self.presentation.text("Name").unwrap_or_default();
        let named: Vec<HWND> = candidates
            .iter()
            .copied()
            .filter(|&h| !name.is_empty() && window_text(h).contains(&name))
            .collect();
        let pool = if named.is_empty() { candidates } else { &named };
        // SlideShowWindow 的位置大小（點），換成各視窗所在螢幕的實體像素後比對
        let points = ["Left", "Top", "Width", "Height"]
            .map(|p| self.window.get(p).and_then(|v| v.to_f64()).unwrap_or(0.0));
        let distance = |h: HWND| -> f64 {
            per_monitor_dpi(|| {
                let mut r = RECT::default();
                // SAFETY: h 是剛列舉到的視窗；r 是呼叫期間有效的區域變數。
                if unsafe { GetWindowRect(h, &mut r) }.is_err() {
                    return f64::MAX;
                }
                // SAFETY: 同上。
                let scale = f64::from(unsafe { GetDpiForWindow(h) }.max(1)) / 72.0;
                let px = [r.left, r.top, r.right - r.left, r.bottom - r.top].map(f64::from);
                px.iter()
                    .zip(points)
                    .map(|(a, b)| (a - b * scale).abs())
                    .sum()
            })
        };
        pool.iter()
            .copied()
            .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
            .unwrap_or(candidates[0])
    }

    /// 放映視窗客戶區在虛擬桌面上的範圍（實體像素）。
    fn client_rect(&mut self) -> Result<overlay::Rect, String> {
        let hwnd = self.show_window()?;
        per_monitor_dpi(|| {
            let mut rect = RECT::default();
            // SAFETY: hwnd 是剛確認過的放映視窗代碼；rect 是呼叫期間有效的區域變數。
            unsafe { GetClientRect(hwnd, &mut rect) }.map_err(|e| e.message().to_string())?;
            // 客戶區左上角換成螢幕座標（第二螢幕可能是負值）
            let mut origin = POINT { x: 0, y: 0 };
            // SAFETY: 同上；origin 是呼叫期間有效的區域變數。
            unsafe { ClientToScreen(hwnd, &mut origin) }
                .ok()
                .map_err(|e| e.message().to_string())?;
            Ok(overlay::Rect {
                x: origin.x,
                y: origin.y,
                w: rect.right - rect.left,
                h: rect.bottom - rect.top,
            })
        })
    }

    /// 放映視窗裡投影片實際顯示的範圍（扣掉黑邊）。讀不到投影片長寬比時用整個客戶區。
    fn slide_area(&mut self) -> Result<overlay::Rect, String> {
        slide_rect(self.client_rect()?, self.size.0 / self.size.1)
    }

    /// PowerPoint 目前有幾個放映視窗。
    fn show_count(&self) -> Result<i32, ComError> {
        self.app.obj("SlideShowWindows")?.int("Count")
    }

    fn read_status(&self) -> Result<Option<Status>, ComError> {
        if self.show_count()? == 0 {
            return Ok(None);
        }
        let state = self.view.int("State")?;
        let last = || -> Result<u32, ComError> {
            Ok(self.presentation.obj("Slides")?.int("Count")?.max(1) as u32)
        };
        let page = if state == PP_DONE {
            // 最後一頁再按下一頁：「放映結束」黑畫面，沒有目前投影片，回報最後一頁
            // （實測再按一次下一頁 PowerPoint 就會結束放映）。
            last()?
        } else {
            match self.view.obj("Slide").and_then(|s| s.int("SlideIndex")) {
                Ok(n) => n.max(1) as u32,
                // 忙碌或物件失效不是「沒有目前投影片」，照實回報，免得誤報成最後一頁
                Err(e) if e.busy() || e.gone() => return Err(e),
                // 保險：其他讀不到目前投影片的情況也當成最後一頁
                Err(_) => last()?,
            }
        };
        let screen = match state {
            PP_DONE => Screen::Ended,
            PP_BLACK => Screen::Black,
            PP_WHITE => Screen::White,
            _ => Screen::Normal,
        };
        Ok(Some(Status { page, screen }))
    }
}

impl ShowApi for Show {
    fn info(&mut self) -> Result<DeckInfo, String> {
        let count = self.presentation.obj("Slides")?.int("Count")?.max(0) as u32;
        let mut info = DeckInfo {
            title: self.presentation.text("Name").unwrap_or_default(),
            size: self.size,
            ..DeckInfo::default()
        };
        for i in 1..=count {
            let slide = self.slide(i)?;
            info.notes.push(Show::notes_of(&slide));
            info.titles.push(Show::title_of(&slide));
        }
        Ok(info)
    }

    fn status(&mut self) -> Result<Option<Status>, String> {
        match self.read_status() {
            Ok(s) => Ok(s),
            // PowerPoint 關掉了，或放映視窗的物件已被釋放
            Err(e) if e.gone() => Ok(None),
            // PowerPoint 自己丟出的例外（例如「物件不存在」）：保守處理，
            // 只有確定已經沒有任何放映視窗時才算結束。
            Err(e) if e.is(DISP_E_EXCEPTION) => match self.show_count() {
                Ok(0) => Ok(None),
                Err(c) if c.gone() => Ok(None),
                _ => Err(e.into()),
            },
            Err(e) => Err(e.into()),
        }
    }

    fn next(&mut self) -> Result<(), String> {
        Ok(self.view.call("Next", vec![]).map(drop)?)
    }

    fn previous(&mut self) -> Result<(), String> {
        Ok(self.view.call("Previous", vec![]).map(drop)?)
    }

    fn first(&mut self) -> Result<(), String> {
        Ok(self.view.call("First", vec![]).map(drop)?)
    }

    fn last(&mut self) -> Result<(), String> {
        Ok(self.view.call("Last", vec![]).map(drop)?)
    }

    fn goto(&mut self, page: u32) -> Result<(), String> {
        Ok(self
            .view
            .call("GotoSlide", vec![Var::i32(page as i32)])
            .map(drop)?)
    }

    fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
        let state = match screen {
            // Ended 只會讀到、不會設定；防萬一照一般畫面處理
            Screen::Normal | Screen::Ended => PP_RUNNING,
            Screen::Black => PP_BLACK,
            Screen::White => PP_WHITE,
        };
        Ok(self.view.put("State", Var::i32(state))?)
    }

    fn export_thumb(&mut self, page: u32, path: &Path, width: u32) -> Result<(), String> {
        let height = (f64::from(width) * self.size.1 / self.size.0.max(1.0)).round() as i32;
        Ok(self
            .slide(page)?
            .call(
                "Export",
                vec![
                    Var::str(&path.to_string_lossy()),
                    Var::str("PNG"),
                    Var::i32(width as i32),
                    Var::i32(height),
                ],
            )
            .map(drop)?)
    }

    fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String> {
        match at {
            Some((x, y)) => {
                overlay::show(self.slide_area()?, style, x, y);
                Ok(())
            }
            None => {
                overlay::hide();
                Ok(())
            }
        }
    }

    fn draw(&mut self, from: (f64, f64), to: (f64, f64), color: u32) -> Result<(), String> {
        // PowerPoint 的顏色是 0xBBGGRR。
        // 注意：實測 Microsoft 365（16.0.20625）的 DrawLine 一律畫黑線，不受 PointerColor 影響；
        // 這裡照樣設定，留給會採用它的版本（設定失敗不影響畫線）。
        let bgr = (((color & 0xFF) << 16) | (color & 0xFF00) | ((color >> 16) & 0xFF)) as i32;
        if self.pen_color != Some(bgr) {
            // 設定顏色失敗不影響畫線；沒記下來，下一段會再試一次。
            let set = self
                .view
                .obj("PointerColor")
                .and_then(|c| c.put("RGB", Var::i32(bgr)));
            self.pen_color = set.ok().map(|()| bgr);
        }
        // 座標單位是點，原點是投影片左上角（不是視窗），不必先把 PointerType 設成畫筆。
        let (w, h) = self.size;
        Ok(self
            .view
            .call(
                "DrawLine",
                vec![
                    Var::f32((from.0 * w) as f32),
                    Var::f32((from.1 * h) as f32),
                    Var::f32((to.0 * w) as f32),
                    Var::f32((to.1 * h) as f32),
                ],
            )
            .map(drop)?)
    }

    fn erase(&mut self) -> Result<(), String> {
        Ok(self.view.call("EraseDrawing", vec![]).map(drop)?)
    }

    fn end(&mut self) -> Result<(), String> {
        // 放映中有筆跡時直接 Exit，PowerPoint 會跳出「是否要保留筆跡標註?」的強制回應對話框，
        // Exit 會一直卡到有人按下按鈕。EraseDrawing 會清掉這場放映所有投影片的筆跡（實測），
        // 先清掉就不會問。清除失敗不影響結束放映。
        let _ = self.view.call("EraseDrawing", vec![]);
        Ok(self.view.call("Exit", vec![]).map(drop)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_error_classification() {
        assert!(ComError::new(RPC_E_CALL_REJECTED, "x").busy());
        assert!(ComError::new(RPC_E_SERVERCALL_RETRYLATER, "x").busy());
        assert!(!ComError::new(DISP_E_EXCEPTION, "x").busy());
        assert!(ComError::new(RPC_E_DISCONNECTED, "x").gone());
        assert!(ComError::new(RPC_S_SERVER_UNAVAILABLE, "x").gone());
        assert!(ComError::new(CO_E_OBJNOTCONNECTED, "x").gone());
        assert!(!ComError::new(DISP_E_EXCEPTION, "x").gone());
        let s: String = ComError::new(RPC_E_CALL_REJECTED, "Next：忙碌").into();
        assert_eq!(s, "Next：忙碌（0x80010001）");
    }
}
