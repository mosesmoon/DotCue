//! 命令列參數。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
DotCue：用手機遙控 HTML 簡報和 PowerPoint 放映

用法：
  dotcue [簡報檔…]                   開啟管理視窗（可以直接帶入 .html 或 .pptx）
  dotcue --serve [選項] <HTML 簡報…>  不開視窗，提供 HTML 簡報給手機遙控
  dotcue --powerpoint [選項] <檔案>    不開視窗，放映並遙控 PowerPoint（Windows）
  dotcue --attach [選項]              不開視窗，接手 PowerPoint 目前的放映（Windows）
  dotcue --ppt-check [檔案]           診斷 PowerPoint 遙控（Windows）：逐項試過並印出結果
                                      有檔案就開啟並放映，沒有就接手目前的放映
  dotcue --help                       顯示這段說明

選項：
  --port <埠號>    從這個埠號開始找可用的埠（預設 8765）
  --local          只讓這台電腦連線（手機無法遙控，測試用）
  --folder         也開放 HTML 簡報同資料夾裡的檔案（簡報引用旁邊的圖片、影片時）
  --no-browser     不要自動打開瀏覽器

手機和電腦要連同一個 Wi‑Fi。在 HTML 簡報裡按 M 會顯示 QR Code。
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeckKind {
    Html,
    PowerPoint,
}

/// 依副檔名判斷簡報種類。
pub fn deck_kind(path: &Path) -> Option<DeckKind> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => Some(DeckKind::Html),
        "pptx" | "ppt" | "pptm" | "ppsx" | "pps" | "ppsm" => Some(DeckKind::PowerPoint),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub port: u16,
    pub local: bool,
    pub folder: bool,
    pub browser: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            port: crate_port(),
            local: false,
            folder: false,
            browser: true,
        }
    }
}

fn crate_port() -> u16 {
    dotcue::server::DEFAULT_PORT
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Gui(Vec<PathBuf>),
    Serve(Vec<PathBuf>, Options),
    PowerPoint(Option<PathBuf>, Options),
    PptCheck(Option<PathBuf>),
    Help,
}

pub fn parse(args: &[OsString]) -> Result<Command, String> {
    #[derive(PartialEq)]
    enum Mode {
        Gui,
        Serve,
        Ppt,
        Attach,
        Check,
    }
    let mut mode = Mode::Gui;
    let mut options = Options::default();
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        // macOS 從 Finder 開啟時會帶 -psn_ 參數
        if s.starts_with("-psn_") {
            continue;
        }
        match s.as_ref() {
            "-h" | "--help" | "/?" => return Ok(Command::Help),
            "--serve" => mode = Mode::Serve,
            "--powerpoint" | "--ppt" => mode = Mode::Ppt,
            "--attach" => mode = Mode::Attach,
            "--ppt-check" => mode = Mode::Check,
            "--local" => options.local = true,
            "--folder" => options.folder = true,
            "--no-browser" => options.browser = false,
            "--port" => {
                let v = it.next().ok_or("--port 後面要接埠號")?;
                options.port = v
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| format!("埠號不正確：{}", v.to_string_lossy()))?;
            }
            _ if s.starts_with("--") => return Err(format!("不認得的選項：{s}")),
            _ => files.push(PathBuf::from(arg)),
        }
    }
    match mode {
        Mode::Gui => Ok(Command::Gui(files)),
        Mode::Serve => {
            if files.is_empty() {
                return Err("--serve 後面要接至少一個 HTML 簡報".into());
            }
            if let Some(f) = files.iter().find(|f| deck_kind(f) != Some(DeckKind::Html)) {
                return Err(format!("不是 HTML 簡報：{}", f.display()));
            }
            Ok(Command::Serve(files, options))
        }
        Mode::Ppt => match files.as_slice() {
            [one] => Ok(Command::PowerPoint(Some(one.clone()), options)),
            _ => Err("--powerpoint 後面要接一個 PowerPoint 檔案".into()),
        },
        Mode::Check => match files.as_slice() {
            [] => Ok(Command::PptCheck(None)),
            [one] => Ok(Command::PptCheck(Some(one.clone()))),
            _ => Err("--ppt-check 後面最多接一個 PowerPoint 檔案".into()),
        },
        Mode::Attach if files.is_empty() => Ok(Command::PowerPoint(None, options)),
        Mode::Attach => Err("--attach 不需要檔案".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn window_by_default() {
        assert_eq!(parse(&[]), Ok(Command::Gui(vec![])));
        assert_eq!(
            parse(&args(&["-psn_0_1", "a.html", "b.pptx"])),
            Ok(Command::Gui(vec!["a.html".into(), "b.pptx".into()]))
        );
    }

    #[test]
    fn serve_with_options() {
        let Ok(Command::Serve(files, o)) = parse(&args(&[
            "--serve",
            "deck.HTML",
            "--port",
            "9000",
            "--local",
            "--folder",
            "--no-browser",
        ])) else {
            panic!()
        };
        assert_eq!(files, [PathBuf::from("deck.HTML")]);
        assert_eq!(
            o,
            Options {
                port: 9000,
                local: true,
                folder: true,
                browser: false
            }
        );
        assert!(parse(&args(&["--serve"])).is_err());
        assert!(parse(&args(&["--serve", "a.pptx"])).is_err());
        assert!(parse(&args(&["--serve", "a.html", "--port", "x"])).is_err());
        assert!(parse(&args(&["--nope"])).is_err());
    }

    #[test]
    fn powerpoint_modes() {
        assert!(matches!(
            parse(&args(&["--ppt", "q.pptx"])),
            Ok(Command::PowerPoint(Some(_), _))
        ));
        assert!(matches!(
            parse(&args(&["--attach"])),
            Ok(Command::PowerPoint(None, _))
        ));
        assert!(parse(&args(&["--attach", "q.pptx"])).is_err());
        assert!(parse(&args(&["--powerpoint"])).is_err());
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn ppt_check_modes() {
        assert_eq!(parse(&args(&["--ppt-check"])), Ok(Command::PptCheck(None)));
        assert_eq!(
            parse(&args(&["--ppt-check", "q.pptx"])),
            Ok(Command::PptCheck(Some("q.pptx".into())))
        );
        assert!(parse(&args(&["--ppt-check", "a.pptx", "b.pptx"])).is_err());
        // 與其他模式互斥：以最後一個模式旗標為準，不會同時啟動
        assert!(matches!(
            parse(&args(&["--ppt-check", "--attach"])),
            Ok(Command::PowerPoint(None, _))
        ));
        assert!(matches!(
            parse(&args(&["--attach", "--ppt-check"])),
            Ok(Command::PptCheck(None))
        ));
    }

    #[test]
    fn kinds() {
        assert_eq!(deck_kind(Path::new("a.Html")), Some(DeckKind::Html));
        assert_eq!(
            deck_kind(Path::new("季報.pptx")),
            Some(DeckKind::PowerPoint)
        );
        assert_eq!(deck_kind(Path::new("a.key")), None);
    }
}
