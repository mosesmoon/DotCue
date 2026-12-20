//! HTML 簡報的覆蓋層指標設定與指令轉接。
//!
//! 開啟後，手機的雷射指令（`laser`）不再轉給瀏覽器裡的簡報，而是由 [`route_html`]
//! 交給 [`crate::overlay`] 在指定螢幕上畫光點／聚光。

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::overlay::{Monitor, Rect, Style};

/// 代表「關閉」的特殊值。
const OFF: usize = usize::MAX;

/// 行程全域設定：HTML 簡報使用覆蓋層的螢幕索引。
static HTML_OVERLAY: AtomicUsize = AtomicUsize::new(OFF);

/// 已開啟時回傳螢幕索引（0 起算）。
pub fn html_overlay() -> Option<usize> {
    match HTML_OVERLAY.load(Ordering::Relaxed) {
        OFF => None,
        n => Some(n),
    }
}

/// 設定 HTML 簡報使用的覆蓋層螢幕；`None` 為關閉。
pub fn set_html_overlay(monitor: Option<usize>) {
    HTML_OVERLAY.store(monitor.unwrap_or(OFF), Ordering::Relaxed);
}

/// 覆蓋層輸出端。正式環境直接呼叫 `overlay::*`（無動態配置）；
/// 測試時改走記錄呼叫的假輸出端，不會真的開視窗。
#[cfg(not(test))]
mod out {
    use super::*;
    use crate::overlay;

    pub fn available() -> bool {
        overlay::available()
    }
    pub fn monitors() -> Vec<Monitor> {
        overlay::monitors()
    }
    pub fn show(area: Rect, style: Style, x: f64, y: f64) {
        overlay::show(area, style, x, y);
    }
    pub fn hide() {
        overlay::hide();
    }
}

#[cfg(test)]
mod out {
    use super::*;
    use std::sync::Mutex;

    /// 假輸出端的一次呼叫紀錄。
    #[derive(Debug, Clone, PartialEq)]
    pub enum Call {
        Show(Rect, Style, f64, f64),
        Hide,
    }

    /// 假輸出端的狀態；為 `None` 時視為覆蓋層不可用。
    #[derive(Debug, Default)]
    pub struct Fake {
        pub available: bool,
        pub monitors: Vec<Monitor>,
        pub calls: Vec<Call>,
    }

    pub static FAKE: Mutex<Option<Fake>> = Mutex::new(None);

    fn with<R>(f: impl FnOnce(&mut Fake) -> R, default: R) -> R {
        match FAKE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(fake) => f(fake),
            None => default,
        }
    }

    pub fn available() -> bool {
        with(|f| f.available, false)
    }
    pub fn monitors() -> Vec<Monitor> {
        with(|f| f.monitors.clone(), Vec::new())
    }
    pub fn show(area: Rect, style: Style, x: f64, y: f64) {
        with(|f| f.calls.push(Call::Show(area, style, x, y)), ());
    }
    pub fn hide() {
        with(|f| f.calls.push(Call::Hide), ());
    }
}

/// 若 `cmd` 是 laser 指令且已由覆蓋層處理（吃掉、不必再轉給簡報）則回傳 `true`。
///
/// - 不是 `laser`、HTML 覆蓋層未開啟、覆蓋層不可用、或沒有螢幕：回 `false`。
/// - `off` 為真：隱藏覆蓋層。
/// - 有數值的 `x`、`y`：限制在 0～1 後在指定螢幕（索引超出範圍用第一個）顯示。
/// - 其他（沒有 `off` 也沒有合法座標）：吃掉但不做事。
pub fn route_html(cmd: &serde_json::Value) -> bool {
    if cmd["t"].as_str() != Some("laser") {
        return false;
    }
    let Some(index) = html_overlay() else {
        return false;
    };
    if !out::available() {
        return false;
    }
    let monitors = out::monitors();
    let Some(monitor) = monitors.get(index).or_else(|| monitors.first()) else {
        return false;
    };
    let off = match &cmd["off"] {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    };
    if off {
        out::hide();
    } else if let (Some(x), Some(y)) = (cmd["x"].as_f64(), cmd["y"].as_f64()) {
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        out::show(monitor.rect, Style::parse(cmd["s"].as_str()), x, y);
    }
    true
}

/// 測試輔助：取得全域狀態的測試鎖，重設設定並裝上假輸出端；
/// 回傳的守衛在結束時還原（關閉覆蓋層、移除假輸出端）。`hub` 的測試也要用這把鎖。
#[cfg(test)]
pub(crate) fn test_guard(available: bool, monitors: Vec<Monitor>) -> TestGuard {
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_html_overlay(None);
    *out::FAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(out::Fake {
        available,
        monitors,
        calls: Vec::new(),
    });
    TestGuard { _lock: lock }
}

#[cfg(test)]
pub(crate) struct TestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestGuard {
    /// 取走目前為止的呼叫紀錄。
    fn take_calls(&self) -> Vec<out::Call> {
        out::FAKE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(|f| std::mem::take(&mut f.calls))
            .unwrap_or_default()
    }

    /// 取走目前為止「顯示」呼叫的 `(螢幕矩形, 樣式, x, y)`；有 `Hide` 時以 `None` 表示。
    pub(crate) fn shown(&self) -> Vec<Option<(Rect, Style, f64, f64)>> {
        self.take_calls()
            .into_iter()
            .map(|c| match c {
                out::Call::Show(r, s, x, y) => Some((r, s, x, y)),
                out::Call::Hide => None,
            })
            .collect()
    }
}

#[cfg(test)]
impl Drop for TestGuard {
    fn drop(&mut self) {
        set_html_overlay(None);
        *out::FAKE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// 測試輔助：兩個假螢幕（主螢幕在前）。
#[cfg(test)]
pub(crate) fn test_monitors() -> Vec<Monitor> {
    vec![
        Monitor {
            name: "主".into(),
            rect: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            primary: true,
        },
        Monitor {
            name: "副".into(),
            rect: Rect {
                x: 1920,
                y: 0,
                w: 1280,
                h: 720,
            },
            primary: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MAIN: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    const SIDE: Rect = Rect {
        x: 1920,
        y: 0,
        w: 1280,
        h: 720,
    };

    #[test]
    fn html_overlay_roundtrip() {
        let _g = test_guard(true, test_monitors());
        assert_eq!(html_overlay(), None);
        set_html_overlay(Some(2));
        assert_eq!(html_overlay(), Some(2));
        set_html_overlay(Some(0));
        assert_eq!(html_overlay(), Some(0));
        set_html_overlay(None);
        assert_eq!(html_overlay(), None);
    }

    #[test]
    fn disabled_does_not_route_or_touch_output() {
        let g = test_guard(true, test_monitors());
        assert!(!route_html(&json!({"t":"laser","x":0.5,"y":0.5})));
        assert!(!route_html(&json!({"t":"laser","off":1})));
        assert!(g.shown().is_empty());
    }

    #[test]
    fn laser_shows_on_selected_monitor_with_style() {
        let g = test_guard(true, test_monitors());
        set_html_overlay(Some(1));
        for (s, style) in [
            ("r", Style::Red),
            ("g", Style::Green),
            ("b", Style::Blue),
            ("spot", Style::Spotlight),
        ] {
            assert!(route_html(&json!({"t":"laser","x":0.25,"y":0.75,"s":s})));
            assert_eq!(g.shown(), vec![Some((SIDE, style, 0.25, 0.75))]);
        }
        // 沒有 s 或未知的 s 一律紅光。
        assert!(route_html(&json!({"t":"laser","x":0,"y":1})));
        assert_eq!(g.shown(), vec![Some((SIDE, Style::Red, 0.0, 1.0))]);
    }

    #[test]
    fn off_hides_with_number_or_bool() {
        let g = test_guard(true, test_monitors());
        set_html_overlay(Some(0));
        assert!(route_html(&json!({"t":"laser","off":1})));
        assert!(route_html(&json!({"t":"laser","off":true})));
        assert_eq!(g.shown(), vec![None, None]);
        // off 為 0／false 且沒有座標：吃掉但不做事。
        assert!(route_html(&json!({"t":"laser","off":0})));
        assert!(route_html(&json!({"t":"laser"})));
        assert!(route_html(&json!({"t":"laser","x":"a","y":0.5})));
        assert!(g.shown().is_empty());
    }

    #[test]
    fn out_of_range_index_uses_primary() {
        let g = test_guard(true, test_monitors());
        set_html_overlay(Some(7));
        assert!(route_html(&json!({"t":"laser","x":0.5,"y":0.5})));
        assert_eq!(g.shown(), vec![Some((MAIN, Style::Red, 0.5, 0.5))]);
    }

    #[test]
    fn coordinates_are_clamped() {
        let g = test_guard(true, test_monitors());
        set_html_overlay(Some(0));
        assert!(route_html(&json!({"t":"laser","x":-3.0,"y":9.5})));
        assert_eq!(g.shown(), vec![Some((MAIN, Style::Red, 0.0, 1.0))]);
    }

    #[test]
    fn other_commands_are_not_routed() {
        let g = test_guard(true, test_monitors());
        set_html_overlay(Some(0));
        assert!(!route_html(&json!({"t":"key","k":"ArrowRight"})));
        assert!(!route_html(&json!({"x":0.5,"y":0.5})));
        assert!(g.shown().is_empty());
    }

    #[test]
    fn unavailable_or_no_monitor_is_not_routed() {
        let g = test_guard(false, test_monitors());
        set_html_overlay(Some(0));
        assert!(!route_html(&json!({"t":"laser","x":0.5,"y":0.5})));
        drop(g);
        let g = test_guard(true, Vec::new());
        set_html_overlay(Some(0));
        assert!(!route_html(&json!({"t":"laser","x":0.5,"y":0.5})));
        assert!(g.shown().is_empty());
    }
}
