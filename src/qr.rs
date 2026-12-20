//! QR Code：給瀏覽器的 SVG，以及給管理介面自己畫的點陣。

use qrcode::render::svg;
use qrcode::{Color, EcLevel, QrCode};

fn code(text: &str) -> Option<QrCode> {
    QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()
}

pub fn svg(text: &str) -> Option<String> {
    Some(
        code(text)?
            .render::<svg::Color<'_>>()
            .quiet_zone(true)
            .min_dimensions(240, 240)
            .dark_color(svg::Color("#000"))
            .light_color(svg::Color("#fff"))
            .build(),
    )
}

/// 每邊幾格，以及每一格是不是黑的（由上到下、由左到右）。不含外圍空白。
pub fn modules(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = code(text)?;
    let width = code.width();
    let dark = code
        .to_colors()
        .into_iter()
        .map(|c| c == Color::Dark)
        .collect();
    Some((width, dark))
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_lan_url() {
        let url = "http://192.168.100.200:8765/remote#123456";
        let svg = super::svg(url).unwrap();
        assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"));
        let (w, cells) = super::modules(url).unwrap();
        assert_eq!(cells.len(), w * w);
        assert!(w >= 21);
    }
}
