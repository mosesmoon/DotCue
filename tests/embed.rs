//! 簡報端嵌入腳本（skill/dotcue-deck）：範例簡報內嵌的腳本要和獨立檔案逐字一致，
//! 而且照 docs/PROTOCOL.md 的流程能和手機配對、收到所有指令。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dotcue::hub::Hub;
use dotcue::net::{Library, Served};
use dotcue::server::{self, Config, Running};
use serde_json::{Value, json};

const EMBED: &str = include_str!("../skill/dotcue-deck/dotcue-embed.js");
const EXAMPLE: &str = include_str!("../skill/dotcue-deck/example.html");

/// 換行一律當成 `\n`（版本庫的換行設定可能在取出時改成 `\r\n`）。
fn lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

#[test]
fn example_embeds_the_script_verbatim() {
    let embed = lf(EMBED);
    let embed = embed.trim_end();
    assert!(embed.len() > 1000, "嵌入腳本不該是空的");
    assert!(
        lf(EXAMPLE).contains(embed),
        "example.html 內嵌的腳本必須和 dotcue-embed.js 完全相同"
    );
}

#[test]
fn embed_script_can_be_inlined_and_speaks_the_protocol() {
    assert!(
        !EMBED.to_ascii_lowercase().contains("</script"),
        "內嵌時 script 結束標籤會讓腳本提早結束"
    );
    for needle in [
        "/api/info",
        "/events?role=deck",
        "/state`",
        "presenter-preview",
        "/api/qr.svg?text=",
        "/remote#",
        "sessionStorage",
    ] {
        assert!(EMBED.contains(needle), "嵌入腳本少了 {needle}");
    }
}

#[test]
fn embed_full_state_declares_all_laser_styles() {
    let src = lf(EMBED);
    let full = src
        .split("function fullState()")
        .nth(1)
        .and_then(|s| s.split("/* 狀態依序送出").next())
        .expect("找不到 fullState");
    let line = full
        .lines()
        .find(|l| l.trim_start().starts_with("pointer:"))
        .expect("完整狀態少了 pointer 欄位");
    for style in ["'r'", "'g'", "'b'", "'spot'"] {
        assert!(line.contains(style), "pointer 少了 {style}");
    }
}

struct Events(BufReader<TcpStream>);

impl Events {
    fn open(port: u16, path: &str) -> (u16, Events) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\n\r\n"
        )
        .unwrap();
        let mut r = BufReader::new(s);
        let mut status = String::new();
        r.read_line(&mut status).unwrap();
        let code = status
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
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
            assert!(self.0.read_line(&mut line).unwrap() > 0, "串流結束了");
            if let Some(data) = line.trim_end().strip_prefix("data: ") {
                return serde_json::from_str(data).unwrap();
            }
        }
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

fn post(url: &str, body: &Value) -> u16 {
    agent()
        .post(url)
        .header("Content-Type", "application/json")
        .send(body.to_string().as_bytes())
        .unwrap()
        .status()
        .as_u16()
}

/// 只開本機：不會啟動 HTTPS，也就不會碰到憑證資料夾。
fn start() -> (Arc<Library>, Running) {
    let library = Arc::new(Library::default());
    let running = server::start(
        Hub::new(),
        library.clone(),
        &Config {
            port: 0,
            lan: false,
        },
    )
    .unwrap();
    (library, running)
}

#[test]
fn served_example_pairs_with_a_phone() {
    let (library, running) = start();
    let port = running.port;
    let base = format!("http://127.0.0.1:{port}");
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skill/dotcue-deck/example.html");
    let deck_url = library.add(Served {
        path: example,
        folder: false,
    });

    // 嵌入腳本探測用的 /api/info 形狀
    let (status, body) = get(&format!("{base}/api/info"));
    assert_eq!(status, 200);
    let info: Value = serde_json::from_str(&body).unwrap();
    assert!(info["ips"].is_array() && info["port"] == port, "{info}");

    let (status, page) = get(&format!("{base}{deck_url}"));
    assert_eq!(status, 200);
    assert!(lf(&page).contains(lf(EMBED).trim_end()));

    // SSE 連上之前，Session 不存在，回報狀態會被拒絕
    let code = "246813";
    let state_url = format!("{base}/api/s/{code}/state");
    assert_eq!(post(&state_url, &json!({"page":1})), 403);

    let (status, mut deck) = Events::open(port, &format!("/api/s/{code}/events?role=deck"));
    assert_eq!(status, 200);
    assert_eq!(deck.next(), json!({"t":"remote","count":0}));

    // 嵌入腳本連上時送出的完整狀態
    let full = json!({
        "title": "DotCue 手機遙控示範", "n": 6, "page": 1, "blank": "",
        "deck": deck_url, "aspect": 1.7778,
        "titles": ["一", "二", "三", "四", "五", "六"],
        "notes": ["備註一\n第二行", "", "", "", "", ""],
    });
    assert_eq!(post(&state_url, &full), 200);

    let (status, mut phone) = Events::open(port, &format!("/api/s/{code}/events?role=remote"));
    assert_eq!(status, 200);
    let mut expect = full.clone();
    expect["t"] = json!("state");
    assert_eq!(phone.next(), expect);
    assert_eq!(phone.next(), json!({"t":"deck","online":true}));
    assert_eq!(deck.next(), json!({"t":"remote","count":1}));

    // 換頁、黑屏只送變動的欄位，手機收到合併後的完整狀態
    assert_eq!(post(&state_url, &json!({"page":3,"blank":"b"})), 200);
    let merged = phone.next();
    assert_eq!(
        (merged["page"].as_u64(), merged["blank"].as_str()),
        (Some(3), Some("b"))
    );
    assert_eq!(merged["notes"][0], "備註一\n第二行");

    // 遙控頁送出的每一種指令都原樣轉給簡報
    let cmd_url = format!("{base}/api/s/{code}/cmd");
    for cmd in [
        json!({"t":"key","k":"ArrowRight"}),
        json!({"t":"go","n":4}),
        json!({"t":"blank","m":"b"}),
        json!({"t":"blank","m":""}),
        json!({"t":"laser","x":0.5,"y":0.25}),
        json!({"t":"laser","x":0.5,"y":0.25,"s":"spot"}),
        json!({"t":"laser","off":1}),
        json!({"t":"pen","a":"down","c":"#FF3B30","pts":[[0.1,0.2]]}),
        json!({"t":"pen","a":"move","pts":[[0.2,0.3],[0.3,0.4]]}),
        json!({"t":"pen","a":"up","pts":[]}),
        json!({"t":"undo"}),
        json!({"t":"clear"}),
    ] {
        assert_eq!(post(&cmd_url, &cmd), 200, "{cmd}");
        assert_eq!(deck.next(), cmd);
    }

    drop(phone);
    assert_eq!(deck.next(), json!({"t":"remote","count":0}));
}
