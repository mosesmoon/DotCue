# DotCue 遙控簡報：通用提示詞

給不支援技能格式的 AI 助理使用。把下面「提示詞」整段貼進對話或自訂指示，**並在同一則訊息（或附件）一併提供 `skill/dotcue-deck/dotcue-embed.js` 的完整內容**。AI 助理拿不到這個檔案就無法產生可遙控的簡報。內容與 `skill/dotcue-deck/SKILL.md` 等價；範例簡報見 `skill/dotcue-deck/example.html`。

---

## 提示詞

```text
請幫我產生可以用 DotCue 手機遙控的 HTML 簡報，嚴格遵守以下規格。

【輸出】
只輸出一個完整的 .html 檔（單一檔案）。CSS 寫在 <style>，腳本寫在 <script>。
不要引用同資料夾的其他檔案、外部圖片、外部字型或 CDN；圖片用 inline SVG 或 data URI。

【結構】
- <body> 裡放一個 <main class="deck">，每頁一個 <section class="slide" data-title="這頁的標題">，依播放順序排列，不要巢狀，也不要讓別的元素帶 slide 這個 class。
- 舞台固定 16:9、等比縮放置中，每頁與舞台同大小。照這段 CSS 開始：
    :root{--w:min(100vw,calc(100vh * 16 / 9))}
    html,body{margin:0;height:100%;overflow:hidden;background:#000}
    .deck{position:absolute;left:50%;top:50%;width:var(--w);height:calc(var(--w) * 9 / 16);
          transform:translate(-50%,-50%);overflow:hidden;font-size:calc(var(--w) / 44)}
    .slide{position:absolute;inset:0;box-sizing:border-box;padding:6% 8%}
  其他尺寸一律用 em、% 或以 --w 計算。手機上的雷射筆與畫筆座標是相對於這個舞台。
- 每頁內容要放得下（大約一個標題加 3～5 個要點），不可捲動。
- 深色與淺色模式下文字都要清楚（可用 prefers-color-scheme）。

【講者備註】
- 每頁的 <section> 最後放一個 <aside class="notes">，寫講者要說的話（開場、重點、轉場），2～5 行純文字，一行一段。
- 不要放 HTML 標籤、Markdown 符號或表格，也不要重複投影片上的字。

【禁止】
- 不要自己寫翻頁、keydown、切換哪一頁顯示的程式；嵌入腳本會處理：只顯示目前頁、方向鍵／空白鍵／PageUp／PageDown／Home／End 翻頁、B 黑屏、W 白屏、M 配對面板，並把頁碼寫進網址 #頁碼。自己再寫會一次翻兩頁。
- 不要把 M、B、W 鍵用在別的用途，不要改寫網址的 #。
- 如果簡報真的必須有自己的翻頁邏輯：在嵌入腳本之前加
    <script>window.DotCue = { count: () => 總頁數, current: () => 目前頁（1 起算）, go: n => { 跳到第 n 頁 } };</script>
  並在你自己的程式換頁後呼叫 DotCue.changed()。一般簡報不要這樣做。

【內嵌 dotcue-embed.js】
- 在 </body> 前的最後一個 <script> 裡，貼上我提供的 dotcue-embed.js 完整內容，原封不動：不改寫、不刪註解、不壓縮、不只貼一部分。輸出後核對開頭與結尾，確認中間沒有省略。
- 簡報自己的其他腳本放在另一個 <script>。
- 如果我沒有提供 dotcue-embed.js 的內容，先跟我要，不要自己憑記憶寫。

【交付前自我檢查】
1. 只有一個 .html 檔，沒有任何外部或同資料夾的引用。
2. 每頁都是 .deck 底下的 <section class="slide" data-title="…">。
3. 16:9 舞台等比縮放置中，.slide 與舞台同大小，內容不超出頁面。
4. 每頁都有 <aside class="notes"> 純文字講稿。
5. 沒有自己的翻頁或 keydown 程式（或已依規定提供 window.DotCue）。
6. dotcue-embed.js 整段原封不動貼在最後一個 <script>，開頭是「DotCue 簡報端嵌入腳本」的註解，結尾是 })();。
7. 深淺色模式文字都清楚。

【完成後告訴我】
1. 開啟 DotCue，把這個 .html 檔加入清單，按「開啟」。
2. 在簡報畫面按 M，會出現 QR Code 和 6 位數配對碼。
3. 手機連上和電腦同一個 Wi-Fi，用相機掃 QR Code（或在手機開遙控頁輸入配對碼）。
4. 連上後再按一次 M 收起面板，就能用手機翻頁、看備註、用雷射筆與畫筆。
直接雙擊開啟檔案也能用鍵盤播放，但手機遙控必須透過 DotCue 開啟。
```
