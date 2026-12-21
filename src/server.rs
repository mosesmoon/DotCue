//! 網頁伺服器：提供簡報檔、手機遙控頁，以及簡報和手機互相傳訊的 API。
//!
//! 路徑：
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
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{ReceiverStream, UnboundedReceiverStream};

use crate::hub::{Hub, Refusal, Role, is_code};
use crate::net::{Library, content_type, lan_ips};
use crate::qr;
use crate::tls::{self, Identity};
use crate::{overlay, pointer};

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
    https: Option<u16>,
    lan: bool,
}

/// 執行中的伺服器。丟掉（drop）或呼叫 `stop` 就停止。
pub struct Running {
    pub port: u16,
    pub lan: bool,
    /// HTTPS 埠（自簽憑證；手機讀陀螺儀需要）。只開本機或 HTTPS 起不來時為 `None`。
    pub https_port: Option<u16>,
    https_handle: Option<axum_server::Handle<SocketAddr>>,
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

    /// 手機要開的 HTTPS 網址（每個區域網路 IP 一個）；沒有 HTTPS 時為空。
    pub fn lan_https_urls(&self, path: &str) -> Vec<String> {
        let Some(port) = self.https_port else {
            return Vec::new();
        };
        if !self.lan {
            return Vec::new();
        }
        lan_ips()
            .into_iter()
            .map(|ip| format!("https://{ip}:{port}{path}"))
            .collect()
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(h) = self.https_handle.take() {
            h.shutdown();
        }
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
    let https = if config.lan {
        match runtime.block_on(prepare_https(port, config.port == 0)) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("無法開啟 HTTPS 埠（HTTP 照常運作）：{e}");
                None
            }
        }
    } else {
        None
    };
    let https_port = https.as_ref().map(|h| h.port);
    let app = App {
        hub: hub.clone(),
        library,
        port,
        https: https_port,
        lan: config.lan,
    };
    let router = router(app);
    let https_handle = https.map(|h| {
        let handle = axum_server::Handle::new();
        let server = h.server.handle(handle.clone());
        let service = router
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        runtime.spawn(async move {
            if let Err(e) = server.serve(service).await {
                eprintln!("HTTPS 伺服器錯誤：{e}");
            }
        });
        handle
    });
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
        https_port,
        https_handle,
        runtime: Some(runtime),
        hub,
    })
}

struct HttpsReady {
    port: u16,
    server: axum_server::Server<SocketAddr, axum_server::tls_rustls::RustlsAcceptor>,
}

/// 行程內快取的憑證：鍵是區網 IP 清單，只有 IP 清單改變才重新載入。
static IDENTITY: Mutex<Option<(Vec<IpAddr>, Identity)>> = Mutex::new(None);

fn cached_identity() -> std::io::Result<Identity> {
    let ips: Vec<IpAddr> = lan_ips().into_iter().map(IpAddr::V4).collect();
    let mut slot = IDENTITY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((k, id)) = slot.as_ref()
        && *k == ips
    {
        return Ok(id.clone());
    }
    let id = tls::load_or_create(&tls::default_dir(), &ips)?;
    *slot = Some((ips, id.clone()));
    Ok(id)
}

/// 在「HTTP 埠＋1」起找可用的埠（最多 20 個）並備好 TLS 設定。
/// HTTP 埠是由系統挑的（設定為 0，測試用）時，HTTPS 也交給系統挑：
/// 系統配發的埠號彼此相鄰，往後找很容易撞到別的伺服器剛拿到的埠。
async fn prepare_https(http_port: u16, any_port: bool) -> std::io::Result<HttpsReady> {
    let identity = cached_identity()?;
    let tls_config = tls::rustls_config(&identity).await?;
    if any_port {
        let l = TcpListener::bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
        l.set_nonblocking(true)?;
        let port = l.local_addr()?.port();
        let server = axum_server::from_tcp_rustls(l, tls_config)?;
        return Ok(HttpsReady { port, server });
    }
    let mut last_err = None;
    for port in http_port.saturating_add(1)..http_port.saturating_add(21) {
        // Windows 允許萬用位址與 127.0.0.1 綁同一個埠，所以綁定成功不代表沒人在用：
        // 先連一次本機，連得上就是別的伺服器（例如只開本機的）占著，跳過。
        // 不能用「先綁 127.0.0.1 試試」：那會短暫攔下別人的連線。
        if std::net::TcpStream::connect_timeout(
            &SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
            Duration::from_millis(200),
        )
        .is_ok()
        {
            last_err = Some(std::io::Error::from(std::io::ErrorKind::AddrInUse));
            continue;
        }
        match TcpListener::bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port)) {
            Ok(l) => {
                l.set_nonblocking(true)?;
                let port = l.local_addr()?.port();
                let server = axum_server::from_tcp_rustls(l, tls_config)?;
                return Ok(HttpsReady { port, server });
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("沒有可用的 HTTPS 埠號")))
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
        drain(req).await;
        return (StatusCode::FORBIDDEN, "已封鎖").into_response();
    }
    let mut res = if cross_site(&req) {
        drain(req).await;
        (StatusCode::FORBIDDEN, "不接受跨網站的請求").into_response()
    } else {
        next.run(req).await
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

/// 拒絕請求之前先把（小的）請求內容讀掉。不讀就回應並關閉連線時，
/// 對方還在送的資料會讓系統直接重設連線（Windows 上尤其常見），用戶端就收不到 403。
async fn drain(req: Request) {
    let _ = axum::body::to_bytes(req.into_body(), 64 * 1024).await;
}

/// 會改變狀態或訂閱訊息的請求（所有 POST、`GET /api/s/…/events`），
/// 帶有 `Origin` 而且和 `Host` 不同源時視為跨網站請求。沒有 `Origin` 的照常放行。
fn cross_site(req: &Request) -> bool {
    let path = req.uri().path();
    let guarded = req.method() == Method::POST
        || (req.method() == Method::GET
            && path.starts_with("/api/s/")
            && path.ends_with("/events"));
    if !guarded {
        return false;
    }
    let Some(origin) = req.headers().get(header::ORIGIN) else {
        return false;
    };
    // HTTP/2 沒有 `Host` 標頭，主機寫在 `:authority`，要從請求的 URI 讀。
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()));
    !origin
        .to_str()
        .ok()
        .zip(host)
        .is_some_and(|(origin, host)| same_origin(origin, host))
}

/// `Origin`（`scheme://主機[:埠]`）的主機與埠是否等於 `Host`。比較不分大小寫；
/// 沒寫埠時依 scheme 用 80／443（`Host` 沒寫埠時用同一個預設值）。
fn same_origin(origin: &str, host: &str) -> bool {
    let origin = origin.trim();
    let (default_port, authority) = if let Some(rest) = strip_prefix_ci(origin, "http://") {
        (80, rest)
    } else if let Some(rest) = strip_prefix_ci(origin, "https://") {
        (443, rest)
    } else {
        return false; // 含 `null`
    };
    let authority = authority.trim_end_matches('/');
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return false;
    }
    host_port(authority, default_port) == host_port(host.trim(), default_port)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn host_port(authority: &str, default_port: u16) -> (String, u16) {
    let authority = authority.to_ascii_lowercase();
    if let Some((h, p)) = authority.rsplit_once(':')
        && !p.contains(']')
        && let Ok(port) = p.parse::<u16>()
    {
        return (h.to_owned(), port);
    }
    (authority, default_port)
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
    axum::Json(json!({
        "ips": ips,
        "port": app.port,
        "https": app.https,
        "overlay": overlay::available() && pointer::html_overlay().is_some(),
    }))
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

/// 串流時每塊的大小。
const CHUNK: usize = 64 * 1024;

/// `Range` 標頭的解析結果。
enum RangeSpec {
    /// 沒有（或看不懂、多區間）：回整檔。
    Whole,
    /// 合法區間（含頭尾）。
    Part(u64, u64),
    /// 不合法或超出檔尾：416。
    Unsatisfiable,
}

fn parse_range(value: Option<&HeaderValue>, total: u64) -> RangeSpec {
    let Some(spec) = value
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes="))
    else {
        return RangeSpec::Whole;
    };
    if spec.contains(',') {
        return RangeSpec::Whole;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return RangeSpec::Whole;
    };
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| {
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse::<u64>().ok())
    };
    match (a.is_empty(), b.is_empty()) {
        (true, true) => RangeSpec::Whole,
        // bytes=-n：最後 n 個位元組
        (true, false) => match num(b) {
            None => RangeSpec::Whole,
            Some(n) => match n {
                Some(n) if n > 0 && total > 0 => {
                    RangeSpec::Part(total.saturating_sub(n), total - 1)
                }
                _ => RangeSpec::Unsatisfiable,
            },
        },
        // bytes=a-
        (false, true) => match num(a) {
            None => RangeSpec::Whole,
            Some(Some(start)) if start < total => RangeSpec::Part(start, total - 1),
            Some(_) => RangeSpec::Unsatisfiable,
        },
        // bytes=a-b
        (false, false) => match (num(a), num(b)) {
            (Some(start), Some(end)) => match (start, end) {
                (Some(start), Some(end)) if start <= end && start < total => {
                    RangeSpec::Part(start, end.min(total - 1))
                }
                _ => RangeSpec::Unsatisfiable,
            },
            _ => RangeSpec::Whole,
        },
    }
}

/// 以串流送檔（不把整個檔案讀進記憶體），支援單一區間的 `Range`。
async fn send_file(path: std::path::PathBuf, headers: &HeaderMap) -> Response {
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let total = match file.metadata().await {
        Ok(m) if m.is_file() => m.len(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let (status, start, len, content_range) = match parse_range(headers.get(header::RANGE), total) {
        RangeSpec::Whole => (StatusCode::OK, 0, total, None),
        RangeSpec::Part(a, b) => (
            StatusCode::PARTIAL_CONTENT,
            a,
            b - a + 1,
            Some(format!("bytes {a}-{b}/{total}")),
        ),
        RangeSpec::Unsatisfiable => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    tokio::spawn(async move {
        let mut left = len;
        while left > 0 {
            let want = usize::try_from(left).map_or(CHUNK, |l| l.min(CHUNK));
            let mut buf = vec![0u8; want];
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    buf.truncate(n);
                    left -= n as u64;
                    if tx.send(Ok(buf)).await.is_err() {
                        return; // 對方斷線
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
        }
    });
    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, content_type_value(&path));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if let Some(cr) = content_range
        && let Ok(v) = HeaderValue::from_str(&cr)
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    res
}

fn content_type_value(path: &std::path::Path) -> HeaderValue {
    HeaderValue::from_str(content_type(path))
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

async fn deck_file(
    State(app): State<App>,
    Path((id, rest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match app.library.resolve(&id, &rest) {
        Some(path) => send_file(path, &headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn thumb(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path((code, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_code(&code) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(n) = file
        .strip_suffix(".png")
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse::<u32>().ok())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app.hub.thumbs(&code) {
        Some(dir) => send_file(dir.join(format!("{n}.png")), &headers).await,
        None => {
            app.hub.note_miss(addr.ip());
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn post(uri: &str, host: Option<&str>, origin: &str) -> Request {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::ORIGIN, origin);
        if let Some(h) = host {
            b = b.header(header::HOST, h);
        }
        b.body(Body::empty()).unwrap()
    }

    /// HTTP/2 的請求沒有 `Host` 標頭，主機在 URI 裡；同源的不能被當成跨網站。
    #[test]
    fn http2_requests_use_the_uri_authority() {
        let uri = "https://192.168.1.20:8766/api/s/314159/cmd";
        assert!(!cross_site(&post(uri, None, "https://192.168.1.20:8766")));
        assert!(cross_site(&post(uri, None, "https://192.168.1.20:8765")));
        assert!(cross_site(&post(uri, None, "https://evil.example")));
        assert!(cross_site(&post(uri, None, "null")));
    }

    /// HTTP/1.1：有 `Host` 就以它為準；兩者都沒有時一律拒絕。
    #[test]
    fn http1_requests_use_the_host_header() {
        let path = "/api/s/314159/cmd";
        let host = Some("192.168.1.20:8765");
        assert!(!cross_site(&post(path, host, "http://192.168.1.20:8765")));
        assert!(cross_site(&post(path, host, "http://192.168.1.20:8766")));
        assert!(cross_site(&post(path, None, "http://192.168.1.20:8765")));
    }
}
