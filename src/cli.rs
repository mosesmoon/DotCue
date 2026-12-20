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
  --overlay [編號]  只用於 --serve：HTML 簡報的雷射筆改由 DotCue 用覆蓋層畫在螢幕上（Windows）
                   編號從 1 起算，省略就是主螢幕；後面接的是檔名或其他選項時不會被當成編號
                   搭配其他模式會報錯；不支援的平台會提示並照常執行（不開啟覆蓋層）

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
    /// HTML 簡報使用覆蓋層指標的螢幕編號（從 1 起算）；`None` 為不使用。
    pub overlay: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            port: crate_port(),
            local: false,
            folder: false,
            browser: true,
            overlay: None,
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
    let mut it = args.iter().peekable();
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
            "--overlay" => {
                // 下一個參數不是選項、也不是簡報檔時，才當作螢幕編號
                let takes_number = it.peek().is_some_and(|next| {
                    let t = next.to_string_lossy();
                    !t.starts_with("--") && deck_kind(Path::new(next)).is_none()
                });
                options.overlay = Some(if takes_number {
                    let v = it.next().map(|v| v.to_string_lossy().into_owned());
                    parse_monitor_number(v.as_deref().unwrap_or_default())?
                } else {
                    1
                });
            }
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
    if options.overlay.is_some() && mode != Mode::Serve {
        return Err("--overlay 只能搭配 --serve 使用".into());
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

/// 螢幕編號從 1 起算；0、負數、小數、非數字都不接受。
fn parse_monitor_number(text: &str) -> Result<usize, String> {
    match text.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(format!("螢幕編號不正確：{text}（要從 1 起算的整數）")),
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
                browser: false,
                overlay: None
            }
        );
        assert!(parse(&args(&["--serve"])).is_err());
        assert!(parse(&args(&["--serve", "a.pptx"])).is_err());
        assert!(parse(&args(&["--serve", "a.html", "--port", "x"])).is_err());
        assert!(parse(&args(&["--nope"])).is_err());
    }

    #[test]
    fn overlay_option() {
        let overlay = |list: &[&str]| match parse(&args(list)) {
            Ok(Command::Serve(files, o)) => Ok((files, o.overlay)),
            Ok(other) => panic!("不是 Serve：{other:?}"),
            Err(e) => Err(e),
        };
        let deck = vec![PathBuf::from("a.html")];
        // 沒有 --overlay：不使用
        assert_eq!(overlay(&["--serve", "a.html"]), Ok((deck.clone(), None)));
        // 有編號
        assert_eq!(
            overlay(&["--serve", "--overlay", "2", "a.html"]),
            Ok((deck.clone(), Some(2)))
        );
        assert_eq!(
            overlay(&["--serve", "a.html", "--overlay", "12"]),
            Ok((deck.clone(), Some(12)))
        );
        // 沒編號：主螢幕（1）；後面接檔名或其他選項時，不把它們吃成編號
        assert_eq!(
            overlay(&["--serve", "--overlay", "a.html"]),
            Ok((deck.clone(), Some(1)))
        );
        assert_eq!(
            overlay(&["--serve", "a.html", "--overlay"]),
            Ok((deck.clone(), Some(1)))
        );
        assert_eq!(
            overlay(&["--serve", "--overlay", "--local", "a.html"]),
            Ok((deck.clone(), Some(1)))
        );
        // 檔名長得像數字也不會被吃掉
        assert_eq!(
            overlay(&["--serve", "--overlay", "2.html"]),
            Ok((vec![PathBuf::from("2.html")], Some(1)))
        );
        // 0、負數、小數、非數字都要報錯
        for bad in ["0", "-1", "1.5", "abc", "99999999999999999999999"] {
            let r = overlay(&["--serve", "--overlay", bad, "a.html"]);
            assert!(r.is_err_and(|e| e.contains("螢幕編號")), "{bad}");
        }
        // 只能搭配 --serve
        for list in [
            &["--overlay"][..],
            &["--overlay", "a.html"],
            &["--attach", "--overlay"],
            &["--powerpoint", "q.pptx", "--overlay", "1"],
            &["--ppt-check", "--overlay"],
        ] {
            let r = parse(&args(list));
            assert!(r.is_err_and(|e| e.contains("--serve")), "{list:?}");
        }
        // 最後一個模式旗標為準
        assert!(parse(&args(&["--overlay", "--serve", "a.html"])).is_ok());
        assert!(parse(&args(&["--serve", "a.html", "--overlay", "--attach"])).is_err());
        // 說明裡有寫
        assert!(USAGE.contains("--overlay"));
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
