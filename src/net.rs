//! 找出手機連得到的區域網路 IP，以及要提供給瀏覽器的簡報檔。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

/// 這台電腦的區域網路 IPv4 位址，私人網段（家裡、公司的 Wi‑Fi）排前面。
pub fn lan_ips() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    if let Ok(IpAddr::V4(ip)) = local_ip_address::local_ip() {
        ips.push(ip);
    }
    if let Ok(list) = local_ip_address::list_afinet_netifas() {
        ips.extend(list.into_iter().filter_map(|(_, ip)| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        }));
    }
    let mut seen = Vec::new();
    for ip in ips {
        if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() && !seen.contains(&ip) {
            seen.push(ip);
        }
    }
    seen.sort_by_key(|ip| !ip.is_private());
    seen
}

/// 一份由 DotCue 提供的 HTML 簡報。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub path: PathBuf,
    /// 也提供同資料夾裡的其他檔案（簡報引用旁邊的圖片、影片時才需要）。
    pub folder: bool,
}

impl Served {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// 允許瀏覽器讀取的檔案清單。只有加進來的簡報（和選擇開放的資料夾）讀得到，
/// 不像原本的 present.py 會把整個資料夾開放給同一個網路的所有人。
#[derive(Default)]
pub struct Library {
    decks: Mutex<HashMap<String, Served>>,
}

/// 同一個檔案每次都得到同一個網址，重新啟動後手機和瀏覽器分頁還能用。
pub fn deck_id(path: &Path) -> String {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    format!("{:010x}", h.finish() & 0xff_ffff_ffff)
}

/// 網址裡的檔名要做百分比編碼（中文檔名）。
pub fn encode_path_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode_path(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl Library {
    /// 加入一份簡報，回傳它的網址路徑（`/d/<id>/<檔名>`）。
    pub fn add(&self, served: Served) -> String {
        let id = deck_id(&served.path);
        let url = format!("/d/{id}/{}", encode_path_segment(&served.file_name()));
        self.decks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, served);
        url
    }

    pub fn remove(&self, path: &Path) {
        self.decks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, s| s.path != path);
    }

    pub fn list(&self) -> Vec<(String, Served)> {
        let mut list: Vec<_> = self
            .decks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, s)| {
                (
                    format!("/d/{id}/{}", encode_path_segment(&s.file_name())),
                    s.clone(),
                )
            })
            .collect();
        list.sort_by(|a, b| a.1.path.cmp(&b.1.path));
        list
    }

    /// `/d/<id>/<rest>` 對應到磁碟上的哪個檔案；不允許的一律回傳 `None`。
    pub fn resolve(&self, id: &str, rest: &str) -> Option<PathBuf> {
        let served = self
            .decks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)?
            .clone();
        let rest = decode_path(rest)?;
        if rest == served.file_name() {
            return Some(served.path);
        }
        if !served.folder {
            return None;
        }
        let relative = Path::new(&rest);
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        let dir = served.path.parent()?.canonicalize().ok()?;
        let target = dir.join(relative).canonicalize().ok()?;
        (target.starts_with(&dir) && target.is_file()).then_some(target)
    }
}

pub fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_serves_only_added_files() {
        let dir = std::env::temp_dir().join(format!("dotcue-lib-{}", crate::hub::random_u64()));
        std::fs::create_dir_all(dir.join("img")).unwrap();
        let deck = dir.join("簡報 1.html");
        std::fs::write(&deck, "<title>x</title>").unwrap();
        std::fs::write(dir.join("img/a.png"), "png").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();

        let lib = Library::default();
        let url = lib.add(Served {
            path: deck.clone(),
            folder: false,
        });
        let mut parts = url.trim_start_matches("/d/").splitn(2, '/');
        let (id, name) = (parts.next().unwrap(), parts.next().unwrap());
        assert_eq!(name, "%E7%B0%A1%E5%A0%B1%201.html");
        assert_eq!(lib.resolve(id, name), Some(deck.clone()));
        assert_eq!(lib.resolve(id, "secret.txt"), None);
        assert_eq!(lib.resolve(id, "img/a.png"), None);
        assert_eq!(lib.resolve("0000000000", name), None);

        lib.add(Served {
            path: deck.clone(),
            folder: true,
        });
        assert!(lib.resolve(id, "img/a.png").is_some());
        assert_eq!(lib.resolve(id, "../secret.txt"), None);
        assert_eq!(lib.resolve(id, "%2E%2E/secret.txt"), None);
        assert_eq!(lib.resolve(id, "img/../../etc/passwd"), None);

        lib.remove(&deck);
        assert_eq!(lib.resolve(id, name), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn percent_round_trip() {
        let s = "報告 v2 (final).html";
        assert_eq!(decode_path(&encode_path_segment(s)).as_deref(), Some(s));
        assert_eq!(decode_path("%zz"), None);
    }
}
