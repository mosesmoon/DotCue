# DotCue

用手機遙控簡報：翻頁、看講稿、跳頁、黑屏、雷射筆、聚光、畫筆。支援兩種簡報：

- **HTML 簡報**：內嵌 DotCue 遙控腳本的 HTML 簡報。腳本、範例與給 AI 助理的製作指引都在 [`skill/`](skill/)，協定規格在 [`docs/PROTOCOL.md`](docs/PROTOCOL.md)。
- **PowerPoint**（Windows）：DotCue 透過 COM 自動化直接操作 PowerPoint 的放映，讀出講者備註、標題和投影片縮圖。

一個執行檔，不用裝 Python。手機那端是網頁，不用裝 App。

> **開發中，尚未發佈正式版本。** 下面「功能與進度」標明了每一項目前做到哪裡。

## 功能與進度

狀態說明：**已驗證**＝在真實環境實測過；**已完成**＝程式與自動測試完成，還沒有完整的人工驗收；**規劃中**＝還沒開始。

### 遙控

| 功能 | 狀態 |
| --- | --- |
| 翻頁、跳頁、第一頁／最後一頁、黑屏 | 已完成（PowerPoint 已驗證） |
| 手機上看講者備註、每頁標題、投影片預覽、計時 | 已完成（PowerPoint 已驗證） |
| 掃描 QR Code 或輸入 6 位數配對碼連線 | 已完成 |
| 斷線自動重連 | 已完成 |

### 指標（Windows）

DotCue 用一層透明、置頂、滑鼠點擊會穿透的覆蓋層把指標畫在放映畫面上，不會搬動滑鼠游標，也不會搶走簡報的焦點。

| 功能 | 狀態 |
| --- | --- |
| 紅光、綠光、藍光雷射 | 已驗證（蓋得過 PowerPoint 全螢幕放映） |
| 聚光（spotlight）：周圍壓暗、指標處亮圈 | 已驗證 |
| PowerPoint：依投影片長寬比對準位置（4:3 投影片在 16:9 螢幕上有黑邊也對得上） | 已驗證 |
| HTML 簡報：改由 DotCue 把指標畫在指定的螢幕上 | 已完成 |
| 在手機上用手指拖曳來指向 | 已完成 |
| **體感指向**：按住按鈕、轉動手機來移動指標（用手機的陀螺儀，可調靈敏度） | 已完成（Android Chrome 已確認讀得到陀螺儀；手感與 iPhone 尚待實測） |

體感指向只移動畫面上的指標，**不會控制電腦的滑鼠或鍵盤**。

### 畫筆

| 功能 | 狀態 |
| --- | --- |
| 在投影片上畫線、復原、清除 | 已完成（PowerPoint 的位置已驗證） |
| PowerPoint：畫筆顏色 | 只有黑色（PowerPoint 的畫線指令不支援指定顏色）；放映 PowerPoint 時手機上不顯示顏色選擇 |
| PowerPoint：每一頁各自保留筆跡、復原與清除只影響目前這一頁 | 已完成（尚待在真實 PowerPoint 上驗收） |

### 安全

| 功能 | 狀態 |
| --- | --- |
| 只開放加入的簡報檔，不會把整個資料夾開放給同一個網路的人 | 已完成 |
| 配對碼防猜：同一個 IP 猜錯太多次就暫時封鎖 | 已完成 |
| 管理視窗列出每支連線中的手機，可以請它離開或封鎖 | 已完成 |
| 手機要先連上那一場放映才能送指令 | 已完成 |
| 拒絕其他網站對 DotCue 發出的跨網站請求 | 已完成 |
| 只有簡報端可以更新講稿與狀態 | 已完成 |

### 管理視窗與命令列

| 功能 | 狀態 |
| --- | --- |
| 管理視窗：加入簡報、放映、看連線、QR Code；深色／淺色／自動主題；繁體中文 | 已完成（新增的設定項目尚待人工驗收） |
| 不開視窗的命令列模式 | 已完成 |
| PowerPoint 診斷指令 `--ppt-check` | 已驗證 |
| 手機連不上時的排解提示 | 已完成 |

### HTML 簡報製作

| 功能 | 狀態 |
| --- | --- |
| 簡報端嵌入腳本 [`dotcue-embed.js`](skill/dotcue-deck/dotcue-embed.js)：貼進任何 HTML 簡報就能被遙控（翻頁、備註、黑屏、雷射、畫筆、配對面板） | 已驗證（桌面瀏覽器） |
| 給 AI 助理的技能 [`skill/dotcue-deck`](skill/dotcue-deck/)：讓 AI 助理產生的簡報可以直接遙控 | 已驗證（以一個 AI 助理實測產生的簡報） |
| 通用提示詞 [`skill/PROMPT.md`](skill/PROMPT.md)：給不支援技能格式的 AI 助理 | 已完成（尚未在其他 AI 助理上實測） |

簡報沒有透過 DotCue 開啟時（例如直接點兩下檔案），仍然可以用鍵盤播放，只是不能用手機遙控。

### 平台

| 平台 | HTML 簡報 | PowerPoint | 覆蓋層指標 |
| --- | --- | --- | --- |
| Windows | 支援 | 支援 | 支援 |
| macOS | 支援 | 不支援 | 不支援 |
| Linux | 支援 | 不支援 | 不支援 |

### 之後考慮的方向

這些還沒有排進時程：

- PowerPoint 的圖層畫筆：用覆蓋層畫出彩色筆跡，可以在設定裡選擇用它或 PowerPoint 原生的畫筆。
- macOS 上遙控 Keynote 與 Mac 版 PowerPoint。
- 直接讀取 `.pptx` 檔的備註與標題，讓沒有 PowerPoint 的平台也看得到講稿。
- 以模擬鍵盤的方式為其他簡報軟體翻頁。

## 使用方式

1. 打開 DotCue，在左邊加入簡報（按鈕、或把檔案拖進視窗）。
2. HTML 簡報按「開啟」，在瀏覽器的簡報裡按 `M`；PowerPoint 按「放映」，或按「接手 PowerPoint 目前的放映」。
3. 用手機相機掃描 DotCue 視窗（或簡報）上的 QR Code。手機和電腦要連同一個 Wi‑Fi。

管理視窗會列出每場放映的配對碼、目前頁碼、連線中的手機 IP，可以中斷或封鎖手機。

### 雷射筆、聚光與體感指向

在手機遙控頁的「雷射筆」分頁：

- 在預覽畫面上按住並移動手指，指標就會出現在大螢幕上；放開就消失。
- 可以選擇紅、綠、藍或聚光。
- 按住「按住指向」的大按鈕、轉動手機，指標會跟著移動；放開就消失。「回到中央」會把指標移回畫面中央，滑桿可以調整靈敏度。

體感指向需要加密連線，因為手機瀏覽器只在加密連線下才提供陀螺儀資料。第一次按「啟用體感」時，遙控頁會切換到 DotCue 的加密連線，手機會出現**憑證警告**——這是因為 DotCue 用的是這台電腦自己產生的憑證，請選擇「進階」→「繼續前往」。iPhone 另外會詢問是否允許存取動作與方向，請按允許。

HTML 簡報要使用覆蓋層指標，請在管理視窗的設定裡勾選「HTML 簡報使用覆蓋層指標」並選擇螢幕（瀏覽器全螢幕時位置最準）。

### 不開視窗

```bash
dotcue --serve 簡報.html            # 提供 HTML 簡報
dotcue --serve --overlay 簡報.html  # 同上，雷射筆改用覆蓋層畫在主螢幕（Windows）
dotcue --powerpoint 季報.pptx       # 放映並遙控 PowerPoint（Windows）
dotcue --attach                     # 接手 PowerPoint 目前的放映（Windows）
dotcue --ppt-check [檔案]           # 診斷 PowerPoint 遙控（Windows）
dotcue --help
```

選項：`--port`、`--local`（只限本機）、`--folder`（也開放簡報同資料夾的檔案）、`--no-browser`、`--overlay [螢幕編號]`（只用於 `--serve`，編號從 1 起算）。

`--ppt-check` 不帶檔案時會接手目前的放映來測試，過程中會清掉這場放映所有頁的筆跡，請不要在正式放映時執行。

## 手機連不上？

依序檢查：

1. 手機和電腦連的是同一個 Wi‑Fi（不是訪客網路），手機請關閉 VPN。
2. **把電腦的 Wi‑Fi 中斷再重新連線。** 有些無線網卡長時間連線後會收不到區域網路的廣播封包，手機就找不到電腦；重連即可恢復。
3. 在 Windows 防火牆允許 DotCue（私人網路）。
4. 路由器若開啟了「AP 隔離」（禁止無線用戶互通），同一個 Wi‑Fi 上的裝置也無法互連，需要關閉。
5. 場地的網路無法調整時，改用手機開熱點、電腦連手機熱點。

## PowerPoint 支援程度

以 Microsoft 365（64 位元）在 Windows 11 上實測，紀錄在 [`docs/VERIFY.md`](docs/VERIFY.md)。

| 功能 | 作法 | 狀態 |
| --- | --- | --- |
| 翻頁、跳頁、第一頁／最後一頁 | `SlideShowView.Next/Previous/GotoSlide` | 已驗證 |
| 黑屏／白屏 | `SlideShowView.State` | 已驗證 |
| 講者備註、每頁標題 | 從投影片的備註頁和標題版面配置區讀出 | 已驗證 |
| 手機上的預覽 | 每張投影片匯出成 640 像素寬的 PNG（每張約 14～44 毫秒） | 已驗證 |
| 動畫、隱藏投影片 | 有動畫的頁面按下一頁會先播動畫；隱藏的投影片會跳過 | 已驗證 |
| 雷射筆、聚光 | 覆蓋層視窗，不使用 PowerPoint 的雷射筆與滑鼠游標 | 已驗證 |
| 畫筆 | `SlideShowView.DrawLine`；復原會清掉再重畫 | 位置已驗證；只有黑色 |
| 長時間操作 | 連續 180 秒、約 1 萬 3 千次操作沒有失敗或卡住 | 已驗證 |

已知限制：

- 最後一頁再按下一頁會進入 PowerPoint 的「放映結束」畫面；此時手機的下一頁會被忽略，避免誤按而結束放映（極短時間內連按兩次仍可能結束）。在電腦上按鍵則照 PowerPoint 原本的行為結束放映。
- 手機按「復原」或「清除」時，PowerPoint 會清掉整場的筆跡，DotCue 再把手機畫的補畫回去；**用滑鼠在 PowerPoint 裡畫的筆跡不會補回來**。
- 從背景啟動的放映視窗不一定會跳到最上層，可能需要手動點一下放映畫面。
- 簡報者檢視畫面、多螢幕、OneDrive 同步資料夾裡的檔案、「受保護的檢視」的檔案，還沒有實測。
- 視訊會議若只分享單一視窗，對方看不到覆蓋層的指標；請分享整個螢幕。
- HTML 簡報的覆蓋層指標是以整個螢幕來對應位置的。

## 隱私與網路

- DotCue 只在區域網路內運作，不會連到外部伺服器，也不收集任何資料。
- 加密連線用的憑證與私鑰由這台電腦自行產生，存放在使用者設定資料夾（Windows：`%APPDATA%\DotCue\tls`），不會離開這台電腦。
- DotCue 不會自動修改防火牆或網路設定。

## 開發

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo run --locked -- --serve path/to/deck.html
```

Windows 上可以用 `powershell -ExecutionPolicy Bypass -File scripts\verify.ps1` 一次跑完前三項。

- `src/hub.rs`：配對中樞（6 位數配對碼、轉送訊息、防猜與封鎖）
- `src/server.rs`：網頁伺服器（axum，HTTP 與 HTTPS）；`src/remote.html`：手機遙控頁
- `src/ppt/`：PowerPoint 遙控；`mod.rs` 是平台無關的指令翻譯，`com.rs` 是 Windows COM，`check.rs` 是診斷流程
- `src/overlay/`：覆蓋層指標（雷射與聚光）；`src/pointer.rs`：HTML 簡報的指標設定
- `src/tls.rs`：自簽憑證
- `src/net.rs`：區域網路 IP、允許讀取的檔案；`src/qr.rs`：QR Code
- `src/app.rs`：管理視窗（egui）；`src/cli.rs`、`src/main.rs`：命令列
- `assets/icon.svg`：圖示原始檔，改完執行 `scripts/render-icons.sh`
- `scripts/make-test-deck.ps1`：產生 PowerPoint 測試簡報
- `skill/`：簡報端嵌入腳本、範例簡報、給 AI 助理的技能與提示詞；`example.html` 內嵌的腳本必須與 `dotcue-embed.js` 一致（`tests/embed.rs` 會檢查）

推送 `v` 開頭的 tag 時，GitHub Actions 會產出 Windows zip、macOS DMG、Linux AppImage 並發佈 Release。

## 授權

[MIT](LICENSE)
