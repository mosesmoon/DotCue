//! 自簽憑證：供 HTTPS 埠使用（手機陀螺儀需要安全連線）。
//!
//! 骨架階段：僅定義介面；[`default_dir`] 與 [`load_or_create`] 的實作由後續任務完成。

use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// 憑證與私鑰（PEM）。
#[derive(Debug, Clone)]
pub struct Identity {
    pub cert_pem: String,
    pub key_pem: String,
}

/// 憑證存放的預設資料夾。（暫定路徑，由後續任務完成。）
pub fn default_dir() -> PathBuf {
    PathBuf::from("tls")
}

/// 讀取 `dir` 內既有憑證，不存在、未涵蓋 `ips` 或快到期則重新產生。（由後續任務完成。）
pub fn load_or_create(dir: &Path, ips: &[IpAddr]) -> std::io::Result<Identity> {
    let _ = (dir, ips);
    Err(std::io::Error::other("尚未實作"))
}
