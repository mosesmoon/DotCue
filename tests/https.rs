//! HTTPS 埠：自簽憑證、與 HTTP 共用同一個 Router、同源檢查、關閉後釋放埠。

use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use dotcue::hub::Hub;
use dotcue::net::{Library, lan_ips};
use dotcue::server::{self, Config, Running};
use serde_json::Value;

/// 行程內只設一次：把憑證資料夾指到暫存資料夾，不碰使用者真正的設定。
fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("dotcue-https-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // SAFETY: 在任何伺服器或其他執行緒讀取環境變數之前，由 Once 保證只執行一次。
        unsafe { std::env::set_var("DOTCUE_TLS_DIR", &dir) };
        dotcue::tls::ensure_crypto_provider();
    });
}

fn start(lan: bool) -> Running {
    init();
    server::start(
        Hub::new(),
        Arc::new(Library::default()),
        &Config { port: 0, lan },
    )
    .unwrap()
}

fn agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .disable_verification(true)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into()
}

fn get_json(url: &str) -> (u16, Value) {
    let mut r = agent().get(url).call().unwrap();
    let status = r.status().as_u16();
    let body = r.body_mut().read_to_string().unwrap();
    (status, serde_json::from_str(&body).unwrap())
}

fn post_with_origin(url: &str, origin: &str) -> (u16, String) {
    let mut r = agent()
        .post(url)
        .header("Origin", origin)
        .send(b"{\"t\":\"key\",\"k\":\"ArrowRight\"}".as_slice())
        .unwrap();
    (
        r.status().as_u16(),
        r.body_mut().read_to_string().unwrap_or_default(),
    )
}

#[test]
fn https_info_and_http_info_agree() {
    let s = start(true);
    let https = s.https_port.expect("應該有 HTTPS 埠");
    // 測試讓系統挑埠（port: 0），HTTPS 埠也是系統挑的，兩者只保證不同、不保證大小順序。
    assert_ne!(https, s.port);

    let (status, v) = get_json(&format!("https://127.0.0.1:{https}/api/info"));
    assert_eq!(status, 200);
    assert_eq!(v["https"], https);
    assert_eq!(v["port"], s.port);
    assert!(v["overlay"].is_boolean());

    let (status, v) = get_json(&format!("http://127.0.0.1:{}/api/info", s.port));
    assert_eq!(status, 200);
    assert_eq!(v["https"], https);
    assert!(v["overlay"].is_boolean());
    // 原有欄位仍在最前面
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    assert!(keys.contains(&&"ips".to_owned()) && keys.contains(&&"port".to_owned()));
}

#[test]
fn same_origin_https_posts_pass_and_cross_origin_are_refused() {
    let s = start(true);
    let https = s.https_port.unwrap();
    let url = format!("https://127.0.0.1:{https}/api/s/314159/cmd");
    let marker = "跨網站";

    let same = format!("https://127.0.0.1:{https}");
    let (_, body) = post_with_origin(&url, &same);
    assert!(!body.contains(marker), "同源不該被擋：{body}");

    for origin in [
        format!("http://127.0.0.1:{}", s.port), // HTTP 埠的頁面送到 HTTPS 埠
        format!("https://127.0.0.1:{}", https + 1),
        "https://evil.example".to_owned(),
        "null".to_owned(),
    ] {
        let (status, body) = post_with_origin(&url, &origin);
        assert_eq!(status, 403, "{origin}");
        assert!(body.contains(marker), "{origin}：{body}");
    }

    // 反過來：HTTPS 頁面送到 HTTP 埠
    let http_url = format!("http://127.0.0.1:{}/api/s/314159/cmd", s.port);
    let (status, body) = post_with_origin(&http_url, &format!("https://127.0.0.1:{https}"));
    assert_eq!(status, 403);
    assert!(body.contains(marker));
    let (_, body) = post_with_origin(&http_url, &format!("http://127.0.0.1:{}", s.port));
    assert!(!body.contains(marker));
}

#[test]
fn local_only_has_no_https() {
    let s = start(false);
    assert_eq!(s.https_port, None);
    assert!(s.lan_https_urls("/remote").is_empty());
    let (status, v) = get_json(&format!("http://127.0.0.1:{}/api/info", s.port));
    assert_eq!(status, 200);
    assert!(v["https"].is_null());
}

#[test]
fn lan_https_urls_format() {
    let s = start(true);
    let https = s.https_port.unwrap();
    let urls = s.lan_https_urls("/remote");
    let expected: Vec<String> = lan_ips()
        .into_iter()
        .map(|ip| format!("https://{ip}:{https}/remote"))
        .collect();
    assert_eq!(urls, expected);
}

#[test]
fn stop_releases_the_https_port() {
    let s = start(true);
    let https = s.https_port.unwrap();
    // 先建立一條連線，確認關閉時連線中的 HTTPS 也會收掉
    assert_eq!(
        get_json(&format!("https://127.0.0.1:{https}/api/info")).0,
        200
    );
    s.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, https)) {
            Ok(_) => break,
            Err(e) => {
                assert!(Instant::now() < deadline, "HTTPS 埠 {https} 沒有釋放：{e}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}
