//! PowerPoint 遙控：DotCue 自己扮演「簡報端」，把手機的指令翻譯成 PowerPoint 的操作，
//! 再把 PowerPoint 的頁碼、講稿、縮圖回報給手機。
//!
//! 真正和 PowerPoint 溝通的部分（Windows 的 COM 自動化）在 `com.rs`，透過 [`ShowApi`]
//! 抽象出來；翻譯指令的邏輯（[`Bridge`]）因此可以在任何平台上用假的 PowerPoint 測試。

pub mod check;

#[cfg(windows)]
mod com;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::hub::{Hub, Kind};

/// 平台是否支援 PowerPoint 遙控。
pub const SUPPORTED: bool = cfg!(windows);

/// 雷射筆多久沒收到新位置就自動關掉（和 HTML 簡報一樣）。
const LASER_TIMEOUT: Duration = Duration::from_millis(2500);
/// 多久檢查一次 PowerPoint 的頁碼。
const POLL: Duration = Duration::from_millis(250);
/// 縮圖寬度（像素）。
pub const THUMB_WIDTH: u32 = 640;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Normal,
    Black,
    White,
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
    fn laser(&mut self, at: Option<(f64, f64)>) -> Result<(), String>;
    /// `color` 是 0xRRGGBB。
    fn draw(&mut self, from: (f64, f64), to: (f64, f64), color: u32) -> Result<(), String>;
    fn erase(&mut self) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
struct Stroke {
    color: u32,
    points: Vec<(f64, f64)>,
}

/// 把手機指令翻譯成 [`ShowApi`] 呼叫。
#[derive(Default)]
pub struct Bridge {
    strokes: HashMap<u32, Vec<Stroke>>,
    current: Option<Stroke>,
    laser_seen: Option<Instant>,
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
                "ArrowRight" | "ArrowDown" | "PageDown" | " " | "Enter" | "n" | "N" => api.next(),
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
                    api.laser(None)
                } else {
                    let (Some(x), Some(y)) = (
                        cmd.get("x").and_then(Value::as_f64),
                        cmd.get("y").and_then(Value::as_f64),
                    ) else {
                        return Ok(());
                    };
                    self.laser_seen = Some(Instant::now());
                    api.laser(Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))))
                }
            }
            "pen" => self.pen(api, cmd),
            "undo" => {
                let list = self.strokes.entry(self.page).or_default();
                if list.pop().is_none() {
                    return Ok(());
                }
                api.erase()?;
                for s in list.iter() {
                    draw_stroke(api, s)?;
                }
                Ok(())
            }
            "clear" => {
                self.strokes.remove(&self.page);
                self.current = None;
                api.erase()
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
            api.laser(None)?;
        }
        Ok(())
    }

    /// PowerPoint 的狀態改變時呼叫。換頁後 PowerPoint 會清掉筆跡，這裡也跟著清掉紀錄。
    pub fn observe(&mut self, status: Status) {
        if status.page != self.page {
            self.strokes.clear();
            self.current = None;
            self.page = status.page;
        }
        self.screen = Some(status.screen);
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
        Screen::Normal => "",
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
    thread: Option<JoinHandle<()>>,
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
        self.phase.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_active(&self) -> bool {
        matches!(self.phase(), Phase::Starting | Phase::Running { .. })
    }

    /// 停止遙控（不會關掉 PowerPoint 的放映）。
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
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

/// 在目前的執行緒上連線並跑一遍診斷（COM 物件只能在建立它的執行緒使用）。
/// 連不上 PowerPoint 時回傳 `Err`。
pub fn check(source: Source, out: &mut dyn std::io::Write) -> Result<check::Report, String> {
    #[cfg(windows)]
    {
        let mut api = com::Show::connect(&source)?;
        let dir = std::env::temp_dir().join(format!("dotcue-check-{}", std::process::id()));
        let report = check::run(&mut api, out, &dir);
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
    fn laser(&mut self, _: Option<(f64, f64)>) -> Result<(), String> {
        match *self {}
    }
    fn draw(&mut self, _: (f64, f64), _: (f64, f64), _: u32) -> Result<(), String> {
        match *self {}
    }
    fn erase(&mut self) -> Result<(), String> {
        match *self {}
    }
}

/// 用任意的 [`ShowApi`] 開始遙控。`connect` 在背景執行緒裡呼叫
/// （COM 物件只能在建立它的執行緒上使用）。
pub fn spawn_with<A, F>(hub: Arc<Hub>, source: Source, connect: F) -> Controller
where
    A: ShowApi,
    F: FnOnce() -> Result<A, String> + Send + 'static,
{
    let phase = Arc::new(Mutex::new(Phase::Starting));
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let (phase, stop) = (phase.clone(), stop.clone());
        std::thread::Builder::new()
            .name("dotcue-ppt".into())
            .spawn(move || {
                let set = |p: Phase| *phase.lock().unwrap_or_else(|e| e.into_inner()) = p;
                let result = connect().and_then(|mut api| {
                    let (code, _, mut rx) = hub.create_local(Kind::PowerPoint);
                    set(Phase::Running { code: code.clone() });
                    let dir = std::env::temp_dir().join("dotcue-thumbs").join(&code);
                    let r = drive(&hub, &code, &mut rx, &mut api, &dir, &stop);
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
        *phase.lock().unwrap_or_else(|e| e.into_inner()) = Phase::Failed("無法建立執行緒".into());
    }
    Controller {
        source,
        phase,
        stop,
        thread,
    }
}

/// 遙控主迴圈：轉送指令、定時回報頁碼、背景產生縮圖。放映結束或被要求停止時回傳。
pub fn drive(
    hub: &Hub,
    code: &str,
    rx: &mut UnboundedReceiver<Value>,
    api: &mut dyn ShowApi,
    thumbs: &Path,
    stop: &AtomicBool,
) -> Result<(), String> {
    let info = api.info()?;
    let Some(mut status) = api.status()? else {
        return Ok(());
    };
    let pages = info.notes.len().max(info.titles.len()) as u32;
    let mut bridge = Bridge::default();
    bridge.observe(status);
    hub.post_state(code, full_state(&info, status));

    let mut next_thumb = 1u32;
    let _ = std::fs::create_dir_all(thumbs);
    let mut last_poll = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        while let Ok(cmd) = rx.try_recv() {
            // 單一指令失敗（例如在最後一頁按下一頁）不該中斷整場遙控
            let _ = bridge.handle(api, &cmd);
        }
        let _ = bridge.tick(api);
        if last_poll.elapsed() >= POLL {
            last_poll = Instant::now();
            match api.status() {
                Ok(Some(now)) => {
                    if now != status {
                        status = now;
                        bridge.observe(now);
                        hub.post_state(code, status_state(now));
                    }
                }
                Ok(None) => return Ok(()),
                Err(_) => return Ok(()), // 放映視窗被關掉時，COM 呼叫會失敗
            }
        }
        if next_thumb <= pages {
            if api
                .export_thumb(
                    next_thumb,
                    &thumbs.join(format!("{next_thumb}.png")),
                    THUMB_WIDTH,
                )
                .is_err()
            {
                next_thumb = pages + 1; // 匯出失敗就不再提供縮圖
            } else if next_thumb == pages {
                hub.set_thumbs(code, thumbs.to_path_buf());
                let mut m = Map::new();
                m.insert("thumbs".into(), format!("/ppt/{code}/").into());
                hub.post_state(code, m);
            }
            next_thumb += 1;
        } else {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Role;
    use std::net::IpAddr;

    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        page: u32,
        pages: u32,
        screen: Option<Screen>,
        ended: bool,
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
            Ok((!self.ended).then_some(Status {
                page: self.page,
                screen: self.screen.unwrap_or(Screen::Normal),
            }))
        }
        fn next(&mut self) -> Result<(), String> {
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
        fn laser(&mut self, at: Option<(f64, f64)>) -> Result<(), String> {
            self.log.push(format!("laser {at:?}"));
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
            ["laser Some((0.5, 1.0))", "laser None", "laser None"]
        );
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
}
