#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod fonts;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use dotcue::hub::Hub;
use dotcue::net::{Library, Served};
use dotcue::overlay;
use dotcue::pointer;
use dotcue::ppt::{self, Phase, Source};
use dotcue::server::{self, Config};

use cli::Command;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let command = cli::parse(&args);
    if !matches!(command, Ok(Command::Gui(_))) {
        attach_parent_console();
    }
    match command {
        Ok(Command::Gui(files)) => run_gui(files),
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::Serve(files, options)) => serve(files, &options),
        Ok(Command::PowerPoint(file, options)) => powerpoint(file, &options),
        Ok(Command::PptCheck(file)) => ppt_check(file),
        Err(e) => fail(&format!("{e}\n\n{}", cli::USAGE)),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

fn start(options: &cli::Options) -> Result<(Arc<Hub>, Arc<Library>, server::Running), String> {
    let hub = Hub::new();
    let library = Arc::new(Library::default());
    let config = Config {
        port: options.port,
        lan: !options.local,
    };
    let running = server::start(hub.clone(), library.clone(), &config)
        .map_err(|e| format!("無法啟動伺服器：{e}"))?;
    Ok((hub, library, running))
}

fn print_phone_hint(running: &server::Running, code: Option<&str>) {
    let hash = code.map(|c| format!("#{c}")).unwrap_or_default();
    let urls = running.lan_urls(&format!("/remote{hash}"));
    if urls.is_empty() {
        println!("  手機遙控：目前只開放給這台電腦（--local），或找不到區域網路連線。");
        return;
    }
    println!("  手機遙控：{}", urls[0]);
    for url in &urls[1..] {
        println!("            {url}");
    }
    // 體感（陀螺儀）遙控要 HTTPS 才讀得到感測器
    match running.lan_https_urls(&format!("/remote{hash}")).first() {
        Some(url) => {
            println!("  體感遙控（加密連線）：{url}");
            println!("  手機第一次會出現憑證警告，請選擇繼續。");
        }
        None => println!("  體感遙控：無法開啟加密連線。"),
    }
    if let Some(code) = code {
        println!("  配對碼：  {code}");
        println!();
        println!("{}", terminal_qr(&urls[0]));
    }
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

/// 依 `--overlay` 開啟 HTML 簡報的覆蓋層指標（螢幕編號從 1 起算）。
fn enable_overlay(number: usize) {
    if !overlay::available() {
        println!("這個平台不支援覆蓋層指標");
        return;
    }
    let count = overlay::monitors().len();
    let index = if number <= count {
        number - 1
    } else {
        println!("找不到螢幕 {number}（目前有 {count} 個螢幕），改用螢幕 1。");
        0
    };
    pointer::set_html_overlay(Some(index));
    println!("HTML 簡報的雷射筆使用覆蓋層（螢幕 {}）", index + 1);
}

fn serve(files: Vec<PathBuf>, options: &cli::Options) -> ExitCode {
    if let Some(number) = options.overlay {
        enable_overlay(number);
    }
    let (_hub, library, running) = match start(options) {
        Ok(ok) => ok,
        Err(e) => return fail(&e),
    };
    let mut first = None;
    println!("DotCue 已啟動（Ctrl+C 結束）");
    for file in files {
        let path = match std::path::absolute(&file) {
            Ok(p) if p.is_file() => p,
            _ => return fail(&format!("找不到檔案：{}", file.display())),
        };
        let url = library.add(Served {
            path: path.clone(),
            folder: options.folder,
        });
        println!("  {}：{}", path.display(), running.local_url(&url));
        first.get_or_insert(url);
    }
    print_phone_hint(&running, None);
    println!("  在簡報裡按 M 會顯示 QR Code，用手機相機掃描即可遙控。");
    if options.browser
        && let Some(url) = first
        && let Err(e) = opener::open_browser(running.local_url(&url))
    {
        eprintln!("無法打開瀏覽器：{e}");
    }
    loop {
        std::thread::park();
    }
}

fn powerpoint(file: Option<PathBuf>, options: &cli::Options) -> ExitCode {
    if !ppt::SUPPORTED {
        return fail("PowerPoint 遙控只支援 Windows。");
    }
    let (hub, _library, running) = match start(options) {
        Ok(ok) => ok,
        Err(e) => return fail(&e),
    };
    let source = match file {
        Some(f) => Source::Open(std::path::absolute(&f).unwrap_or(f)),
        None => Source::Attach,
    };
    let controller = ppt::spawn(hub, source);
    let mut shown = false;
    loop {
        match controller.phase() {
            Phase::Starting => {}
            Phase::Running { code } if !shown => {
                println!("PowerPoint 放映中（Ctrl+C 結束遙控）");
                print_phone_hint(&running, Some(&code));
                shown = true;
            }
            Phase::Running { .. } => {}
            Phase::Ended => {
                println!("放映已結束。");
                return ExitCode::SUCCESS;
            }
            Phase::Failed(e) => return fail(&e),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn ppt_check(file: Option<PathBuf>) -> ExitCode {
    let source = match file {
        Some(f) => Source::Open(std::path::absolute(&f).unwrap_or(f)),
        None => Source::Attach,
    };
    let mut out = std::io::stdout();
    match ppt::check(source, &mut out) {
        Ok(report) if report.ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(e) => {
            eprintln!("連不上 PowerPoint：{e}");
            ExitCode::from(2)
        }
    }
}

fn run_gui(files: Vec<PathBuf>) -> ExitCode {
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("DotCue")
            .with_app_id("dotcue")
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    match eframe::run_native(
        "DotCue",
        options,
        Box::new(move |cc| Ok(Box::new(app::DotCue::new(cc, files)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("無法開啟視窗：{e}")),
    }
}

/// 從命令提示字元執行時，把輸出接回那個視窗（GUI 程式預設沒有主控台）。
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: 不傳指標；沒有父主控台時安全地失敗。
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(windows))]
fn attach_parent_console() {}
