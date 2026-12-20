//! 用 Windows 的 COM 自動化（IDispatch 晚期繫結）操作 PowerPoint。
//!
//! 只用到 PowerPoint 物件模型裡很穩定的部分：
//! `Application.Presentations.Open`、`SlideShowSettings.Run`、`SlideShowWindow.View`
//! 的 `Next/Previous/First/Last/GotoSlide/State`、`Slide.Export`、`DrawLine`、`EraseDrawing`。

use std::mem::ManuallyDrop;
use std::path::Path;

use windows::Win32::Foundation::{HWND, POINT, RECT};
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
use windows::core::{BSTR, GUID, Interface, PCWSTR, w};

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

/// 自動釋放的 VARIANT。
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: self.0 是由本模組初始化、或由 COM 呼叫填入的合法 VARIANT。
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
        Var::with(VT_BSTR, |u| u.bstrVal = ManuallyDrop::new(BSTR::from(s)))
    }

    fn vt(&self) -> VARENUM {
        // SAFETY: vt 永遠可以讀。
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn convert(&self, vt: VARENUM) -> Result<Var, String> {
        let mut out = Var::empty();
        // SAFETY: 兩個都是合法的 VARIANT；out 由 Var 負責釋放。
        unsafe { VariantChangeType(&mut out.0, &self.0, Default::default(), vt) }
            .map_err(|e| e.message().to_string())?;
        Ok(out)
    }

    fn to_i32(&self) -> Result<i32, String> {
        let v = self.convert(VT_I4)?;
        // SAFETY: 轉換成 VT_I4 之後 lVal 有效。
        Ok(unsafe { v.0.Anonymous.Anonymous.Anonymous.lVal })
    }

    fn to_f64(&self) -> Result<f64, String> {
        let v = self.convert(VT_R8)?;
        // SAFETY: 轉換成 VT_R8 之後 dblVal 有效。
        Ok(unsafe { v.0.Anonymous.Anonymous.Anonymous.dblVal })
    }

    fn to_string(&self) -> Result<String, String> {
        let v = self.convert(VT_BSTR)?;
        // SAFETY: 轉換成 VT_BSTR 之後 bstrVal 有效（由 v 擁有，這裡只讀）。
        Ok(unsafe { String::from_utf16_lossy(&v.0.Anonymous.Anonymous.Anonymous.bstrVal) })
    }

    fn to_dispatch(&self) -> Result<Disp, String> {
        if self.vt() != VT_DISPATCH {
            return Err("PowerPoint 回傳的不是物件".into());
        }
        // SAFETY: vt 是 VT_DISPATCH，pdispVal 有效；clone 會增加參考計數。
        let d = unsafe { (*self.0.Anonymous.Anonymous.Anonymous.pdispVal).clone() };
        d.map(Disp).ok_or_else(|| "PowerPoint 回傳空物件".into())
    }
}

/// IDispatch 的簡單包裝：用名稱呼叫屬性和方法。
#[derive(Clone)]
struct Disp(IDispatch);

impl Disp {
    fn id(&self, name: &str) -> Result<i32, String> {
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
        .map_err(|e| format!("{name}：{}", e.message()))?;
        Ok(id)
    }

    fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, args: &mut [Var]) -> Result<Var, String> {
        let id = self.id(name)?;
        // COM 的參數要倒過來放。
        let mut raw: Vec<VARIANT> = args.iter().rev().map(|v| clone_shallow(&v.0)).collect();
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
        // raw 只是 args 的淺拷貝，不能釋放（args 自己會釋放）。
        std::mem::forget(raw);
        // SAFETY: 取出 EXCEPINFO 裡的 BSTR，交給 Rust 釋放。
        let description = unsafe {
            let _ = ManuallyDrop::into_inner(std::ptr::read(&excep.bstrSource));
            let _ = ManuallyDrop::into_inner(std::ptr::read(&excep.bstrHelpFile));
            String::from_utf16_lossy(&ManuallyDrop::into_inner(std::ptr::read(
                &excep.bstrDescription,
            )))
        };
        match r {
            Ok(()) => Ok(result),
            Err(_) if !description.is_empty() => Err(format!("{name}：{description}")),
            Err(e) => Err(format!("{name}：{}", e.message())),
        }
    }

    fn get(&self, name: &str) -> Result<Var, String> {
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            &mut [],
        )
    }

    fn call(&self, name: &str, mut args: Vec<Var>) -> Result<Var, String> {
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            &mut args,
        )
    }

    fn put(&self, name: &str, value: Var) -> Result<(), String> {
        self.invoke(name, DISPATCH_PROPERTYPUT, &mut [value])
            .map(drop)
    }

    fn obj(&self, name: &str) -> Result<Disp, String> {
        self.get(name)?.to_dispatch()
    }

    fn item(&self, index: i32) -> Result<Disp, String> {
        self.call("Item", vec![Var::i32(index)])?.to_dispatch()
    }

    fn int(&self, name: &str) -> Result<i32, String> {
        self.get(name)?.to_i32()
    }

    fn text(&self, name: &str) -> Result<String, String> {
        self.get(name)?.to_string()
    }
}

/// 不增加參考計數的位元拷貝，只給 Invoke 的參數陣列用。
fn clone_shallow(v: &VARIANT) -> VARIANT {
    // SAFETY: VARIANT 是 POD 結構；拷貝之後由呼叫端保證不重複釋放。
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
    size: (f64, f64),
    laser_on: bool,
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
            size,
            laser_on: false,
            _com: com,
        })
    }

    fn slide(&self, index: u32) -> Result<Disp, String> {
        self.presentation.obj("Slides")?.item(index as i32)
    }

    fn notes_of(slide: &Disp) -> String {
        let read = || -> Result<String, String> {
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
        let read = || -> Result<String, String> {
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
        let (w, h) = (
            f64::from(rect.right - rect.left),
            f64::from(rect.bottom - rect.top),
        );
        let aspect = if self.size.1 > 0.0 {
            self.size.0 / self.size.1
        } else {
            16.0 / 9.0
        };
        let (sw, sh) = if w / h > aspect {
            (h * aspect, h)
        } else {
            (w, w / aspect)
        };
        let mut p = POINT {
            x: ((w - sw) / 2.0 + at.0 * sw).round() as i32,
            y: ((h - sh) / 2.0 + at.1 * sh).round() as i32,
        };
        // SAFETY: 同上。
        let _ = unsafe { ClientToScreen(hwnd, &mut p) };
        Ok((p.x, p.y))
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
        let state = self.view.int("State")?;
        let page = match self.view.obj("Slide").and_then(|s| s.int("SlideIndex")) {
            Ok(n) => n.max(1) as u32,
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

    fn next(&mut self) -> Result<(), String> {
        self.view.call("Next", vec![]).map(drop)
    }

    fn previous(&mut self) -> Result<(), String> {
        self.view.call("Previous", vec![]).map(drop)
    }

    fn first(&mut self) -> Result<(), String> {
        self.view.call("First", vec![]).map(drop)
    }

    fn last(&mut self) -> Result<(), String> {
        self.view.call("Last", vec![]).map(drop)
    }

    fn goto(&mut self, page: u32) -> Result<(), String> {
        self.view
            .call("GotoSlide", vec![Var::i32(page as i32)])
            .map(drop)
    }

    fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
        let state = match screen {
            Screen::Normal => PP_RUNNING,
            Screen::Black => PP_BLACK,
            Screen::White => PP_WHITE,
        };
        self.view.put("State", Var::i32(state))
    }

    fn export_thumb(&mut self, page: u32, path: &Path, width: u32) -> Result<(), String> {
        let height = (f64::from(width) * self.size.1 / self.size.0.max(1.0)).round() as i32;
        self.slide(page)?
            .call(
                "Export",
                vec![
                    Var::str(&path.to_string_lossy()),
                    Var::str("PNG"),
                    Var::i32(width as i32),
                    Var::i32(height),
                ],
            )
            .map(drop)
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
        let bgr = ((color & 0xFF) << 16) | (color & 0xFF00) | ((color >> 16) & 0xFF);
        let _ = self
            .view
            .obj("PointerColor")
            .and_then(|c| c.put("RGB", Var::i32(bgr as i32)));
        let (w, h) = self.size;
        self.view
            .call(
                "DrawLine",
                vec![
                    Var::f32((from.0 * w) as f32),
                    Var::f32((from.1 * h) as f32),
                    Var::f32((to.0 * w) as f32),
                    Var::f32((to.1 * h) as f32),
                ],
            )
            .map(drop)
    }

    fn erase(&mut self) -> Result<(), String> {
        self.view.call("EraseDrawing", vec![]).map(drop)
    }
}
