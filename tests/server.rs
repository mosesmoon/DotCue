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

fn fixture_with(hub: Arc<Hub>) -> Fixture {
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
