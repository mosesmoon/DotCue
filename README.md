# DotCue

用手機遙控簡報：翻頁、看講稿、跳頁、黑屏、雷射筆、畫筆。支援兩種簡報：

- **HTML 簡報**：相容[嵐叔 HTML 演示模板](https://github.com/cclank/lanshu-html-ppt-templates)內建的手機遙控協定，模板不用修改。
- **PowerPoint**（Windows）：DotCue 透過 COM 自動化直接操作 PowerPoint 的放映，讀出講者備註、標題和投影片縮圖。

一個執行檔，不用裝 Python。手機那端是網頁，不用裝 App。

## 使用方式

1. 打開 DotCue，在左邊加入簡報（按鈕、或把檔案拖進視窗）。
2. HTML 簡報按「開啟」，在瀏覽器的簡報裡按 `M`；PowerPoint 按「放映」，或按「接手 PowerPoint 目前的放映」。
3. 用手機相機掃描 DotCue 視窗（或簡報）上的 QR Code。手機和電腦要連同一個 Wi‑Fi。

管理視窗會列出每場放映的配對碼、目前頁碼、連線中的手機 IP，可以中斷或封鎖手機。

### 不開視窗

```bash
dotcue --serve 簡報.html            # 提供 HTML 簡報
dotcue --powerpoint 季報.pptx       # 放映並遙控 PowerPoint（Windows）
dotcue --attach                     # 接手 PowerPoint 目前的放映（Windows）
dotcue --help
```

選項：`--port`、`--local`（只限本機）、`--folder`（也開放簡報同資料夾的檔案）、`--no-browser`。

## 和模板內建 present.py 的差異

| | present.py | DotCue |
| --- | --- | --- |
| 開放的檔案 | 簡報所在的整個資料夾 | 只有加入的簡報檔（可選擇開放同資料夾） |
| 猜配對碼 | 沒有限制 | 猜錯的碼會記錄，同一個 IP 10 分鐘內錯 20 次就封鎖 10 分鐘 |
| 誰能改講稿 | 任何裝置 | 只有簡報端（本機或以簡報身分連線的裝置） |
| 管理 | 終端機 | 視窗：看連線、中斷、封鎖 |
| PowerPoint | 不支援 | Windows 支援 |

## PowerPoint 支援程度

| 功能 | 狀態 |
| --- | --- |
| 翻頁、跳頁、第一頁／最後一頁 | `SlideShowView.Next/Previous/GotoSlide` |
| 黑屏／白屏 | `SlideShowView.State` |
| 講者備註、每頁標題 | 從投影片的備註頁和標題版面配置區讀出 |
| 手機上的預覽 | 每張投影片匯出成 640 像素寬的 PNG |
| 雷射筆 | 開啟 PowerPoint 的雷射筆，移動滑鼠游標到對應位置 |
| 畫筆 | `SlideShowView.DrawLine`；復原會清掉再重畫 |

> COM 部分在 Linux 上交叉編譯通過，翻譯邏輯有測試，但還沒在裝了 PowerPoint 的 Windows 上實測。

## 開發

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -- --serve path/to/deck.html
```

- `src/hub.rs`：配對中樞（6 位數配對碼、轉送訊息、防猜與封鎖）
- `src/server.rs`：網頁伺服器（axum）；`src/remote.html`：手機遙控頁
- `src/ppt/`：PowerPoint 遙控；`mod.rs` 是平台無關的指令翻譯，`com.rs` 是 Windows COM
- `src/net.rs`：區域網路 IP、允許讀取的檔案；`src/qr.rs`：QR Code
- `src/app.rs`：管理視窗（egui）；`src/cli.rs`、`src/main.rs`：命令列
- `assets/icon.svg`：圖示原始檔，改完執行 `scripts/render-icons.sh`

推送 `v` 開頭的 tag 時，GitHub Actions 會產出 Windows zip、macOS DMG、Linux AppImage 並發佈 Release。
