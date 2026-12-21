/* DotCue 簡報端嵌入腳本（版本 1）
 *
 * 用法：把整段原封不動貼進 HTML 簡報結尾的 script 元素裡（或用 script 的 src 屬性引用）。
 * 注意：這段腳本裡不能出現 script 結束標籤的字樣，否則內嵌時會提早結束。
 * - 由 DotCue 提供（網址是 /d/<id>/<檔名>）時，自動和 DotCue 連線，讓手機遙控；
 *   按 M 顯示／隱藏配對面板（QR Code、6 位數配對碼、已連線的手機數）。
 * - 直接開啟檔案、放在其他網站或預覽環境時不連線、不報錯，鍵盤翻頁照常可用。
 * - 預設把 [data-slide]、section.slide、.slide 或 body > section 當成一頁；
 *   講者備註取自每頁裡的 <aside class="notes"> 或 data-notes 屬性。
 * - 簡報有自己的翻頁邏輯時，用 window.DotCue = {...} 或 DotCue.init({...}) 接上。
 * 協定與 adapter 的完整說明見 DotCue 原始碼的 docs/PROTOCOL.md。
 */
(() => {
  'use strict';
  const W = window, D = document;
  if (W.DotCue && W.DotCue.version) return; // 已經載入過

  const opts = {};
  const adopt = o => { if (o && typeof o === 'object' && !o.version) Object.assign(opts, o); };
  adopt(W.DotCue);

  /* 遙控頁 iframe 裡的預覽副本：只照網址的 #頁碼 顯示，不連線、不顯示面板 */
  const PREVIEW = /(^|&)presenter-preview(=|&|$)/.test(location.search.slice(1));
  const attempt = (f, d) => { try { return f(); } catch (_) { return d; } };
  const int = v => Math.max(0, Math.floor(+v || 0));
  const clamp = v => Math.min(1, Math.max(0, v));
  const clean = s => String(s == null ? '' : s).split('\n').map(l => l.trim()).join('\n').replace(/\n{3,}/g, '\n\n').trim();
  const hashPage = () => int((location.hash.match(/^#(\d+)$/) || [])[1]);
  const LAYER = 2147483000; // 疊在簡報上方的圖層起點

  /* ---------- adapter：頁數、目前頁、跳頁、標題、備註、舞台 ---------- */
  const SELECTORS = ['[data-slide]', 'section.slide', '.slide', 'body > section'];
  let slides = [], idx = 0; // 預設 adapter 用：所有頁面元素、目前頁（0 起算）
  const custom = () => typeof opts.go === 'function' && typeof opts.count === 'function' && typeof opts.current === 'function';
  function findSlides() {
    for (const s of opts.slides ? [opts.slides] : SELECTORS) {
      const list = attempt(() => [...D.querySelectorAll(s)], []);
      if (list.length) return list;
    }
    return [];
  }
  function count() { return custom() ? int(attempt(opts.count, 0)) : slides.length; }
  function current() {
    const n = count();
    if (!n) return 0;
    return Math.min(n, Math.max(1, custom() ? int(attempt(opts.current, 1)) : idx + 1));
  }
  function slideEl(n) { return slides[n - 1] || null; }
  function pageTitle(n) {
    if (typeof opts.pageTitle === 'function') return clean(attempt(() => opts.pageTitle(n), ''));
    const el = slideEl(n);
    if (!el) return '';
    const h = el.getAttribute('data-title') || (el.querySelector('h1,h2,h3') || {}).textContent;
    return clean(h).replace(/\s+/g, ' ');
  }
  function pageNotes(n) {
    if (typeof opts.pageNotes === 'function') return clean(attempt(() => opts.pageNotes(n), ''));
    const el = slideEl(n);
    if (!el) return '';
    const a = el.getAttribute('data-notes');
    if (a != null) return clean(a);
    const aside = el.querySelector('aside.notes');
    return aside ? clean(aside.textContent) : '';
  }
  /* 舞台：投影片實際顯示的矩形。手機送來的 0～1 座標以它為準 */
  function stageRect() {
    let el = opts.stage;
    if (typeof el === 'function') el = attempt(el, null);
    else if (typeof el === 'string') el = attempt(() => D.querySelector(el), null);
    if (!el || !el.getBoundingClientRect) el = slideEl(current());
    const r = el && el.getBoundingClientRect();
    if (r && r.width > 1 && r.height > 1) return { x: r.left, y: r.top, w: r.width, h: r.height };
    return { x: 0, y: 0, w: innerWidth || 1, h: innerHeight || 1 };
  }

  /* 預設 adapter：只顯示目前頁，其他頁用注入的樣式隱藏 */
  function prepare() {
    slides = findSlides();
    if (custom()) { // 改由簡報自己翻頁：撤掉預設 adapter 加上的標記，不再隱藏任何頁
      D.querySelectorAll('[data-dotcue-slide]').forEach(el => { el.removeAttribute('data-dotcue-slide'); el.removeAttribute('data-dotcue-active'); });
      return;
    }
    slides.forEach(el => el.setAttribute('data-dotcue-slide', ''));
    idx = Math.min(Math.max(0, (hashPage() || idx + 1) - 1), Math.max(0, slides.length - 1));
    show(idx);
  }
  function show(i) {
    idx = i;
    slides.forEach((el, k) => k === i ? el.setAttribute('data-dotcue-active', '') : el.removeAttribute('data-dotcue-active'));
    if (!PREVIEW && slides.length) attempt(() => history.replaceState(history.state, '', '#' + (i + 1)));
  }
  function goTo(n) {
    const total = count();
    if (!total) return;
    n = Math.min(total, Math.max(1, int(n)));
    if (custom()) attempt(() => opts.go(n));
    else show(n - 1);
    sync();
  }
  function step(d) {
    const f = d > 0 ? opts.next : opts.prev;
    if (custom() && typeof f === 'function') { attempt(f); sync(); } else goTo(current() + d);
  }

  /* ---------- 樣式與圖層 ---------- */
  const css = D.createElement('style');
  css.textContent =
    '[data-dotcue-slide]:not([data-dotcue-active]){display:none!important}' +
    'aside.notes{display:none!important}' + // 講者備註只給手機看

    '.dotcue-layer{position:fixed;inset:0;pointer-events:none}canvas.dotcue-layer{width:100%;height:100%}' +
    '.dotcue-panel{position:fixed;left:50%;top:50%;transform:translate(-50%,-50%);z-index:' + (LAYER + 3) + ';' +
    'min-width:280px;max-width:90vw;padding:24px 28px;border-radius:16px;background:#fff;color:#16181d;' +
    'font:16px/1.6 system-ui,-apple-system,"PingFang TC","Microsoft JhengHei","Noto Sans TC",sans-serif;' +
    'text-align:center;box-shadow:0 12px 48px rgba(0,0,0,.45)}' +
    '.dotcue-panel img{display:block;width:240px;height:240px;margin:0 auto 12px}' +
    '.dotcue-panel b{display:block;font:700 40px/1.2 ui-monospace,Menlo,Consolas,monospace;letter-spacing:.12em}' +
    '.dotcue-panel small{display:block;color:#5b6070;font-size:14px;word-break:break-all}';
  let ink = null, g = null, dotEl = null, spotEl = null, blankEl = null, panelEl = null;
  function layers() {
    (D.head || D.documentElement).appendChild(css);
    if (PREVIEW) return;
    const make = (z, tag) => { const el = D.createElement(tag || 'div'); el.className = 'dotcue-layer'; el.style.zIndex = LAYER + z; D.body.appendChild(el); return el; };
    ink = make(0, 'canvas'); g = ink.getContext('2d');
    spotEl = make(1); spotEl.hidden = true;
    dotEl = make(1); dotEl.hidden = true; dotEl.style.inset = 'auto'; dotEl.style.borderRadius = '50%';
    blankEl = make(2); blankEl.hidden = true;
    panelEl = D.createElement('div'); panelEl.className = 'dotcue-panel'; panelEl.hidden = true; D.body.appendChild(panelEl);
  }

  /* ---------- 黑屏 ---------- */
  let blank = '';
  function setBlank(m) {
    m = m === 'b' || m === 'w' ? m : '';
    if (m === blank) return;
    blank = m;
    if (blankEl) { blankEl.hidden = !m; blankEl.style.background = m === 'w' ? '#fff' : '#000'; }
    post({ blank });
  }

  /* ---------- 畫筆：依頁保存，座標 0～1 相對於舞台 ---------- */
  const strokes = {}; let stroke = null, frame = 0;
  const color = c => /^#[0-9a-f]{3,8}$/i.test(c) ? c : '#FF3B30';
  const points = a => Array.isArray(a) ? a.filter(p => Array.isArray(p) && Number.isFinite(+p[0]) && Number.isFinite(+p[1])).map(p => [clamp(+p[0]), clamp(+p[1])]) : [];
  function pen(m) {
    const list = strokes[shown] || (strokes[shown] = []), pts = points(m.pts);
    if (m.a === 'down') { stroke = { c: color(m.c), pts }; list.push(stroke); }
    else if (m.a === 'move') {
      if (!stroke) { stroke = { c: color(m.c), pts: [] }; list.push(stroke); } // 簡報中途重新整理，從半筆接續
      stroke.pts.push(...pts);
    } else if (m.a === 'up') { if (stroke) stroke.pts.push(...pts); stroke = null; }
    redraw();
  }
  /* 合併成一次重畫；畫面不更新（例如視窗在背景）時用計時器補上 */
  function redraw() {
    if (!ink || frame) return;
    frame = 1;
    const run = () => { if (frame) paint(); };
    requestAnimationFrame(run);
    setTimeout(run, 100);
  }
  function paint() {
    frame = 0;
    const k = Math.min(2, devicePixelRatio || 1), w = Math.round(innerWidth * k), h = Math.round(innerHeight * k);
    if (ink.width !== w || ink.height !== h) { ink.width = w; ink.height = h; }
    g.setTransform(k, 0, 0, k, 0, 0);
    g.clearRect(0, 0, innerWidth, innerHeight);
    const r = stageRect();
    g.lineCap = g.lineJoin = 'round';
    g.lineWidth = Math.max(2, r.w / 1920 * 6);
    for (const s of strokes[shown] || []) {
      if (!s.pts.length) continue;
      g.strokeStyle = s.c;
      g.beginPath();
      s.pts.forEach(([x, y], i) => i ? g.lineTo(r.x + x * r.w, r.y + y * r.h) : g.moveTo(r.x + x * r.w, r.y + y * r.h));
      if (s.pts.length === 1) g.lineTo(r.x + s.pts[0][0] * r.w + 0.5, r.y + s.pts[0][1] * r.h);
      g.stroke();
    }
    paintLaser();
  }

  /* ---------- 雷射筆：s 是 r／g／b／spot，沒有就當紅色 ---------- */
  const COL = { r: '#FF1010', g: '#39FF14', b: '#1040FF' };
  let dot = null;
  function laser(m) {
    if (m.off != null && m.off !== 0 && m.off !== false) { dot = null; paintLaser(); return; }
    if (typeof m.x !== 'number' || typeof m.y !== 'number' || !Number.isFinite(m.x) || !Number.isFinite(m.y)) return;
    dot = { x: clamp(m.x), y: clamp(m.y), s: m.s in COL || m.s === 'spot' ? m.s : 'r' };
    paintLaser();
  }
  function paintLaser() {
    if (!dotEl) return;
    const r = stageRect(), on = !!dot;
    const px = on ? r.x + dot.x * r.w : 0, py = on ? r.y + dot.y * r.h : 0;
    spotEl.hidden = !(on && dot.s === 'spot');
    dotEl.hidden = !(on && dot.s !== 'spot');
    if (!on) return;
    if (dot.s === 'spot') {
      const rad = Math.max(40, r.h * 0.12);
      spotEl.style.background = `radial-gradient(circle at ${px}px ${py}px,transparent ${rad}px,rgba(0,0,0,.6) ${rad + 2}px)`;
    } else {
      const size = Math.max(14, r.h * 0.03), c = COL[dot.s];
      Object.assign(dotEl.style, {
        width: size + 'px', height: size + 'px', left: px - size / 2 + 'px', top: py - size / 2 + 'px',
        background: `radial-gradient(circle,#fff 0 18%,${c} 38%,${c}00 72%)`,
      });
    }
  }

  /* ---------- 與 DotCue 連線 ---------- */
  let info = null, code = '', es = null, live = false, phones = 0, retry = 0, shown = 0, lastN = -1, lastAspect = 0;
  const aspect = () => { const r = stageRect(); return Math.round(r.w / r.h * 10000) / 10000; };
  function fullState() {
    const n = count(), list = Array.from({ length: n }, (_, i) => i + 1);
    lastN = n; lastAspect = aspect();
    return {
      title: clean(typeof opts.title === 'string' ? opts.title : D.title || pageTitle(1)),
      n, page: current(), blank, deck: location.pathname, aspect: lastAspect,
      titles: list.map(pageTitle), notes: list.map(pageNotes),
      pointer: ['r', 'g', 'b', 'spot'], // 宣告這份腳本畫得出的雷射樣式，手機據此顯示選項
    };
  }
  /* 狀態依序送出；送出中又有變化就合併成下一筆 */
  let pending = null, sending = false;
  function post(o) {
    if (!live) return; // 還沒連上：連上時會送完整狀態
    pending = Object.assign(pending || {}, o);
    if (sending) return;
    const body = pending; pending = null; sending = true;
    fetch(`/api/s/${code}/state`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
      .catch(() => {}).finally(() => { sending = false; if (pending) post({}); });
  }
  function loadCode() {
    let c = attempt(() => sessionStorage.getItem('dotcue-code'), null);
    if (!/^\d{6}$/.test(c || '')) {
      const r = attempt(() => crypto.getRandomValues(new Uint32Array(1))[0], Math.floor(Math.random() * 4294967296));
      c = String(100000 + r % 900000);
      attempt(() => sessionStorage.setItem('dotcue-code', c));
    }
    return c;
  }
  /* 只有網址是 DotCue 的 /d/<id>/… 而且 /api/info 回應正確時才連線 */
  function probe() {
    if (!/^https?:$/.test(location.protocol) || !/^\/d\/[^/]+\/./.test(location.pathname) || !W.fetch || !W.EventSource) return;
    fetch('/api/info', { cache: 'no-store' }).then(r => r.ok ? r.json() : null).then(j => {
      if (!j || typeof j.port !== 'number' || !Array.isArray(j.ips)) return;
      info = j; code = loadCode(); connect();
    }).catch(() => {});
  }
  function connect() {
    if (es) es.close();
    live = false;
    const cur = attempt(() => new EventSource(`/api/s/${code}/events?role=deck`), null);
    es = cur;
    if (!cur) return;
    cur.onopen = () => {
      if (es !== cur) return;
      live = true; retry = 0; pending = null;
      post(fullState()); // 每次連上都送完整狀態（DotCue 重新啟動後狀態會清空）
      panel();
    };
    cur.onmessage = e => { if (es !== cur) return; const m = attempt(() => JSON.parse(e.data), null); if (m) onMessage(m); };
    cur.onerror = () => {
      if (es !== cur) return;
      live = false;
      if (cur.readyState === 2) { // 伺服器拒絕（例如 429）或已停止：自己重試
        cur.close();
        setTimeout(() => { if (es === cur) connect(); }, Math.min(15000, 2000 * ++retry));
      }
      panel();
    };
    panel();
  }
  function onMessage(m) {
    switch (m.t) {
      case 'remote': phones = int(m.count); panel(); break;
      case 'key': key(String(m.k || ''), true); break;
      case 'go': if (int(m.n) >= 1) goTo(int(m.n)); break;
      case 'blank': setBlank(m.m); break;
      case 'laser': laser(m); break;
      case 'pen': pen(m); break;
      case 'undo': (strokes[shown] || []).pop(); stroke = null; redraw(); break;
      case 'clear': strokes[shown] = []; stroke = null; redraw(); break;
    }
  }

  /* 換頁、頁數、比例有變化時回報；也讓自己翻頁的簡報不必一定要通知 */
  function sync() {
    if (count() !== lastN && lastN >= 0 && live) post(fullState());
    const p = current();
    if (p !== shown) { shown = p; stroke = null; dot = null; redraw(); paintLaser(); post({ page: p }); }
  }

  /* ---------- 鍵盤 ---------- */
  const NEXT = ['ArrowRight', 'ArrowDown', 'PageDown', ' ', 'Spacebar', 'n', 'N'];
  const PREV = ['ArrowLeft', 'ArrowUp', 'PageUp', 'p', 'P'];
  function key(k, remote) {
    if (NEXT.includes(k) || (remote && k === 'Enter')) step(1);
    else if (PREV.includes(k) || (remote && k === 'Backspace')) step(-1);
    else if (k === 'Home') goTo(1);
    else if (k === 'End') goTo(count());
    else if (k === 'b' || k === 'B' || k === '.') setBlank(blank === 'b' ? '' : 'b');
    else if (k === 'w' || k === 'W' || k === ',') setBlank(blank === 'w' ? '' : 'w');
    else return false;
    return true;
  }
  const keyboard = () => opts.keyboard !== undefined ? !!opts.keyboard : !custom();
  function onKey(e) {
    if (e.ctrlKey || e.metaKey || e.altKey || e.isComposing) return;
    const t = e.target;
    if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
    if (e.key === 'm' || e.key === 'M') { e.preventDefault(); togglePanel(); return; }
    if (e.key === 'Escape' && panelEl && !panelEl.hidden) { togglePanel(false); return; }
    if (keyboard() && key(e.key, false)) e.preventDefault();
  }

  /* ---------- 配對面板（M） ---------- */
  function remoteUrl() {
    const h = location.hostname;
    let ip = info.ips.includes(h) ? h : info.ips[0];
    if (!ip && !/^(localhost|127\.|\[::1\]$|::1$)/.test(h)) ip = h; // 只開本機時沒有區網 IP
    return ip ? `http://${ip}:${info.port}/remote#${code}` : '';
  }
  function togglePanel(v) {
    if (!panelEl) return;
    panelEl.hidden = v === undefined ? !panelEl.hidden : !v;
    panel();
  }
  function panel() {
    if (!panelEl || panelEl.hidden) return;
    const line = (tag, text) => { const el = D.createElement(tag); el.textContent = text; return el; };
    const parts = [];
    if (!info) {
      parts.push(line('p', '把這個檔案加入 DotCue 後，就能用手機遙控。'));
    } else {
      const url = remoteUrl();
      if (url) {
        const img = D.createElement('img');
        img.alt = 'QR Code';
        img.src = '/api/qr.svg?text=' + encodeURIComponent(url);
        parts.push(img, line('p', '用手機相機掃描，或在手機開啟遙控頁輸入配對碼'));
      } else {
        parts.push(line('p', 'DotCue 目前只開放這台電腦連線，手機無法連上'));
      }
      parts.push(line('b', code));
      parts.push(line('p', !live ? '正在連線到 DotCue…' : phones ? `已連線 ${phones} 支手機` : '等待手機連線'));
      if (url) parts.push(line('small', url));
    }
    parts.push(line('small', '按 M 關閉'));
    panelEl.replaceChildren(...parts);
  }

  /* ---------- 啟動 ---------- */
  function boot() {
    adopt(W.DotCue); // 簡報在腳本之後才指定 window.DotCue = {...} 的情況
    W.DotCue = api;
    layers();
    prepare();
    if (PREVIEW) {
      const follow = () => { const n = hashPage(); if (n) goTo(n); };
      follow();
      addEventListener('hashchange', follow);
      return;
    }
    shown = current();
    D.addEventListener('keydown', onKey);
    addEventListener('resize', () => {
      redraw();
      if (live && aspect() !== lastAspect) { lastAspect = aspect(); post({ aspect: lastAspect }); }
    });
    addEventListener('hashchange', () => { const n = hashPage(); if (n && !custom() && n !== idx + 1) goTo(n); });
    setInterval(sync, 500);
    probe();
  }
  const api = {
    version: 2,
    /* 設定 adapter；可以在腳本載入後的任何時候呼叫 */
    init(o) { adopt(o); if (booted) { prepare(); sync(); if (live) post(fullState()); } return api; },
    /* 簡報自己換頁之後呼叫，立刻回報（不呼叫也會在半秒內偵測到） */
    changed() { if (booted) sync(); },
    /* 頁數、標題或備註改變之後呼叫，重送完整狀態 */
    refresh() { if (booted) { if (!custom()) prepare(); sync(); if (live) post(fullState()); } },
    go: n => goTo(n), next: () => step(1), prev: () => step(-1),
    panel: v => togglePanel(v),
  };
  let booted = false;
  W.DotCue = api;
  const start = () => { if (booted) return; booted = true; boot(); };
  if (D.readyState === 'loading') D.addEventListener('DOMContentLoaded', start); else setTimeout(start, 0);
})();
