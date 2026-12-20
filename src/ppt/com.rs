//! 用 Windows 的 COM 自動化（IDispatch 晚期繫結）操作 PowerPoint。
//!
//! 只用到 PowerPoint 物件模型裡很穩定的部分：
//! `Application.Presentations.Open`、`SlideShowSettings.Run`、`SlideShowWindow.View`
//! 的 `Next/Previous/First/Last/GotoSlide/State/Exit`、`Slide.Export`、`DrawLine`、`EraseDrawing`。

use std::fmt;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CO_E_OBJNOTCONNECTED, DISP_E_EXCEPTION, E_FAIL, HWND, POINT, RECT, RPC_E_CALL_REJECTED,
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
    VARENUM, VARIANT, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I4, VT_R4, VT_R8, VariantChangeType,
    VariantClear,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SetCursorPos};
use windows::core::{BSTR, GUID, HRESULT, Interface, PCWSTR, w};

use super::{DeckInfo, Screen, ShowApi, Source, Status};

const LOCALE_USER_DEFAULT: u32 = 0x0400;
const MSO_TRUE: i32 = -1;
const MSO_FALSE: i32 = 0;
// PpSlideShowState
const PP_RUNNING: i32 = 1;
const PP_BLACK: i32 = 3;
const PP_WHITE: i32 = 4;
// PpPlaceholderType
const PP_PLACEHOLDER_BODY: i32 = 2;
// PpSlideShowPointerType
const PP_POINTER_AUTO_ARROW: i32 = 1;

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

    fn bool(b: bool) -> Var {
        Var::with(VT_BOOL, |u| {
            u.boolVal = windows::Win32::Foundation::VARIANT_BOOL(if b { -1 } else { 0 })
        })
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
                Err(e) if e.busy() && Instant::now() < deadline => std::thread::sleep(RETRY_GAP),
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

pub struct Show {
    presentation: Disp,
    window: Disp,
    view: Disp,
    app: Disp,
    size: (f64, f64),
    laser_on: bool,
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

/// 放映視窗的用戶區大小與投影片長寬比換算：投影片在視窗裡的位置（放映視窗可能有黑邊）。
/// 視窗寬或高 ≤ 0（例如最小化）時無法換算。
fn fit_point((w, h): (f64, f64), slide: (f64, f64), at: (f64, f64)) -> Result<(f64, f64), String> {
    if w <= 0.0 || h <= 0.0 {
        return Err("放映視窗沒有可用的大小（可能被最小化了）".into());
    }
    let aspect = if slide.1 > 0.0 {
        slide.0 / slide.1
    } else {
        16.0 / 9.0
    };
    let (sw, sh) = if w / h > aspect {
        (h * aspect, h)
    } else {
        (w, w / aspect)
    };
    Ok(((w - sw) / 2.0 + at.0 * sw, (h - sh) / 2.0 + at.1 * sh))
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
            laser_on: false,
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

    /// 投影片上的比例座標換成螢幕座標（放映視窗可能有黑邊）。
    fn screen_point(&self, at: (f64, f64)) -> Result<(i32, i32), String> {
        let hwnd = HWND(self.window.int("HWND")? as isize as *mut core::ffi::c_void);
        let mut rect = RECT::default();
        // SAFETY: hwnd 是 PowerPoint 給的放映視窗代碼。
        unsafe { GetClientRect(hwnd, &mut rect) }.map_err(|e| e.message().to_string())?;
        let size = (
            f64::from(rect.right - rect.left),
            f64::from(rect.bottom - rect.top),
        );
        let (x, y) = fit_point(size, self.size, at)?;
        let mut p = POINT {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        // SAFETY: 同上。
        let _ = unsafe { ClientToScreen(hwnd, &mut p) };
        Ok((p.x, p.y))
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
        let page = match self.view.obj("Slide").and_then(|s| s.int("SlideIndex")) {
            Ok(n) => n.max(1) as u32,
            // 忙碌或物件失效不是「沒有目前投影片」，照實回報，免得誤報成最後一頁
            Err(e) if e.busy() || e.gone() => return Err(e),
            // 放映到最後的黑畫面時沒有目前投影片
            Err(_) => self.presentation.obj("Slides")?.int("Count")?.max(1) as u32,
        };
        let screen = match state {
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
            Screen::Normal => PP_RUNNING,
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

    fn laser(&mut self, at: Option<(f64, f64)>) -> Result<(), String> {
        match at {
            Some(at) => {
                if !self.laser_on {
                    self.view.put("LaserPointerEnabled", Var::bool(true))?;
                    self.laser_on = true;
                }
                let (x, y) = self.screen_point(at)?;
                // SAFETY: 移動滑鼠游標；PowerPoint 的雷射筆跟著游標走。
                unsafe { SetCursorPos(x, y) }.map_err(|e| e.message().to_string())
            }
            None => {
                if self.laser_on {
                    self.laser_on = false;
                    self.view.put("LaserPointerEnabled", Var::bool(false))?;
                    let _ = self
                        .view
                        .put("PointerType", Var::i32(PP_POINTER_AUTO_ARROW));
                }
                Ok(())
            }
        }
    }

    fn draw(&mut self, from: (f64, f64), to: (f64, f64), color: u32) -> Result<(), String> {
        // PowerPoint 的顏色是 0xBBGGRR
        let bgr = (((color & 0xFF) << 16) | (color & 0xFF00) | ((color >> 16) & 0xFF)) as i32;
        if self.pen_color != Some(bgr) {
            // 設定顏色失敗不影響畫線；沒記下來，下一段會再試一次。
            let set = self
                .view
                .obj("PointerColor")
                .and_then(|c| c.put("RGB", Var::i32(bgr)));
            self.pen_color = set.ok().map(|()| bgr);
        }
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
        Ok(self.view.call("Exit", vec![]).map(drop)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_point_rejects_empty_window() {
        assert!(fit_point((0.0, 600.0), (960.0, 540.0), (0.5, 0.5)).is_err());
        assert!(fit_point((800.0, 0.0), (960.0, 540.0), (0.5, 0.5)).is_err());
        assert!(fit_point((-1.0, -1.0), (960.0, 540.0), (0.5, 0.5)).is_err());
    }

    #[test]
    fn fit_point_letterboxes() {
        // 4:3 的視窗放 16:9 的投影片：上下有黑邊
        let (x, y) = fit_point((1600.0, 1200.0), (1600.0, 900.0), (0.0, 0.0)).unwrap();
        assert_eq!((x, y), (0.0, 150.0));
        let (x, y) = fit_point((1600.0, 1200.0), (1600.0, 900.0), (1.0, 1.0)).unwrap();
        assert_eq!((x, y), (1600.0, 1050.0));
    }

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
