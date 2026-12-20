//! 找出手機連得到的區域網路 IP，以及要提供給瀏覽器的簡報檔。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

/// 這台電腦的區域網路 IPv4 位址，「手機最可能連得到的」排最前面。
///
/// 排序規則：
/// 1. 預設路由的來源位址（真正連著路由器的那張網卡）。
/// 2. 一般介面的私人位址（192.168.x.x、10.x.x.x 等）。
/// 3. 一般介面的非私人位址。
/// 4. 疑似虛擬介面（WSL、Hyper-V、Docker、VPN 等）的位址。
///
/// 原因：WSL 之類的虛擬網卡也是私人位址，但手機連不到；若單看「是不是私人位址」，
/// QR Code 可能指向它。虛擬介面的位址仍保留在清單最後，因為名稱判斷可能誤判，
/// 憑證的 SAN 與 `/api/info` 也需要完整清單。loopback、link-local 與重複的位址會去掉。
///
/// 不再另外呼叫 `local_ip_address::local_ip()`：它的結果就是預設路由的來源位址，
/// 與第 1 項重複。
pub fn lan_ips() -> Vec<Ipv4Addr> {
    let ifaces: Vec<(String, Ipv4Addr)> = local_ip_address::list_afinet_netifas()
        .map(|list| {
            list.into_iter()
                .filter_map(|(name, ip)| match ip {
                    IpAddr::V4(v4) => Some((name, v4)),
                    IpAddr::V6(_) => None,
                })
                .collect()
        })
        .unwrap_or_default();
    order_lan_ips(default_route_ip(), &ifaces)
}

/// 系統依路由表選出的對外來源位址。UDP `connect` 只設定目的地，不會送出任何封包；
/// 沒有預設路由（離線）時回傳 `None`。
fn default_route_ip() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // 192.0.2.1 是文件用的 TEST-NET-1 位址，只用來讓系統挑選來源位址。
    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

fn usable_ip(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified()
}

/// 介面名稱是否像虛擬網卡（不分大小寫）。
fn is_virtual_iface(name: &str) -> bool {
    let n = name.to_lowercase();
    const CONTAINS: &[&str] = &[
        "vethernet",
        "wsl",
        "hyper-v",
        "virtualbox",
        "vmware",
        "vmnet",
        "docker",
        "virbr",
        "loopback",
        "tailscale",
        "zerotier",
        "bluetooth",
    ];
    const PREFIXES: &[&str] = &["br-", "veth", "utun", "tun", "tap"];
    CONTAINS.iter().any(|s| n.contains(s)) || PREFIXES.iter().any(|s| n.starts_with(s))
}

/// 排序邏輯（純函式，方便測試）：`default_route` 是預設路由的來源位址，
/// `ifaces` 是「介面名稱, IPv4」清單。
fn order_lan_ips(default_route: Option<Ipv4Addr>, ifaces: &[(String, Ipv4Addr)]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    let mut push = |ip: Ipv4Addr| {
        if usable_ip(ip) && !out.contains(&ip) {
            out.push(ip);
        }
    };
    if let Some(ip) = default_route {
        push(ip);
    }
    let normal = || ifaces.iter().filter(|(n, _)| !is_virtual_iface(n));
    for (_, ip) in normal().filter(|(_, ip)| ip.is_private()) {
        push(*ip);
    }
    for (_, ip) in normal().filter(|(_, ip)| !ip.is_private()) {
        push(*ip);
    }
    for (_, ip) in ifaces.iter().filter(|(n, _)| is_virtual_iface(n)) {
        push(*ip);
    }
    out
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

    fn ip(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
        Ipv4Addr::new(a, b, c, d)
    }

    fn iface(name: &str, ip: Ipv4Addr) -> (String, Ipv4Addr) {
        (name.to_string(), ip)
    }

    fn wsl_and_wifi() -> Vec<(String, Ipv4Addr)> {
        vec![
            iface("vEthernet (WSL (Hyper-V firewall))", ip(172, 29, 96, 1)),
            iface("Wi-Fi 2", ip(192, 168, 0, 101)),
        ]
    }

    #[test]
    fn default_route_comes_first_and_virtual_last() {
        let r = order_lan_ips(Some(ip(192, 168, 0, 101)), &wsl_and_wifi());
        assert_eq!(r, vec![ip(192, 168, 0, 101), ip(172, 29, 96, 1)]);
    }

    #[test]
    fn virtual_iface_goes_last_without_default_route() {
        let r = order_lan_ips(None, &wsl_and_wifi());
        assert_eq!(r, vec![ip(192, 168, 0, 101), ip(172, 29, 96, 1)]);
    }

    #[test]
    fn dedup_and_drop_unusable() {
        let ifaces = vec![
            iface("lo", ip(127, 0, 0, 1)),
            iface("eth0", ip(169, 254, 1, 2)),
            iface("eth0", ip(0, 0, 0, 0)),
            iface("eth0", ip(10, 0, 0, 5)),
            iface("eth1", ip(10, 0, 0, 5)),
        ];
        let r = order_lan_ips(Some(ip(10, 0, 0, 5)), &ifaces);
        assert_eq!(r, vec![ip(10, 0, 0, 5)]);
        assert!(order_lan_ips(Some(ip(127, 0, 0, 1)), &[]).is_empty());
    }

    #[test]
    fn public_after_private_before_virtual() {
        let ifaces = vec![
            iface("docker0", ip(172, 17, 0, 1)),
            iface("eth1", ip(8, 8, 4, 4)),
            iface("eth0", ip(192, 168, 1, 9)),
        ];
        let r = order_lan_ips(None, &ifaces);
        assert_eq!(
            r,
            vec![ip(192, 168, 1, 9), ip(8, 8, 4, 4), ip(172, 17, 0, 1)]
        );
    }

    #[test]
    fn only_virtual_is_still_returned() {
        let ifaces = vec![iface("VMware Network Adapter VMnet1", ip(192, 168, 56, 1))];
        assert_eq!(order_lan_ips(None, &ifaces), vec![ip(192, 168, 56, 1)]);
    }

    #[test]
    fn virtual_name_match_is_case_insensitive() {
        for n in [
            "VETHERNET (x)",
            "Docker0",
            "TAILSCALE",
            "br-1a2b",
            "Veth9f",
            "UTUN3",
            "tun0",
            "TAP-Windows",
            "Bluetooth 網路連線",
            "VirtualBox Host-Only",
        ] {
            assert!(is_virtual_iface(n), "{n}");
        }
        for n in ["Wi-Fi 2", "Ethernet", "en0", "wlan0", "eth0"] {
            assert!(!is_virtual_iface(n), "{n}");
        }
    }

    #[test]
    fn print_lan_ips() {
        println!("lan_ips() = {:?}", lan_ips());
    }

    #[test]
    fn percent_round_trip() {
        let s = "報告 v2 (final).html";
        assert_eq!(decode_path(&encode_path_segment(s)).as_deref(), Some(s));
        assert_eq!(decode_path("%zz"), None);
    }
}
