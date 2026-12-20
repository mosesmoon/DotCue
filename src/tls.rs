//! 自簽憑證：供 HTTPS 埠使用（手機陀螺儀需要安全連線）。
//!
//! - [`default_dir`]：憑證存放的資料夾（可用環境變數 `DOTCUE_TLS_DIR` 覆寫）；
//! - [`load_or_create`]：沿用資料夾內仍有效、且涵蓋所有區域網路 IP 的憑證，否則重新產生；
//! - [`rustls_config`]：把 [`Identity`] 轉成 `axum-server` 使用的 TLS 設定。
//!
//! 憑證是自簽的，手機瀏覽器第一次連線會出現警告，使用者需手動選擇繼續前往。

use std::ffi::OsString;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair,
    PKCS_ECDSA_P256_SHA256, SanType, date_time_ymd,
};
use x509_parser::extensions::GeneralName;

/// 憑證與私鑰（PEM）。
#[derive(Debug, Clone)]
pub struct Identity {
    pub cert_pem: String,
    pub key_pem: String,
}

const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
/// 距離到期不足這麼多天就重新產生。
const RENEW_BEFORE_DAYS: i64 = 30;
/// 新憑證的有效天數（Apple 要求不超過 398 天）。
const VALID_DAYS: i64 = 397;
const SECS_PER_DAY: i64 = 86_400;

/// 路徑解析所依據的作業系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    Windows,
    MacOs,
    Other,
}

impl Platform {
    fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Other
        }
    }
}

fn non_empty(v: Option<OsString>) -> Option<PathBuf> {
    v.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// 純函式：依序判斷覆寫路徑、各平台的設定資料夾，最後退回暫存資料夾。
fn resolve_dir(
    platform: Platform,
    override_dir: Option<OsString>,
    appdata: Option<OsString>,
    home: Option<OsString>,
    xdg_config: Option<OsString>,
) -> PathBuf {
    if let Some(dir) = non_empty(override_dir) {
        return dir;
    }
    let base = match platform {
        Platform::Windows => non_empty(appdata).map(|d| d.join("DotCue").join("tls")),
        Platform::MacOs => non_empty(home).map(|h| {
            h.join("Library")
                .join("Application Support")
                .join("DotCue")
                .join("tls")
        }),
        Platform::Other => non_empty(xdg_config)
            .or_else(|| non_empty(home).map(|h| h.join(".config")))
            .map(|d| d.join("dotcue").join("tls")),
    };
    base.unwrap_or_else(|| std::env::temp_dir().join("dotcue-tls"))
}

/// 憑證存放的預設資料夾。
///
/// 環境變數 `DOTCUE_TLS_DIR` 有設定（且非空）時優先使用；否則放在使用者設定資料夾下的 `DotCue/tls`。
pub fn default_dir() -> PathBuf {
    resolve_dir(
        Platform::current(),
        std::env::var_os("DOTCUE_TLS_DIR"),
        std::env::var_os("APPDATA"),
        std::env::var_os("HOME"),
        std::env::var_os("XDG_CONFIG_HOME"),
    )
}

/// 讀取 `dir` 內既有憑證；不存在、損毀、未涵蓋 `ips` 或快到期則重新產生並寫回。
///
/// 寫檔失敗時仍回傳記憶體中的憑證（錯誤印到 stderr），不讓功能失效。
pub fn load_or_create(dir: &Path, ips: &[IpAddr]) -> std::io::Result<Identity> {
    if let Some(id) = load_existing(dir, ips) {
        return Ok(id);
    }
    let id = generate(ips)?;
    if let Err(e) = save(dir, &id) {
        eprintln!("無法儲存憑證到 {}：{e}", dir.display());
    }
    Ok(id)
}

fn io_err(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

fn now_secs() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// 自 1970-01-01 起算的天數 → (年, 月, 日)（公曆）。
fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u8, d as u8)
}

fn ymd_after_days(offset_days: i64) -> (i32, u8, u8) {
    civil_from_days(now_secs().div_euclid(SECS_PER_DAY) + offset_days)
}

fn generate(ips: &[IpAddr]) -> std::io::Result<Identity> {
    let mut sans = vec![
        SanType::DnsName("localhost".try_into().map_err(io_err)?),
        SanType::IpAddress(IpAddr::from([127, 0, 0, 1])),
    ];
    for ip in ips {
        let san = SanType::IpAddress(*ip);
        if !sans.contains(&san) {
            sans.push(san);
        }
    }
    let mut params = CertificateParams::default();
    params.subject_alt_names = sans;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "DotCue");
    params.distinguished_name = name;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // 往前 1 天，容忍手機與電腦的時鐘誤差。
    let (y, m, d) = ymd_after_days(-1);
    params.not_before = date_time_ymd(y, m, d);
    let (y, m, d) = ymd_after_days(VALID_DAYS);
    params.not_after = date_time_ymd(y, m, d);

    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(io_err)?;
    let cert = params.self_signed(&key).map_err(io_err)?;
    Ok(Identity {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    })
}

fn ip_bytes(ip: &IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

/// 憑證可解析、與私鑰成對、涵蓋全部 `ips`，且距離到期超過 30 天才算可用。
fn is_usable(id: &Identity, ips: &[IpAddr]) -> Option<()> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(id.cert_pem.as_bytes()).ok()?;
    let cert = pem.parse_x509().ok()?;
    let key = KeyPair::from_pem(&id.key_pem).ok()?;
    use rcgen::PublicKeyData;
    if key.subject_public_key_info().as_slice() != cert.public_key().raw {
        // 私鑰與憑證不成對（例如兩個行程交錯寫檔）。
        return None;
    }
    let not_after = cert.validity().not_after.timestamp();
    if not_after - now_secs() <= RENEW_BEFORE_DAYS * SECS_PER_DAY {
        return None;
    }
    let san = cert.subject_alternative_name().ok()??;
    let have: Vec<&[u8]> = san
        .value
        .general_names
        .iter()
        .filter_map(|g| match g {
            GeneralName::IPAddress(b) => Some(*b),
            _ => None,
        })
        .collect();
    ips.iter()
        .all(|ip| have.contains(&ip_bytes(ip).as_slice()))
        .then_some(())
}

fn load_existing(dir: &Path, ips: &[IpAddr]) -> Option<Identity> {
    let id = Identity {
        cert_pem: std::fs::read_to_string(dir.join(CERT_FILE)).ok()?,
        key_pem: std::fs::read_to_string(dir.join(KEY_FILE)).ok()?,
    };
    is_usable(&id, ips).map(|()| id)
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 原子寫檔：先寫到同資料夾的暫存檔，再 rename 蓋過目標。
fn write_atomic(dir: &Path, name: &str, content: &str, private: bool) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut f = opts.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(name))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn save(dir: &Path, id: &Identity) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_atomic(dir, KEY_FILE, &id.key_pem, true)?;
    write_atomic(dir, CERT_FILE, &id.cert_pem, false)
}

/// 確保 rustls 有行程預設的 `CryptoProvider`（ring）。可重複呼叫。
#[allow(deprecated)] // 0.23.48 起標為棄用（缺後量子演算法），但本專案只用 ring 後端。
pub fn ensure_crypto_provider() {
    // 已安裝時會回傳 Err，忽略即可。
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 把 [`Identity`] 轉成 `axum-server` 的 TLS 設定。
pub async fn rustls_config(
    id: &Identity,
) -> std::io::Result<axum_server::tls_rustls::RustlsConfig> {
    ensure_crypto_provider();
    axum_server::tls_rustls::RustlsConfig::from_pem(
        id.cert_pem.clone().into_bytes(),
        id.key_pem.clone().into_bytes(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "dotcue-tls-test-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn sans_of(id: &Identity) -> Vec<Vec<u8>> {
        let (_, pem) = x509_parser::pem::parse_x509_pem(id.cert_pem.as_bytes()).unwrap();
        let cert = pem.parse_x509().unwrap();
        let san = cert.subject_alternative_name().unwrap().unwrap();
        san.value
            .general_names
            .iter()
            .filter_map(|g| match g {
                GeneralName::IPAddress(b) => Some(b.to_vec()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn first_call_creates_files() {
        let t = TempDir::new("create");
        let id = load_or_create(&t.0, &[ip("192.168.1.5")]).unwrap();
        assert!(t.0.join(CERT_FILE).is_file());
        assert!(t.0.join(KEY_FILE).is_file());
        assert!(id.cert_pem.contains("CERTIFICATE"));
        let sans = sans_of(&id);
        assert!(sans.contains(&vec![127, 0, 0, 1]));
        assert!(sans.contains(&vec![192, 168, 1, 5]));
    }

    #[test]
    fn second_call_reuses() {
        let t = TempDir::new("reuse");
        let ips = [ip("192.168.1.5")];
        let a = load_or_create(&t.0, &ips).unwrap();
        let b = load_or_create(&t.0, &ips).unwrap();
        assert_eq!(a.cert_pem, b.cert_pem);
        assert_eq!(a.key_pem, b.key_pem);
    }

    #[test]
    fn new_ip_regenerates() {
        let t = TempDir::new("newip");
        let a = load_or_create(&t.0, &[ip("192.168.1.5")]).unwrap();
        let b = load_or_create(&t.0, &[ip("192.168.1.5"), ip("10.0.0.7")]).unwrap();
        assert_ne!(a.cert_pem, b.cert_pem);
        assert!(sans_of(&b).contains(&vec![10, 0, 0, 7]));
        // 之後再呼叫就沿用新的。
        let c = load_or_create(&t.0, &[ip("10.0.0.7")]).unwrap();
        assert_eq!(b.cert_pem, c.cert_pem);
    }

    #[test]
    fn corrupt_files_regenerate() {
        let t = TempDir::new("corrupt");
        let ips = [ip("192.168.1.5")];
        let a = load_or_create(&t.0, &ips).unwrap();
        std::fs::write(t.0.join(CERT_FILE), "garbage").unwrap();
        let b = load_or_create(&t.0, &ips).unwrap();
        assert_ne!(a.cert_pem, b.cert_pem);
        std::fs::write(t.0.join(KEY_FILE), "garbage").unwrap();
        let c = load_or_create(&t.0, &ips).unwrap();
        assert_ne!(b.key_pem, c.key_pem);
        assert!(is_usable(&c, &ips).is_some());
    }

    #[test]
    fn mismatched_key_regenerates() {
        let t = TempDir::new("mismatch");
        let ips = [ip("192.168.1.5")];
        let a = load_or_create(&t.0, &ips).unwrap();
        let other = generate(&ips).unwrap();
        std::fs::write(t.0.join(KEY_FILE), &other.key_pem).unwrap();
        let b = load_or_create(&t.0, &ips).unwrap();
        assert_ne!(a.cert_pem, b.cert_pem);
    }

    #[test]
    fn validity_window_is_reasonable() {
        let id = generate(&[]).unwrap();
        let (_, pem) = x509_parser::pem::parse_x509_pem(id.cert_pem.as_bytes()).unwrap();
        let cert = pem.parse_x509().unwrap();
        let v = cert.validity();
        let now = now_secs();
        assert!(v.not_before.timestamp() <= now);
        let days = (v.not_after.timestamp() - now) / SECS_PER_DAY;
        assert!((390..=397).contains(&days), "days = {days}");
    }

    #[tokio::test]
    async fn identity_loads_as_rustls_config() {
        let id = generate(&[ip("192.168.1.5")]).unwrap();
        rustls_config(&id).await.unwrap();
    }

    #[test]
    fn resolve_dir_rules() {
        let s = |v: &str| Some(OsString::from(v));
        let p = |v: &str| PathBuf::from(v);
        // 覆寫優先；空字串視為沒設定。
        assert_eq!(
            resolve_dir(Platform::Windows, s("X"), s("A"), None, None),
            p("X")
        );
        assert_eq!(
            resolve_dir(Platform::Windows, s(""), s("A"), None, None),
            p("A").join("DotCue").join("tls")
        );
        assert_eq!(
            resolve_dir(Platform::MacOs, None, None, s("H"), None),
            p("H")
                .join("Library")
                .join("Application Support")
                .join("DotCue")
                .join("tls")
        );
        assert_eq!(
            resolve_dir(Platform::Other, None, None, s("H"), s("C")),
            p("C").join("dotcue").join("tls")
        );
        assert_eq!(
            resolve_dir(Platform::Other, None, None, s("H"), None),
            p("H").join(".config").join("dotcue").join("tls")
        );
        assert_eq!(
            resolve_dir(Platform::Other, None, None, None, None),
            std::env::temp_dir().join("dotcue-tls")
        );
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }
}
