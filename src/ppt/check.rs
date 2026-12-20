//! PowerPoint 診斷：依序試一遍 [`ShowApi`] 的每個操作，逐行印出通過或失敗，
//! 讓「哪一步壞掉」一目了然。一步失敗不會中斷後面的步驟。

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use super::{Screen, ShowApi, THUMB_WIDTH};
use crate::overlay::Style;

/// 每一步之間留給 PowerPoint 更新狀態的時間。
const GAP: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub passed: u32,
    pub failed: u32,
}

impl Report {
    /// 沒有任何失敗。
    pub fn ok(&self) -> bool {
        self.failed == 0
    }
}

/// 執行全部檢查，輸出寫到 `out`，縮圖暫存在 `thumbs`。不會結束放映。
pub fn run(api: &mut dyn ShowApi, out: &mut dyn Write, thumbs: &Path) -> Report {
    run_with_gap(api, out, thumbs, GAP, false)
}

/// 和 [`run`] 一樣，最後再結束放映（[`ShowApi::end`]），結果也算一個步驟。
pub fn run_and_end(api: &mut dyn ShowApi, out: &mut dyn Write, thumbs: &Path) -> Report {
    run_with_gap(api, out, thumbs, GAP, true)
}

struct Runner<'a> {
    out: &'a mut dyn Write,
    report: Report,
    gap: Duration,
}

impl Runner<'_> {
    fn step(&mut self, name: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.report.passed += 1;
                let _ = writeln!(self.out, "PASS {name}");
            }
            Err(e) => {
                self.report.failed += 1;
                let _ = writeln!(self.out, "FAIL {name}：{e}");
            }
        }
        if !self.gap.is_zero() {
            std::thread::sleep(self.gap);
        }
    }
}

fn head(text: &str) -> String {
    let flat = text.replace(['\r', '\n'], " ");
    let mut it = flat.chars();
    let short: String = it.by_ref().take(20).collect();
    if it.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn page(api: &mut dyn ShowApi) -> Result<u32, String> {
    match api.status()? {
        Some(s) => Ok(s.page),
        None => Err("放映已經結束".into()),
    }
}

fn expect_page(api: &mut dyn ShowApi, want: u32) -> Result<(), String> {
    let got = page(api)?;
    if got == want {
        Ok(())
    } else {
        Err(format!("預期第 {want} 頁，實際第 {got} 頁"))
    }
}

fn expect_screen(api: &mut dyn ShowApi, want: Screen) -> Result<(), String> {
    match api.status()? {
        Some(s) if s.screen == want => Ok(()),
        Some(s) => Err(format!("預期畫面 {want:?}，實際 {:?}", s.screen)),
        None => Err("放映已經結束".into()),
    }
}

fn check_thumb(api: &mut dyn ShowApi, thumbs: &Path) -> Result<(), String> {
    std::fs::create_dir_all(thumbs).map_err(|e| format!("無法建立暫存資料夾：{e}"))?;
    let path = thumbs.join("1.png");
    api.export_thumb(1, &path, THUMB_WIDTH)?;
    let mut magic = [0u8; 4];
    std::fs::File::open(&path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| format!("讀不到縮圖檔：{e}"))?;
    if magic == [0x89, 0x50, 0x4E, 0x47] {
        Ok(())
    } else {
        Err("縮圖檔不是 PNG".into())
    }
}

fn run_with_gap(
    api: &mut dyn ShowApi,
    out: &mut dyn Write,
    thumbs: &Path,
    gap: Duration,
    end: bool,
) -> Report {
    let mut r = Runner {
        out,
        report: Report::default(),
        gap,
    };

    // info：另外印出標題、頁數與每頁的標題和備註
    let mut pages = 0u32;
    let info = api.info();
    if let Ok(i) = &info {
        pages = i.notes.len().max(i.titles.len()) as u32;
        let _ = writeln!(r.out, "  標題：{}　頁數：{pages}", i.title);
        for n in 0..pages as usize {
            let title = i.titles.get(n).map_or("", String::as_str);
            let note = i.notes.get(n).map_or("", String::as_str);
            let _ = writeln!(r.out, "  {}. {}｜備註：{}", n + 1, head(title), head(note));
        }
    }
    r.step("info", info.map(|_| ()));

    r.step("status", page(api).map(|_| ()));
    r.step("first", api.first());

    let before = page(api).unwrap_or(1);
    r.step(
        "next",
        api.next().and_then(|_| {
            std::thread::sleep(r.gap);
            expect_page(api, before + 1)
        }),
    );

    if pages >= 3 {
        r.step(
            "goto 3",
            api.goto(3).and_then(|_| {
                std::thread::sleep(r.gap);
                expect_page(api, 3)
            }),
        );
    }

    r.step(
        "last",
        api.last().and_then(|_| {
            std::thread::sleep(r.gap);
            if pages > 0 {
                expect_page(api, pages)
            } else {
                Ok(())
            }
        }),
    );
    r.step(
        "previous",
        api.previous().and_then(|_| {
            std::thread::sleep(r.gap);
            if pages > 1 {
                expect_page(api, pages - 1)
            } else {
                Ok(())
            }
        }),
    );
    r.step(
        "first（回到第 1 頁）",
        api.first().and_then(|_| {
            std::thread::sleep(r.gap);
            expect_page(api, 1)
        }),
    );

    r.step(
        "黑屏",
        api.set_screen(Screen::Black).and_then(|_| {
            std::thread::sleep(r.gap);
            expect_screen(api, Screen::Black)
        }),
    );
    r.step("白屏", api.set_screen(Screen::White));
    r.step(
        "恢復畫面",
        api.set_screen(Screen::Normal).and_then(|_| {
            std::thread::sleep(r.gap);
            expect_screen(api, Screen::Normal)
        }),
    );

    r.step("export_thumb 1", check_thumb(api, thumbs));

    for (name, style) in [
        ("紅", Style::Red),
        ("綠", Style::Green),
        ("藍", Style::Blue),
        ("聚光", Style::Spotlight),
    ] {
        r.step(
            &format!("雷射筆 {name}（開 (0.5, 0.5)、移到 (0.25, 0.75)）"),
            api.laser(Some((0.5, 0.5)), style)
                .and_then(|_| api.laser(Some((0.25, 0.75)), style)),
        );
    }
    r.step("雷射筆關", api.laser(None, Style::Red));
    r.step("畫線", api.draw((0.2, 0.2), (0.8, 0.8), 0xFF0000));
    r.step("erase", api.erase());
    if end {
        r.step("結束放映", api.end());
    }

    let report = r.report;
    let _ = writeln!(
        out,
        "RESULT：通過 {} 項，失敗 {} 項",
        report.passed, report.failed
    );
    report
}

#[cfg(test)]
mod tests {
    use super::super::{DeckInfo, Status};
    use super::*;

    struct Fake {
        page: u32,
        pages: u32,
        screen: Screen,
        fail: Vec<&'static str>,
        ended: bool,
        /// 雷射筆「開」時收到的樣式（依序）。
        styles: Vec<Style>,
    }

    impl Fake {
        fn new(fail: &[&'static str]) -> Fake {
            Fake {
                page: 1,
                pages: 5,
                screen: Screen::Normal,
                fail: fail.to_vec(),
                ended: false,
                styles: Vec::new(),
            }
        }
        fn gate(&self, what: &str) -> Result<(), String> {
            if self.fail.contains(&what) {
                Err(format!("{what} 壞了"))
            } else {
                Ok(())
            }
        }
    }

    impl ShowApi for Fake {
        fn info(&mut self) -> Result<DeckInfo, String> {
            self.gate("info")?;
            Ok(DeckInfo {
                title: "測試".into(),
                notes: (1..=self.pages)
                    .map(|n| format!("備註 {n}\n第二行"))
                    .collect(),
                titles: (1..=self.pages).map(|n| format!("第 {n} 頁")).collect(),
                size: (960.0, 540.0),
            })
        }
        fn status(&mut self) -> Result<Option<Status>, String> {
            self.gate("status")?;
            Ok(Some(Status {
                page: self.page,
                screen: self.screen,
            }))
        }
        fn next(&mut self) -> Result<(), String> {
            self.gate("next")?;
            self.page = (self.page + 1).min(self.pages);
            Ok(())
        }
        fn previous(&mut self) -> Result<(), String> {
            self.page = self.page.saturating_sub(1).max(1);
            Ok(())
        }
        fn first(&mut self) -> Result<(), String> {
            self.page = 1;
            Ok(())
        }
        fn last(&mut self) -> Result<(), String> {
            self.page = self.pages;
            Ok(())
        }
        fn goto(&mut self, page: u32) -> Result<(), String> {
            self.page = page;
            Ok(())
        }
        fn set_screen(&mut self, screen: Screen) -> Result<(), String> {
            self.screen = screen;
            Ok(())
        }
        fn export_thumb(&mut self, _: u32, path: &Path, _: u32) -> Result<(), String> {
            self.gate("thumb")?;
            std::fs::write(path, [0x89, 0x50, 0x4E, 0x47, 0, 0]).map_err(|e| e.to_string())
        }
        fn laser(&mut self, at: Option<(f64, f64)>, style: Style) -> Result<(), String> {
            if at.is_some() {
                self.styles.push(style);
            }
            self.gate("laser")
        }
        fn draw(&mut self, _: (f64, f64), _: (f64, f64), _: u32) -> Result<(), String> {
            Ok(())
        }
        fn erase(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn end(&mut self) -> Result<(), String> {
            self.gate("end")?;
            self.ended = true;
            Ok(())
        }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dotcue-check-{name}-{}", std::process::id()))
    }

    fn go_with(fake: &mut Fake, name: &str, end: bool) -> (Report, String) {
        let d = dir(name);
        let mut out = Vec::new();
        let report = run_with_gap(fake, &mut out, &d, Duration::ZERO, end);
        let _ = std::fs::remove_dir_all(&d);
        (report, String::from_utf8(out).unwrap())
    }

    fn go(fake: &mut Fake, name: &str) -> (Report, String) {
        go_with(fake, name, false)
    }

    #[test]
    fn all_pass() {
        let mut fake = Fake::new(&[]);
        let (report, text) = go(&mut fake, "pass");
        assert!(!fake.ended, "run 不結束放映");
        assert!(!text.contains("結束放映"));
        assert!(report.ok(), "{text}");
        assert_eq!(report.passed, 19);
        assert!(text.lines().filter(|l| l.starts_with("PASS ")).count() == 19);
        for name in ["紅", "綠", "藍", "聚光"] {
            assert!(text.contains(&format!("PASS 雷射筆 {name}")), "{text}");
        }
        let (r, g, b, spot) = (Style::Red, Style::Green, Style::Blue, Style::Spotlight);
        assert_eq!(fake.styles, [r, r, g, g, b, b, spot, spot]);
        assert!(!text.contains("FAIL"));
        assert!(text.contains("備註 1 第二行"));
        assert!(text.trim_end().ends_with("RESULT：通過 19 項，失敗 0 項"));
    }

    #[test]
    fn failures_do_not_stop_later_steps() {
        let (report, text) = go(&mut Fake::new(&["laser", "thumb"]), "fail");
        assert!(!report.ok());
        assert_eq!(report.failed, 6);
        assert!(text.contains("FAIL export_thumb 1：thumb 壞了"));
        assert!(text.contains("FAIL 雷射筆關：laser 壞了"));
        assert!(text.contains("PASS erase"));
        assert!(text.trim_end().ends_with("RESULT：通過 13 項，失敗 6 項"));
    }

    #[test]
    fn wrong_page_is_reported() {
        // next 沒有真的翻頁
        let (report, text) = go(&mut Fake::new(&["next"]), "next");
        assert_eq!(report.failed, 1, "{text}");
        assert!(text.contains("FAIL next：next 壞了"));
    }

    #[test]
    fn run_and_end_ends_the_show_as_last_step() {
        let mut fake = Fake::new(&[]);
        let (report, text) = go_with(&mut fake, "end", true);
        assert!(fake.ended);
        assert!(report.ok(), "{text}");
        assert_eq!(report.passed, 20);
        let steps: Vec<&str> = text.lines().filter(|l| l.starts_with("PASS ")).collect();
        assert_eq!(steps.last(), Some(&"PASS 結束放映"));
        assert!(text.trim_end().ends_with("RESULT：通過 20 項，失敗 0 項"));
    }

    #[test]
    fn failed_end_is_reported() {
        let mut fake = Fake::new(&["end"]);
        let (report, text) = go_with(&mut fake, "end-fail", true);
        assert!(!fake.ended);
        assert_eq!(report.failed, 1, "{text}");
        assert!(text.contains("FAIL 結束放映：end 壞了"));
        assert!(text.trim_end().ends_with("RESULT：通過 19 項，失敗 1 項"));
    }

    #[test]
    fn head_truncates_and_flattens() {
        assert_eq!(head("a\nb"), "a b");
        assert_eq!(head(&"字".repeat(25)), format!("{}…", "字".repeat(20)));
    }
}
