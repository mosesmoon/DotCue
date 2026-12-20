//! 覆蓋層：透明、置頂、滑鼠穿透的視窗，用來畫雷射光點與 spotlight（僅 Windows）。
//!
//! 骨架階段：僅 [`Style::parse`] 完成；[`available`]、[`monitors`]、[`show`]、[`hide`]
//! 的實際行為由後續任務完成。

/// 光點樣式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// 紅光雷射。
    Red,
    /// 綠光雷射。
    Green,
    /// 藍光雷射。
    Blue,
    /// 聚光燈（spotlight）。
    Spotlight,
}

impl Style {
    /// 由指令字串解析樣式：`"r"`／`"g"`／`"b"`／`"spot"`，其他或 `None` 一律當紅光。
    pub fn parse(s: Option<&str>) -> Style {
        match s {
            Some("g") => Style::Green,
            Some("b") => Style::Blue,
            Some("spot") => Style::Spotlight,
            _ => Style::Red,
        }
    }
}

/// 矩形，單位為實體像素，座標為虛擬桌面座標。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 一個螢幕。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// 顯示用名稱。
    pub name: String,
    /// 螢幕範圍。
    pub rect: Rect,
    /// 是否為主螢幕。
    pub primary: bool,
}

/// 此平台是否支援覆蓋層。（由後續任務完成；骨架階段一律回 `false`。）
pub fn available() -> bool {
    false
}

/// 列出所有螢幕。（由後續任務完成；骨架階段回空。）
pub fn monitors() -> Vec<Monitor> {
    Vec::new()
}

/// 在 `area` 內的相對位置 (`x`, `y`)（皆為 0～1）顯示光點。（由後續任務完成；骨架階段不做事。）
pub fn show(area: Rect, style: Style, x: f64, y: f64) {
    let _ = (area, style, x, y);
}

/// 隱藏覆蓋層。（由後續任務完成；骨架階段不做事。）
pub fn hide() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_parse() {
        assert_eq!(Style::parse(Some("r")), Style::Red);
        assert_eq!(Style::parse(Some("g")), Style::Green);
        assert_eq!(Style::parse(Some("b")), Style::Blue);
        assert_eq!(Style::parse(Some("spot")), Style::Spotlight);
        assert_eq!(Style::parse(Some("x")), Style::Red);
        assert_eq!(Style::parse(None), Style::Red);
    }
}
