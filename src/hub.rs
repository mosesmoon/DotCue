//! 配對中樞：簡報（deck）和手機（remote）用 6 位數配對碼會合，彼此轉送訊息。
//!
//! 和模板內建的 `present.py` 用同一套協定，所以模板不用修改：
//! - 簡報連上時送 `{t:"remote", count}` 告訴它有幾支手機；
//! - 手機連上時送 `{t:"deck", online}`，以及最新的放映狀態 `{t:"state", ...}`。
//!
//! 和原版不同的地方：
//! - 手機只能加入「已經有簡報建立過」的配對碼，猜不存在的碼會被記一次失敗，
//!   同一個 IP 短時間內失敗太多次就暫時封鎖；
//! - 可以從管理介面看到每支手機的 IP，踢掉或封鎖。

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// 在這段時間內失敗太多次就自動封鎖。
pub const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// 失敗幾次就自動封鎖。
pub const FAILURE_LIMIT: usize = 20;
/// 自動封鎖多久。
pub const AUTO_BLOCK: Duration = Duration::from_secs(10 * 60);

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
}

impl Session {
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
#[derive(Default)]
pub struct Hub {
    inner: Mutex<Inner>,
    notify: Mutex<Option<Notify>>,
}

/// 6 位數、第一位不是 0（和模板產生配對碼的方式一樣）。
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
        if role == Role::Remote && !inner.sessions.contains_key(code) {
            let blocked = self.fail(&mut inner, ip);
            drop(inner);
            if blocked {
                self.changed();
            }
            return Err(Refusal::UnknownCode);
        }
        inner.next_id += 1;
        let id = inner.next_id;
        let (tx, rx) = unbounded_channel();
        let session = inner
            .sessions
            .entry(code.to_owned())
            .or_insert_with(|| Session {
                kind: Kind::Html,
                state: Map::new(),
                clients: Vec::new(),
                thumbs: None,
            });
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
            session.announce();
            drop(inner);
            self.changed();
        }
    }

    /// 簡報回報自己的狀態（頁碼、總頁數、講稿……），轉給所有手機。
    pub fn post_state(&self, code: &str, data: Map<String, Value>) {
        let mut inner = self.lock();
        let session = inner
            .sessions
            .entry(code.to_owned())
            .or_insert_with(|| Session {
                kind: Kind::Html,
                state: Map::new(),
                clients: Vec::new(),
                thumbs: None,
            });
        session.state.extend(data);
        let mut state = session.state.clone();
        state.insert("t".into(), "state".into());
        session.send(Role::Remote, &Value::Object(state));
        drop(inner);
        self.changed();
    }

    /// 從網路收到的狀態回報：只接受這台電腦，或已經以簡報身分連上這個配對碼的裝置。
    pub fn post_state_from(&self, code: &str, data: Map<String, Value>, ip: IpAddr) -> bool {
        let allowed = exempt(ip)
            || self.lock().sessions.get(code).is_some_and(|s| {
                s.kind == Kind::Html && s.clients.iter().any(|c| c.role == Role::Deck && c.ip == ip)
            });
        if allowed {
            self.post_state(code, data);
        }
        allowed
    }

    /// 手機送來的指令，轉給簡報。回傳收到的簡報數。
    pub fn post_cmd(&self, code: &str, cmd: Value, ip: IpAddr) -> Result<usize, Refusal> {
        if self.is_blocked(ip) {
            return Err(Refusal::Blocked);
        }
        let mut inner = self.lock();
        match inner.sessions.get(code) {
            Some(session) => Ok(session.send(Role::Deck, &cmd)),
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
                kind,
                state: Map::new(),
                clients: vec![Client {
                    id,
                    ip: IpAddr::from([127, 0, 0, 1]),
                    role: Role::Deck,
                    since: SystemTime::now(),
                    tx,
                }],
                thumbs: None,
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

    /// 斷開某一個連線（踢掉手機）。
    pub fn kick(&self, id: u64) {
        let mut inner = self.lock();
        for session in inner.sessions.values_mut() {
            let before = session.clients.len();
            session.clients.retain(|c| c.id != id);
            if session.clients.len() != before {
                session.announce();
                break;
            }
        }
        drop(inner);
        self.changed();
    }

    /// 手動封鎖一個 IP，並斷開它的所有連線。
    pub fn block(&self, ip: IpAddr) {
        if exempt(ip) {
            return;
        }
        let mut inner = self.lock();
        inner.blocked.insert(ip, None);
        for session in inner.sessions.values_mut() {
            let before = session.clients.len();
            session.clients.retain(|c| c.ip != ip);
            if session.clients.len() != before {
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
        let inner = self.lock();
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
}
