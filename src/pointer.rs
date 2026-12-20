//! HTML 簡報的覆蓋層指標設定與指令轉接。
//!
//! 骨架階段：[`html_overlay`]、[`set_html_overlay`] 已完成；[`route_html`] 由後續任務完成。

use std::sync::atomic::{AtomicUsize, Ordering};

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

/// 若 `cmd` 是 laser 指令且已處理則回傳 `true`。（由後續任務完成；骨架階段一律回 `false`。）
pub fn route_html(cmd: &serde_json::Value) -> bool {
    let _ = cmd;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_overlay_roundtrip() {
        let before = html_overlay();
        assert_eq!(before, None);
        set_html_overlay(Some(2));
        assert_eq!(html_overlay(), Some(2));
        set_html_overlay(Some(0));
        assert_eq!(html_overlay(), Some(0));
        set_html_overlay(None);
        assert_eq!(html_overlay(), None);
        set_html_overlay(before);
    }
}
