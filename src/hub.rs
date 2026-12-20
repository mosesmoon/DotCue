//! 配對中樞：簡報（deck）和手機（remote）用 6 位數配對碼會合，彼此轉送訊息。
//!
//! 和模板內建的 `present.py` 用同一套協定，所以模板不用修改：
//! - 簡報連上時送 `{t:"remote", count}` 告訴它有幾支手機；
//! - 手機連上時送 `{t:"deck", online}`，以及最新的放映狀態 `{t:"state", ...}`。
//!
//! 和原版不同的地方：
//! - 手機只能加入「已經有簡報建立過」的配對碼，猜不存在的碼會被記一次失敗，
//!   同一個 IP 短時間內失敗太多次就暫時封鎖；
//! - 可以從管理介面看到每支手機的 IP，踢掉或封鎖（手機會先收到 `{t:"kicked"}`，頁面不會自動重連）；
//! - 手機要送指令，必須先以手機身分連上那個配對碼（本機除外）；
//! - HTML 簡報的 Session 在所有連線離開後只保留一段時間，逾時移除；
//!   非本機的 IP 能建立的 Session 數量有上限。

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use crate::pointer;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// 在這段時間內失敗太多次就自動封鎖。
pub const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// 失敗幾次就自動封鎖。
pub const FAILURE_LIMIT: usize = 20;
/// 自動封鎖多久。
pub const AUTO_BLOCK: Duration = Duration::from_secs(10 * 60);
/// HTML 簡報的 Session 在最後一個連線離開後保留多久（簡報重新整理、手機短暫斷線都還接得回來）。
pub const IDLE_TTL: Duration = Duration::from_secs(10 * 60);
/// 非本機的同一個 IP，最多同時擁有幾個由它以簡報身分建立的 Session。
pub const MAX_SESSIONS_PER_IP: usize = 4;
/// 所有 Session 的總數上限。
pub const MAX_SESSIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Deck,
    Remote,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "deck" => Some(Role::Deck),
            "remote" => Some(Role::Remote),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 瀏覽器裡的 HTML 簡報，自己連上來並產生配對碼。
    Html,
    /// 由 DotCue 控制的 PowerPoint 放映，配對碼由 DotCue 產生。
    PowerPoint,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 這個 IP 被封鎖。
    Blocked,
    /// 沒有這個配對碼。
    UnknownCode,
    /// 這個裝置目前沒有以手機身分連著這個配對碼（例如被踢掉了），不能送指令。
    NotJoined,
    /// Session 太多（每個 IP 的上限或總上限），不再建立新的。
    TooMany,
}

struct Client {
    id: u64,
    ip: IpAddr,
    role: Role,
    since: SystemTime,
    tx: UnboundedSender<Value>,
}

struct Session {
    kind: Kind,
    state: Map<String, Value>,
    clients: Vec<Client>,
    thumbs: Option<PathBuf>,
    /// 以簡報身分建立這個 Session 的 IP（`create_local` 建的沒有）。
    owner: Option<IpAddr>,
    /// 最後一個連線離開的時間；有連線時是 `None`。
    empty_since: Option<Instant>,
}

impl Session {
    fn new(kind: Kind, owner: Option<IpAddr>) -> Session {
        Session {
            kind,
            state: Map::new(),
            clients: Vec::new(),
            thumbs: None,
            owner,
            empty_since: None,
        }
    }

    /// 連線減少之後呼叫：沒有任何連線了就開始計時。
    fn note_idle(&mut self) {
        if self.clients.is_empty() && self.empty_since.is_none() {
            self.empty_since = Some(Instant::now());
        }
    }

    /// 把簡報回報的狀態合併進來，轉給所有手機。
    fn merge_state(&mut self, data: Map<String, Value>) {
        self.state.extend(data);
        let mut state = self.state.clone();
        state.insert("t".into(), "state".into());
        self.send(Role::Remote, &Value::Object(state));
    }

    fn count(&self, role: Role) -> usize {
        self.clients.iter().filter(|c| c.role == role).count()
    }

    fn send(&self, role: Role, msg: &Value) -> usize {
        self.clients
            .iter()
            .filter(|c| c.role == role && c.tx.send(msg.clone()).is_ok())
            .count()
    }

    fn announce(&self) {
        self.send(
            Role::Deck,
            &json!({"t": "remote", "count": self.count(Role::Remote)}),
        );
        self.send(
            Role::Remote,
            &json!({"t": "deck", "online": self.count(Role::Deck) > 0}),
        );
    }
}

/// 給管理介面看的一支手機或一個簡報視窗。
#[derive(Clone, Debug)]
pub struct ClientInfo {
    pub id: u64,
    pub ip: IpAddr,
    pub role: Role,
    pub since: SystemTime,
}

/// 給管理介面看的一場放映。
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub code: String,
    pub kind: Kind,
    pub title: String,
    pub page: u64,
    pub pages: u64,
    pub blank: bool,
    pub decks: usize,
    pub clients: Vec<ClientInfo>,
}

impl SessionInfo {
    pub fn remotes(&self) -> impl Iterator<Item = &ClientInfo> {
        self.clients.iter().filter(|c| c.role == Role::Remote)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockInfo {
    pub ip: IpAddr,
    /// `None` 表示手動封鎖，直到手動解除。
    pub until: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, Session>,
    next_id: u64,
    blocked: HashMap<IpAddr, Option<Instant>>,
    failures: HashMap<IpAddr, Vec<Instant>>,
}

type Notify = Box<dyn Fn() + Send + Sync>;

/// 所有放映共用的配對中樞。多執行緒共用：伺服器、PowerPoint 控制執行緒和管理介面都會用到。
pub struct Hub {
    inner: Mutex<Inner>,
    notify: Mutex<Option<Notify>>,
    /// HTML Session 沒有任何連線之後保留多久（測試可以縮短）。
    idle_ttl: Duration,
}

impl Default for Hub {
    fn default() -> Self {
        Hub {
            inner: Mutex::default(),
            notify: Mutex::default(),
            idle_ttl: IDLE_TTL,
        }
    }
}

/// 6 位數（模板產生的碼是 100000～999999，但任何 6 位數都接受，開頭是 0 也可以）。
pub fn is_code(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

/// 本機永遠不封鎖：簡報本身就在這台電腦上開。
fn exempt(ip: IpAddr) -> bool {
    ip.is_loopback()
        || match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
            IpAddr::V4(_) => false,
        }
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        Arc::new(Hub::default())
    }

    /// 和 `new` 一樣，但自訂 HTML Session 的保留時間（測試用）。
    pub fn with_idle_ttl(idle_ttl: Duration) -> Arc<Hub> {
        Arc::new(Hub {
            idle_ttl,
            ..Hub::default()
        })
    }

    /// 狀態有變化時呼叫（管理介面用來重畫）。
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.notify.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if let Some(f) = &*self.notify.lock().unwrap_or_else(|e| e.into_inner()) {
            f();
        }
    }

    pub fn is_blocked(&self, ip: IpAddr) -> bool {
        if exempt(ip) {
            return false;
        }
        let mut inner = self.lock();
        match inner.blocked.get(&ip) {
            Some(None) => true,
            Some(Some(until)) if *until > Instant::now() => true,
            Some(Some(_)) => {
                inner.blocked.remove(&ip);
                false
            }
            None => false,
        }
    }

    /// 順手清理：移除逾時沒人連線的 HTML Session，以及已經過期的猜錯紀錄。
    /// 沒有計時器，每次有請求進來時才做。
    fn sweep(&self, inner: &mut Inner) {
        let now = Instant::now();
        let ttl = self.idle_ttl;
        inner.sessions.retain(|_, s| {
            if s.kind != Kind::Html || !s.clients.is_empty() {
                return true;
            }
            let since = *s.empty_since.get_or_insert(now);
            now.duration_since(since) < ttl
        });
        inner.failures.retain(|_, list| {
            list.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
            !list.is_empty()
        });
    }

    /// 記一次失敗（猜錯配對碼）。回傳這次是否觸發了自動封鎖。
    fn fail(&self, inner: &mut Inner, ip: IpAddr) -> bool {
        if exempt(ip) {
            return false;
        }
        let now = Instant::now();
        let list = inner.failures.entry(ip).or_default();
        list.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
        list.push(now);
        if list.len() >= FAILURE_LIMIT {
            inner.failures.remove(&ip);
            inner.blocked.entry(ip).or_insert(Some(now + AUTO_BLOCK));
            return true;
        }
        false
    }

    /// 記一次猜錯（例如猜不存在配對碼的縮圖）。本機豁免；達到門檻會封鎖並通知變更。
    pub fn note_miss(&self, ip: IpAddr) {
        let blocked = self.fail(&mut self.lock(), ip);
        if blocked {
            self.changed();
        }
    }

    /// 簡報或手機連上配對碼 `code`，回傳之後要推給它的訊息。
    pub fn subscribe(
        &self,
        code: &str,
        role: Role,
        ip: IpAddr,
    ) -> Result<(u64, UnboundedReceiver<Value>), Refusal> {
        if self.is_blocked(ip) {
            return Err(Refusal::Blocked);
        }
        let mut inner = self.lock();
        self.sweep(&mut inner);
        if !inner.sessions.contains_key(code) {
            if role == Role::Remote {
                let blocked = self.fail(&mut inner, ip);
                drop(inner);
                if blocked {
                    self.changed();
                }
                return Err(Refusal::UnknownCode);
            }
            // 簡報要建立新的 Session：先看有沒有超過上限（不算猜錯）。
            let mine = inner
                .sessions
                .values()
                .filter(|s| s.owner == Some(ip))
                .count();
            // 本機（主持人自己）不受總數與每 IP 上限約束，免得被區域網路上的裝置佔滿名額。
            if !exempt(ip) && (inner.sessions.len() >= MAX_SESSIONS || mine >= MAX_SESSIONS_PER_IP)
            {
                return Err(Refusal::TooMany);
            }
        }
        inner.next_id += 1;
        let id = inner.next_id;
        let (tx, rx) = unbounded_channel();
        let session = inner
            .sessions
            .entry(code.to_owned())
            .or_insert_with(|| Session::new(Kind::Html, Some(ip)));
        session.empty_since = None;
        if role == Role::Remote && !session.state.is_empty() {
            let mut state = session.state.clone();
            state.insert("t".into(), "state".into());
            let _ = tx.send(Value::Object(state));
        }
        session.clients.push(Client {
            id,
            ip,
            role,
            since: SystemTime::now(),
            tx,
        });
        session.announce();
        drop(inner);
        self.changed();
        Ok((id, rx))
    }

    /// 連線中斷時呼叫。
    pub fn unsubscribe(&self, code: &str, id: u64) {
        let mut inner = self.lock();
        let Some(session) = inner.sessions.get_mut(code) else {
            return;
        };
        let before = session.clients.len();
        session.clients.retain(|c| c.id != id);
        if session.clients.len() != before {
            session.note_idle();
            session.announce();
            drop(inner);
            self.changed();
        }
    }

    /// 簡報回報自己的狀態（頁碼、總頁數、講稿……），轉給所有手機。
    /// 不存在的配對碼不會自動建立 Session（簡報一定是先連上 SSE 才回報狀態）。
    pub fn post_state(&self, code: &str, data: Map<String, Value>) {
        let mut inner = self.lock();
        self.sweep(&mut inner);
        let Some(session) = inner.sessions.get_mut(code) else {
            return;
        };
        session.merge_state(data);
        drop(inner);
        self.changed();
    }

    /// 從網路收到的狀態回報：只接受這台電腦，或已經以簡報身分連上這個配對碼的裝置。
    /// 配對碼不存在時回傳 `false`。
    pub fn post_state_from(&self, code: &str, data: Map<String, Value>, ip: IpAddr) -> bool {
        let mut inner = self.lock();
        self.sweep(&mut inner);
        let Some(session) = inner.sessions.get_mut(code) else {
            return false;
        };
        let allowed = exempt(ip)
            || (session.kind == Kind::Html
                && session
                    .clients
                    .iter()
                    .any(|c| c.role == Role::Deck && c.ip == ip));
        if allowed {
            session.merge_state(data);
            drop(inner);
            self.changed();
        }
        allowed
    }

    /// 手機送來的指令，轉給簡報。回傳收到的簡報數。
    pub fn post_cmd(&self, code: &str, cmd: Value, ip: IpAddr) -> Result<usize, Refusal> {
        if self.is_blocked(ip) {
            return Err(Refusal::Blocked);
        }
        let mut inner = self.lock();
        self.sweep(&mut inner);
        match inner.sessions.get(code) {
            Some(session) => {
                // 只有目前連著這個配對碼的手機（或本機）能送指令；被踢掉的裝置不行。
                // 這不算猜錯配對碼，不會累計到封鎖。
                let joined = exempt(ip)
                    || session
                        .clients
                        .iter()
                        .any(|c| c.role == Role::Remote && c.ip == ip);
                if joined {
                    // HTML 簡報且所有簡報端都在本機：雷射指令可能由覆蓋層處理。
                    // 先放掉內部鎖再呼叫，避免拖慢其他請求。
                    let decks = session.count(Role::Deck);
                    let overlay_candidate = session.kind == Kind::Html
                        && decks > 0
                        && session
                            .clients
                            .iter()
                            .filter(|c| c.role == Role::Deck)
                            .all(|c| exempt(c.ip))
                        && cmd["t"] == "laser"
                        && pointer::html_overlay().is_some();
                    if overlay_candidate {
                        drop(inner);
                        if pointer::route_html(&cmd) {
                            return Ok(decks);
                        }
                        let inner = self.lock();
                        return Ok(inner
                            .sessions
                            .get(code)
                            .map_or(0, |s| s.send(Role::Deck, &cmd)));
                    }
                    Ok(session.send(Role::Deck, &cmd))
                } else {
                    Err(Refusal::NotJoined)
                }
            }
            None => {
                let blocked = self.fail(&mut inner, ip);
                drop(inner);
                if blocked {
                    self.changed();
                }
                Err(Refusal::UnknownCode)
            }
        }
    }

    /// 建立一場由 DotCue 自己當簡報端的放映（PowerPoint）。
    /// 回傳配對碼，以及收手機指令的通道。
    pub fn create_local(&self, kind: Kind) -> (String, u64, UnboundedReceiver<Value>) {
        let mut inner = self.lock();
        let code = loop {
            let code = random_code();
            if !inner.sessions.contains_key(&code) {
                break code;
            }
        };
        inner.next_id += 1;
        let id = inner.next_id;
        let (tx, rx) = unbounded_channel();
        inner.sessions.insert(
            code.clone(),
            Session {
                clients: vec![Client {
                    id,
                    ip: IpAddr::from([127, 0, 0, 1]),
                    role: Role::Deck,
                    since: SystemTime::now(),
                    tx,
                }],
                ..Session::new(kind, None)
            },
        );
        drop(inner);
        self.changed();
        (code, id, rx)
    }

    /// 投影片縮圖資料夾（`/ppt/<code>/<n>.png`）。
    pub fn set_thumbs(&self, code: &str, dir: PathBuf) {
        if let Some(s) = self.lock().sessions.get_mut(code) {
            s.thumbs = Some(dir);
        }
    }

    pub fn thumbs(&self, code: &str) -> Option<PathBuf> {
        self.lock()
            .sessions
            .get(code)
            .and_then(|s| s.thumbs.clone())
    }

    /// 結束一場放映：所有連線都會斷開，手機會看到「連線中斷」。
    pub fn close(&self, code: &str) {
        let removed = self.lock().sessions.remove(code);
        if removed.is_some() {
            self.changed();
        }
    }

    /// 斷開某一個連線（踢掉手機）。手機會先收到 `{"t":"kicked"}`，之後串流才結束；
    /// 手機頁收到後不會自動重連。
    pub fn kick(&self, id: u64) {
        let mut inner = self.lock();
        for session in inner.sessions.values_mut() {
            if let Some(pos) = session.clients.iter().position(|c| c.id == id) {
                let client = session.clients.remove(pos);
                if client.role == Role::Remote {
                    let _ = client.tx.send(json!({"t": "kicked"}));
                }
                session.note_idle();
                session.announce();
                break;
            }
        }
        drop(inner);
        self.changed();
    }

    /// 手動封鎖一個 IP，並斷開它的所有連線（手機會先收到 `{"t":"kicked","blocked":true}`）。
    pub fn block(&self, ip: IpAddr) {
        if exempt(ip) {
            return;
        }
        let mut inner = self.lock();
        inner.blocked.insert(ip, None);
        for session in inner.sessions.values_mut() {
            let before = session.clients.len();
            session.clients.retain(|c| {
                if c.ip != ip {
                    return true;
                }
                if c.role == Role::Remote {
                    let _ = c.tx.send(json!({"t": "kicked", "blocked": true}));
                }
                false
            });
            if session.clients.len() != before {
                session.note_idle();
                session.announce();
            }
        }
        drop(inner);
        self.changed();
    }

    pub fn unblock(&self, ip: IpAddr) {
        let mut inner = self.lock();
        inner.blocked.remove(&ip);
        inner.failures.remove(&ip);
        drop(inner);
        self.changed();
    }

    pub fn blocked(&self) -> Vec<BlockInfo> {
        let now = Instant::now();
        let mut list: Vec<_> = self
            .lock()
            .blocked
            .iter()
            .filter(|(_, until)| until.is_none_or(|t| t > now))
            .map(|(ip, until)| BlockInfo {
                ip: *ip,
                until: *until,
            })
            .collect();
        list.sort_by_key(|b| b.ip);
        list
    }

    /// 斷開所有連線、清空所有放映（伺服器停止時用）。
    pub fn clear(&self) {
        self.lock().sessions.clear();
        self.changed();
    }

    pub fn snapshot(&self) -> Vec<SessionInfo> {
        let mut inner = self.lock();
        self.sweep(&mut inner);
        let mut list: Vec<SessionInfo> = inner
            .sessions
            .iter()
            .filter(|(_, s)| !s.clients.is_empty() || s.kind == Kind::PowerPoint)
            .map(|(code, s)| SessionInfo {
                code: code.clone(),
                kind: s.kind,
                title: s
                    .state
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                page: s.state.get("page").and_then(Value::as_u64).unwrap_or(0),
                pages: s.state.get("n").and_then(Value::as_u64).unwrap_or(0),
                blank: s
                    .state
                    .get("blank")
                    .and_then(Value::as_str)
                    .is_some_and(|b| !b.is_empty()),
                decks: s.count(Role::Deck),
                clients: s
                    .clients
                    .iter()
                    .map(|c| ClientInfo {
                        id: c.id,
                        ip: c.ip,
                        role: c.role,
                        since: c.since,
                    })
                    .collect(),
            })
            .collect();
        list.sort_by(|a, b| a.code.cmp(&b.code));
        list
    }
}

/// 隨機 6 位數配對碼，第一位不是 0。
pub fn random_code() -> String {
    format!("{}", 100_000 + random_u64() % 900_000)
}

/// 不需要密碼學強度：配對碼的防猜靠的是「猜錯會被封鎖」。
/// 用標準函式庫的 RandomState（每次程式啟動都有不同的隨機種子）加上時間和計數器。
pub fn random_u64() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u128(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAN: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 20));
    const HOME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn drain(rx: &mut UnboundedReceiver<Value>) -> Vec<Value> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn deck_and_remote_meet() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("123456", Role::Deck, HOME).unwrap();
        assert_eq!(drain(&mut deck), vec![json!({"t":"remote","count":0})]);

        let mut state = Map::new();
        state.insert("page".into(), 3.into());
        state.insert("n".into(), 10.into());
        hub.post_state("123456", state);

        let (_, mut remote) = hub.subscribe("123456", Role::Remote, LAN).unwrap();
        assert_eq!(
            drain(&mut remote),
            vec![
                json!({"t":"state","page":3,"n":10}),
                json!({"t":"deck","online":true})
            ]
        );
        assert_eq!(drain(&mut deck), vec![json!({"t":"remote","count":1})]);

        assert_eq!(
            hub.post_cmd("123456", json!({"t":"key","k":"ArrowRight"}), LAN),
            Ok(1)
        );
        assert_eq!(drain(&mut deck), vec![json!({"t":"key","k":"ArrowRight"})]);

        assert!(
            !hub.post_state_from("123456", Map::new(), LAN),
            "a phone cannot post state"
        );

        let info = &hub.snapshot()[0];
        assert_eq!(
            (info.page, info.pages, info.decks, info.remotes().count()),
            (3, 10, 1, 1)
        );
    }

    #[test]
    fn unknown_codes_count_as_failures_and_block() {
        let hub = Hub::new();
        for _ in 0..FAILURE_LIMIT - 1 {
            assert_eq!(
                hub.subscribe("999999", Role::Remote, LAN).unwrap_err(),
                Refusal::UnknownCode
            );
        }
        assert!(!hub.is_blocked(LAN));
        assert_eq!(
            hub.post_cmd("999998", json!({}), LAN),
            Err(Refusal::UnknownCode)
        );
        assert!(hub.is_blocked(LAN));
        assert_eq!(
            hub.subscribe("999999", Role::Remote, LAN).unwrap_err(),
            Refusal::Blocked
        );
        assert_eq!(hub.blocked().len(), 1);
        hub.unblock(LAN);
        assert!(!hub.is_blocked(LAN));
    }

    #[test]
    fn localhost_is_never_blocked() {
        let hub = Hub::new();
        for _ in 0..FAILURE_LIMIT * 2 {
            let _ = hub.subscribe("999999", Role::Remote, HOME);
        }
        hub.block(HOME);
        assert!(!hub.is_blocked(HOME));
    }

    #[test]
    fn block_and_kick_disconnect_clients() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("111111", Role::Deck, HOME).unwrap();
        let (id, mut remote) = hub.subscribe("111111", Role::Remote, LAN).unwrap();
        hub.kick(id);
        drain(&mut remote);
        assert!(
            remote.try_recv().is_err(),
            "kicked client's channel is closed"
        );
        assert_eq!(
            drain(&mut deck).last(),
            Some(&json!({"t":"remote","count":0}))
        );

        let (_, _remote) = hub.subscribe("111111", Role::Remote, LAN).unwrap();
        hub.block(LAN);
        assert_eq!(hub.snapshot()[0].remotes().count(), 0);
        assert!(hub.is_blocked(LAN));
    }

    const OTHER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 77));

    #[test]
    fn kick_tells_the_phone_first_and_never_the_deck() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("222222", Role::Deck, HOME).unwrap();
        let (id, mut remote) = hub.subscribe("222222", Role::Remote, LAN).unwrap();
        drain(&mut deck);
        hub.kick(id);
        let got = drain(&mut remote);
        assert_eq!(got.last(), Some(&json!({"t":"kicked"})));
        assert!(
            drain(&mut deck).iter().all(|m| m["t"] != "kicked"),
            "kicked goes to the phone only"
        );
        // 這支手機的通道在訊息送完之後就結束了
        assert!(matches!(
            remote.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn block_tells_the_phone_it_is_blocked() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("222223", Role::Deck, HOME).unwrap();
        let (_, mut remote) = hub.subscribe("222223", Role::Remote, LAN).unwrap();
        let (_, mut other) = hub.subscribe("222223", Role::Remote, OTHER).unwrap();
        drain(&mut deck);
        drain(&mut other);
        hub.block(LAN);
        assert_eq!(
            drain(&mut remote).last(),
            Some(&json!({"t":"kicked","blocked":true}))
        );
        assert!(drain(&mut deck).iter().all(|m| m["t"] != "kicked"));
        assert!(
            drain(&mut other).iter().all(|m| m["t"] != "kicked"),
            "other phones are untouched"
        );
        assert_eq!(
            hub.post_cmd("222223", json!({}), LAN),
            Err(Refusal::Blocked)
        );
    }

    #[test]
    fn kicked_phone_cannot_send_commands_and_is_not_blocked_for_it() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("333333", Role::Deck, HOME).unwrap();
        let (id, _remote) = hub.subscribe("333333", Role::Remote, LAN).unwrap();
        assert_eq!(hub.post_cmd("333333", json!({"t":"go"}), LAN), Ok(1));
        hub.kick(id);
        drain(&mut deck);
        for _ in 0..FAILURE_LIMIT * 2 {
            assert_eq!(
                hub.post_cmd("333333", json!({"t":"go"}), LAN),
                Err(Refusal::NotJoined)
            );
        }
        assert!(!hub.is_blocked(LAN), "not joined is not a wrong guess");
        assert!(drain(&mut deck).is_empty(), "the deck got nothing");
        // 重新連上就可以再送
        let (_, _again) = hub.subscribe("333333", Role::Remote, LAN).unwrap();
        assert_eq!(hub.post_cmd("333333", json!({"t":"go"}), LAN), Ok(1));
    }

    #[test]
    fn commands_need_a_joined_phone_but_not_from_this_computer() {
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("444444", Role::Deck, HOME).unwrap();
        let (_, _remote) = hub.subscribe("444444", Role::Remote, LAN).unwrap();
        drain(&mut deck);
        // 沒連線的 IP：被拒絕，而且不管試幾次都不會被封鎖
        for _ in 0..FAILURE_LIMIT * 2 {
            assert_eq!(
                hub.post_cmd("444444", json!({}), OTHER),
                Err(Refusal::NotJoined)
            );
        }
        assert!(!hub.is_blocked(OTHER));
        assert!(drain(&mut deck).is_empty());
        // 只連著別的配對碼也不行
        let (_, _d2) = hub.subscribe("444445", Role::Deck, HOME).unwrap();
        let (_, _r2) = hub.subscribe("444445", Role::Remote, OTHER).unwrap();
        assert_eq!(
            hub.post_cmd("444444", json!({}), OTHER),
            Err(Refusal::NotJoined)
        );
        // 簡報身分連著的不算手機
        let (_, _d3) = hub.subscribe("444444", Role::Deck, OTHER).unwrap();
        assert_eq!(
            hub.post_cmd("444444", json!({}), OTHER),
            Err(Refusal::NotJoined)
        );
        // 本機永遠可以
        assert_eq!(hub.post_cmd("444444", json!({}), HOME), Ok(2));
        // 不存在的碼仍然是猜錯
        assert_eq!(
            hub.post_cmd("999999", json!({}), OTHER),
            Err(Refusal::UnknownCode)
        );
    }

    #[test]
    fn idle_html_sessions_expire_but_powerpoint_ones_do_not() {
        let hub = Hub::with_idle_ttl(Duration::from_millis(60));
        let (id, _rx) = hub.subscribe("555551", Role::Deck, LAN).unwrap();
        let mut state = Map::new();
        state.insert("page".into(), 2.into());
        hub.post_state("555551", state);
        hub.unsubscribe("555551", id);
        assert!(hub.snapshot().is_empty(), "no connection, not listed");

        // 逾時之前還接得回來，狀態也還在
        let (rid, mut remote) = hub.subscribe("555551", Role::Remote, OTHER).unwrap();
        assert_eq!(drain(&mut remote)[0], json!({"t":"state","page":2}));
        hub.unsubscribe("555551", rid);

        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            hub.subscribe("555551", Role::Remote, OTHER).unwrap_err(),
            Refusal::UnknownCode
        );
        assert!(hub.lock().sessions.is_empty(), "session was removed");

        // 同一個碼重新建立，不會帶著舊狀態
        let (_, _deck) = hub.subscribe("555551", Role::Deck, LAN).unwrap();
        let (_, mut remote) = hub.subscribe("555551", Role::Remote, OTHER).unwrap();
        assert_eq!(drain(&mut remote), vec![json!({"t":"deck","online":true})]);

        // PowerPoint 的 Session 由 close 移除，不看逾時
        let (code, id, _rx) = hub.create_local(Kind::PowerPoint);
        hub.kick(id);
        std::thread::sleep(Duration::from_millis(150));
        assert!(hub.subscribe(&code, Role::Remote, OTHER).is_ok());
        hub.close(&code);
        assert_eq!(
            hub.subscribe(&code, Role::Remote, OTHER).unwrap_err(),
            Refusal::UnknownCode
        );
    }

    #[test]
    fn sessions_with_a_connection_never_expire() {
        let hub = Hub::with_idle_ttl(Duration::from_millis(30));
        let (_, _deck) = hub.subscribe("555552", Role::Deck, LAN).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(hub.snapshot().len(), 1);
        assert!(hub.subscribe("555552", Role::Remote, OTHER).is_ok());
    }

    #[test]
    fn old_failures_are_forgotten() {
        let hub = Hub::new();
        let _ = hub.subscribe("999999", Role::Remote, LAN);
        let Some(old) = Instant::now().checked_sub(FAILURE_WINDOW + Duration::from_secs(1)) else {
            return; // 電腦剛開機不到 10 分鐘，Instant 退不回去
        };
        hub.lock().failures.insert(OTHER, vec![old, old]);
        let _ = hub.snapshot();
        let inner = hub.lock();
        assert!(!inner.failures.contains_key(&OTHER), "expired record swept");
        assert!(inner.failures.contains_key(&LAN), "recent record kept");
    }

    #[test]
    fn deck_sessions_per_ip_and_total_are_capped() {
        let hub = Hub::new();
        let mut keep = Vec::new();
        for i in 0..MAX_SESSIONS_PER_IP {
            keep.push(
                hub.subscribe(&format!("60000{i}"), Role::Deck, LAN)
                    .unwrap(),
            );
        }
        for _ in 0..FAILURE_LIMIT * 2 {
            assert_eq!(
                hub.subscribe("600100", Role::Deck, LAN).unwrap_err(),
                Refusal::TooMany
            );
        }
        assert!(!hub.is_blocked(LAN), "too many is not a wrong guess");
        // 已經存在的配對碼還是可以連（手機、簡報重新整理）
        assert!(hub.subscribe("600000", Role::Deck, LAN).is_ok());
        assert!(hub.subscribe("600000", Role::Remote, OTHER).is_ok());
        // 別的 IP 不受影響；本機不受每 IP 上限限制
        assert!(hub.subscribe("600101", Role::Deck, OTHER).is_ok());
        for i in 0..10 {
            assert!(
                hub.subscribe(&format!("61000{i}"), Role::Deck, HOME)
                    .is_ok()
            );
        }
        drop(keep);

        // 總數上限：非本機被擋，本機（主持人）仍可建立
        let hub = Hub::new();
        for i in 0..MAX_SESSIONS {
            assert!(
                hub.subscribe(&format!("{}", 700_000 + i), Role::Deck, HOME)
                    .is_ok()
            );
        }
        assert_eq!(
            hub.subscribe("799999", Role::Deck, LAN).unwrap_err(),
            Refusal::TooMany
        );
        assert!(hub.subscribe("799998", Role::Deck, HOME).is_ok());
        assert!(hub.subscribe("700000", Role::Remote, LAN).is_ok());
    }

    #[test]
    fn note_miss_counts_and_blocks_but_exempts_local() {
        let hub = Hub::new();
        for _ in 0..FAILURE_LIMIT * 2 {
            hub.note_miss(HOME);
        }
        assert!(!hub.is_blocked(HOME));
        for _ in 0..FAILURE_LIMIT {
            hub.note_miss(LAN);
        }
        assert!(hub.is_blocked(LAN));
    }

    #[test]
    fn expired_sessions_free_their_slots() {
        let hub = Hub::with_idle_ttl(Duration::from_millis(30));
        for i in 0..MAX_SESSIONS_PER_IP {
            let (id, _) = hub
                .subscribe(&format!("80000{i}"), Role::Deck, LAN)
                .unwrap();
            hub.unsubscribe(&format!("80000{i}"), id);
        }
        std::thread::sleep(Duration::from_millis(80));
        assert!(hub.subscribe("800100", Role::Deck, LAN).is_ok());
    }

    #[test]
    fn post_state_does_not_create_sessions() {
        let hub = Hub::new();
        let mut state = Map::new();
        state.insert("page".into(), 1.into());
        hub.post_state("424242", state.clone());
        assert!(!hub.post_state_from("424242", state.clone(), HOME));
        assert!(!hub.post_state_from("424242", state, LAN));
        assert!(hub.lock().sessions.is_empty());
        assert_eq!(
            hub.subscribe("424242", Role::Remote, LAN).unwrap_err(),
            Refusal::UnknownCode
        );
    }

    #[test]
    fn local_sessions_have_fresh_codes() {
        let hub = Hub::new();
        let (a, _, _rx1) = hub.create_local(Kind::PowerPoint);
        let (b, _, _rx2) = hub.create_local(Kind::PowerPoint);
        assert!(is_code(&a) && is_code(&b) && a != b);
        assert!(!a.starts_with('0'));
        let (_, _remote) = hub.subscribe(&a, Role::Remote, LAN).unwrap();
        hub.close(&a);
        assert_eq!(hub.snapshot().len(), 1);
    }

    const LASER: fn() -> Value = || json!({"t":"laser","x":0.5,"y":0.25,"s":"g"});

    #[test]
    fn laser_is_forwarded_when_overlay_is_off() {
        let g = crate::pointer::test_guard(true, crate::pointer::test_monitors());
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("123456", Role::Deck, HOME).unwrap();
        let (_, _remote) = hub.subscribe("123456", Role::Remote, LAN).unwrap();
        drain(&mut deck);
        assert_eq!(hub.post_cmd("123456", LASER(), LAN), Ok(1));
        assert_eq!(drain(&mut deck), vec![LASER()]);
        assert!(g.shown().is_empty());
    }

    #[test]
    fn laser_goes_to_overlay_when_deck_is_local() {
        let g = crate::pointer::test_guard(true, crate::pointer::test_monitors());
        crate::pointer::set_html_overlay(Some(0));
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("123456", Role::Deck, HOME).unwrap();
        let (_, _remote) = hub.subscribe("123456", Role::Remote, LAN).unwrap();
        drain(&mut deck);
        assert_eq!(hub.post_cmd("123456", LASER(), LAN), Ok(1));
        assert!(drain(&mut deck).is_empty(), "laser must not reach the deck");
        assert_eq!(g.shown().len(), 1);
        // 其他指令照轉。
        for cmd in [
            json!({"t":"key","k":"ArrowRight"}),
            json!({"t":"pen","x":0.1,"y":0.2}),
            json!({"t":"go","n":3}),
        ] {
            assert_eq!(hub.post_cmd("123456", cmd.clone(), LAN), Ok(1));
            assert_eq!(drain(&mut deck), vec![cmd]);
        }
        assert!(g.shown().is_empty());
    }

    #[test]
    fn laser_is_forwarded_when_a_deck_is_not_local() {
        let g = crate::pointer::test_guard(true, crate::pointer::test_monitors());
        crate::pointer::set_html_overlay(Some(0));
        let hub = Hub::new();
        let other = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 30));
        let (_, mut local) = hub.subscribe("123456", Role::Deck, HOME).unwrap();
        let (_, mut far) = hub.subscribe("123456", Role::Deck, other).unwrap();
        let (_, _remote) = hub.subscribe("123456", Role::Remote, LAN).unwrap();
        drain(&mut local);
        drain(&mut far);
        assert_eq!(hub.post_cmd("123456", LASER(), LAN), Ok(2));
        assert_eq!(drain(&mut local), vec![LASER()]);
        assert_eq!(drain(&mut far), vec![LASER()]);
        assert!(g.shown().is_empty());
    }

    #[test]
    fn powerpoint_sessions_ignore_the_overlay_setting() {
        let g = crate::pointer::test_guard(true, crate::pointer::test_monitors());
        crate::pointer::set_html_overlay(Some(0));
        let hub = Hub::new();
        let (code, _, mut rx) = hub.create_local(Kind::PowerPoint);
        let (_, _remote) = hub.subscribe(&code, Role::Remote, LAN).unwrap();
        drain(&mut rx);
        assert_eq!(hub.post_cmd(&code, LASER(), LAN), Ok(1));
        assert_eq!(drain(&mut rx), vec![LASER()]);
        assert!(g.shown().is_empty());
    }

    #[test]
    fn laser_falls_back_to_deck_when_overlay_unavailable() {
        let g = crate::pointer::test_guard(false, crate::pointer::test_monitors());
        crate::pointer::set_html_overlay(Some(0));
        let hub = Hub::new();
        let (_, mut deck) = hub.subscribe("123456", Role::Deck, HOME).unwrap();
        let (_, _remote) = hub.subscribe("123456", Role::Remote, LAN).unwrap();
        drain(&mut deck);
        assert_eq!(hub.post_cmd("123456", LASER(), LAN), Ok(1));
        assert_eq!(drain(&mut deck), vec![LASER()]);
        assert!(g.shown().is_empty());
    }
}
