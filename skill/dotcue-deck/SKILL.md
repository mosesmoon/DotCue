---
name: dotcue-deck
description: 產生可以用 DotCue 手機遙控的單一檔案 HTML 簡報。當使用者要你做 HTML 簡報、網頁投影片，或提到 DotCue、手機遙控、用手機翻頁、雷射筆、講者備註要在手機上看時使用。輸出一個內嵌 dotcue-embed.js 的 .html 檔，每頁一個 section.slide，備註寫在 aside.notes。
---

# DotCue 遙控簡報

DotCue 會在電腦上提供這份 HTML 簡報，手機掃 QR Code 後就能翻頁、看講者備註、用雷射筆和畫筆、黑屏。這些功能全靠簡報裡內嵌的 `dotcue-embed.js`。你的工作是：照下面的結構寫投影片，最後把 `dotcue-embed.js` 整段貼進去。

本技能資料夾裡的檔案：

- `dotcue-embed.js`：要內嵌的腳本。**原封不動整段貼入**。
- `example.html`：完整範例（6 頁），結構與樣式可以照抄後改內容。

## 必須遵守的結構

```html
<!doctype html>
<html lang="zh-Hant">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>簡報名稱</title>
<style>
  :root{--w:min(100vw,calc(100vh * 16 / 9))}
  html,body{margin:0;height:100%;overflow:hidden;background:#000}
  .deck{position:absolute;left:50%;top:50%;width:var(--w);height:calc(var(--w) * 9 / 16);
        transform:translate(-50%,-50%);overflow:hidden;font-size:calc(var(--w) / 44)}
  .slide{position:absolute;inset:0;box-sizing:border-box;padding:6% 8%}
  /* 其他樣式自由發揮，但尺寸一律用 em、%，或以 --w 計算 */
</style>
</head>
<body>
<main class="deck">
  <section class="slide" data-title="第一頁的標題">
    <h1>第一頁的標題</h1>
    <p>內容……</p>
    <aside class="notes">
      這一頁要講的話。
      可以寫好幾行。
    </aside>
  </section>
  <section class="slide" data-title="第二頁">
    ……
  </section>
</main>
<script>
/* 在這裡貼上 dotcue-embed.js 的完整內容 */
</script>
</body>
</html>
```

規則：

1. **單一 .html 檔**。CSS 寫在 `<style>`、腳本寫在 `<script>`。不要引用同資料夾的其他檔案（DotCue 預設只提供這一個檔案）。圖片用 inline SVG 或 data URI；外部字型、外部 CDN 都不要用，簡報現場可能沒有網路。
2. **每頁一個 `<section class="slide">`**，全部放在同一個 `.deck` 裡，依播放順序排列。不要巢狀，也不要讓別的元素帶 `slide` 這個 class。
3. **固定 16:9 舞台**：`.deck` 等比縮放置中，每個 `.slide` 用 `position:absolute;inset:0` 和舞台同大小。手機上的雷射筆、畫筆座標是相對於這個舞台，舞台不對齊就會畫歪。
4. **內容不可超出一頁**：`.deck` 設 `overflow:hidden`，每頁的字數與項目要少到放得下（大約一個標題加 3～5 個要點），不要讓頁面捲動。`.slide` 裡可以自由使用 flex、偽元素與絕對定位的裝飾。
5. **每頁要有標題**：`data-title="…"`（手機的總覽清單顯示它）；沒寫時會取第一個 `h1`／`h2`／`h3`。
6. **不要自己寫翻頁、隱藏頁面或鍵盤處理的程式**。腳本會處理：只顯示目前頁、方向鍵／空白鍵／PageUp／PageDown／Home／End 翻頁、B 黑屏、W 白屏、M 顯示配對面板，並把頁碼寫進網址 `#頁碼`。你自己再寫一份會變成一次翻兩頁。
7. 不要用 `M`、`B`、`W` 鍵做別的事；不要改寫網址的 `#`。
8. 深淺色都要看得清楚（可用 `prefers-color-scheme`），文字與背景對比要夠。

## 內嵌 `dotcue-embed.js`

- 放在 `</body>` 前的最後一個 `<script>` 裡，**整段原封不動**：不改寫、不刪註解、不壓縮、不「修正」、不只貼一部分（縮排與檔尾換行不影響功能）。
- 能執行程式時，用程式讀檔後代入，不要自己逐字重打；只能手動輸出時，完成後核對開頭與結尾，確認中間沒有省略。
- 沒有拿到這個檔案的內容時，不要憑記憶寫一份，請使用者提供 `dotcue-embed.js` 的內容。
- 簡報自己的其他腳本（例如動畫）放在另一個 `<script>`，不要和它混在一起。
- 如果簡報**真的需要**自己的翻頁邏輯（例如互動式頁面切換），在嵌入腳本**之前**加：

  ```html
  <script>
  window.DotCue = {
    count: () => 總頁數,
    current: () => 目前頁（1 起算）,
    go: n => { /* 跳到第 n 頁 */ },
  };
  </script>
  ```

  這時腳本不處理翻頁鍵（`keyboard` 預設 `false`），你自己的翻頁程式在換頁後呼叫 `DotCue.changed()`。其他選項（`pageTitle(n)`、`pageNotes(n)`、`stage`、`next`、`prev`）見 DotCue 原始碼的 `docs/PROTOCOL.md`。一般簡報不需要這樣做。

## 講者備註

- 每頁一個 `<aside class="notes">`，放在該頁 `<section>` 的最後。只會出現在手機上，觀眾看不到。
- 寫講者要**說**的話，不要重複投影片上的字：開場一句、重點、轉場到下一頁的一句。每頁 2～5 行。
- 純文字，一行一個段落；不要放 HTML 標籤、Markdown 符號或表格（會以純文字顯示）。
- 沒有內容要講的頁面也寫一句，例如「停兩秒，讓觀眾看圖」。

## 常見錯誤

- 把 `dotcue-embed.js` 改短、改寫或只貼部分 → 手機連不上或功能缺漏。
- 自己又寫了 `keydown` 翻頁 → 一次跳兩頁。
- 自己寫 `.active` 之類的類別切換哪一頁顯示 → 不需要，腳本會隱藏非目前頁（`.slide` 可以照常設 `display:flex`）。
- 投影片用 `100vw`／`100vh` 鋪滿整個視窗而不是 16:9 舞台 → 手機上雷射筆位置對不準。
- 內容太多需要捲動 → 投影時看不到下半部。
- 引用外部圖片、字型、CDN → 現場沒網路時版面壞掉。
- 把備註寫在投影片內容裡，或忘了 `class="notes"` → 觀眾看到備註，手機卻沒有。

## 完成後告訴使用者

照這個順序說明（可以直接引用）：

1. 開啟 DotCue，把這個 `.html` 檔加入清單，按「開啟」（瀏覽器會打開簡報）。
2. 在簡報畫面按 `M`，會出現 QR Code 和 6 位數配對碼。
3. 手機連上和電腦同一個 Wi-Fi，用相機掃 QR Code（或在手機開遙控頁輸入配對碼）。
4. 手機連上後再按一次 `M` 收起面板，就能用手機翻頁、看備註、用雷射筆與畫筆。

另外提醒：直接雙擊開啟這個檔案也能用鍵盤播放，但要用手機遙控必須透過 DotCue 開啟。

## 自我檢查清單

交付前逐項確認：

- [ ] 只有一個 .html 檔，沒有引用任何外部或同資料夾的檔案。
- [ ] 每頁都是 `.deck` 底下的 `<section class="slide" data-title="…">`。
- [ ] 舞台是等比縮放置中的 16:9，`.slide` 與舞台同大小，內容不超出頁面。
- [ ] 每頁都有 `<aside class="notes">`，內容是純文字的講稿。
- [ ] 沒有自己寫翻頁、`keydown`、隱藏頁面的程式（或已依上面的方式提供 `window.DotCue`）。
- [ ] `dotcue-embed.js` 整段原封不動貼在最後一個 `<script>`，開頭是「DotCue 簡報端嵌入腳本」的註解，結尾是 `})();`。
- [ ] 深色與淺色模式下文字都清楚。
- [ ] 已告訴使用者上面的 4 個使用步驟。
