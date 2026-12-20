//! PowerPoint 遙控：DotCue 自己扮演「簡報端」，把手機的指令翻譯成 PowerPoint 的操作，
//! 再把 PowerPoint 的頁碼、講稿、縮圖回報給手機。
//!
//! 真正和 PowerPoint 溝通的部分（Windows 的 COM 自動化）在 `com.rs`，透過 [`ShowApi`]
//! 抽象出來；翻譯指令的邏輯（[`Bridge`]）因此可以在任何平台上用假的 PowerPoint 測試。

pub mod check;

#[cfg(windows)]
mod com;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::hub::{Hub, Kind};
use crate::overlay::{self, Style};

/// 平台是否支援 PowerPoint 遙控。
pub const SUPPORTED: bool = cfg!(windows);

/// 雷射筆多久沒收到新位置就自動關掉（和 HTML 簡報一樣）。
const LASER_TIMEOUT: Duration = Duration::from_millis(2500);
/// 多久檢查一次 PowerPoint 的頁碼。
const POLL: Duration = Duration::from_millis(250);
/// 讀取放映狀態連續失敗超過這麼多次（約 2 秒）才放棄遙控；中間成功一次就重新計算。
const MAX_STATUS_ERRORS: u32 = 8;
/// 停止遙控時最多等背景執行緒多久，逾時就放手讓它自己結束。
const STOP_WAIT: Duration = Duration::from_secs(2);
/// 沒有縮圖要匯出時，主迴圈每一輪休息多久。
const IDLE: Duration = Duration::from_millis(20);
/// 縮圖寬度（像素）。
pub const THUMB_WIDTH: u32 = 640;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Normal,
    Black,
    White,
    /// 最後一頁之後的「放映結束」黑畫面（再按一次下一頁 PowerPoint 就會結束放映）。
    /// 只會從 [`ShowApi::status`] 讀到，不能拿來設定；回報給手機時視同一般畫面。
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// 目前第幾張投影片（從 1 開始）。
    pub page: u32,
    pub screen: Screen,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeckInfo {
    pub title: String,
    pub notes: Vec<String>,
    pub titles: Vec<String>,
    /// 投影片寬高（點）。
    pub size: (f64, f64),
}

/// 一場正在放映的 PowerPoint。座標都是投影片上的比例（0 到 1）。
pub trait ShowApi {
    fn info(&mut self) -> Result<DeckInfo, String>;
    /// `None` 表示放映已經結束。
    fn status(&mut self) -> Result<Option<Status>, String>;
    fn next(&mut self) -> Result<(), String>;
    fn previous(&mut self) -> Result<(), String>;
    fn first(&mut self) -> Result<(), String>;
    fn last(&mut self) -> Result<(), String>;
    fn goto(&mut self, page: u32) -> Result<(), String>;
    fn set_screen(&mut self, screen: Screen) -> Result<(), String>;
    fn export_thumb(&mut self, page: u32, path: &Path, width: u32) -> Result<(), String>;
    /// 顯示（`Some`）或隱藏（`None`）雷射光點；`style` 只在顯示時有意義。
    /// 光點由 [`crate::overlay`] 的覆蓋層畫在放映畫面上。
    fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String>;
    /// `color` 是 0xRRGGBB。
    fn draw(&mut self, from: (f64, f64), to: (f64, f64), color: u32) -> Result<(), String>;
    fn erase(&mut self) -> Result<(), String>;
    /// 結束放映。只給診斷（`--ppt-check`）收尾用；遙控流程（[`Bridge`]、[`drive`]）
    /// 不呼叫它——停止遙控不會結束使用者的放映。
    fn end(&mut self) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
struct Stroke {
    color: u32,
    points: Vec<(f64, f64)>,
}

/// 把手機指令翻譯成 [`ShowApi`] 呼叫。
#[derive(Default)]
pub struct Bridge {
    /// 每一頁各自的筆畫（PowerPoint 每頁各自保留筆跡，換頁不會清掉）。
    strokes: HashMap<u32, Vec<Stroke>>,
    /// 筆跡被 `erase` 清掉（它清的是整場放映所有頁）、等換到那一頁再重畫的頁碼。
    pending: HashSet<u32>,
    current: Option<Stroke>,
    laser_seen: Option<Instant>,
    /// 最近一次顯示雷射光點用的樣式；逾時自動關閉時沿用。
    laser_style: Option<Style>,
    page: u32,
    screen: Option<Screen>,
}

fn parse_color(s: &str) -> u32 {
    s.strip_prefix('#')
        .filter(|h| h.len() == 6)
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .unwrap_or(0xFF3B30)
}

fn point(v: &Value) -> Option<(f64, f64)> {
    let x = v.get(0)?.as_f64()?;
    let y = v.get(1)?.as_f64()?;
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

impl Bridge {
    pub fn handle(&mut self, api: &mut dyn ShowApi, cmd: &Value) -> Result<(), String> {
        match cmd.get("t").and_then(Value::as_str).unwrap_or("") {
            "key" => match cmd.get("k").and_then(Value::as_str).unwrap_or("") {
                // 已在「放映結束」畫面時再按下一頁，PowerPoint 會結束整場放映：忽略
                "ArrowRight" | "ArrowDown" | "PageDown" | " " | "Enter" | "n" | "N" => {
                    if self.screen == Some(Screen::Ended) {
                        Ok(())
                    } else {
                        api.next()
                    }
                }
                "ArrowLeft" | "ArrowUp" | "PageUp" | "Backspace" | "p" | "P" => api.previous(),
                "Home" => api.first(),
                "End" => api.last(),
                "b" | "B" | "." => self.toggle(api, Screen::Black),
                "w" | "W" | "," => self.toggle(api, Screen::White),
                _ => Ok(()),
            },
            "go" => match cmd.get("n").and_then(Value::as_u64) {
                Some(n) if n >= 1 => api.goto(n as u32),
                _ => Ok(()),
            },
            "blank" => {
                let screen = match cmd.get("m").and_then(Value::as_str).unwrap_or("") {
                    "b" => Screen::Black,
                    "w" => Screen::White,
                    _ => Screen::Normal,
                };
                self.screen = Some(screen);
                api.set_screen(screen)
            }
            "laser" => {
                if cmd
                    .get("off")
                    .is_some_and(|v| !v.is_null() && v != &json!(0) && v != &json!(false))
                {
                    self.laser_seen = None;
                    api.laser(None, self.laser_style.unwrap_or(Style::Red))
                } else {
                    let (Some(x), Some(y)) = (
                        cmd.get("x").and_then(Value::as_f64),
                        cmd.get("y").and_then(Value::as_f64),
                    ) else {
                        return Ok(());
                    };
                    let style = Style::parse(cmd.get("s").and_then(Value::as_str));
                    self.laser_seen = Some(Instant::now());
                    self.laser_style = Some(style);
                    api.laser(Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))), style)
                }
            }
            "pen" => self.pen(api, cmd),
            "undo" => {
                self.sync(api)?;
                let list = self.strokes.entry(self.page).or_default();
                if list.pop().is_none() {
                    return Ok(());
                }
                self.erase_all(api)
            }
            "clear" => {
                self.sync(api)?;
                self.strokes.remove(&self.page);
                self.current = None;
                self.erase_all(api)
            }
            _ => Ok(()),
        }
    }

    fn toggle(&mut self, api: &mut dyn ShowApi, screen: Screen) -> Result<(), String> {
        let next = if self.screen == Some(screen) {
            Screen::Normal
        } else {
            screen
        };
        self.screen = Some(next);
        api.set_screen(next)
    }

    fn pen(&mut self, api: &mut dyn ShowApi, cmd: &Value) -> Result<(), String> {
        let points: Vec<(f64, f64)> = cmd
            .get("pts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(point).collect())
            .unwrap_or_default();
        match cmd.get("a").and_then(Value::as_str).unwrap_or("") {
            "down" => {
                // 這一頁若還有待重畫的舊筆跡，先畫回去再畫新的
                self.sync(api)?;
                let color = parse_color(cmd.get("c").and_then(Value::as_str).unwrap_or(""));
                let stroke = Stroke { color, points };
                // 只有一個點時畫一個小點
                if let Some(&p) = stroke.points.first() {
                    api.draw(p, (p.0 + 0.0005, p.1), color)?;
                }
                for w in stroke.points.windows(2) {
                    api.draw(w[0], w[1], color)?;
                }
                self.current = Some(stroke);
                Ok(())
            }
            "move" | "up" => {
                let up = cmd.get("a").and_then(Value::as_str) == Some("up");
                if let Some(stroke) = &mut self.current {
                    for p in points {
                        if let Some(&last) = stroke.points.last() {
                            api.draw(last, p, stroke.color)?;
                        }
                        stroke.points.push(p);
                    }
                }
                if up && let Some(stroke) = self.current.take() {
                    self.strokes.entry(self.page).or_default().push(stroke);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// 定時呼叫：雷射筆逾時關掉。
    pub fn tick(&mut self, api: &mut dyn ShowApi) -> Result<(), String> {
        if self.laser_seen.is_some_and(|t| t.elapsed() > LASER_TIMEOUT) {
            self.laser_seen = None;
            api.laser(None, self.laser_style.unwrap_or(Style::Red))?;
        }
        Ok(())
    }

    /// PowerPoint 的狀態改變時呼叫。PowerPoint 每頁各自保留筆跡，所以換頁時筆畫紀錄不清；
    /// 只丟掉還沒畫完的那一筆。要重畫的頁由 [`Bridge::sync`] 處理（這裡讀不到 `ShowApi`）。
    pub fn observe(&mut self, status: Status) {
        if status.page != self.page {
            self.current = None;
            self.page = status.page;
        }
        self.screen = Some(status.screen);
    }

    /// 目前這一頁若被 `erase` 清掉過（在 `pending` 裡），把它的筆畫重畫回去。
    /// 成功才取消標記；失敗保留標記，下次再進這一頁（或畫筆、復原、清除前）會再試。
    /// 只在持有 `ShowApi` 的指令處理與主迴圈呼叫，不在讀狀態的路徑上。
    pub fn sync(&mut self, api: &mut dyn ShowApi) -> Result<(), String> {
        if !self.pending.contains(&self.page) {
            return Ok(());
        }
        if let Some(list) = self.strokes.get(&self.page) {
            for s in list {
                draw_stroke(api, s)?;
            }
        }
        self.pending.remove(&self.page);
        Ok(())
    }

    /// `ShowApi::erase` 會清掉整場放映所有頁的筆跡：清完後所有有紀錄筆畫的頁都標成待重畫，
    /// 目前這一頁立刻重畫，其他頁等換過去時再由 [`Bridge::sync`] 畫回去。
    fn erase_all(&mut self, api: &mut dyn ShowApi) -> Result<(), String> {
        api.erase()?;
        self.pending = self
            .strokes
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(&p, _)| p)
            .collect();
        self.sync(api)
    }
}

fn draw_stroke(api: &mut dyn ShowApi, s: &Stroke) -> Result<(), String> {
    if let Some(&p) = s.points.first() {
        api.draw(p, (p.0 + 0.0005, p.1), s.color)?;
    }
    for w in s.points.windows(2) {
        api.draw(w[0], w[1], s.color)?;
    }
    Ok(())
}

fn screen_code(screen: Screen) -> &'static str {
    match screen {
        Screen::Normal | Screen::Ended => "",
        Screen::Black => "b",
        Screen::White => "w",
    }
}

/// 第一次回報給手機的完整狀態。
pub fn full_state(info: &DeckInfo, status: Status) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("kind".into(), "ppt".into());
    m.insert("title".into(), info.title.clone().into());
    m.insert("n".into(), info.notes.len().max(info.titles.len()).into());
    m.insert("page".into(), status.page.into());
    m.insert("blank".into(), screen_code(status.screen).into());
    m.insert("notes".into(), json!(info.notes));
    m.insert("titles".into(), json!(info.titles));
    let (w, h) = info.size;
    if w > 0.0 && h > 0.0 {
        m.insert("aspect".into(), json!(w / h));
    }
    m
}

pub fn status_state(status: Status) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("page".into(), status.page.into());
    m.insert("blank".into(), screen_code(status.screen).into());
    m
}

/// 手機可以選的雷射光點樣式代碼（和 [`Style::parse`] 對應）：紅、綠、藍、聚光。
const POINTER_STYLES: [&str; 4] = ["r", "g", "b", "spot"];

/// 放映視窗客戶區內，投影片實際顯示的範圍（投影片等比縮放後置中，上下或左右可能有黑邊）。
///
/// `client` 是客戶區（實體像素、虛擬桌面座標），`aspect` 是投影片的寬除以高；
/// `aspect` 無效（非有限數或 ≤ 0）時退回整個客戶區。客戶區寬或高 ≤ 0（例如視窗被最小化）回傳錯誤。
#[cfg(any(windows, test))]
fn slide_rect(client: overlay::Rect, aspect: f64) -> Result<overlay::Rect, String> {
    if client.w <= 0 || client.h <= 0 {
        return Err("放映視窗沒有可用的大小（可能被最小化了）".into());
    }
    if !(aspect.is_finite() && aspect > 0.0) {
        return Ok(client);
    }
    let (cw, ch) = (f64::from(client.w), f64::from(client.h));
    let (sw, sh) = if cw / ch > aspect {
        (ch * aspect, ch)
    } else {
        (cw, cw / aspect)
    };
    let w = (sw.round() as i32).clamp(1, client.w);
    let h = (sh.round() as i32).clamp(1, client.h);
    Ok(overlay::Rect {
        x: client.x + (client.w - w) / 2,
        y: client.y + (client.h - h) / 2,
        w,
        h,
    })
}

/// 管理介面看到的 PowerPoint 放映狀態。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running { code: String },
    Ended,
    Failed(String),
}

/// 在背景執行的一場 PowerPoint 遙控。
pub struct Controller {
    pub source: Source,
    phase: Arc<Mutex<Phase>>,
    stop: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
    /// 停止時最多等多久。
    stop_wait: Duration,
    /// 第一次呼叫 [`Controller::stop`] 時定下的等待期限；之後再呼叫（例如 `Drop`）不會再多等。
    stop_deadline: Option<Instant>,
}

/// 鎖住 Mutex；持有鎖的執行緒 panic 過也照樣取得內容。
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// 打開這個檔案並開始放映。
    Open(PathBuf),
    /// 接手 PowerPoint 裡已經在放映的簡報。
    Attach,
}

impl Controller {
    pub fn phase(&self) -> Phase {
        lock(&self.phase).clone()
    }

    pub fn is_active(&self) -> bool {
        matches!(self.phase(), Phase::Starting | Phase::Running { .. })
    }

    /// 最近一次指令、雷射筆逾時、讀取狀態或匯出縮圖失敗的訊息（含是哪個動作）。
    /// 之後的成功不會清掉它，新的錯誤會覆蓋它。
    pub fn last_error(&self) -> Option<String> {
        lock(&self.last_error).clone()
    }

    /// 要求背景執行緒停止，不等待（不會關掉 PowerPoint 的放映）。
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// 背景執行緒是否已經結束（收尾都做完了）。
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// 停止遙控（不會關掉 PowerPoint 的放映）。最多等約 2 秒；
    /// 背景執行緒卡在 PowerPoint 上（例如還在啟動）時就放手，讓它之後自己做完收尾。
    pub fn stop(&mut self) {
        self.request_stop();
        let deadline = *self
            .stop_deadline
            .get_or_insert_with(|| Instant::now() + self.stop_wait);
        while !self.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.is_finished()
            && let Some(t) = self.thread.take()
        {
            let _ = t.join();
        }
        // 逾時：JoinHandle 留著（is_finished 才不會誤報），Controller 釋放時自然分離。
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 開始遙控 PowerPoint。
pub fn spawn(hub: Arc<Hub>, source: Source) -> Controller {
    #[cfg(windows)]
    {
        let s = source.clone();
        spawn_with(hub, source, move || com::Show::connect(&s))
    }
    #[cfg(not(windows))]
    {
        spawn_with(hub, source, || {
            Err::<NoShow, _>("PowerPoint 遙控只支援 Windows".to_owned())
        })
    }
}

/// 在目前的執行緒上連線並跑一遍診斷（COM 物件只能在建立它的執行緒使用），
/// 連不上 PowerPoint 時回傳 `Err`。放映是診斷自己開的（`Source::Open`）才在最後結束它
/// （也算一個步驟）；接手使用者已經在放映的簡報（`Source::Attach`）時不結束。
pub fn check(source: Source, out: &mut dyn std::io::Write) -> Result<check::Report, String> {
    #[cfg(windows)]
    {
        let mut api = com::Show::connect(&source)?;
        let dir = std::env::temp_dir().join(format!("dotcue-check-{}", std::process::id()));
        let report = match source {
            Source::Open(_) => check::run_and_end(&mut api, out, &dir),
            Source::Attach => check::run(&mut api, out, &dir),
        };
        let _ = std::fs::remove_dir_all(&dir);
        Ok(report)
    }
    #[cfg(not(windows))]
    {
        let _ = (source, out);
        Err("PowerPoint 遙控只支援 Windows".to_owned())
    }
}
#[cfg(not(windows))]
enum NoShow {}

#[cfg(not(windows))]
impl ShowApi for NoShow {
    fn info(&mut self) -> Result<DeckInfo, String> {
        match *self {}
    }
    fn status(&mut self) -> Result<Option<Status>, String> {
        match *self {}
    }
    fn next(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn previous(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn first(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn last(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn goto(&mut self, _: u32) -> Result<(), String> {
        match *self {}
    }
    fn set_screen(&mut self, _: Screen) -> Result<(), String> {
        match *self {}
    }
    fn export_thumb(&mut self, _: u32, _: &Path, _: u32) -> Result<(), String> {
        match *self {}
    }
    fn laser(&mut self, _: Option<(f64, f64)>, _: Style) -> Result<(), String> {
        match *self {}
    }
    fn draw(&mut self, _: (f64, f64), _: (f64, f64), _: u32) -> Result<(), String> {
        match *self {}
    }
    fn erase(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn end(&mut self) -> Result<(), String> {
        match *self {}
    }
}

/// 縮圖的根資料夾：底下每場放映一個以連線碼命名的子資料夾。
/// 測試用帶行程編號的資料夾，免得清理時刪到同時在跑的其他行程（或真正的 DotCue）的縮圖。
fn thumbs_root() -> PathBuf {
    let tmp = std::env::temp_dir();
    if cfg!(test) {
        tmp.join(format!("dotcue-thumbs-test-{}", std::process::id()))
    } else {
        tmp.join("dotcue-thumbs")
    }
}

/// 清掉上次被強制關掉時留下的縮圖。只在行程內第一次開始遙控時做一次，
/// 之後同一行程內的放映互不影響（`call_once` 會讓同時呼叫的人等清理做完）。
fn clean_stale_thumbs(root: &Path) {
    static CLEAN: Once = Once::new();
    CLEAN.call_once(|| {
        let _ = std::fs::remove_dir_all(root);
    });
}

/// 背景執行緒和 [`Controller`] 共用的設定。
#[derive(Clone, Copy)]
struct Timing {
    /// 多久檢查一次 PowerPoint 的頁碼。
    poll: Duration,
    /// 停止時最多等多久。
    stop_wait: Duration,
}

const TIMING: Timing = Timing {
    poll: POLL,
    stop_wait: STOP_WAIT,
};

/// 用任意的 [`ShowApi`] 開始遙控。`connect` 在背景執行緒裡呼叫
/// （COM 物件只能在建立它的執行緒上使用）。
pub fn spawn_with<A, F>(hub: Arc<Hub>, source: Source, connect: F) -> Controller
where
    A: ShowApi,
    F: FnOnce() -> Result<A, String> + Send + 'static,
{
    spawn_timed(hub, source, connect, TIMING)
}

fn spawn_timed<A, F>(hub: Arc<Hub>, source: Source, connect: F, timing: Timing) -> Controller
where
    A: ShowApi,
    F: FnOnce() -> Result<A, String> + Send + 'static,
{
    // 在建立任何縮圖資料夾之前（呼叫端的執行緒上）清掉舊的。
    let root = thumbs_root();
    clean_stale_thumbs(&root);
    let phase = Arc::new(Mutex::new(Phase::Starting));
    let stop = Arc::new(AtomicBool::new(false));
    let last_error = Arc::new(Mutex::new(None));
    let thread = {
        let (phase, stop, last_error) = (phase.clone(), stop.clone(), last_error.clone());
        std::thread::Builder::new()
            .name("dotcue-ppt".into())
            .spawn(move || {
                let set = |p: Phase| *lock(&phase) = p;
                let result = connect().and_then(|mut api| {
                    // 連線期間（PowerPoint 啟動可能要好幾秒）就被要求停止：不開 Session。
                    if stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let (code, _, mut rx) = hub.create_local(Kind::PowerPoint);
                    set(Phase::Running { code: code.clone() });
                    let dir = root.join(&code);
                    let shared = Shared {
                        stop: &stop,
                        last_error: &last_error,
                        poll: timing.poll,
                        pointer: overlay::available(),
                    };
                    let r = drive_inner(&hub, &code, &mut rx, &mut api, &dir, &shared);
                    hub.close(&code);
                    let _ = std::fs::remove_dir_all(&dir);
                    r
                });
                set(match result {
                    Ok(()) => Phase::Ended,
                    Err(e) => Phase::Failed(e),
                });
            })
            .ok()
    };
    if thread.is_none() {
        *lock(&phase) = Phase::Failed("無法建立執行緒".into());
    }
    Controller {
        source,
        phase,
        stop,
        last_error,
        thread,
        stop_wait: timing.stop_wait,
        stop_deadline: None,
    }
}

/// [`drive_inner`] 需要、和 [`Controller`] 共用的東西。
struct Shared<'a> {
    stop: &'a AtomicBool,
    last_error: &'a Mutex<Option<String>>,
    poll: Duration,
    /// 是否有覆蓋層可用（有才告訴手機可以選雷射光點樣式）。
    pointer: bool,
}

/// 遙控主迴圈：轉送指令、定時回報頁碼、背景產生縮圖。放映結束或被要求停止時回傳 `Ok`；
/// 讀取放映狀態連續失敗太多次時回傳最後的錯誤。
pub fn drive(
    hub: &Hub,
    code: &str,
    rx: &mut UnboundedReceiver<Value>,
    api: &mut dyn ShowApi,
    thumbs: &Path,
    stop: &AtomicBool,
) -> Result<(), String> {
    let last_error = Mutex::new(None);
    let shared = Shared {
        stop,
        last_error: &last_error,
        poll: POLL,
        pointer: overlay::available(),
    };
    drive_inner(hub, code, rx, api, thumbs, &shared)
}

/// 錯誤訊息裡用來說明是哪個指令，例如「指令 key ArrowRight」。
fn describe(cmd: &Value) -> String {
    let t = cmd.get("t").and_then(Value::as_str).unwrap_or("?");
    let detail = ["k", "a", "m"]
        .iter()
        .find_map(|k| cmd.get(*k).and_then(Value::as_str).map(str::to_owned))
        .or_else(|| cmd.get("n").map(Value::to_string));
    match detail {
        Some(d) => format!("指令 {t} {d}"),
        None => format!("指令 {t}"),
    }
}

fn drive_inner(
    hub: &Hub,
    code: &str,
    rx: &mut UnboundedReceiver<Value>,
    api: &mut dyn ShowApi,
    thumbs: &Path,
    shared: &Shared,
) -> Result<(), String> {
    let record = |e: String| *lock(shared.last_error) = Some(e);
    let stopped = || shared.stop.load(Ordering::Relaxed);
    let info = api.info()?;
    if stopped() {
        return Ok(());
    }
    let Some(mut status) = api.status()? else {
        return Ok(());
    };
    let pages = info.notes.len().max(info.titles.len()) as u32;
    let mut bridge = Bridge::default();
    bridge.observe(status);
    let mut first = full_state(&info, status);
    if shared.pointer {
        first.insert("pointer".into(), json!(POINTER_STYLES));
    }
    hub.post_state(code, first);

    let mut next_thumb = 1u32;
    let _ = std::fs::create_dir_all(thumbs);
    let mut last_poll = Instant::now();
    let mut errors = 0u32;
    while !stopped() {
        while let Ok(cmd) = rx.try_recv() {
            // 單一指令失敗（例如在最後一頁按下一頁）不該中斷整場遙控，記下來給管理介面看
            if let Err(e) = bridge.handle(api, &cmd) {
                record(format!("{}：{e}", describe(&cmd)));
            }
        }
        if let Err(e) = bridge.tick(api) {
            record(format!("雷射筆逾時關閉：{e}"));
        }
        if last_poll.elapsed() >= shared.poll {
            last_poll = Instant::now();
            match api.status() {
                Ok(Some(now)) => {
                    errors = 0;
                    if now != status {
                        status = now;
                        bridge.observe(now);
                        if let Err(e) = bridge.sync(api) {
                            record(format!("重畫第 {} 頁筆跡：{e}", now.page));
                        }
                        hub.post_state(code, status_state(now));
                    }
                }
                Ok(None) => return Ok(()),
                // 暫時讀不到（例如 PowerPoint 忙碌）先忍耐；連續失敗太多次才放棄
                Err(e) => {
                    record(format!("讀取放映狀態：{e}"));
                    errors += 1;
                    if errors > MAX_STATUS_ERRORS {
                        return Err(e);
                    }
                }
            }
        }
        if next_thumb <= pages {
            let path = thumbs.join(format!("{next_thumb}.png"));
            if let Err(e) = api.export_thumb(next_thumb, &path, THUMB_WIDTH) {
                record(format!("匯出第 {next_thumb} 頁縮圖：{e}"));
                next_thumb = pages + 1; // 匯出失敗就不再提供縮圖
            } else if next_thumb == pages {
                hub.set_thumbs(code, thumbs.to_path_buf());
                let mut m = Map::new();
                m.insert("thumbs".into(), format!("/ppt/{code}/").into());
                hub.post_state(code, m);
            }
            next_thumb += 1;
        } else {
            std::thread::sleep(IDLE.min(shared.poll));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Role;
    use std::collections::VecDeque;
    use std::net::IpAddr;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        page: u32,
        pages: u32,
        screen: Option<Screen>,
        ended: bool,
        /// `status` 依序先回傳這些結果，用完才照目前狀態回答。
        script: VecDeque<Result<Option<Status>, String>>,
        /// `status` 被呼叫了幾次（Fake 搬進背景執行緒後，測試靠它知道進度）。
        status_calls: Arc<AtomicUsize>,
        /// 這些操作會失敗。
        fail: Vec<&'static str>,
    }

    impl Fake {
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
            Ok(DeckInfo {
                title: "季報".into(),
                notes: (1..=self.pages).map(|i| format!("備註 {i}")).collect(),
                titles: (1..=self.pages).map(|i| format!("第 {i} 頁")).collect(),
                size: (960.0, 540.0),
            })
        }
        fn status(&mut self) -> Result<Option<Status>, String> {
            self.status_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(r) = self.script.pop_front() {
                return r;
            }
            Ok((!self.ended).then_some(Status {
                page: self.page,
                screen: self.screen.unwrap_or(Screen::Normal),
            }))
        }
        fn next(&mut self) -> Result<(), String> {
            self.gate("next")?;
            self.page = (self.page + 1).min(self.pages);
            self.log.push("next".into());
            Ok(())
        }
        fn previous(&mut self) -> Result<(), String> {
            self.page = self.page.saturating_sub(1).max(1);
            self.log.push("previous".into());
            Ok(())
        }
        fn first(&mut self) -> Result<(), String> {
            self.page = 1;
            self.log.push("first".into());
            Ok(())
        }
        fn last(&mut self) -> Result<(), String> {
            self.page = self.pages;
            self.log.push("last".into());
            Ok(())
        }
        fn goto(&mut self, page: u32) -> Result<(), String> {
            self.page = page;
            self.log.push(format!("goto {page}"));
            Ok(())
        }
        fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
            self.screen = Some(screen);
            self.log.push(format!("screen {screen:?}"));
            Ok(())
        }
        fn export_thumb(&mut self, page: u32, path: &Path, _: u32) -> Result<(), String> {
            std::fs::write(path, format!("png {page}")).map_err(|e| e.to_string())
        }
        fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String> {
            self.log.push(format!("laser {at:?} {style:?}"));
            Ok(())
        }
        fn draw(&mut self, from: (f64, f64), to: (f64, f64), color: u32) -> Result<(), String> {
            self.log.push(format!("draw {from:?}->{to:?} {color:06x}"));
            Ok(())
        }
        fn erase(&mut self) -> Result<(), String> {
            self.log.push("erase".into());
            Ok(())
        }
        fn end(&mut self) -> Result<(), String> {
            self.log.push("end".into());
            self.ended = true;
            Ok(())
        }
    }

    fn fake() -> Fake {
        Fake {
            page: 1,
            pages: 5,
            ..Fake::default()
        }
    }

    #[test]
    fn keys_and_jumps() {
        let (mut api, mut b) = (fake(), Bridge::default());
        for cmd in [
            json!({"t":"key","k":"ArrowRight"}),
            json!({"t":"key","k":"ArrowLeft"}),
            json!({"t":"key","k":"End"}),
            json!({"t":"key","k":"Home"}),
            json!({"t":"go","n":4}),
            json!({"t":"go","n":0}),
            json!({"t":"key","k":"x"}),
        ] {
            b.handle(&mut api, &cmd).unwrap();
        }
        assert_eq!(api.log, ["next", "previous", "last", "first", "goto 4"]);
    }

    #[test]
    fn blank_screen_toggles() {
        let (mut api, mut b) = (fake(), Bridge::default());
        b.handle(&mut api, &json!({"t":"blank","m":"b"})).unwrap();
        b.handle(&mut api, &json!({"t":"blank","m":""})).unwrap();
        b.handle(&mut api, &json!({"t":"key","k":"b"})).unwrap();
        b.handle(&mut api, &json!({"t":"key","k":"b"})).unwrap();
        b.handle(&mut api, &json!({"t":"key","k":"w"})).unwrap();
        assert_eq!(
            api.log,
            [
                "screen Black",
                "screen Normal",
                "screen Black",
                "screen Normal",
                "screen White"
            ]
        );
    }

    #[test]
    fn laser_moves_and_times_out() {
        let (mut api, mut b) = (fake(), Bridge::default());
        b.handle(&mut api, &json!({"t":"laser","x":0.5,"y":1.5}))
            .unwrap();
        b.tick(&mut api).unwrap();
        b.laser_seen = Some(Instant::now() - LASER_TIMEOUT * 2);
        b.tick(&mut api).unwrap();
        b.handle(&mut api, &json!({"t":"laser","off":1})).unwrap();
        assert_eq!(
            api.log,
            [
                "laser Some((0.5, 1.0)) Red",
                "laser None Red",
                "laser None Red"
            ]
        );
    }

    #[test]
    fn laser_style_follows_command() {
        let (mut api, mut b) = (fake(), Bridge::default());
        for cmd in [
            json!({"t":"laser","x":0.2,"y":0.3,"s":"g"}),
            json!({"t":"laser","x":0.4,"y":0.5,"s":"spot"}),
            json!({"t":"laser","x":0.6,"y":0.7,"s":"b"}),
            json!({"t":"laser","x":0.8,"y":0.9,"s":"???"}),
            json!({"t":"laser","x":0.1,"y":0.1}),
        ] {
            b.handle(&mut api, &cmd).unwrap();
        }
        assert_eq!(
            api.log,
            [
                "laser Some((0.2, 0.3)) Green",
                "laser Some((0.4, 0.5)) Spotlight",
                "laser Some((0.6, 0.7)) Blue",
                "laser Some((0.8, 0.9)) Red",
                "laser Some((0.1, 0.1)) Red",
            ]
        );
    }

    #[test]
    fn laser_off_and_timeout_remember_last_style() {
        let (mut api, mut b) = (fake(), Bridge::default());
        b.handle(&mut api, &json!({"t":"laser","x":0.5,"y":0.5,"s":"g"}))
            .unwrap();
        b.handle(&mut api, &json!({"t":"laser","off":1})).unwrap();
        b.handle(&mut api, &json!({"t":"laser","x":0.5,"y":0.5,"s":"spot"}))
            .unwrap();
        b.laser_seen = Some(Instant::now() - LASER_TIMEOUT * 2);
        b.tick(&mut api).unwrap();
        assert_eq!(
            api.log,
            [
                "laser Some((0.5, 0.5)) Green",
                "laser None Green",
                "laser Some((0.5, 0.5)) Spotlight",
                "laser None Spotlight",
            ]
        );
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> overlay::Rect {
        overlay::Rect { x, y, w, h }
    }

    #[test]
    fn slide_rect_without_bars() {
        // 16:9 投影片在 16:9 視窗：整個客戶區
        assert_eq!(
            slide_rect(rect(0, 0, 1920, 1080), 16.0 / 9.0).unwrap(),
            rect(0, 0, 1920, 1080)
        );
    }

    #[test]
    fn slide_rect_pillarboxes_narrow_slide() {
        // 4:3 投影片在 16:9 視窗：左右黑邊、置中
        assert_eq!(
            slide_rect(rect(0, 0, 1920, 1080), 4.0 / 3.0).unwrap(),
            rect(240, 0, 1440, 1080)
        );
    }

    #[test]
    fn slide_rect_letterboxes_wide_slide() {
        // 16:9 投影片在 4:3 視窗：上下黑邊
        assert_eq!(
            slide_rect(rect(0, 0, 1600, 1200), 16.0 / 9.0).unwrap(),
            rect(0, 150, 1600, 900)
        );
    }

    #[test]
    fn slide_rect_keeps_window_origin() {
        // 第二螢幕在主螢幕左邊（負座標）、或在右下方
        assert_eq!(
            slide_rect(rect(-1920, 0, 1920, 1080), 4.0 / 3.0).unwrap(),
            rect(-1680, 0, 1440, 1080)
        );
        assert_eq!(
            slide_rect(rect(2560, -300, 1600, 1200), 16.0 / 9.0).unwrap(),
            rect(2560, -150, 1600, 900)
        );
    }

    #[test]
    fn slide_rect_rejects_empty_window() {
        for (w, h) in [(0, 600), (800, 0), (-1, -1), (0, 0)] {
            assert!(
                slide_rect(rect(10, 20, w, h), 16.0 / 9.0).is_err(),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn slide_rect_falls_back_to_client_on_bad_aspect() {
        let client = rect(100, -50, 1280, 720);
        for aspect in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(slide_rect(client, aspect).unwrap(), client, "{aspect}");
        }
    }

    #[test]
    fn pen_undo_redraws_remaining_strokes() {
        let (mut api, mut b) = (fake(), Bridge::default());
        b.observe(Status {
            page: 1,
            screen: Screen::Normal,
        });
        b.handle(
            &mut api,
            &json!({"t":"pen","a":"down","c":"#0A84FF","pts":[[0.1,0.1]]}),
        )
        .unwrap();
        b.handle(
            &mut api,
            &json!({"t":"pen","a":"move","pts":[[0.2,0.2],[0.3,0.3]]}),
        )
        .unwrap();
        b.handle(&mut api, &json!({"t":"pen","a":"up","pts":[]}))
            .unwrap();
        b.handle(
            &mut api,
            &json!({"t":"pen","a":"down","c":"#FF3B30","pts":[[0.5,0.5]]}),
        )
        .unwrap();
        b.handle(&mut api, &json!({"t":"pen","a":"up","pts":[]}))
            .unwrap();
        api.log.clear();
        b.handle(&mut api, &json!({"t":"undo"})).unwrap();
        assert_eq!(api.log[0], "erase");
        assert_eq!(
            api.log.len(),
            4,
            "erase + dot + 2 segments of the first stroke: {:?}",
            api.log
        );
        assert!(api.log.iter().skip(1).all(|l| l.ends_with("0a84ff")));
        api.log.clear();
        b.handle(&mut api, &json!({"t":"clear"})).unwrap();
        b.handle(&mut api, &json!({"t":"undo"})).unwrap();
        assert_eq!(api.log, ["erase"]);
    }

    fn at_page(b: &mut Bridge, page: u32) {
        b.observe(Status {
            page,
            screen: Screen::Normal,
        });
    }

    /// 在目前這一頁畫一個單點的筆畫，`x` 用來分辨是哪一筆。
    fn dot(b: &mut Bridge, api: &mut Fake, x: f64) {
        b.handle(
            api,
            &json!({"t":"pen","a":"down","c":"#000000","pts":[[x,0.5]]}),
        )
        .unwrap();
        b.handle(api, &json!({"t":"pen","a":"up","pts":[]}))
            .unwrap();
    }

    fn draws(api: &Fake) -> usize {
        api.log.iter().filter(|l| l.starts_with("draw")).count()
    }

    #[test]
    fn strokes_survive_page_change_and_undo_works_after_return() {
        let (mut api, mut b) = (fake(), Bridge::default());
        at_page(&mut b, 1);
        dot(&mut b, &mut api, 0.1);
        dot(&mut b, &mut api, 0.2);
        at_page(&mut b, 2);
        at_page(&mut b, 1);
        b.sync(&mut api).unwrap();
        api.log.clear();
        b.handle(&mut api, &json!({"t":"undo"})).unwrap();
        assert_eq!(api.log.len(), 2, "erase + 剩下那一筆：{:?}", api.log);
        assert_eq!(api.log[0], "erase");
        assert!(api.log[1].starts_with("draw (0.1, 0.5)"), "{:?}", api.log);
    }

    #[test]
    fn other_pages_are_redrawn_once_after_clear() {
        let (mut api, mut b) = (fake(), Bridge::default());
        at_page(&mut b, 1);
        dot(&mut b, &mut api, 0.1);
        at_page(&mut b, 2);
        dot(&mut b, &mut api, 0.9);
        api.log.clear();
        b.handle(&mut api, &json!({"t":"clear"})).unwrap();
        assert_eq!(api.log, ["erase"], "第 2 頁已清空，沒有東西要重畫");
        at_page(&mut b, 1);
        b.sync(&mut api).unwrap();
        assert_eq!(draws(&api), 1, "第 1 頁重畫一次：{:?}", api.log);
        api.log.clear();
        at_page(&mut b, 2);
        b.sync(&mut api).unwrap();
        at_page(&mut b, 1);
        b.sync(&mut api).unwrap();
        assert!(api.log.is_empty(), "不重複重畫：{:?}", api.log);
    }

    #[test]
    fn undo_marks_other_pages_for_redraw() {
        let (mut api, mut b) = (fake(), Bridge::default());
        at_page(&mut b, 1);
        dot(&mut b, &mut api, 0.1);
        at_page(&mut b, 2);
        dot(&mut b, &mut api, 0.9);
        dot(&mut b, &mut api, 0.8);
        api.log.clear();
        b.handle(&mut api, &json!({"t":"undo"})).unwrap();
        assert_eq!(draws(&api), 1, "目前頁立刻重畫剩下的一筆");
        at_page(&mut b, 1);
        api.log.clear();
        b.sync(&mut api).unwrap();
        assert_eq!(draws(&api), 1, "第 1 頁換過去時重畫");
    }

    #[test]
    fn failed_redraw_keeps_the_mark() {
        let (mut api, mut b) = (fake(), Bridge::default());
        at_page(&mut b, 1);
        dot(&mut b, &mut api, 0.1);
        at_page(&mut b, 2);
        dot(&mut b, &mut api, 0.9);
        b.handle(&mut api, &json!({"t":"clear"})).unwrap();
        at_page(&mut b, 1);
        let mut broken = FailDraw(fake());
        assert!(b.sync(&mut broken).is_err());
        at_page(&mut b, 2);
        at_page(&mut b, 1);
        api.log.clear();
        b.sync(&mut api).unwrap();
        assert_eq!(draws(&api), 1, "標記還在，這次重畫成功");
        api.log.clear();
        b.sync(&mut api).unwrap();
        assert!(api.log.is_empty());
    }

    /// `draw` 一律失敗的包裝。
    struct FailDraw(Fake);

    impl ShowApi for FailDraw {
        fn info(&mut self) -> Result<DeckInfo, String> {
            self.0.info()
        }
        fn status(&mut self) -> Result<Option<Status>, String> {
            self.0.status()
        }
        fn next(&mut self) -> Result<(), String> {
            self.0.next()
        }
        fn previous(&mut self) -> Result<(), String> {
            self.0.previous()
        }
        fn first(&mut self) -> Result<(), String> {
            self.0.first()
        }
        fn last(&mut self) -> Result<(), String> {
            self.0.last()
        }
        fn goto(&mut self, page: u32) -> Result<(), String> {
            self.0.goto(page)
        }
        fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
            self.0.set_screen(screen)
        }
        fn export_thumb(&mut self, page: u32, path: &Path, width: u32) -> Result<(), String> {
            self.0.export_thumb(page, path, width)
        }
        fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String> {
            self.0.laser(at, style)
        }
        fn draw(&mut self, _: (f64, f64), _: (f64, f64), _: u32) -> Result<(), String> {
            Err("畫不出來".into())
        }
        fn erase(&mut self) -> Result<(), String> {
            self.0.erase()
        }
        fn end(&mut self) -> Result<(), String> {
            self.0.end()
        }
    }

    #[test]
    fn next_keys_ignored_on_end_screen() {
        let (mut api, mut b) = (fake(), Bridge::default());
        b.observe(Status {
            page: 5,
            screen: Screen::Ended,
        });
        for k in [
            "ArrowRight",
            "ArrowDown",
            "PageDown",
            " ",
            "Enter",
            "n",
            "N",
        ] {
            b.handle(&mut api, &json!({"t":"key","k":k})).unwrap();
        }
        assert!(api.log.is_empty(), "{:?}", api.log);
        b.handle(&mut api, &json!({"t":"key","k":"ArrowLeft"}))
            .unwrap();
        b.handle(&mut api, &json!({"t":"go","n":3})).unwrap();
        assert_eq!(api.log, ["previous", "goto 3"]);
        // 回到一般畫面後下一頁恢復作用
        at_page(&mut b, 4);
        b.handle(&mut api, &json!({"t":"key","k":"ArrowRight"}))
            .unwrap();
        assert_eq!(api.log.last().unwrap(), "next");
    }

    #[test]
    fn end_screen_is_shown_to_phone_as_normal() {
        let s = status_state(Status {
            page: 5,
            screen: Screen::Ended,
        });
        assert_eq!(s["blank"], "");
    }

    #[test]
    fn state_for_phone() {
        let mut api = fake();
        let info = api.info().unwrap();
        let s = full_state(
            &info,
            Status {
                page: 2,
                screen: Screen::Black,
            },
        );
        assert_eq!(s["n"], 5);
        assert_eq!(s["page"], 2);
        assert_eq!(s["blank"], "b");
        assert_eq!(s["kind"], "ppt");
        assert_eq!(s["notes"][4], "備註 5");
        assert!((s["aspect"].as_f64().unwrap() - 16.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn controller_relays_phone_commands() {
        let hub = Hub::new();
        let phone: IpAddr = [192, 168, 1, 9].into();
        let mut c = spawn_with(hub.clone(), Source::Attach, || Ok(fake()));
        let code = loop {
            if let Phase::Running { code } = c.phase() {
                break code;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let (_, mut rx) = hub.subscribe(&code, Role::Remote, phone).unwrap();
        hub.post_cmd(&code, json!({"t":"key","k":"ArrowRight"}), phone)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen_page2 = false;
        let mut seen_thumbs = false;
        while Instant::now() < deadline && !(seen_page2 && seen_thumbs) {
            match rx.try_recv() {
                Ok(m) => {
                    seen_page2 |= m["page"] == 2;
                    seen_thumbs |= m["thumbs"] == format!("/ppt/{code}/");
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(seen_page2, "phone saw the page change");
        assert!(seen_thumbs, "phone was told where thumbnails are");
        let dir = hub.thumbs(&code).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("5.png")).unwrap(), "png 5");

        c.stop();
        assert_eq!(c.phase(), Phase::Ended);
        assert!(hub.snapshot().is_empty(), "session closed");
        assert!(!dir.exists(), "thumbnails cleaned up");
    }

    /// 測試用的短間隔，不必真的等好幾秒。
    const FAST: Timing = Timing {
        poll: Duration::from_millis(2),
        stop_wait: Duration::from_millis(300),
    };

    const PAGE1: Status = Status {
        page: 1,
        screen: Screen::Normal,
    };

    /// 等到條件成立，最多 5 秒。
    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ok() {
            assert!(Instant::now() < deadline, "等不到：{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn running_code(c: &Controller) -> String {
        let mut code = String::new();
        wait_until("開始放映", || match c.phase() {
            Phase::Running { code: k } => {
                code = k;
                true
            }
            _ => false,
        });
        code
    }

    /// 第一次讀狀態成功，接著依序回傳 `then`。
    fn scripted(then: impl IntoIterator<Item = Result<Option<Status>, String>>) -> Fake {
        let mut f = fake();
        f.script.push_back(Ok(Some(PAGE1)));
        f.script.extend(then);
        f
    }

    #[test]
    fn transient_status_errors_do_not_end_remote() {
        // 連續 8 次失敗（還沒超過上限）之後恢復
        let f = scripted((1..=MAX_STATUS_ERRORS).map(|i| Err(format!("忙碌 {i}"))));
        let calls = f.status_calls.clone();
        let hub = Hub::new();
        let mut c = spawn_timed(hub.clone(), Source::Attach, move || Ok(f), FAST);
        let code = running_code(&c);
        let want = MAX_STATUS_ERRORS as usize + 4; // 初次 + 8 次失敗 + 之後幾次成功
        wait_until("腳本跑完", || calls.load(Ordering::SeqCst) >= want);
        assert_eq!(c.phase(), Phase::Running { code });
        assert!(
            c.last_error()
                .is_some_and(|e| e.contains(&format!("忙碌 {MAX_STATUS_ERRORS}"))),
            "{:?}",
            c.last_error()
        );
        c.stop();
        assert_eq!(c.phase(), Phase::Ended);
    }

    #[test]
    fn persistent_status_errors_fail_with_last_message() {
        let f = scripted((1..=50).map(|i| Err(format!("掛了 {i}"))));
        let hub = Hub::new();
        let c = spawn_timed(hub.clone(), Source::Attach, move || Ok(f), FAST);
        wait_until("放棄遙控", || c.is_finished());
        // 連續第 9 次（超過 8 次）失敗時放棄，訊息是最後那次的錯誤
        assert_eq!(
            c.phase(),
            Phase::Failed(format!("掛了 {}", MAX_STATUS_ERRORS + 1))
        );
        assert!(hub.snapshot().is_empty(), "session closed");
    }

    #[test]
    fn errors_counted_only_when_consecutive() {
        // 7 次失敗、1 次成功、再 7 次失敗：沒有連續超過 8 次，不會放棄
        let mut then: Vec<_> = (1..=7).map(|i| Err(format!("忙碌 {i}"))).collect();
        then.push(Ok(Some(PAGE1)));
        then.extend((8..=14).map(|i| Err(format!("忙碌 {i}"))));
        let f = scripted(then);
        let calls = f.status_calls.clone();
        let hub = Hub::new();
        let mut c = spawn_timed(hub.clone(), Source::Attach, move || Ok(f), FAST);
        let code = running_code(&c);
        wait_until("腳本跑完", || calls.load(Ordering::SeqCst) >= 20);
        assert_eq!(c.phase(), Phase::Running { code });
        c.stop();
    }

    #[test]
    fn show_ended_finishes_normally() {
        let f = scripted([Ok(Some(PAGE1)), Ok(None)]);
        let hub = Hub::new();
        let c = spawn_timed(hub.clone(), Source::Attach, move || Ok(f), FAST);
        wait_until("放映結束", || c.is_finished());
        assert_eq!(c.phase(), Phase::Ended);
        assert!(hub.snapshot().is_empty(), "session closed");
        assert_eq!(c.last_error(), None);
    }

    /// 跑一遍 `drive_inner`（第二次讀狀態就回報放映結束），回傳手機連上後收到的完整狀態。
    fn first_state(pointer: bool, name: &str) -> Value {
        let hub = Hub::new();
        let (code, _, mut rx) = hub.create_local(Kind::PowerPoint);
        let dir =
            std::env::temp_dir().join(format!("dotcue-pointer-{name}-{}", std::process::id()));
        let last_error = Mutex::new(None);
        let stop = AtomicBool::new(false);
        let shared = Shared {
            stop: &stop,
            last_error: &last_error,
            poll: Duration::from_millis(2),
            pointer,
        };
        let mut api = scripted([Ok(None)]);
        drive_inner(&hub, &code, &mut rx, &mut api, &dir, &shared).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let phone: IpAddr = [192, 168, 1, 9].into();
        let (_, mut remote) = hub.subscribe(&code, Role::Remote, phone).unwrap();
        let mut state = None;
        while let Ok(m) = remote.try_recv() {
            if m["t"] == "state" {
                state = Some(m);
            }
        }
        state.expect("手機收到完整狀態")
    }

    #[test]
    fn full_state_lists_pointer_styles_when_overlay_available() {
        let s = first_state(true, "on");
        assert_eq!(s["pointer"], json!(["r", "g", "b", "spot"]));
        assert_eq!(s["kind"], "ppt");
    }

    #[test]
    fn full_state_omits_pointer_without_overlay() {
        let s = first_state(false, "off");
        assert!(s.get("pointer").is_none(), "{s}");
        assert_eq!(s["kind"], "ppt");
    }

    #[test]
    fn request_stop_does_not_block() {
        // connect 卡住，模擬 PowerPoint 還在啟動
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let hub = Hub::new();
        let c = spawn_timed(
            hub.clone(),
            Source::Attach,
            move || {
                let _ = wait.recv();
                Ok(fake())
            },
            FAST,
        );
        let t = Instant::now();
        c.request_stop();
        assert!(t.elapsed() < Duration::from_millis(100));
        assert!(!c.is_finished());
        assert_eq!(c.phase(), Phase::Starting);
        go.send(()).unwrap();
        wait_until("執行緒結束", || c.is_finished());
        assert_eq!(c.phase(), Phase::Ended);
        assert!(hub.snapshot().is_empty(), "停止後才連上，不開 Session");
    }

    #[test]
    fn stop_gives_up_waiting_and_thread_still_cleans_up() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let hub = Hub::new();
        let mut c = spawn_timed(
            hub.clone(),
            Source::Attach,
            move || {
                let _ = wait.recv();
                Ok(fake())
            },
            FAST,
        );
        let t = Instant::now();
        c.stop();
        let waited = t.elapsed();
        assert!(waited >= FAST.stop_wait, "{waited:?}");
        assert!(
            waited < FAST.stop_wait + Duration::from_secs(2),
            "{waited:?}"
        );
        assert!(!c.is_finished(), "逾時就放手，不 join");
        // 再呼叫一次（例如 Drop）不會再多等
        let t = Instant::now();
        c.stop();
        assert!(t.elapsed() < Duration::from_millis(100));
        go.send(()).unwrap();
        wait_until("執行緒自己結束", || c.is_finished());
        assert_eq!(c.phase(), Phase::Ended);
        assert!(hub.snapshot().is_empty());
    }

    #[test]
    fn last_error_records_failed_command() {
        let mut f = fake();
        f.fail = vec!["next"];
        let hub = Hub::new();
        let phone: IpAddr = [192, 168, 1, 10].into();
        let mut c = spawn_timed(hub.clone(), Source::Attach, move || Ok(f), FAST);
        let code = running_code(&c);
        assert_eq!(c.last_error(), None);
        let (_, _rx) = hub.subscribe(&code, Role::Remote, phone).unwrap();
        hub.post_cmd(&code, json!({"t":"key","k":"ArrowRight"}), phone)
            .unwrap();
        wait_until("記下錯誤", || c.last_error().is_some());
        assert_eq!(
            c.last_error().unwrap(),
            "指令 key ArrowRight：next 壞了",
            "記下是哪個指令失敗"
        );
        // 之後的成功指令不會清掉它
        hub.post_cmd(&code, json!({"t":"go","n":3}), phone).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(c.phase(), Phase::Running { code });
        assert_eq!(c.last_error().unwrap(), "指令 key ArrowRight：next 壞了");
        c.stop();
        assert_eq!(c.phase(), Phase::Ended);
    }

    #[test]
    fn describe_names_the_command() {
        assert_eq!(describe(&json!({"t":"key","k":"End"})), "指令 key End");
        assert_eq!(describe(&json!({"t":"pen","a":"down"})), "指令 pen down");
        assert_eq!(describe(&json!({"t":"go","n":4})), "指令 go 4");
        assert_eq!(describe(&json!({"t":"undo"})), "指令 undo");
    }

    #[test]
    fn bridge_never_ends_the_show() {
        let (mut api, mut b) = (fake(), Bridge::default());
        for cmd in [
            json!({"t":"key","k":"Escape"}),
            json!({"t":"key","k":"End"}),
            json!({"t":"blank","m":""}),
            json!({"t":"clear"}),
        ] {
            b.handle(&mut api, &cmd).unwrap();
        }
        b.tick(&mut api).unwrap();
        assert!(!api.log.iter().any(|l| l == "end"), "{:?}", api.log);
    }
}
