//! 啟動真的伺服器，用 HTTP 走一遍：簡報連線、手機配對、送指令、讀檔權限、封鎖。

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use dotcue::hub::{FAILURE_LIMIT, Hub};
use dotcue::net::{Library, Served, lan_ips};
use dotcue::server::{self, Config, Running};
use serde_json::{Value, json};

struct Fixture {
    hub: Arc<Hub>,
    library: Arc<Library>,
    running: Running,
    dir: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn fixture() -> Fixture {
    fixture_with(Hub::new())
}

/// 測試一律把自簽憑證放到暫存資料夾，不碰使用者真正的設定資料夾。
fn isolate_tls_dir() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("dotcue-it-tls-{}", std::process::id()));
        // SAFETY: 在啟動任何伺服器之前，由 Once 保證只執行一次。
        unsafe { std::env::set_var("DOTCUE_TLS_DIR", &dir) };
    });
}

fn fixture_with(hub: Arc<Hub>) -> Fixture {
    isolate_tls_dir();
    let library = Arc::new(Library::default());
    let running =
        server::start(hub.clone(), library.clone(), &Config { port: 0, lan: true }).unwrap();
    let dir = std::env::temp_dir().join(format!("dotcue-it-{}", dotcue::hub::random_u64()));
    std::fs::create_dir_all(&dir).unwrap();
    Fixture {
        hub,
        library,
        running,
        dir,
    }
}

impl Fixture {
    fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.running.port)
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into()
}

fn get(url: &str) -> (u16, String) {
    let mut r = agent().get(url).call().unwrap();
    (
        r.status().as_u16(),
        r.body_mut().read_to_string().unwrap_or_default(),
    )
}

fn post(url: &str, body: &Value) -> (u16, String) {
    let mut r = agent()
        .post(url)
        .header("Content-Type", "application/json")
        .send(body.to_string().as_bytes())
        .unwrap();
    (
        r.status().as_u16(),
        r.body_mut().read_to_string().unwrap_or_default(),
    )
}

/// 讀 Server-Sent Events 的 data 行。
struct Events(BufReader<TcpStream>);

impl Events {
    fn open(host: &str, port: u16, path: &str) -> (u16, Events) {
        let mut s = TcpStream::connect((host, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: text/event-stream\r\n\r\n"
        )
        .unwrap();
        let mut r = BufReader::new(s);
        let mut status = String::new();
        r.read_line(&mut status).unwrap();
        let code = status
            .split_whitespace()
            .nth(1)
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        (code, Events(r))
    }

    fn next(&mut self) -> Value {
        loop {
            let mut line = String::new();
            if self.0.read_line(&mut line).unwrap() == 0 {
                panic!("stream closed");
            }
            if let Some(data) = line.trim_end().strip_prefix("data: ") {
                return serde_json::from_str(data).unwrap();
            }
        }
    }

    /// 串流是否已經結束（HTTP 分塊編碼的結尾 `0`，或連線關閉）。中間的訊息會被略過。
    fn ended(&mut self) -> bool {
        loop {
            let mut line = String::new();
            match self.0.read_line(&mut line) {
                Ok(0) => return true,
                Ok(_) if line.trim_end() == "0" => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }
}

/// 管理介面看到的第一支手機的連線代號。
fn first_remote_id(hub: &Hub) -> u64 {
    hub.snapshot()
        .iter()
        .flat_map(|s| s.remotes().map(|c| c.id))
        .next()
        .expect("a phone is connected")
}

#[test]
fn info_qr_and_remote_page() {
    let f = fixture();
    let (status, body) = get(&f.url("127.0.0.1", "/api/info"));
    assert_eq!(status, 200);
    let info: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(info["port"], f.running.port);
    assert!(info["ips"].is_array());

    let (status, svg) = get(&f.url(
        "127.0.0.1",
        "/api/qr.svg?text=http%3A%2F%2F10.0.0.2%3A8765%2Fremote%23123456",
    ));
    assert_eq!(status, 200);
    assert!(svg.contains("<svg"));

    let (status, page) = get(&f.url("127.0.0.1", "/remote"));
    assert_eq!(status, 200);
    assert!(page.contains("DotCue 遙控器"));
}

#[test]
fn only_added_decks_are_readable() {
    let f = fixture();
    let deck = f.dir.join("季報.html");
    std::fs::write(&deck, "<title>季報</title>").unwrap();
    std::fs::write(f.dir.join("private.txt"), "secret").unwrap();
    let url = f.library.add(Served {
        path: deck,
        folder: false,
    });
    let (status, body) = get(&f.url("127.0.0.1", &url));
    assert_eq!((status, body.as_str()), (200, "<title>季報</title>"));
    let id = url.split('/').nth(2).unwrap();
    assert_eq!(
        get(&f.url("127.0.0.1", &format!("/d/{id}/private.txt"))).0,
        404
    );
    assert_eq!(
        get(&f.url("127.0.0.1", &format!("/d/{id}/..%2Fprivate.txt"))).0,
        404
    );
    assert_eq!(get(&f.url("127.0.0.1", "/private.txt")).0, 404);
    let (_, index) = get(&f.url("127.0.0.1", "/"));
    assert!(index.contains("季報.html"));
}

#[test]
fn deck_and_phone_pair_and_relay() {
    let f = fixture();
    let port = f.running.port;
    let (status, mut deck) = Events::open("127.0.0.1", port, "/api/s/482913/events?role=deck");
    assert_eq!(status, 200);
    assert_eq!(deck.next(), json!({"t":"remote","count":0}));

    let state = json!({"page":2,"n":12,"title":"年度回顧","notes":["a","b"],"deck":"/d/x/a.html"});
    assert_eq!(
        post(&f.url("127.0.0.1", "/api/s/482913/state"), &state).0,
        200
    );

    let (status, mut phone) = Events::open("127.0.0.1", port, "/api/s/482913/events?role=remote");
    assert_eq!(status, 200);
    let first = phone.next();
    assert_eq!(
        (first["t"].as_str(), first["page"].as_u64()),
        (Some("state"), Some(2))
    );
    assert_eq!(phone.next(), json!({"t":"deck","online":true}));
    assert_eq!(deck.next(), json!({"t":"remote","count":1}));

    let (status, body) = post(
        &f.url("127.0.0.1", "/api/s/482913/cmd"),
        &json!({"t":"key","k":"ArrowRight"}),
    );
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["decks"], 1);
    assert_eq!(deck.next(), json!({"t":"key","k":"ArrowRight"}));

    assert_eq!(
        post(
            &f.url("127.0.0.1", "/api/s/482913/state"),
            &json!({"page":3})
        )
        .0,
        200
    );
    assert_eq!(phone.next()["page"], 3);

    let info = &f.hub.snapshot()[0];
    assert_eq!(
        (info.title.as_str(), info.page, info.pages),
        ("年度回顧", 3, 12)
    );
    assert_eq!(info.remotes().count(), 1);

    // 手機斷線後，簡報會收到手機數變成 0
    drop(phone);
    assert_eq!(deck.next(), json!({"t":"remote","count":0}));
}

#[test]
fn bad_requests() {
    let f = fixture();
    assert_eq!(get(&f.url("127.0.0.1", "/api/s/12345/events")).0, 404);
    assert_eq!(
        get(&f.url("127.0.0.1", "/api/s/123456/events?role=boss")).0,
        400
    );
    assert_eq!(
        post(&f.url("127.0.0.1", "/api/s/123456/cmd"), &json!([1, 2])).0,
        400
    );
    let big = "x".repeat(600 * 1024);
    let r = agent()
        .post(&f.url("127.0.0.1", "/api/s/123456/state"))
        .send(big.as_bytes())
        .unwrap();
    assert_eq!(r.status().as_u16(), 413);
}

/// 用這台電腦的區域網路 IP 連線，伺服器看到的就不是本機，會套用防猜與封鎖。
#[test]
fn guessing_codes_from_the_network_gets_blocked() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    let (_, mut deck) = Events::open(
        "127.0.0.1",
        f.running.port,
        "/api/s/555555/events?role=deck",
    );
    deck.next();

    // 手機不能冒充簡報回報狀態
    assert_eq!(
        post(
            &f.url(&host, "/api/s/555555/state"),
            &json!({"notes":["假的"]})
        )
        .0,
        403
    );

    for i in 0..FAILURE_LIMIT {
        let code = 100_000 + i;
        let (status, _) = Events::open(
            &host,
            f.running.port,
            &format!("/api/s/{code}/events?role=remote"),
        );
        assert_eq!(status, 404, "guess {i}");
    }
    assert!(f.hub.is_blocked(IpAddr::V4(ip)));
    assert_eq!(get(&f.url(&host, "/remote")).0, 403);
    // 本機不受影響
    assert_eq!(get(&f.url("127.0.0.1", "/remote")).0, 200);
    f.hub.unblock(IpAddr::V4(ip));
    let (status, _) = Events::open(&host, f.running.port, "/api/s/555555/events?role=remote");
    assert_eq!(status, 200);
}

#[test]
fn local_only_server_refuses_the_network() {
    let hub = Hub::new();
    let running = server::start(
        hub,
        Arc::new(Library::default()),
        &Config {
            port: 0,
            lan: false,
        },
    )
    .unwrap();
    let (_, body) = get(&format!("http://127.0.0.1:{}/api/info", running.port));
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["ips"],
        json!([])
    );
    if let Some(ip) = lan_ips().into_iter().next() {
        assert!(TcpStream::connect((ip, running.port)).is_err());
    }
}

/// 被踢掉的手機：先收到 `kicked`、串流結束；之後不能再送指令，而且送指令不會害它被封鎖。
#[test]
fn kicked_phone_is_told_and_loses_command_rights() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    let port = f.running.port;
    let (_, mut deck) = Events::open("127.0.0.1", port, "/api/s/246810/events?role=deck");
    deck.next();
    let (status, mut phone) = Events::open(&host, port, "/api/s/246810/events?role=remote");
    assert_eq!(status, 200);
    assert_eq!(phone.next(), json!({"t":"deck","online":true}));
    assert_eq!(deck.next(), json!({"t":"remote","count":1}));

    let cmd = f.url(&host, "/api/s/246810/cmd");
    assert_eq!(post(&cmd, &json!({"t":"key","k":"ArrowRight"})).0, 200);
    assert_eq!(deck.next(), json!({"t":"key","k":"ArrowRight"}));

    f.hub.kick(first_remote_id(&f.hub));
    assert_eq!(phone.next(), json!({"t":"kicked"}));
    assert!(phone.ended(), "stream ends after kicked");
    assert_eq!(deck.next(), json!({"t":"remote","count":0}));

    for _ in 0..FAILURE_LIMIT * 2 {
        assert_eq!(post(&cmd, &json!({"t":"key","k":"ArrowRight"})).0, 403);
    }
    assert!(!f.hub.is_blocked(IpAddr::V4(ip)));
    // 這台電腦自己不受限制
    let (status, body) = post(
        &f.url("127.0.0.1", "/api/s/246810/cmd"),
        &json!({"t":"key","k":"ArrowLeft"}),
    );
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["decks"], 1);
    // 重新連線就又可以
    let (status, _phone) = Events::open(&host, port, "/api/s/246810/events?role=remote");
    assert_eq!(status, 200);
    assert_eq!(post(&cmd, &json!({"t":"key","k":"ArrowLeft"})).0, 200);
}

/// 沒連線過的裝置（猜到配對碼也一樣）不能送指令，也不會因此被封鎖。
#[test]
fn unconnected_device_cannot_send_commands() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    let (_, mut deck) = Events::open(
        "127.0.0.1",
        f.running.port,
        "/api/s/135790/events?role=deck",
    );
    deck.next();
    for _ in 0..FAILURE_LIMIT * 2 {
        assert_eq!(
            post(&f.url(&host, "/api/s/135790/cmd"), &json!({"t":"key"})).0,
            403
        );
    }
    assert!(!f.hub.is_blocked(IpAddr::V4(ip)));
    assert_eq!(get(&f.url(&host, "/remote")).0, 200);
}

/// 被封鎖的手機：收到 `kicked` 與 `blocked`，之後所有請求都是 403。
#[test]
fn blocked_phone_is_told_and_shut_out() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    let port = f.running.port;
    let (_, mut deck) = Events::open("127.0.0.1", port, "/api/s/246811/events?role=deck");
    deck.next();
    let (_, mut phone) = Events::open(&host, port, "/api/s/246811/events?role=remote");
    assert_eq!(phone.next(), json!({"t":"deck","online":true}));
    f.hub.block(IpAddr::V4(ip));
    assert_eq!(phone.next(), json!({"t":"kicked","blocked":true}));
    assert!(phone.ended());
    assert_eq!(get(&f.url(&host, "/api/info")).0, 403);
    assert_eq!(
        Events::open(&host, port, "/api/s/246811/events?role=remote").0,
        403
    );
    f.hub.unblock(IpAddr::V4(ip));
    assert_eq!(get(&f.url(&host, "/api/info")).0, 200);
}

/// 所有連線離開後，配對碼還保留一小段時間，逾時就失效。
#[test]
fn idle_session_expires() {
    let f = fixture_with(Hub::with_idle_ttl(Duration::from_millis(500)));
    let port = f.running.port;
    let (_, mut deck) = Events::open("127.0.0.1", port, "/api/s/112233/events?role=deck");
    deck.next();
    assert_eq!(
        post(
            &f.url("127.0.0.1", "/api/s/112233/state"),
            &json!({"page":4,"n":9})
        )
        .0,
        200
    );
    drop(deck);
    // 簡報重新整理：很快重連，手機還接得回來
    let (status, mut phone) = Events::open("127.0.0.1", port, "/api/s/112233/events?role=remote");
    assert_eq!(status, 200);
    assert_eq!(phone.next()["page"], 4);
    drop(phone);
    std::thread::sleep(Duration::from_millis(1500));
    let (status, _) = Events::open("127.0.0.1", port, "/api/s/112233/events?role=remote");
    assert_eq!(status, 404);
}

/// 沒有簡報連上的配對碼，回報狀態不會憑空建立 Session。
#[test]
fn state_post_does_not_create_a_session() {
    let f = fixture();
    let (status, _) = post(
        &f.url("127.0.0.1", "/api/s/998877/state"),
        &json!({"page":1}),
    );
    assert_eq!(status, 403);
    let (status, _) = Events::open(
        "127.0.0.1",
        f.running.port,
        "/api/s/998877/events?role=remote",
    );
    assert_eq!(status, 404);
}

/// 同一個非本機 IP 最多 4 個由它建立的 Session，超過回 429；本機和別的 IP 不受影響。
#[test]
fn deck_sessions_per_ip_are_limited() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    let port = f.running.port;
    let mut keep = Vec::new();
    for i in 0..4 {
        let (status, es) = Events::open(&host, port, &format!("/api/s/55000{i}/events?role=deck"));
        assert_eq!(status, 200, "deck {i}");
        keep.push(es);
    }
    assert_eq!(
        Events::open(&host, port, "/api/s/550009/events?role=deck").0,
        429
    );
    assert!(!f.hub.is_blocked(IpAddr::V4(ip)));
    // 已存在的配對碼不算新建
    assert_eq!(
        Events::open(&host, port, "/api/s/550000/events?role=deck").0,
        200
    );
    // 本機不受每 IP 上限限制
    assert_eq!(
        Events::open("127.0.0.1", port, "/api/s/550010/events?role=deck").0,
        200
    );
}

/// 帶任意標頭的 GET／POST，回傳狀態碼、回應標頭與內容位元組。
fn raw(method: &str, url: &str, headers: &[(&str, &str)]) -> (u16, ureq::http::HeaderMap, Vec<u8>) {
    let a = agent();
    let mut res = if method == "POST" {
        let mut r = a.post(url);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        r.send(b"{\"t\":\"key\",\"k\":\"ArrowRight\"}".as_slice())
            .unwrap()
    } else {
        let mut r = a.get(url);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        r.call().unwrap()
    };
    let status = res.status().as_u16();
    let h = res.headers().clone();
    let body = if url.contains("/events") {
        Vec::new() // SSE 不會結束，只看標頭
    } else {
        res.body_mut().read_to_vec().unwrap_or_default()
    };
    (status, h, body)
}

#[test]
fn cross_origin_posts_and_events_are_refused() {
    let f = fixture();
    let port = f.running.port;
    let (_, mut deck) = Events::open("127.0.0.1", port, "/api/s/314159/events?role=deck");
    deck.next();
    let cmd = f.url("127.0.0.1", "/api/s/314159/cmd");
    let events = f.url("127.0.0.1", "/api/s/314159/events?role=remote");

    for origin in ["http://evil.example", "null", "http://127.0.0.1:1"] {
        assert_eq!(raw("POST", &cmd, &[("Origin", origin)]).0, 403, "{origin}");
        assert_eq!(
            raw("GET", &events, &[("Origin", origin)]).0,
            403,
            "{origin}"
        );
    }
    // 其他 GET 不受影響
    assert_eq!(
        raw(
            "GET",
            &f.url("127.0.0.1", "/api/info"),
            &[("Origin", "http://evil.example")]
        )
        .0,
        200
    );
    // 同源（Origin 和 Host 相同，不分大小寫）與沒有 Origin
    let same = format!("http://127.0.0.1:{port}");
    assert_eq!(raw("POST", &cmd, &[("Origin", &same)]).0, 200);
    assert_eq!(raw("GET", &events, &[("Origin", &same)]).0, 200);
    assert_eq!(
        raw("POST", &cmd, &[("Origin", &same.to_uppercase())]).0,
        200
    );
    assert_eq!(raw("POST", &cmd, &[]).0, 200);
    drop(deck);
}

#[test]
fn responses_are_nosniff() {
    let f = fixture();
    for path in ["/api/info", "/remote", "/nope"] {
        let (_, h, _) = raw("GET", &f.url("127.0.0.1", path), &[]);
        assert_eq!(
            h.get("x-content-type-options").unwrap(),
            "nosniff",
            "{path}"
        );
    }
    let (_, h, _) = raw(
        "POST",
        &f.url("127.0.0.1", "/api/s/123456/cmd"),
        &[("Origin", "http://evil.example")],
    );
    assert_eq!(h.get("x-content-type-options").unwrap(), "nosniff");
}

#[test]
fn thumbnail_guessing_is_counted_and_blocked() {
    let Some(ip) = lan_ips().into_iter().next() else {
        eprintln!("沒有區域網路 IP，略過");
        return;
    };
    let host = ip.to_string();
    let f = fixture();
    // 格式不對：404，不計猜錯
    for path in [
        "/ppt/12345/1.png",
        "/ppt/abcdef/1.png",
        "/ppt/123456/x.png",
        "/ppt/123456/+1.png",
    ] {
        for _ in 0..FAILURE_LIMIT {
            assert_eq!(get(&f.url(&host, path)).0, 404, "{path}");
        }
    }
    assert!(!f.hub.is_blocked(IpAddr::V4(ip)));
    // 本機豁免
    for _ in 0..FAILURE_LIMIT * 2 {
        assert_eq!(get(&f.url("127.0.0.1", "/ppt/123456/1.png")).0, 404);
    }
    assert!(!f.hub.is_blocked(IpAddr::V4(ip)));
    // 猜不存在的配對碼：累計到門檻後封鎖
    for i in 0..FAILURE_LIMIT {
        assert_eq!(
            get(&f.url(&host, &format!("/ppt/{}/1.png", 200_000 + i))).0,
            404
        );
    }
    assert!(f.hub.is_blocked(IpAddr::V4(ip)));
    assert_eq!(get(&f.url(&host, "/ppt/123456/1.png")).0, 403);
}

fn add_deck(f: &Fixture, name: &str, bytes: &[u8]) -> String {
    let path = f.dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    f.library.add(Served {
        path,
        folder: false,
    })
}

#[test]
fn range_requests() {
    let f = fixture();
    let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let url = f.url("127.0.0.1", &add_deck(&f, "r.html", &data));

    let (s, h, b) = raw("GET", &url, &[]);
    assert_eq!((s, b.as_slice()), (200, data.as_slice()));
    assert_eq!(h.get("content-length").unwrap(), "1000");
    assert_eq!(h.get("accept-ranges").unwrap(), "bytes");

    let cases: [(&str, u16, &str, &[u8]); 5] = [
        ("bytes=10-19", 206, "bytes 10-19/1000", &data[10..20]),
        ("bytes=990-", 206, "bytes 990-999/1000", &data[990..]),
        ("bytes=-5", 206, "bytes 995-999/1000", &data[995..]),
        ("bytes=990-5000", 206, "bytes 990-999/1000", &data[990..]),
        ("bytes=0-0", 206, "bytes 0-0/1000", &data[..1]),
    ];
    for (range, status, cr, want) in cases {
        let (s, h, b) = raw("GET", &url, &[("Range", range)]);
        assert_eq!(s, status, "{range}");
        assert_eq!(h.get("content-range").unwrap(), cr, "{range}");
        assert_eq!(
            h.get("content-length").unwrap(),
            &want.len().to_string(),
            "{range}"
        );
        assert_eq!(b, want, "{range}");
    }
    for range in ["bytes=1000-", "bytes=2000-3000", "bytes=5-2", "bytes=-0"] {
        let (s, h, _) = raw("GET", &url, &[("Range", range)]);
        assert_eq!(s, 416, "{range}");
        assert_eq!(h.get("content-range").unwrap(), "bytes */1000", "{range}");
    }
    // 多區間與看不懂的單位：忽略，回整檔
    for range in ["bytes=0-1,5-6", "items=0-1"] {
        let (s, _, b) = raw("GET", &url, &[("Range", range)]);
        assert_eq!((s, b.as_slice()), (200, data.as_slice()), "{range}");
    }
}

#[test]
fn large_file_streams_intact() {
    let f = fixture();
    let data: Vec<u8> = (0..3 * 1024 * 1024 + 12_345u32)
        .map(|i| (i % 251) as u8)
        .collect();
    let url = f.url("127.0.0.1", &add_deck(&f, "big.mp4", &data));
    let (s, h, b) = raw("GET", &url, &[]);
    assert_eq!(s, 200);
    assert_eq!(h.get("content-length").unwrap(), &data.len().to_string());
    assert!(b == data, "整檔內容不一致（長度 {}）", b.len());
    let (s, _, b) = raw("GET", &url, &[("Range", "bytes=1000000-1200000")]);
    assert_eq!(s, 206);
    assert!(b == data[1_000_000..=1_200_000]);
}
