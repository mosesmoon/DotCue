//! 管理視窗：加入簡報、開始 PowerPoint 放映、看誰連進來、顯示 QR Code。

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::containers::menu::{MenuButton, MenuConfig};
use eframe::egui::{self, Color32, PopupCloseBehavior, RichText, Ui};
use serde::{Deserialize, Serialize};

use dotcue::hub::{Hub, Kind, SessionInfo};
use dotcue::net::{Library, Served, lan_ips};
use dotcue::ppt::{self, Controller, Phase, Source};
use dotcue::server::{self, Config, Running};
use dotcue::{overlay, pointer};

use crate::cli::{DeckKind, deck_kind};
use crate::fonts;

const SETTINGS_KEY: &str = "dotcue";
const THEME_KEY: &str = "theme";

/// 請求停止後，最多等這麼久才不再因為它擋住新的一場（背景執行緒卡在 PowerPoint 時）。
const STOP_PATIENCE: Duration = Duration::from_secs(15);
/// 放映等了這麼久還沒有手機連線，就顯示連線疑難提示。
const HELP_AFTER: Duration = Duration::from_secs(30);
/// PowerPoint 狀態列的錯誤訊息最多顯示幾個字，完整內容放在提示框。
const ERROR_CHARS: usize = 60;

const KICK_TIP: &str = "請這支手機離開；它重新掃描可以再連線。要徹底擋掉請用封鎖";

#[derive(Serialize, Deserialize)]
struct Saved {
    port: u16,
    lan: bool,
    open_browser: bool,
    decks: Vec<SavedDeck>,
    /// HTML 簡報是否使用覆蓋層指標（舊設定檔沒有這個欄位，預設關閉）。
    #[serde(default)]
    html_overlay: bool,
    /// 覆蓋層用的螢幕索引（從 0 起算；舊設定檔沒有這個欄位，預設為主螢幕）。
    #[serde(default)]
    overlay_monitor: usize,
}

#[derive(Serialize, Deserialize)]
struct SavedDeck {
    path: PathBuf,
    #[serde(default)]
    folder: bool,
}

struct Deck {
    path: PathBuf,
    kind: DeckKind,
    /// 也開放同資料夾的檔案（只對 HTML 有意義）。
    folder: bool,
    /// HTML 簡報的網址路徑。
    url: Option<String>,
}

impl Deck {
    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

enum Action {
    StartServer,
    StopServer,
    AddDialog(DeckKind),
    Add(Vec<PathBuf>),
    Remove(usize),
    SetFolder(usize, bool),
    OpenHtml(usize),
    StartPpt(Source),
    StopPpt,
    SetOverlay(bool, usize),
    Kick(u64),
    Block(IpAddr),
    Unblock(IpAddr),
    Select(String),
    Copy(String),
}

/// 已要求停止、等背景執行緒收尾的 PowerPoint 遙控。
struct Stopping {
    controller: Controller,
    since: Instant,
}

/// 一場放映從被管理視窗看到以來的連線狀況（用來判斷要不要顯示連線疑難提示）。
struct Waiting {
    since: Instant,
    /// 曾經有手機連上。
    connected: bool,
}

pub struct DotCue {
    hub: Arc<Hub>,
    library: Arc<Library>,
    server: Option<Running>,
    server_error: Option<String>,
    config: Config,
    /// 設定選單裡正在編輯、還沒套用的埠號。
    port_edit: u16,
    /// 設定選單裡正在編輯、還沒套用的「開放給同一個 Wi‑Fi」。
    lan_edit: bool,
    open_browser: bool,
    /// HTML 簡報使用覆蓋層指標。
    html_overlay: bool,
    /// 覆蓋層用的螢幕索引（從 0 起算）。
    overlay_monitor: usize,
    /// 覆蓋層是否可用（第一次用到才查，之後沿用）。
    overlay_ok: Option<bool>,
    decks: Vec<Deck>,
    ppt: Option<Controller>,
    /// 停止中的 PowerPoint 遙控；收尾完成（`is_finished`）才丟掉，介面不等它。
    stopping: Vec<Stopping>,
    /// 等舊的停止完成後才開始的下一場。
    pending_ppt: Option<Source>,
    /// 已經自動選取過的 PowerPoint 配對碼（每一場只自動選一次）。
    ppt_selected: Option<String>,
    waiting: HashMap<String, Waiting>,
    selected: Option<String>,
    qr_cache: HashMap<String, (usize, Vec<bool>)>,
    notice: Option<(String, bool, Instant)>,
    saved_theme: egui::ThemePreference,
}

fn theme_to_str(t: egui::ThemePreference) -> &'static str {
    match t {
        egui::ThemePreference::Dark => "dark",
        egui::ThemePreference::Light => "light",
        egui::ThemePreference::System => "system",
    }
}

fn theme_from_str(s: &str) -> Option<egui::ThemePreference> {
    match s {
        "dark" => Some(egui::ThemePreference::Dark),
        "light" => Some(egui::ThemePreference::Light),
        "system" => Some(egui::ThemePreference::System),
        _ => None,
    }
}

impl DotCue {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>) -> DotCue {
        fonts::install_cjk(&cc.egui_ctx);
        cc.egui_ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(8.0, 4.0);
        });
        let theme = cc
            .storage
            .and_then(|s| s.get_string(THEME_KEY))
            .and_then(|s| theme_from_str(&s))
            .unwrap_or(egui::ThemePreference::System);
        cc.egui_ctx.set_theme(theme);
        let saved: Option<Saved> = cc
            .storage
            .and_then(|s| s.get_string(SETTINGS_KEY))
            .and_then(|s| serde_json::from_str(&s).ok());

        let hub = Hub::new();
        let ctx = cc.egui_ctx.clone();
        hub.set_notify(move || ctx.request_repaint());

        let config = Config {
            port: saved.as_ref().map_or(server::DEFAULT_PORT, |s| s.port),
            lan: saved.as_ref().is_none_or(|s| s.lan),
        };
        let html_overlay = saved.as_ref().is_some_and(|s| s.html_overlay);
        let overlay_monitor = saved.as_ref().map_or(0, |s| s.overlay_monitor);
        let mut app = DotCue {
            hub,
            library: Arc::new(Library::default()),
            server: None,
            server_error: None,
            port_edit: config.port,
            lan_edit: config.lan,
            config,
            open_browser: saved.as_ref().is_none_or(|s| s.open_browser),
            html_overlay,
            overlay_monitor,
            overlay_ok: None,
            decks: Vec::new(),
            ppt: None,
            stopping: Vec::new(),
            pending_ppt: None,
            ppt_selected: None,
            waiting: HashMap::new(),
            selected: None,
            qr_cache: HashMap::new(),
            notice: None,
            saved_theme: theme,
        };
        if let Some(saved) = saved {
            for d in saved.decks {
                if d.path.is_file() {
                    app.add_deck(d.path, d.folder);
                }
            }
        }
        app.apply_overlay();
        app.start_server();
        app.add_files(files);
        app
    }

    /// 覆蓋層是否可用。第一次呼叫才會問（Windows 上會建立覆蓋層視窗），之後沿用。
    fn overlay_ok(&mut self) -> bool {
        *self.overlay_ok.get_or_insert_with(overlay::available)
    }

    /// 把「HTML 簡報使用覆蓋層」的設定交給 `pointer`。
    fn apply_overlay(&mut self) {
        let ok = self.html_overlay && self.overlay_ok();
        let count = if ok { overlay::monitors().len() } else { 0 };
        pointer::set_html_overlay(overlay_target(
            self.html_overlay,
            ok,
            self.overlay_monitor,
            count,
        ));
    }

    /// 要求目前的 PowerPoint 遙控停止，移到「停止中」清單，不在介面執行緒上等。
    fn retire_ppt(&mut self) {
        if let Some(c) = self.ppt.take() {
            c.request_stop();
            self.stopping.push(Stopping {
                controller: c,
                since: Instant::now(),
            });
        }
    }

    /// 還有停止中的遙控擋著新的一場（卡太久的不算）。
    fn stop_blocks(&self) -> bool {
        self.stopping
            .iter()
            .any(|s| s.since.elapsed() < STOP_PATIENCE)
    }

    /// 介面上要顯示「正在停止…」、停用放映按鈕。
    fn is_stopping(&self) -> bool {
        self.pending_ppt.is_some() || self.stop_blocks()
    }

    /// 每個畫面更新：丟掉收尾完成的遙控、啟動等著的下一場、自動選取新的放映。
    fn tick_ppt(&mut self) {
        // 丟掉的都已經結束，Drop 裡的 stop() 不會等
        self.stopping.retain(|s| !s.controller.is_finished());
        if !self.stop_blocks()
            && let Some(source) = self.pending_ppt.take()
            && self.server.is_some()
        {
            self.ppt_selected = None;
            self.ppt = Some(ppt::spawn(self.hub.clone(), source));
        }
        if let Some(c) = &self.ppt
            && let Phase::Running { code } = c.phase()
            && self.ppt_selected.as_deref() != Some(code.as_str())
        {
            self.selected = Some(code.clone());
            self.ppt_selected = Some(code);
        }
    }

    /// 記錄每場放映的等待時間與是否有手機連上過，並清掉已經消失的放映。
    fn track_waiting(&mut self, list: &[SessionInfo]) {
        self.waiting
            .retain(|code, _| list.iter().any(|s| &s.code == code));
        for s in list {
            let w = self
                .waiting
                .entry(s.code.clone())
                .or_insert_with(|| Waiting {
                    since: Instant::now(),
                    connected: false,
                });
            if s.remotes().next().is_some() {
                w.connected = true;
            }
        }
    }

    fn note(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some((text.into(), error, Instant::now()));
    }

    fn start_server(&mut self) {
        self.server = None;
        match server::start(self.hub.clone(), self.library.clone(), &self.config) {
            Ok(r) => {
                if r.port != self.config.port {
                    let msg = format!("埠號 {} 已被占用，改用 {}", self.config.port, r.port);
                    self.note(msg, false);
                }
                self.server = Some(r);
                self.server_error = None;
            }
            Err(e) => self.server_error = Some(format!("無法啟動伺服器：{e}")),
        }
    }

    fn add_deck(&mut self, path: PathBuf, folder: bool) -> bool {
        let Some(kind) = deck_kind(&path) else {
            return false;
        };
        let path = std::path::absolute(&path).unwrap_or(path);
        if self.decks.iter().any(|d| d.path == path) {
            return true;
        }
        let url = (kind == DeckKind::Html).then(|| {
            self.library.add(Served {
                path: path.clone(),
                folder,
            })
        });
        self.decks.push(Deck {
            path,
            kind,
            folder,
            url,
        });
        true
    }

    fn add_files(&mut self, files: Vec<PathBuf>) {
        let mut skipped = Vec::new();
        let mut missing = Vec::new();
        let name = |f: &PathBuf| {
            f.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        for f in files {
            if !f.is_file() {
                missing.push(name(&f));
            } else if !self.add_deck(f.clone(), false) {
                skipped.push(name(&f));
            }
        }
        if !missing.is_empty() {
            self.note(format!("找不到檔案：{}", missing.join("、")), true);
        } else if !skipped.is_empty() {
            self.note(
                format!(
                    "不支援的檔案：{}（只支援 .html 和 PowerPoint）",
                    skipped.join("、")
                ),
                true,
            );
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::StartServer => self.start_server(),
            Action::StopServer => {
                self.pending_ppt = None;
                self.retire_ppt();
                if let Some(s) = self.server.take() {
                    s.stop();
                }
            }
            Action::AddDialog(kind) => {
                let dialog = rfd::FileDialog::new();
                let dialog = match kind {
                    DeckKind::Html => dialog.add_filter("HTML 簡報", &["html", "htm"]),
                    DeckKind::PowerPoint => dialog.add_filter(
                        "PowerPoint",
                        &["pptx", "ppt", "pptm", "ppsx", "pps", "ppsm"],
                    ),
                };
                if let Some(files) = dialog.pick_files() {
                    self.add_files(files);
                }
            }
            Action::Add(files) => self.add_files(files),
            Action::Remove(i) => {
                let deck = self.decks.remove(i);
                self.library.remove(&deck.path);
                let source = Source::Open(deck.path.clone());
                if self.pending_ppt.as_ref() == Some(&source) {
                    self.pending_ppt = None;
                }
                if self.ppt.as_ref().is_some_and(|c| c.source == source) {
                    self.retire_ppt();
                }
            }
            Action::SetFolder(i, folder) => {
                let deck = &mut self.decks[i];
                deck.folder = folder;
                deck.url = Some(self.library.add(Served {
                    path: deck.path.clone(),
                    folder,
                }));
            }
            Action::OpenHtml(i) => {
                let (Some(server), Some(url)) = (&self.server, &self.decks[i].url) else {
                    return;
                };
                if let Err(e) = opener::open_browser(server.local_url(url)) {
                    self.note(format!("無法打開瀏覽器：{e}"), true);
                }
            }
            Action::StartPpt(source) => {
                if self.is_stopping() {
                    return;
                }
                if let Some(c) = self.ppt.as_ref().filter(|c| c.is_active()) {
                    let msg = stopped_notice(&c.source);
                    self.note(msg, false);
                }
                self.retire_ppt();
                // 舊的收尾完成之後才開始新的一場，兩邊不會同時動 PowerPoint
                self.pending_ppt = Some(source);
                self.tick_ppt();
            }
            Action::StopPpt => {
                self.pending_ppt = None;
                self.retire_ppt();
            }
            Action::SetOverlay(on, monitor) => {
                self.html_overlay = on;
                self.overlay_monitor = monitor;
                self.apply_overlay();
            }
            Action::Kick(id) => self.hub.kick(id),
            Action::Block(ip) => {
                self.hub.block(ip);
                self.note(format!("已封鎖 {ip}"), false);
            }
            Action::Unblock(ip) => self.hub.unblock(ip),
            Action::Select(code) => self.selected = Some(code),
            Action::Copy(text) => {
                ctx.copy_text(text);
                self.note("已複製網址", false);
            }
        }
    }

    fn qr(&mut self, text: &str) -> Option<(usize, Vec<bool>)> {
        if !self.qr_cache.contains_key(text) {
            let modules = dotcue::qr::modules(text)?;
            if self.qr_cache.len() > 32 {
                self.qr_cache.clear();
            }
            self.qr_cache.insert(text.to_owned(), modules);
        }
        self.qr_cache.get(text).cloned()
    }

    /// 手機遙控頁的網址（有配對碼就帶上）。第一個是最可能連得到的區域網路 IP。
    fn remote_urls(&self, code: Option<&str>) -> Vec<String> {
        let hash = code.map(|c| format!("#{c}")).unwrap_or_default();
        self.server
            .as_ref()
            .map(|s| s.lan_urls(&format!("/remote{hash}")))
            .unwrap_or_default()
    }

    fn save_settings(&self, storage: &mut dyn eframe::Storage) {
        let saved = Saved {
            port: self.config.port,
            lan: self.config.lan,
            open_browser: self.open_browser,
            html_overlay: self.html_overlay,
            overlay_monitor: self.overlay_monitor,
            decks: self
                .decks
                .iter()
                .map(|d| SavedDeck {
                    path: d.path.clone(),
                    folder: d.folder,
                })
                .collect(),
        };
        if let Ok(json) = serde_json::to_string(&saved) {
            storage.set_string(SETTINGS_KEY, json);
        }
    }

    // ---------------------------------------------------------------- panels

    fn top_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("DotCue").strong());
            ui.separator();
            match &self.server {
                Some(s) => {
                    ui.label(RichText::new("●").color(Color32::from_rgb(48, 209, 88)));
                    let where_ = if s.lan {
                        lan_ips()
                            .first()
                            .map(|ip| format!("區域網路 {ip}"))
                            .unwrap_or_else(|| "找不到區域網路連線".into())
                    } else {
                        "只限這台電腦".into()
                    };
                    ui.label(format!("執行中 · 埠 {} · {where_}", s.port));
                    if ui
                        .button("停止")
                        .on_hover_text("停止伺服器，中斷所有手機")
                        .clicked()
                    {
                        actions.push(Action::StopServer);
                    }
                }
                None => {
                    ui.label(RichText::new("●").color(ui.visuals().error_fg_color));
                    ui.label("已停止");
                    if ui.button("啟動").clicked() {
                        actions.push(Action::StartServer);
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // 設定選單要編輯好幾個值再按「套用」，所以點選單內部時不要自動關閉
                MenuButton::new("⚙ 設定")
                    .config(
                        MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside),
                    )
                    .ui(ui, |ui| self.settings_menu(ui, actions));
                ui.separator();
                theme_switch(ui);
            });
        });
        if let Some(s) = &self.server
            && let Some((text, warn)) = remote_motion_status(s.lan, s.https_port)
        {
            let text = RichText::new(text).small();
            ui.label(if warn {
                text.color(ui.visuals().warn_fg_color)
            } else {
                text.weak()
            });
        }
    }

    fn settings_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.set_min_width(300.0);
        ui.horizontal(|ui| {
            ui.label("埠號");
            ui.add(egui::DragValue::new(&mut self.port_edit).range(1024..=65535));
        });
        ui.checkbox(&mut self.lan_edit, "開放給同一個 Wi‑Fi 的手機")
            .on_hover_text("關閉後只有這台電腦連得到，手機無法遙控。按「套用」才會生效");
        ui.checkbox(&mut self.open_browser, "加入 HTML 簡報後自動用瀏覽器打開");
        self.overlay_settings(ui, actions);
        let pending = self.lan_edit != self.config.lan || self.port_edit != self.config.port;
        ui.add_space(4.0);
        if ui
            .add_enabled(
                pending || self.server.is_none(),
                egui::Button::new("套用並重新啟動伺服器"),
            )
            .on_hover_text("正在連線的手機需要重新掃描")
            .clicked()
        {
            self.config.port = self.port_edit;
            self.config.lan = self.lan_edit;
            actions.push(Action::StartServer);
            ui.close();
        }
    }

    /// 「HTML 簡報使用覆蓋層指標」與螢幕選擇；變更立刻生效並存檔。
    fn overlay_settings(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.separator();
        let ok = self.overlay_ok();
        let monitors = if ok { overlay::monitors() } else { Vec::new() };
        let current = effective_monitor(self.overlay_monitor, monitors.len());
        let (on, monitor) = (self.html_overlay, self.overlay_monitor);
        ui.add_enabled_ui(ok, |ui| {
            let mut checked = on && ok;
            if ui
                .checkbox(&mut checked, "HTML 簡報使用覆蓋層指標")
                .on_hover_text(
                    "手機的雷射筆由 DotCue 直接畫在螢幕上，不經過瀏覽器（只用於本機的 HTML 簡報）",
                )
                .changed()
            {
                actions.push(Action::SetOverlay(checked, monitor));
            }
            ui.add_enabled_ui(on && ok, |ui| {
                ui.horizontal(|ui| {
                    ui.label("螢幕");
                    let text = monitors.get(current).map_or_else(
                        || "（找不到螢幕）".to_owned(),
                        |m| monitor_label(current, m.primary, m.rect.w, m.rect.h),
                    );
                    egui::ComboBox::from_id_salt("overlay_monitor")
                        .selected_text(text)
                        .show_ui(ui, |ui| {
                            for (i, m) in monitors.iter().enumerate() {
                                let label = monitor_label(i, m.primary, m.rect.w, m.rect.h);
                                if ui.selectable_label(i == current, label).clicked() {
                                    actions.push(Action::SetOverlay(on, i));
                                }
                            }
                        });
                });
            });
        });
        let note = if ok {
            "瀏覽器全螢幕時位置最準"
        } else if cfg!(windows) {
            "無法建立覆蓋層視窗，這個功能暫時用不了"
        } else {
            "只支援 Windows"
        };
        ui.label(RichText::new(note).small().weak());
        ui.separator();
    }

    fn deck_list(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.add_space(6.0);
        ui.heading("簡報");
        ui.horizontal(|ui| {
            if ui.button("＋ HTML 簡報…").clicked() {
                actions.push(Action::AddDialog(DeckKind::Html));
            }
            if ui.button("＋ PowerPoint…").clicked() {
                actions.push(Action::AddDialog(DeckKind::PowerPoint));
            }
        });
        ui.label(RichText::new("也可以把檔案拖進這個視窗").small().weak());
        ui.separator();

        let ppt_source = self
            .ppt
            .as_ref()
            .filter(|c| c.is_active())
            .map(|c| c.source.clone());
        let server_up = self.server.is_some();
        let stopping = self.is_stopping();
        egui::ScrollArea::vertical().auto_shrink([false, true]).max_height(ui.available_height() - 110.0).show(ui, |ui| {
            if self.decks.is_empty() {
                ui.label(RichText::new("還沒有簡報。").weak());
            }
            for (i, deck) in self.decks.iter().enumerate() {
                ui.horizontal(|ui| {
                    let (icon, tip) = match deck.kind {
                        DeckKind::Html => ("🌐", "HTML 簡報"),
                        DeckKind::PowerPoint => ("📊", "PowerPoint"),
                    };
                    ui.label(icon).on_hover_text(tip);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("⋯", |ui| {
                            if deck.kind == DeckKind::Html {
                                let mut folder = deck.folder;
                                if ui
                                    .checkbox(&mut folder, "也開放同資料夾的檔案")
                                    .on_hover_text("簡報引用旁邊的圖片、影片時才需要。同一個 Wi‑Fi 的人都讀得到這個資料夾。")
                                    .changed()
                                {
                                    actions.push(Action::SetFolder(i, folder));
                                }
                                if let (Some(url), true) = (&deck.url, server_up)
                                    && ui.button("複製網址").clicked()
                                    && let Some(s) = &self.server
                                {
                                    actions.push(Action::Copy(s.local_url(url)));
                                    ui.close();
                                }
                            }
                            if ui.button("從清單移除").clicked() {
                                actions.push(Action::Remove(i));
                                ui.close();
                            }
                        });
                        match deck.kind {
                            DeckKind::Html => {
                                if ui
                                    .add_enabled(server_up, egui::Button::new("開啟"))
                                    .on_hover_text("用瀏覽器打開，再按 M 顯示 QR Code")
                                    .clicked()
                                {
                                    actions.push(Action::OpenHtml(i));
                                }
                            }
                            DeckKind::PowerPoint => {
                                let mine = ppt_source.as_ref() == Some(&Source::Open(deck.path.clone()));
                                if mine {
                                    if ui.button("停止").on_hover_text("停止遙控（不會關掉 PowerPoint）").clicked() {
                                        actions.push(Action::StopPpt);
                                    }
                                } else if ui
                                    .add_enabled(
                                        server_up && ppt::SUPPORTED && !stopping,
                                        egui::Button::new("放映"),
                                    )
                                    .on_hover_text("用 PowerPoint 打開並開始放映")
                                    .on_disabled_hover_text(unavailable_tip(server_up, stopping))
                                    .clicked()
                                {
                                    actions.push(Action::StartPpt(Source::Open(deck.path.clone())));
                                }
                            }
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(deck.name()).truncate())
                                .on_hover_text(deck.path.display().to_string());
                        });
                    });
                });
            }
        });

        ui.separator();
        let attached = ppt_source.as_ref() == Some(&Source::Attach);
        if attached {
            if ui.button("停止遙控目前的 PowerPoint 放映").clicked() {
                actions.push(Action::StopPpt);
            }
        } else if ui
            .add_enabled(
                server_up && ppt::SUPPORTED && !stopping,
                egui::Button::new("📊 接手 PowerPoint 目前的放映"),
            )
            .on_hover_text("PowerPoint 已經在放映時，直接用手機遙控它")
            .on_disabled_hover_text(unavailable_tip(server_up, stopping))
            .clicked()
        {
            actions.push(Action::StartPpt(Source::Attach));
        }
        if stopping {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在停止…");
            });
        } else if let Some(c) = &self.ppt {
            let phase = c.phase();
            let failure = match &phase {
                Phase::Failed(e) => Some(e.clone()),
                _ => None,
            };
            match phase {
                Phase::Starting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在連接 PowerPoint…");
                    });
                }
                Phase::Running { code } => {
                    ui.label(format!("PowerPoint 放映中 · 配對碼 {code}"));
                }
                Phase::Ended => {
                    ui.label(RichText::new("PowerPoint 放映已結束").weak());
                }
                Phase::Failed(e) => {
                    long_label(ui, "", &e, ui.visuals().error_fg_color);
                }
            }
            if let Some(e) = c.last_error()
                && failure.as_ref() != Some(&e)
            {
                long_label(ui, "最近的錯誤：", &e, ui.visuals().warn_fg_color);
            }
        }
    }

    fn sessions(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(server) = &self.server else {
            ui.vertical_centered(|ui| {
                ui.add_space(80.0);
                ui.heading("伺服器已停止");
                if let Some(e) = &self.server_error {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                }
                if ui.button("啟動伺服器").clicked() {
                    actions.push(Action::StartServer);
                }
            });
            return;
        };
        let lan = server.lan;
        let list = self.hub.snapshot();
        if self
            .selected
            .as_ref()
            .is_none_or(|c| !list.iter().any(|s| &s.code == c))
        {
            self.selected = list.first().map(|s| s.code.clone());
        }

        self.track_waiting(&list);
        if list.is_empty() {
            self.getting_started(ui, lan);
            return;
        }

        let selected = self.selected.clone();
        let wide = ui.available_width() > 640.0;
        let show_list = |ui: &mut Ui, actions: &mut Vec<Action>| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for s in &list {
                        session_card(ui, s, selected.as_deref() == Some(&s.code), actions);
                        ui.add_space(6.0);
                    }
                });
        };
        if wide {
            ui.columns(2, |cols| {
                show_list(&mut cols[0], actions);
                if let Some(s) = list.iter().find(|s| Some(&s.code) == selected.as_ref()) {
                    self.pairing(&mut cols[1], s, lan, actions);
                }
            });
        } else {
            if let Some(s) = list.iter().find(|s| Some(&s.code) == selected.as_ref()) {
                self.pairing(ui, s, lan, actions);
                ui.separator();
            }
            show_list(ui, actions);
        }
    }

    fn getting_started(&mut self, ui: &mut Ui, lan: bool) {
        ui.add_space(12.0);
        ui.heading("開始遙控");
        ui.add_space(4.0);
        ui.label("1. 在左邊加入簡報。");
        ui.label("2. HTML 簡報按「開啟」，在瀏覽器裡按 M；PowerPoint 按「放映」。");
        ui.label("3. 用手機相機掃描 QR Code。手機和電腦要連同一個 Wi‑Fi。");
        ui.add_space(12.0);
        if !lan {
            ui.label(
                RichText::new("目前只開放給這台電腦，手機連不到。到「⚙ 設定」開啟「開放給同一個 Wi‑Fi 的手機」。")
                    .color(ui.visuals().warn_fg_color),
            );
            return;
        }
        let urls = self.remote_urls(None);
        let Some(url) = urls.first().cloned() else {
            ui.label(
                RichText::new("找不到區域網路連線，請確認電腦已連上 Wi‑Fi。")
                    .color(ui.visuals().warn_fg_color),
            );
            return;
        };
        ui.label("已經知道配對碼的話，也可以掃這個 QR Code 再輸入：");
        if let Some(q) = self.qr(&url) {
            qr_widget(ui, &q, 180.0);
        }
        ui.label(RichText::new(url).monospace());
    }

    fn pairing(&mut self, ui: &mut Ui, s: &SessionInfo, lan: bool, actions: &mut Vec<Action>) {
        ui.vertical_centered(|ui| {
            ui.add_space(4.0);
            ui.label(
                RichText::new(if s.title.is_empty() {
                    "簡報"
                } else {
                    &s.title
                })
                .strong(),
            );
            ui.label(
                RichText::new(spaced(&s.code))
                    .size(34.0)
                    .monospace()
                    .strong(),
            );
            ui.label(RichText::new("配對碼").weak());
            ui.add_space(6.0);
            if !lan {
                ui.label(
                    RichText::new("目前只開放給這台電腦，手機連不到。")
                        .color(ui.visuals().warn_fg_color),
                );
                return;
            }
            let urls = self.remote_urls(Some(&s.code));
            let Some(url) = urls.first().cloned() else {
                ui.label(RichText::new("找不到區域網路連線。").color(ui.visuals().warn_fg_color));
                return;
            };
            let side = (ui.available_width() - 24.0).clamp(140.0, 280.0);
            if let Some(q) = self.qr(&url) {
                qr_widget(ui, &q, side);
            }
            ui.label("用手機相機掃描");
            if ui
                .link(RichText::new(&url).monospace())
                .on_hover_text("點一下複製")
                .clicked()
            {
                actions.push(Action::Copy(url.clone()));
            }
            if urls.len() > 1 {
                ui.collapsing("掃了打不開？試試其他網址", |ui| {
                    for u in &urls[1..] {
                        if ui.link(RichText::new(u).monospace()).clicked() {
                            actions.push(Action::Copy(u.clone()));
                        }
                    }
                });
            }
            if self
                .waiting
                .get(&s.code)
                .is_some_and(|w| show_connect_help(lan, w.since.elapsed(), w.connected))
            {
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(connect_help_text(cfg!(windows)))
                            .small()
                            .weak(),
                    )
                    .wrap(),
                );
            }
        });
    }

    fn bottom_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            let blocked = self.hub.blocked();
            ui.menu_button(format!("封鎖名單（{}）", blocked.len()), |ui| {
                ui.set_min_width(260.0);
                if blocked.is_empty() {
                    ui.label(RichText::new("沒有被封鎖的裝置").weak());
                }
                for b in &blocked {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(b.ip.to_string()).monospace());
                        match b.until {
                            None => ui.label(RichText::new("手動封鎖").weak()),
                            Some(t) => ui.label(
                                RichText::new(format!(
                                    "猜錯太多次，{} 分鐘後解除",
                                    t.saturating_duration_since(Instant::now()).as_secs() / 60 + 1
                                ))
                                .weak(),
                            ),
                        };
                        if ui.button("解除").clicked() {
                            actions.push(Action::Unblock(b.ip));
                        }
                    });
                }
            });
            if let Some((text, error, at)) = &self.notice {
                if at.elapsed() < Duration::from_secs(6) {
                    let color = if *error {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    ui.label(RichText::new(text).color(color));
                } else {
                    self.notice = None;
                }
            }
        });
    }
}

impl eframe::App for DotCue {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();
        self.tick_ppt();

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            actions.push(Action::Add(dropped));
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui, &mut actions);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("bottom").show(ui, |ui| {
            ui.add_space(2.0);
            self.bottom_bar(ui, &mut actions);
        });
        egui::Panel::left("decks")
            .resizable(true)
            .default_size(340.0)
            .min_size(260.0)
            .show(ui, |ui| self.deck_list(ui, &mut actions));
        egui::CentralPanel::default().show(ui, |ui| self.sessions(ui, &mut actions));

        let added_html = actions
            .iter()
            .any(|a| matches!(a, Action::Add(_) | Action::AddDialog(DeckKind::Html)));
        let before = self.decks.len();
        let mut changed = false;
        for action in actions {
            changed |= matches!(
                action,
                Action::Add(_)
                    | Action::AddDialog(_)
                    | Action::Remove(_)
                    | Action::SetFolder(..)
                    | Action::SetOverlay(..)
                    | Action::StartServer
            );
            self.apply(&ctx, action);
        }
        if added_html && self.open_browser && self.decks.len() > before {
            for i in before..self.decks.len() {
                if self.decks[i].kind == DeckKind::Html {
                    self.apply(&ctx, Action::OpenHtml(i));
                    break;
                }
            }
        }

        // 設定和主題一改就存（eframe 的自動儲存要等到下次重畫才會發生）
        let theme = ctx.options(|o| o.theme_preference);
        if (changed || theme != self.saved_theme)
            && let Some(storage) = frame.storage_mut()
        {
            storage.set_string(THEME_KEY, theme_to_str(theme).to_owned());
            self.save_settings(storage);
            storage.flush();
            self.saved_theme = theme;
        }
        // PowerPoint 的狀態和手機的連線時間要定時更新；停止中要更常看，狀態才跟得上
        let fast = self.is_stopping()
            || self
                .ppt
                .as_ref()
                .is_some_and(|c| c.phase() == Phase::Starting);
        ctx.request_repaint_after(Duration::from_millis(if fast { 100 } else { 1000 }));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(THEME_KEY, theme_to_str(self.saved_theme).to_owned());
        self.save_settings(storage);
    }

    fn on_exit(&mut self) {
        // 視窗關閉時才會等：讓背景執行緒把收尾做完
        self.pending_ppt = None;
        if let Some(mut c) = self.ppt.take() {
            c.stop();
        }
        for mut s in self.stopping.drain(..) {
            s.controller.stop();
        }
        if let Some(s) = self.server.take() {
            s.stop();
        }
    }
}

// -------------------------------------------------------------------- helpers

fn session_card(ui: &mut Ui, s: &SessionInfo, selected: bool, actions: &mut Vec<Action>) {
    let stroke = if selected {
        egui::Stroke::new(2.0, ui.visuals().selection.stroke.color)
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    let response = egui::Frame::group(ui.style())
        .stroke(stroke)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let kind = match s.kind {
                    Kind::Html => "HTML",
                    Kind::PowerPoint => "PowerPoint",
                };
                ui.label(RichText::new(kind).small().strong());
                let title = if s.title.is_empty() {
                    "（未命名）"
                } else {
                    &s.title
                };
                ui.add(egui::Label::new(RichText::new(title).strong()).truncate());
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("配對碼 {}", s.code));
                if s.pages > 0 {
                    ui.label(format!("· 第 {} / {} 頁", s.page, s.pages));
                }
                if s.blank {
                    ui.label("· 黑屏中");
                }
                if s.decks == 0 {
                    ui.label(RichText::new("· 簡報已關閉").color(ui.visuals().warn_fg_color));
                }
            });
            let remotes: Vec<_> = s.remotes().collect();
            if remotes.is_empty() {
                ui.label(RichText::new("還沒有手機連線").weak());
            }
            for c in remotes {
                ui.horizontal(|ui| {
                    ui.label("📱");
                    ui.label(RichText::new(c.ip.to_string()).monospace());
                    ui.label(RichText::new(since(c.since)).weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("封鎖")
                            .on_hover_text("中斷這台裝置，之後也不讓它連線")
                            .clicked()
                        {
                            actions.push(Action::Block(c.ip));
                        }
                        if ui.button("中斷").on_hover_text(KICK_TIP).clicked() {
                            actions.push(Action::Kick(c.id));
                        }
                    });
                });
            }
        })
        .response;
    if response.interact(egui::Sense::click()).clicked() {
        actions.push(Action::Select(s.code.clone()));
    }
}

fn since(t: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(t)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match secs {
        0..60 => "剛連線".to_owned(),
        60..3600 => format!("連線 {} 分鐘", secs / 60),
        _ => format!("連線 {} 小時 {} 分", secs / 3600, secs % 3600 / 60),
    }
}

/// 長訊息的單行顯示：截斷後放進標籤，完整內容放在滑鼠停留的提示框。
fn long_label(ui: &mut Ui, prefix: &str, text: &str, color: Color32) {
    let short = format!("{prefix}{}", shorten(text, ERROR_CHARS));
    ui.add(egui::Label::new(RichText::new(short).color(color)).wrap())
        .on_hover_text(text);
}

/// PowerPoint 按鈕停用時的說明。
fn unavailable_tip(server_up: bool, stopping: bool) -> &'static str {
    if !ppt::SUPPORTED {
        "PowerPoint 遙控只支援 Windows"
    } else if stopping {
        "正在停止上一場遙控，請稍候"
    } else if !server_up {
        "請先啟動伺服器"
    } else {
        ""
    }
}

/// 把訊息壓成一行並截斷到 `max` 個字（以字元計，不是位元組），超過的用「…」代替。
fn shorten(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut out: String = one_line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 換成另一場 PowerPoint 時，提示列告知前一場已停止遙控。
fn stopped_notice(source: &Source) -> String {
    match source {
        Source::Open(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            format!("已停止遙控「{name}」")
        }
        Source::Attach => "已停止遙控目前的 PowerPoint 放映".to_owned(),
    }
}

/// 體感（HTTPS）遙控的狀態文字，以及是否要用警告色。只開本機時不顯示。
fn remote_motion_status(lan: bool, https_port: Option<u16>) -> Option<(String, bool)> {
    match https_port {
        Some(port) => Some((format!("體感遙控：已開啟（埠 {port}）"), false)),
        None if lan => Some(("體感遙控：無法開啟加密連線".to_owned(), true)),
        None => None,
    }
}

/// 螢幕下拉選單的文字，例如「螢幕 1（主螢幕）3840×2160」。`index` 從 0 起算。
fn monitor_label(index: usize, primary: bool, width: i32, height: i32) -> String {
    let main = if primary { "（主螢幕）" } else { " " };
    format!("螢幕 {}{main}{width}×{height}", index + 1)
}

/// 設定檔存的螢幕索引超出目前的螢幕數時，改用第 0 個（主螢幕）。
fn effective_monitor(index: usize, count: usize) -> usize {
    if index < count { index } else { 0 }
}

/// 要交給 `pointer::set_html_overlay` 的值：關閉或不支援為 `None`。
fn overlay_target(enabled: bool, available: bool, index: usize, count: usize) -> Option<usize> {
    (enabled && available).then(|| effective_monitor(index, count))
}

/// 要不要顯示連線疑難提示：開放區域網路、放映等了一陣子還沒有手機連上過。
fn show_connect_help(lan: bool, waited: Duration, connected: bool) -> bool {
    lan && !connected && waited >= HELP_AFTER
}

/// 連線疑難提示。防火牆那一點只有 Windows 有。
fn connect_help_text(windows: bool) -> String {
    let mut steps = vec![
        "確認手機和電腦連同一個 Wi‑Fi（手機請關閉 VPN）",
        "把電腦的 Wi‑Fi 中斷再重新連線",
    ];
    if windows {
        steps.push("在 Windows 防火牆允許 DotCue（私人網路）");
    }
    steps.push("仍然不行時，可改用手機熱點");
    let numbered: String = steps
        .iter()
        .zip(['①', '②', '③', '④'])
        .map(|(step, mark)| format!("{mark}{step}"))
        .collect();
    format!("手機打不開？{numbered}")
}

/// 「123456」顯示成「123 456」，比較好念。
fn spaced(code: &str) -> String {
    if code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_owned()
    }
}

/// 畫 QR Code：白底、四格空白邊。深色主題下也維持白底黑點，手機才掃得到。
fn qr_widget(ui: &mut Ui, (width, cells): &(usize, Vec<bool>), side: f32) {
    let quiet = 4;
    let total = *width + quiet * 2;
    let cell = (side / total as f32).floor().max(1.0);
    let size = cell * total as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, Color32::WHITE);
    for (i, dark) in cells.iter().enumerate() {
        if *dark {
            let (x, y) = (i % width + quiet, i / width + quiet);
            let min = rect.min + egui::vec2(x as f32 * cell, y as f32 * cell);
            painter.rect_filled(
                egui::Rect::from_min_size(min, egui::vec2(cell, cell)),
                0.0,
                Color32::BLACK,
            );
        }
    }
}

fn theme_switch(ui: &mut Ui) {
    use egui::ThemePreference as T;
    let current = ui.ctx().options(|o| o.theme_preference);
    // 由右往左排：最後加的在最左邊
    for (pref, label, tip) in [
        (T::System, "💻 自動", "跟隨作業系統的深淺色設定"),
        (T::Light, "☀ 淺色", "淺色主題"),
        (T::Dark, "🌙 深色", "深色主題"),
    ] {
        if ui
            .selectable_label(current == pref, label)
            .on_hover_text(tip)
            .clicked()
        {
            ui.ctx().set_theme(pref);
        }
    }
    ui.label("主題：");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_round_trip() {
        use egui::ThemePreference as T;
        for t in [T::Dark, T::Light, T::System] {
            assert_eq!(theme_from_str(theme_to_str(t)), Some(t));
        }
        assert_eq!(theme_from_str("x"), None);
    }

    #[test]
    fn shorten_counts_chars_not_bytes() {
        assert_eq!(shorten("短訊息", 10), "短訊息");
        assert_eq!(shorten("一二三四五六七八九十", 10), "一二三四五六七八九十");
        assert_eq!(shorten("一二三四五六七八九十甲", 10), "一二三四五六七八九…");
        assert_eq!(shorten("abcdef", 4), "abc…");
        // 換行與連續空白壓成一個空格
        assert_eq!(shorten("第一行\r\n  第二行\n", 20), "第一行 第二行");
        assert_eq!(shorten("", 5), "");
        assert_eq!(shorten("abc", 0), "…");
    }

    #[test]
    fn notice_names_the_stopped_show() {
        assert_eq!(
            stopped_notice(&Source::Open(PathBuf::from("D:/簡報/季報.pptx"))),
            "已停止遙控「季報.pptx」"
        );
        assert_eq!(
            stopped_notice(&Source::Attach),
            "已停止遙控目前的 PowerPoint 放映"
        );
    }

    #[test]
    fn motion_status_text() {
        assert_eq!(
            remote_motion_status(true, Some(8766)),
            Some(("體感遙控：已開啟（埠 8766）".to_owned(), false))
        );
        assert_eq!(
            remote_motion_status(true, None),
            Some(("體感遙控：無法開啟加密連線".to_owned(), true))
        );
        assert_eq!(remote_motion_status(false, None), None);
    }

    #[test]
    fn monitor_options() {
        assert_eq!(
            monitor_label(0, true, 3840, 2160),
            "螢幕 1（主螢幕）3840×2160"
        );
        assert_eq!(monitor_label(1, false, 1920, 1080), "螢幕 2 1920×1080");
        assert_eq!(effective_monitor(1, 2), 1);
        assert_eq!(effective_monitor(2, 2), 0);
        assert_eq!(effective_monitor(5, 0), 0);
        assert_eq!(overlay_target(true, true, 1, 2), Some(1));
        assert_eq!(overlay_target(true, true, 3, 2), Some(0));
        assert_eq!(overlay_target(false, true, 1, 2), None);
        assert_eq!(overlay_target(true, false, 1, 2), None);
    }

    #[test]
    fn connect_help_rules() {
        let s = Duration::from_secs;
        assert!(!show_connect_help(true, s(29), false));
        assert!(show_connect_help(true, s(30), false));
        assert!(show_connect_help(true, s(600), false));
        // 有手機連上過、或只開本機都不顯示
        assert!(!show_connect_help(true, s(60), true));
        assert!(!show_connect_help(false, s(60), false));
    }

    #[test]
    fn connect_help_wording() {
        let win = connect_help_text(true);
        assert!(win.starts_with("手機打不開？①確認手機和電腦連同一個 Wi‑Fi（手機請關閉 VPN）②"));
        assert!(
            win.contains("③在 Windows 防火牆允許 DotCue（私人網路）④仍然不行時，可改用手機熱點")
        );
        // 不是 Windows：沒有防火牆那一點，編號接續
        let other = connect_help_text(false);
        assert!(!other.contains("防火牆"));
        assert!(other.contains("②把電腦的 Wi‑Fi 中斷再重新連線③仍然不行時，可改用手機熱點"));
        assert!(!other.contains('④'));
    }

    #[test]
    fn kick_tip_matches_behavior() {
        assert!(KICK_TIP.contains("重新掃描可以再連線"));
        assert!(KICK_TIP.contains("封鎖"));
    }

    #[test]
    fn old_settings_without_overlay_fields() {
        let old = r#"{"port":9000,"lan":false,"open_browser":true,"decks":[{"path":"a.html"}]}"#;
        let saved: Saved = serde_json::from_str(old).expect("舊設定檔要讀得進來");
        assert_eq!(saved.port, 9000);
        assert!(!saved.lan);
        assert!(!saved.html_overlay);
        assert_eq!(saved.overlay_monitor, 0);
        assert_eq!(saved.decks.len(), 1);
    }

    #[test]
    fn overlay_settings_round_trip() {
        let saved = Saved {
            port: 8765,
            lan: true,
            open_browser: false,
            decks: Vec::new(),
            html_overlay: true,
            overlay_monitor: 2,
        };
        let json = serde_json::to_string(&saved).unwrap();
        let back: Saved = serde_json::from_str(&json).unwrap();
        assert!(back.html_overlay);
        assert_eq!(back.overlay_monitor, 2);
        assert!(!back.open_browser);
    }

    #[test]
    fn code_and_time_text() {
        assert_eq!(spaced("123456"), "123 456");
        assert_eq!(since(SystemTime::now()), "剛連線");
        assert_eq!(
            since(SystemTime::now() - Duration::from_secs(125)),
            "連線 2 分鐘"
        );
        assert_eq!(
            since(SystemTime::now() - Duration::from_secs(3720)),
            "連線 1 小時 2 分"
        );
    }
}
