//! 網頁伺服器：提供簡報檔、手機遙控頁，以及簡報和手機互相傳訊的 API。
//!
//! 和模板內建的 present.py 相容的路徑：
//! - `GET  /api/info`                     本機 IP 和埠號（簡報用來產生 QR Code）
//! - `GET  /api/qr.svg?text=…`            QR Code
//! - `GET  /remote`                       手機遙控頁
//! - `GET  /api/s/<碼>/events?role=…`     Server-Sent Events，推送訊息
//! - `POST /api/s/<碼>/state`             簡報回報狀態
//! - `POST /api/s/<碼>/cmd`               手機送出指令
//!
//! DotCue 新增的：
//! - `GET  /d/<id>/<檔名>`                加入清單的簡報（只有這些檔案讀得到）
//! - `GET  /ppt/<碼>/<頁>.png`            PowerPoint 投影片縮圖
//!
//! 手機被踢掉或封鎖時，會先在 SSE 收到 `{"t":"kicked"}`（封鎖的多帶 `"blocked":true`），串流才結束。
//! 送指令必須先以手機身分連著那個配對碼（本機除外），否則 403。
//! Session 太多時，簡報端建立新配對碼會得到 429。

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::hub::{Hub, Refusal, Role, is_code};
use crate::net::{Library, content_type, lan_ips};
use crate::qr;

pub const DEFAULT_PORT: u16 = 8765;
const REMOTE_HTML: &str = include_str!("remote.html");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub port: u16,
    /// 開放給同一個區域網路的手機。關閉時只有這台電腦連得到（手機遙控就不能用了）。
    pub lan: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: DEFAULT_PORT,
            lan: true,
        }
    }
}

#[derive(Clone)]
struct App {
    hub: Arc<Hub>,
    library: Arc<Library>,
    port: u16,
    lan: bool,
}

/// 執行中的伺服器。丟掉（drop）或呼叫 `stop` 就停止。
pub struct Running {
    pub port: u16,
    pub lan: bool,
    runtime: Option<tokio::runtime::Runtime>,
    hub: Arc<Hub>,
}

impl Running {
    /// 瀏覽器在這台電腦上要開的網址。
    pub fn local_url(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    /// 手機要開的網址（每個區域網路 IP 一個）。
    pub fn lan_urls(&self, path: &str) -> Vec<String> {
        if !self.lan {
            return Vec::new();
        }
        lan_ips()
            .into_iter()
            .map(|ip| format!("http://{ip}:{}{path}", self.port))
            .collect()
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(rt) = self.runtime.take() {
            self.hub.clear();
            rt.shutdown_background();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 啟動伺服器。埠號被占用時往後找（最多 20 個）。
pub fn start(hub: Arc<Hub>, library: Arc<Library>, config: &Config) -> std::io::Result<Running> {
    let host: IpAddr = if config.lan {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv4Addr::LOCALHOST.into()
    };
    let mut last_err = None;
    let mut listener = None;
    for port in config.port..config.port.saturating_add(20) {
        match TcpListener::bind(SocketAddr::new(host, port)) {
            Ok(l) => {
                listener = Some(l);
                break;
            }
            Err(e) => last_err = Some(e),
        }
        if config.port == 0 {
            break;
        }
    }
    let listener = listener
        .ok_or_else(|| last_err.unwrap_or_else(|| std::io::Error::other("沒有可用的埠號")))?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("dotcue-server")
        .enable_all()
        .build()?;
    let app = App {
        hub: hub.clone(),
        library,
        port,
        lan: config.lan,
    };
    let router = router(app);
    let listener = {
        let _guard = runtime.enter();
        tokio::net::TcpListener::from_std(listener)?
    };
    runtime.spawn(async move {
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        if let Err(e) = axum::serve(listener, service).await {
            eprintln!("伺服器錯誤：{e}");
        }
    });
    Ok(Running {
        port,
        lan: config.lan,
        runtime: Some(runtime),
        hub,
    })
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/remote", get(remote_page))
        .route("/remote.html", get(remote_page))
        .route("/api/info", get(info))
        .route("/api/qr.svg", get(qr_svg))
        .route("/api/s/{code}/events", get(events))
        .route("/api/s/{code}/state", post(state))
        .route("/api/s/{code}/cmd", post(cmd))
        .route("/d/{id}/{*rest}", get(deck_file))
        .route("/ppt/{code}/{file}", get(thumb))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// 被封鎖的 IP 什麼都拿不到；所有回應都不快取。
async fn guard(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if app.hub.is_blocked(addr.ip()) {
        return (StatusCode::FORBIDDEN, "已封鎖").into_response();
    }
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn index(State(app): State<App>) -> Html<String> {
    let items: String = app
        .library
        .list()
        .into_iter()
        .map(|(url, s)| format!(r#"<li><a href="{url}">{}</a></li>"#, escape(&s.file_name())))
        .collect();
    let items = if items.is_empty() {
        "<li>還沒有加入簡報。請在 DotCue 視窗裡加入。</li>".to_owned()
    } else {
        items
    };
    Html(format!(
        r#"<!doctype html><html lang="zh-Hant"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>DotCue</title><style>body{{max-width:720px;margin:48px auto;padding:0 24px;font:16px/1.7 system-ui,"PingFang TC","Microsoft JhengHei",sans-serif;color:#1b1b1f}}a{{color:#0a5bd3}}li{{margin:6px 0}}</style>
<h1>DotCue</h1><p>打開簡報後按 <kbd>M</kbd>，用手機掃描 QR Code 就能遙控；手機遙控頁在 <a href="/remote">/remote</a>。</p><ul>{items}</ul></html>"#
    ))
}

async fn remote_page() -> Html<&'static str> {
    Html(REMOTE_HTML)
}

async fn info(State(app): State<App>) -> axum::Json<Value> {
    let ips: Vec<String> = if app.lan {
        lan_ips().iter().map(ToString::to_string).collect()
    } else {
        Vec::new()
    };
    axum::Json(json!({"ips": ips, "port": app.port}))
}

#[derive(Deserialize)]
struct QrQuery {
    #[serde(default)]
    text: String,
}

async fn qr_svg(Query(q): Query<QrQuery>) -> Response {
    let text: String = q.text.chars().take(200).collect();
    match qr::svg(&text) {
        Some(svg) => ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[derive(Deserialize)]
struct RoleQuery {
    #[serde(default)]
    role: Option<String>,
}

/// 連線中斷（stream 被丟掉）時把自己從配對中樞移除。
struct Leave {
    hub: Arc<Hub>,
    code: String,
    id: u64,
}

impl Drop for Leave {
    fn drop(&mut self) {
        self.hub.unsubscribe(&self.code, self.id);
    }
}

async fn events(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(code): Path<String>,
    Query(q): Query<RoleQuery>,
) -> Response {
    if !is_code(&code) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(role) = Role::parse(q.role.as_deref().unwrap_or("remote")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (id, rx) = match app.hub.subscribe(&code, role, addr.ip()) {
        Ok(ok) => ok,
        Err(Refusal::Blocked | Refusal::NotJoined) => {
            return StatusCode::FORBIDDEN.into_response();
        }
        Err(Refusal::UnknownCode) => return StatusCode::NOT_FOUND.into_response(),
        Err(Refusal::TooMany) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    };
    let leave = Leave {
        hub: app.hub.clone(),
        code,
        id,
    };
    let retry = tokio_stream::once(Ok::<Event, Infallible>(
        Event::default()
            .retry(Duration::from_millis(1500))
            .comment(""),
    ));
    let messages = UnboundedReceiverStream::new(rx).map(move |msg| {
        let _keep = &leave;
        Ok::<Event, Infallible>(Event::default().data(msg.to_string()))
    });
    Sse::new(retry.chain(messages))
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(5))
                .text("ping"),
        )
        .into_response()
}

fn parse_object(body: &[u8]) -> Option<Map<String, Value>> {
    if body.is_empty() {
        return Some(Map::new());
    }
    match serde_json::from_slice(body).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

async fn state(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(code): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if !is_code(&code) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(data) = parse_object(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // 只有簡報端可以回報狀態：手機不該能改別人手機上看到的講稿。
    if app.hub.post_state_from(&code, data, addr.ip()) {
        axum::Json(json!({"ok": true})).into_response()
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn cmd(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(code): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if !is_code(&code) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(data) = parse_object(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match app.hub.post_cmd(&code, Value::Object(data), addr.ip()) {
        Ok(decks) => axum::Json(json!({"ok": true, "decks": decks})).into_response(),
        Err(Refusal::Blocked | Refusal::NotJoined) => StatusCode::FORBIDDEN.into_response(),
        Err(Refusal::UnknownCode) => StatusCode::NOT_FOUND.into_response(),
        Err(Refusal::TooMany) => StatusCode::TOO_MANY_REQUESTS.into_response(),
    }
}

async fn send_file(path: std::path::PathBuf) -> Response {
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, content_type(&path))],
            Body::from(bytes),
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn deck_file(State(app): State<App>, Path((id, rest)): Path<(String, String)>) -> Response {
    match app.library.resolve(&id, &rest) {
        Some(path) => send_file(path).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn thumb(State(app): State<App>, Path((code, file)): Path<(String, String)>) -> Response {
    let Some(n) = file
        .strip_suffix(".png")
        .and_then(|n| n.parse::<u32>().ok())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app.hub.thumbs(&code) {
        Some(dir) => send_file(dir.join(format!("{n}.png"))).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
