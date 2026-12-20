//! 陀螺儀探測工具：開一個自簽憑證的 HTTPS 頁面，讓手機確認拿得到陀螺儀資料。
//!
//! 用法：`cargo run --example gyro_probe`；`--once-selftest` 只做本機自我檢查後結束。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::routing::get;

const PAGE: &str = include_str!("../src/gyro-test.html");
const FIRST_PORT: u16 = 8766;

async fn index(ConnectInfo(peer): ConnectInfo<SocketAddr>) -> impl axum::response::IntoResponse {
    println!("收到請求：{}", peer.ip());
    (
        [
            (CONTENT_TYPE, "text/html; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
        ],
        PAGE,
    )
}

fn bind_free() -> std::io::Result<std::net::TcpListener> {
    let mut last = None;
    for port in FIRST_PORT..FIRST_PORT + 20 {
        match std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Ok(l) => {
                l.set_nonblocking(true)?;
                return Ok(l);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("找不到可用的埠")))
}

fn terminal_qr(text: &str) -> String {
    use qrcode::render::unicode::Dense1x2;
    qrcode::QrCode::new(text.as_bytes())
        .map(|c| {
            c.render::<Dense1x2>()
                .dark_color(Dense1x2::Light)
                .light_color(Dense1x2::Dark)
                .build()
        })
        .unwrap_or_default()
}

struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn selftest(port: u16) -> Result<(), String> {
    dotcue::tls::ensure_crypto_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .disable_verification(true)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(tls).build().into();
    let mut resp = agent
        .get(format!("https://127.0.0.1:{port}/"))
        .call()
        .map_err(|e| format!("請求失敗：{e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("狀態碼不是 200：{status}"));
    }
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("讀取回應失敗：{e}"))?;
    if !body.contains("開始測試") {
        return Err("回應內容缺少「開始測試」".into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let selftest_mode = std::env::args().any(|a| a == "--once-selftest");

    let ips: Vec<IpAddr> = dotcue::net::lan_ips().into_iter().map(IpAddr::V4).collect();
    let (dir, _guard) = if selftest_mode {
        let d = std::env::temp_dir().join(format!("dotcue-gyro-selftest-{}", std::process::id()));
        (d.clone(), Some(TempDir(d)))
    } else {
        (dotcue::tls::default_dir(), None)
    };
    let identity = match dotcue::tls::load_or_create(&dir, &ips) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("無法取得憑證：{e}");
            return ExitCode::FAILURE;
        }
    };
    let config = match dotcue::tls::rustls_config(&identity).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("無法載入憑證：{e}");
            return ExitCode::FAILURE;
        }
    };
    let listener = match bind_free() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("無法開啟 HTTPS 埠：{e}");
            return ExitCode::FAILURE;
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            eprintln!("無法取得埠：{e}");
            return ExitCode::FAILURE;
        }
    };
    let server = match axum_server::from_tcp_rustls(listener, config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("無法啟動 HTTPS 伺服器：{e}");
            return ExitCode::FAILURE;
        }
    };
    let app = Router::new().route("/", get(index));
    let task = tokio::spawn(async move {
        server
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
    });

    if selftest_mode {
        let result = tokio::task::spawn_blocking(move || selftest(port))
            .await
            .unwrap_or_else(|e| Err(format!("自我檢查中斷：{e}")));
        task.abort();
        return match result {
            Ok(()) => {
                println!("SELFTEST 通過");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("SELFTEST 失敗：{e}");
                ExitCode::FAILURE
            }
        };
    }

    let urls: Vec<String> = if ips.is_empty() {
        println!("找不到區域網路 IP，手機可能連不到；以下只有本機網址。");
        vec![format!("https://localhost:{port}/")]
    } else {
        ips.iter()
            .map(|ip| format!("https://{ip}:{port}/"))
            .collect()
    };
    println!("DotCue 陀螺儀測試已啟動，請用手機開啟：");
    for url in &urls {
        println!("  {url}");
    }
    println!();
    println!("{}", terminal_qr(&urls[0]));
    println!("手機與電腦需連同一個 Wi‑Fi。");
    println!(
        "手機會出現憑證警告，請選擇「進階 → 繼續前往」（iPhone：「顯示詳細資訊 → 參訪此網站」）。"
    );
    println!("Windows 防火牆若跳出詢問請按允許。按 Ctrl+C 結束。");

    match task.await {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("伺服器結束：{e}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("伺服器中斷：{e}");
            ExitCode::FAILURE
        }
    }
}
