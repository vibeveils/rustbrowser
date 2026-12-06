// Host glue for the Rust/WebAssembly browser engine.
//
// Everything that understands the web (URLs, HTTP/1.1 messages, charsets,
// HTML, CSS, layout) lives in engine.wasm. This file only:
//   * moves bytes between the network and the engine,
//   * measures text for the engine (canvas measureText),
//   * paints the engine's display list onto a <canvas>,
//   * forwards clicks / form edits back to the engine.

'use strict';

const enc = new TextEncoder();
const dec = new TextDecoder();
let W = null; // wasm exports

const measureCtx = document.createElement('canvas').getContext('2d');
let measureFont = '';

function mem() { return new Uint8Array(W.memory.buffer); }
function readStr(p, n) { return dec.decode(mem().subarray(p, p + n)); }
function outBytes() { const p = W.out_ptr(), n = W.out_len(); return mem().slice(p, p + n); }
function outStr() { const p = W.out_ptr(), n = W.out_len(); return readStr(p, n); }
function outJSON() { return JSON.parse(outStr()); }

// Call an export with byte/string arguments marshalled into linear memory.
function call(name, ...args) {
  const allocs = [];
  const flat = [];
  for (const a of args) {
    if (typeof a === 'string' || a instanceof Uint8Array) {
      const bytes = typeof a === 'string' ? enc.encode(a) : a;
      const p = W.alloc(bytes.length);
      mem().set(bytes, p);
      allocs.push([p, bytes.length]);
      flat.push(p, bytes.length);
    } else {
      flat.push(a);
    }
  }
  try { return W[name](...flat); }
  finally { for (const [p, n] of allocs) W.dealloc(p, n); }
}

const imports = {
  env: {
    // Real font ascent/descent (what Chrome uses for line-height: normal).
    js_font_metrics(fp, fl, outp) {
      const font = readStr(fp, fl);
      if (font !== measureFont) { measureCtx.font = font; measureFont = font; }
      const m = measureCtx.measureText('Hg');
      const f = new Float32Array(W.memory.buffer, outp, 2);
      f[0] = m.fontBoundingBoxAscent || 0;
      f[1] = m.fontBoundingBoxDescent || 0;
    },
    js_measure(fp, fl, tp, tl) {
      const font = readStr(fp, fl);
      if (font !== measureFont) { measureCtx.font = font; measureFont = font; }
      return measureCtx.measureText(readStr(tp, tl)).width;
    },
  },
};

// ------------------------------------------------------------------ UI refs
const $ = (id) => document.getElementById(id);
const view = $('view'), spacer = $('spacer'), canvas = $('canvas'), ctx = canvas.getContext('2d');
const addr = $('addr'), statusEl = $('status'), modeEl = $('mode');

// Global (not per-tab) state. Per-tab state lives in the tab objects below.
const state = {
  relay: false,
  relayTls: false,
  relayoutTimer: 0,
  overlay: null,
};

function status(msg) { statusEl.textContent = msg || ''; }

// ------------------------------------------------------------------ network

const builtin = {
  'about:blank': '',
  'about:history': (q) => historyPage(q),
  'about:tabs': () => tabsPage(),
  'about:console': (q) => consolePage(q),
  'about:shortcuts': () => shortcutsPage(),
  'about:settings': (q) => settingsPage(q),
  'about:home': () => document.getElementById('home-page').textContent,
  'about:demo': () => document.getElementById('demo-page').textContent,
  'about:tables': () => document.getElementById('tables-page').textContent,
  'about:forms': (q, method) => {
    let page = document.getElementById('forms-page').textContent;
    if (q) {
      const rows = q.split('&').filter(Boolean).map((kv) => {
        const [k, v = ''] = kv.split('=').map((x) => decodeURIComponent(x.replace(/\+/g, ' ')));
        const esc = (t) => t.replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c]));
        return `<tr><td><code>${esc(k)}</code></td><td>${esc(v)}</td></tr>`;
      }).join('');
      page = page.replace('<!--RESULT-->', `<div class="result"><b>Received a ${method} submission</b> (application/x-www-form-urlencoded, serialised by the engine):<table class="kv">${rows}</table></div>`);
    }
    return page;
  },
};

// Fetch a URL. Returns {status, url, contentType, location, bodyInEngine|bytes}.
// For http: URLs and an available relay, the engine itself writes the HTTP/1.1
// request and parses the raw response.
async function fetchRaw(url, method = 'GET', body = null, ctype = '', wantBytes = false) {
  const info = (call('url_parse', url) === 0) ? outJSON() : null;
  if (!info) throw new Error('Invalid URL: ' + url);
  if (info.scheme === 'about') {
    const [key, query] = info.nofrag.split('?');
    const src = builtin[key];
    if (src === undefined) throw new Error('Unknown about: page');
    const submitted = method === 'POST' && body ? dec.decode(body) : (query || '');
    const bytes = enc.encode(typeof src === 'function' ? src(submitted, method) : src);
    const r = finishLocal(bytes, 'text/html; charset=utf-8', wantBytes);
    // a settings form submission is shown as plain about:settings (the token stays out of the address bar)
    if (key === 'about:settings' && query) r.finalUrl = 'about:settings';
    return r;
  }
  if (info.scheme === 'data') {
    if (call('data_url', url) !== 0) throw new Error('Bad data: URL: ' + outStr());
    const ct = outStr();
    if (wantBytes) { W.take_body(); return { status: 200, contentType: ct, bytes: outBytes() }; }
    return { status: 200, contentType: ct };
  }
  if (useRelay(info)) {
    const now = Date.now() / 1000;
    const req = call('http_build', method, url, body || new Uint8Array(0), ctype || '', now) === 0 ? outBytes() : null;
    if (!req) throw new Error(outStr());
    const tls = info.scheme === 'https' ? '&tls=1' : '';
    const r = await fetch(`/__relay?host=${encodeURIComponent(info.host)}&port=${info.port}${tls}`, {
      method: 'POST', headers: { 'X-Relay': '1', 'Content-Type': 'application/octet-stream' }, body: req,
    });
    if (!r.ok) throw new Error(await r.text());
    const raw = new Uint8Array(await r.arrayBuffer());
    if (call('http_parse', raw, method, url, Date.now() / 1000) !== 0) throw new Error('Bad HTTP response: ' + outStr());
    const meta = outJSON();
    if (wantBytes) { W.take_body(); meta.bytes = outBytes(); }
    return meta;
  }
  if (info.scheme !== 'http' && info.scheme !== 'https') throw new Error(`Unsupported scheme "${info.scheme}:"`);
  // Fallback: the host page's fetch() (subject to CORS)
  const r = await fetch(url, { method, body: body || undefined, headers: ctype ? { 'Content-Type': ctype } : {}, redirect: 'follow' });
  const bytes = new Uint8Array(await r.arrayBuffer());
  const ct = r.headers.get('content-type') || '';
  const res = { status: r.status, contentType: ct, finalUrl: r.url };
  if (wantBytes) res.bytes = bytes; else call('set_body', bytes, ct);
  return res;
}

function useRelay(info) {
  return state.relay && (info.scheme === 'http' || (info.scheme === 'https' && state.relayTls));
}

function finishLocal(bytes, ct, wantBytes) {
  if (wantBytes) return { status: 200, contentType: ct, bytes };
  call('set_body', bytes, ct);
  return { status: 200, contentType: ct };
}

// Follow redirects (RFC 9110 §15.4) up to 20 times.
async function fetchFollow(url, method, body, ctype, wantBytes) {
  for (let i = 0; i < 20; i++) {
    const r = await fetchRaw(url, method, body, ctype, wantBytes);
    if ([301, 302, 303, 307, 308].includes(r.status) && r.location) {
      call('url_join', url, r.location);
      url = outStr();
      if (r.status === 303 || ((r.status === 301 || r.status === 302) && method === 'POST')) { method = 'GET'; body = null; ctype = ''; }
      status('Redirecting to ' + url);
      continue;
    }
    r.finalUrl = r.finalUrl || url;
    return r;
  }
  throw new Error('Too many redirects');
}

// ------------------------------------------------------------------ tabs

// Every tab owns its engine page (the engine keeps one page per tab id), its
// session history and the decoded images / fonts of its document. Work for a
// background tab runs inside withTab(), which selects that tab's page in the
// engine for the duration of a synchronous block and then re-selects the
// active tab, so UI code can always assume the active tab is selected.
let tabSeq = 1;
const tabs = [];
let T = null; // the active tab

function newTab(url) {
  return {
    id: tabSeq++, url: url || 'about:blank', title: 'New Tab',
    hist: { list: [], idx: -1 },
    images: new Map(), animated: new Set(), patterns: new WeakMap(), fonts: [],
    loadId: 0, loading: false, holding: false, loaded: false, pendingScroll: 0, needsLoad: false,
    docHeight: 0, docWidth: 0, bg: '#ffffff', scroll: 0, lastLayoutMs: 0, status: '',
    js: null, jsReady: Promise.resolve(), docId: 0, console: [], alert: null, hoverNode: -1, sessionStorage: {}, referrer: '',
  };
}

function withTab(tab, fn) {
  W.select_tab(tab.id);
  try { return fn(); } finally { if (T) W.select_tab(T.id); }
}

function openTab(url, { activate = true, after = T } = {}) {
  const tab = newTab(url);
  const i = after ? tabs.indexOf(after) + 1 : tabs.length;
  tabs.splice(i, 0, tab);
  if (activate) { switchTab(tab); navigate(url, { tab }); }
  else { navigate(url, { tab }); }
  renderTabs();
  saveSession();
  return tab;
}

function switchTab(tab) {
  if (T === tab) return;
  if (T) T.scroll = view.scrollTop;
  closeOverlay(); hideMenu(); clearSelectionSilently();
  T = tab;
  W.select_tab(tab.id);
  addr.value = tab.url;
  document.title = tab.title + ' — RustWasm Browser';
  updateNav();
  setLoadingUI(tab.loading);
  status(tab.status);
  showAlert(tab, tab.alert);
  devOnSwitch(tab);
  if (find.open) setTimeout(findChanged, 0);
  renderTabs();
  if (tab.needsLoad) {
    tab.needsLoad = false;
    const e = tab.hist.list[tab.hist.idx];
    navigate(tab.url, { tab, push: false, scroll: e ? e.scroll : 0 });
  } else if (!tab.holding) {
    relayout();
    view.scrollTop = tab.scroll;
  }
  saveSession();
}

function closeTab(tab) {
  const i = tabs.indexOf(tab);
  if (i < 0) return;
  tab.loadId++;
  stopJS(tab);
  freeImages(tab);
  W.close_tab(tab.id);
  W.close_tab(devId(tab));
  tabs.splice(i, 1);
  if (!tabs.length) { openTab('about:home'); return; }
  if (T === tab) { T = null; switchTab(tabs[Math.min(i, tabs.length - 1)]); }
  renderTabs();
  saveSession();
}

const tabsEl = $('tabs');
function renderTabs() {
  tabsEl.replaceChildren();
  for (const tab of tabs) {
    const el = document.createElement('div');
    el.className = 'tab' + (tab === T ? ' active' : '') + (tab.loading ? ' loading' : '');
    el.title = tab.title + '\n' + tab.url;
    el.setAttribute('role', 'tab');
    const label = document.createElement('span');
    label.className = 'tab-title';
    label.textContent = tab.title || tab.url;
    const x = document.createElement('button');
    x.className = 'tab-close'; x.textContent = '×'; x.title = 'Close tab (Alt+W)';
    x.addEventListener('click', (e) => { e.stopPropagation(); closeTab(tab); });
    el.addEventListener('mousedown', (e) => { if (e.button === 0 && e.target !== x) switchTab(tab); });
    el.addEventListener('auxclick', (e) => { if (e.button === 1) { e.preventDefault(); closeTab(tab); } });
    el.append(label, x);
    tabsEl.appendChild(el);
  }
  const plus = document.createElement('button');
  plus.id = 'newtab'; plus.textContent = '+'; plus.title = 'New tab (Alt+T)';
  plus.addEventListener('click', () => { openTab('about:home'); addr.focus(); addr.select(); });
  tabsEl.appendChild(plus);
}

// ------------------------------------------------------------------ persistence

// Global browsing history and the open tabs are kept in localStorage; the host
// browser's own history is never touched.
const store = {
  get(k, d) { try { const v = localStorage.getItem(k); return v ? JSON.parse(v) : d; } catch (e) { return d; } },
  set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) { /* storage unavailable */ } },
};
let browsingHistory = store.get('rwb.history', []);

function recordVisit(url, title) {
  if (/^(about:(blank|history|settings)|view-source:)/.test(url)) return;
  const last = browsingHistory[browsingHistory.length - 1];
  if (last && last.url === url) { last.title = title; last.t = Date.now(); }
  else browsingHistory.push({ url, title, t: Date.now() });
  if (browsingHistory.length > 2000) browsingHistory = browsingHistory.slice(-2000);
  store.set('rwb.history', browsingHistory);
}

let sessionTimer = 0;
function saveSession() {
  clearTimeout(sessionTimer);
  sessionTimer = setTimeout(() => {
    if (T) T.scroll = view.scrollTop;
    store.set('rwb.session', {
      active: tabs.indexOf(T),
      tabs: tabs.map((t) => ({ hist: t.hist.list.map((e, i) => ({ url: e.url, title: e.title || '', scroll: i === t.hist.idx ? t.scroll : e.scroll || 0, state: e.state || null })), idx: t.hist.idx, title: t.title })),
    });
  }, 200);
}
window.addEventListener('beforeunload', () => { clearTimeout(sessionTimer); sessionTimer = 0; if (T) T.scroll = view.scrollTop; saveSessionNow(); });
function saveSessionNow() {
  store.set('rwb.session', {
    active: tabs.indexOf(T),
    tabs: tabs.map((t) => ({ hist: t.hist.list.map((e, i) => ({ url: e.url, title: e.title || '', scroll: i === t.hist.idx ? t.scroll : e.scroll || 0 })), idx: t.hist.idx, title: t.title })),
  });
}

function historyPage(query) {
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  const params = new URLSearchParams(query || '');
  if (params.has('clear')) { browsingHistory = []; store.set('rwb.history', []); }
  const q = (params.get('q') || '').toLowerCase();
  const items = browsingHistory.slice().reverse().filter((h) => !q || h.url.toLowerCase().includes(q) || (h.title || '').toLowerCase().includes(q));
  let html = '', day = '';
  for (const h of items.slice(0, 1000)) {
    const d = new Date(h.t);
    const label = d.toLocaleDateString(undefined, { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' });
    if (label !== day) { html += `${day ? '</ul>' : ''}<h2>${esc(label)}</h2><ul>`; day = label; }
    const time = d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
    html += `<li><span class="time">${esc(time)}</span><a href="${esc(h.url)}">${esc(h.title || h.url)}</a><span class="url">${esc(h.url)}</span></li>`;
  }
  if (day) html += '</ul>';
  if (!items.length) html = `<p class="empty">${q ? 'No matching pages.' : 'Pages you visit will appear here.'}</p>`;
  return `<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>History</title><style>
body{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}
.wrap{max-width:820px;margin:0 auto;padding:28px 24px 60px}
h1{font-weight:600;margin:0 0 16px} h2{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:28px 0 6px;border-bottom:1px solid #e4e1da;padding-bottom:6px}
form{display:flex;gap:8px} input[type=text]{flex:1;padding:7px 10px;border:1px solid #ccc;border-radius:6px;font-size:15px}
input[type=submit]{padding:7px 14px;border:0;border-radius:6px;background:#c2410c;color:#fff}
ul{list-style:none;padding:0;margin:0} li{display:flex;gap:12px;padding:5px 0;border-bottom:1px solid #f0ede6;white-space:nowrap;overflow:hidden}
.time{color:#999;width:76px;flex:none;font-variant-numeric:tabular-nums} a{color:#1d4ed8;text-decoration:none;overflow:hidden} .url{color:#999;overflow:hidden;font-size:13px;padding-top:1px}
.top{display:flex;justify-content:space-between;align-items:baseline} .top a{font-size:14px;color:#b91c1c}
.empty{color:#888}
@media (prefers-color-scheme: dark){body{background:#161514;color:#e7e5e1} h2{border-color:#34312c} li{border-color:#2a2825} a{color:#8ab4f8} input[type=text]{background:#1f1e1c;color:#eee;border-color:#444}}
</style></head><body><div class="wrap"><div class="top"><h1>History</h1><a href="about:history?clear=1">Clear browsing history</a></div>
<form action="about:history" method="get"><input type="text" name="q" value="${esc(params.get('q') || '')}" placeholder="Search history"><input type="submit" value="Search"></form>
${html}</div></body></html>`;
}

function tabsPage() {
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  return `<!DOCTYPE html><title>Tabs</title><ul>${tabs.map((t) => `<li><a href="${esc(t.url)}">${esc(t.title)}</a></li>`).join('')}</ul>`;
}

// ------------------------------------------------------------------ navigation

// Navigation follows what real browsers do to avoid a flash of unstyled
// content: the previous page stays on screen ("paint holding") until the new
// document's render-blocking stylesheets have arrived, with a time limit so a
// slow stylesheet cannot hold the page forever. Images load afterwards.
const HOLD_LIMIT_MS = 3000;
const FONT_BLOCK_MS = 1000; // like font-display: auto, wait briefly before first paint

function setLoadingUI(on) {
  document.body.classList.toggle('loading', on);
  $('reload').textContent = on ? '✕' : '↻';
  $('reload').title = on ? 'Stop loading (Esc)' : 'Reload (F5)';
}

function setLoading(tab, on) {
  tab.loading = on;
  if (tab === T) setLoadingUI(on);
  renderTabs();
}

function setStatus(tab, msg) {
  tab.status = msg || '';
  if (tab === T) status(msg);
}

function releaseHold(tab) {
  if (!tab.holding) return;
  tab.holding = false;
  if (tab !== T) { tab.scroll = tab.pendingScroll || 0; return; }
  view.style.cursor = 'default';
  relayout();
  view.scrollTop = tab.pendingScroll || 0;
  view.scrollLeft = 0;
  const frag = !tab.pendingScroll && call('url_parse', tab.url) === 0 ? outJSON().fragment : '';
  if (frag) scrollToFragment(frag);
  draw();
}

function stopLoading(tab = T) {
  tab.loadId++;
  releaseHold(tab);
  setLoading(tab, false);
  setStatus(tab, 'Stopped');
}

async function navigate(url, { tab = T, method = 'GET', body = null, ctype = '', push = true, scroll = 0 } = {}) {
  url = normalizeInput(url);
  const viewSource = url.startsWith('view-source:');
  const target = viewSource ? url.slice(12) : url;
  // same-document fragment navigation
  if (method === 'GET' && !viewSource && tab.url && tab.loaded && !tab.holding && call('url_parse', target) === 0) {
    const t = outJSON();
    call('url_parse', tab.url);
    const cur = outJSON();
    if (t.fragment && t.nofrag === cur.nofrag) {
      if (push) pushHistory(tab, t.href, tab.title);
      const old = tab.url;
      tab.url = t.href;
      if (tab === T) { addr.value = t.href; scrollToFragment(t.fragment); }
      if (old !== t.href) jsSend(tab, { type: 'hashchange', url: t.href });
      return;
    }
  }
  if (tab.holding) releaseHold(tab);
  const id = ++tab.loadId;
  const navStart = performance.now();
  if (tab === T) { closeOverlay(); hideMenu(); addr.value = url; }
  setLoading(tab, true);
  setStatus(tab, 'Loading ' + target + ' …');
  let res;
  try {
    res = await fetchFollow(target, method, body ? enc.encode(body) : null, ctype, true);
  } catch (e) {
    if (id !== tab.loadId) return;
    const msg = String(e && e.message || e);
    const hint = /Failed to fetch|NetworkError|CORS/i.test(msg)
      ? (state.relay ? 'The server could not be reached.' : 'The page\'s server does not allow cross-origin requests from this page (CORS). Run the bundled relay server to browse arbitrary http:// sites.')
      : '';
    res = { status: 0, finalUrl: target, bytes: enc.encode(errorPage(target, msg, hint)), contentType: 'text/html; charset=utf-8' };
  }
  if (id !== tab.loadId) return;
  const finalUrl = res.finalUrl || target;
  // Commit: the engine now holds the new document, but keep painting the old
  // frame until its stylesheets are in.
  tab.holding = true;
  tab.pendingScroll = scroll;
  tab.loaded = false;
  tab.docId = id;
  if (push) tab.referrer = /^https?:/.test(tab.url) ? tab.url : '';
  const doc = withTab(tab, () => {
    W.set_scripting(jsAllowed(finalUrl) && !viewSource && scriptable(finalUrl) ? 1 : 0);
    call('set_body', res.bytes, viewSource ? 'text/plain; charset=utf-8' : (res.contentType || ''));
    call('load_document', viewSource ? 'view-source:' + finalUrl : finalUrl);
    return outJSON();
  });
  tab.url = viewSource ? url : finalUrl;
  tab.title = doc.title || tab.url;
  if (push) pushHistory(tab, tab.url, tab.title);
  else replaceHistory(tab, tab.url, tab.title, scroll);
  if (tab === T) {
    addr.value = tab.url;
    document.title = tab.title + ' — RustWasm Browser';
  }
  recordVisit(tab.url, tab.title);
  renderTabs();
  saveSession();
  freeImages(tab);
  if (tab === T) clearSelection();
  tab.loaded = true;
  tab.network = [{ url: finalUrl, method, status: res.status, type: 'document', size: res.bytes ? res.bytes.length : 0, ms: Math.round(performance.now() - navStart), initiator: 'navigation', error: res.status ? '' : 'network error' }];
  tab.scripts = [];
  tab.jsStopped = null;
  withTab(tab, () => W.devtools_reset());
  devDirty(tab);
  if (!viewSource) startJS(tab); else { stopJS(tab); tab.js = null; tab.jsReady = Promise.resolve(); }
  const { cssDone, allDone } = loadResources(tab, doc.resources, id);
  const limit = new Promise((r) => setTimeout(r, HOLD_LIMIT_MS));
  const t0 = performance.now();
  await Promise.race([cssDone, limit]);
  if (id !== tab.loadId) return;
  // fonts declared by the stylesheets: hold a little longer for them
  const fontsDone = loadFonts(tab, id);
  const left = Math.min(FONT_BLOCK_MS, Math.max(0, HOLD_LIMIT_MS - (performance.now() - t0)));
  await Promise.race([fontsDone, new Promise((r) => setTimeout(r, left))]);
  if (id !== tab.loadId) return;
  // and for the page's scripts to have run (DOMContentLoaded), within the hold limit
  await Promise.race([tab.jsReady, new Promise((r) => setTimeout(r, Math.max(0, HOLD_LIMIT_MS - (performance.now() - t0))))]);
  if (id !== tab.loadId) return;
  releaseHold(tab);
  setStatus(tab, 'Loading images…');
  await allDone;
  if (id !== tab.loadId) return;
  jsSend(tab, { type: 'images', list: [], all: true });
  setLoading(tab, false);
  setStatus(tab, res.status && res.status >= 400 ? `HTTP ${res.status}` : 'Done');
}

// Web fonts (@font-face): the engine reports the rules with resolved URLs,
// the host loads them with the FontFace API so canvas text can use them.
function pickFontSource(srcs) {
  const ok = (fmt, url) => {
    if (fmt) return /woff2|woff|truetype|opentype|ttf|otf/.test(fmt) && !/embedded|svg/.test(fmt);
    return !/\.(eot|svg)(\?|#|$)/i.test(url);
  };
  return srcs.find(([u, f]) => ok(f, u));
}

function loadFonts(tab, id) {
  const faces = withTab(tab, () => { W.font_faces(); return outJSON(); });
  return Promise.all(faces.map(async (f) => {
    const src = pickFontSource(f.src);
    if (!src) return;
    try {
      const info = call('url_parse', src[0]) === 0 ? outJSON() : null;
      let source;
      if (info && (info.scheme === 'data' || useRelay(info))) {
        const res = await fetchFollow(src[0], 'GET', null, '', true);
        if (res.status >= 400) return;
        source = res.bytes;
      } else {
        source = `url(${JSON.stringify(src[0])})`;
      }
      const desc = {};
      if (f.weight) desc.weight = f.weight;
      if (f.style) desc.style = f.style;
      const face = new FontFace(f.family, source, desc);
      await face.load();
      if (id !== tab.loadId) return;
      document.fonts.add(face);
      tab.fonts.push(face);
      fontsChanged(tab);
    } catch (e) { /* unsupported or failed font: fall back */ }
  }));
}

let fontTimer = 0;
function fontsChanged(tab) {
  clearTimeout(fontTimer);
  fontTimer = setTimeout(() => {
    measureFont = '';
    withTab(tab, () => W.fonts_changed());
    scheduleRelayout(tab);
  }, 30);
}

// Release everything that holds image or font memory for a tab's document.
function freeImages(tab) {
  for (const f of tab.fonts) document.fonts.delete(f);
  tab.fonts = [];
  for (const d of tab.images.values()) {
    if (d && d.frames) for (const f of d.frames) f.bitmap.close();
    else if (d && typeof d.close === 'function') d.close();
    if (d && d.parentNode) d.remove();
  }
  tab.images.clear();
  tab.animated.clear();
  tab.patterns = new WeakMap();
}

function loadResources(tab, list, id) {
  const loadCss = async (r) => {
    const t0 = performance.now();
    try {
      const res = await fetchFollow(r.url, 'GET', null, '', true);
      netLog(tab, { url: res.finalUrl || r.url, method: 'GET', status: res.status, type: 'stylesheet', size: res.bytes ? res.bytes.length : 0, ms: Math.round(performance.now() - t0) });
      if (id !== tab.loadId) return;
      if (res.status >= 400) return;
      const more = withTab(tab, () => { call('add_stylesheet', r.id, res.bytes, res.contentType || 'text/css'); return outJSON(); });
      scheduleRelayout(tab);
      await Promise.all(more.map((m) => loadCss(m)));
    } catch (e) { netLog(tab, { url: r.url, method: 'GET', status: 0, type: 'stylesheet', size: 0, ms: Math.round(performance.now() - t0), error: String(e && e.message || e) }); }
  };
  const cssDone = Promise.all(list.filter((r) => r.kind === 'css').map(loadCss));
  const imgTasks = list.filter((r) => r.kind === 'img').map((r) => loadImage(tab, r.url, id));
  const allDone = (async () => {
    await cssDone;
    if (id !== tab.loadId) return;
    // background images referenced from stylesheets
    const bg = withTab(tab, () => { W.pending_images(); return outJSON(); });
    const bgTasks = bg.map((u) => loadImage(tab, u, id));
    scheduleRelayout(tab);
    await Promise.all(imgTasks.concat(bgTasks));
    await loadFonts(tab, id); // any fonts still pending
  })();
  return { cssDone, allDone };
}

function normalizeInput(s) {
  s = s.trim();
  if (!s) return 'about:blank';
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s) && !/^[^:]+\.[a-z]{2,}:\d+/i.test(s) && !/^localhost:\d+/i.test(s)) return s;
  return 'http://' + s;
}

// ------------------------------------------------------------------ session history (per tab)

function pushHistory(tab, url, title) {
  const h = tab.hist;
  if (h.list[h.idx]) h.list[h.idx].scroll = tab === T ? view.scrollTop : tab.scroll;
  h.list.length = h.idx + 1;
  h.list.push({ url, title, scroll: 0, doc: tab.docId, state: null });
  h.idx = h.list.length - 1;
  if (h.list.length > 100) { h.list.shift(); h.idx--; }
  if (tab === T) updateNav();
}

function replaceHistory(tab, url, title, scroll = 0) {
  const h = tab.hist;
  const prev = h.list[h.idx];
  const st = prev && prev.url === url ? prev.state : null;
  if (h.idx < 0) { h.list = [{ url, title, scroll, doc: tab.docId, state: null }]; h.idx = 0; }
  else h.list[h.idx] = { url, title, scroll, doc: tab.docId, state: st };
  if (tab === T) updateNav();
}

function updateNav() {
  $('back').disabled = !T || T.hist.idx <= 0;
  $('fwd').disabled = !T || T.hist.idx >= T.hist.list.length - 1;
}

function go(delta) {
  const h = T.hist;
  const i = h.idx + delta;
  if (i < 0 || i >= h.list.length) return;
  const old = h.list[h.idx];
  if (old) old.scroll = view.scrollTop;
  h.idx = i;
  updateNav();
  const e = h.list[i];
  // entries of the current document (fragments, pushState) don't reload it
  if (e.doc && e.doc === T.docId && T.loaded && !T.holding) {
    T.url = e.url;
    addr.value = e.url;
    view.scrollTop = e.scroll || 0;
    const fo = old && parseURL(old.url), fn = parseURL(e.url);
    if (fo && fn && fo.fragment !== fn.fragment && !e.state && !(old && old.state)) {
      if (fn.fragment) scrollToFragment(fn.fragment);
      jsSend(T, { type: 'hashchange', url: e.url, pop: true, state: null });
    } else jsSend(T, { type: 'popstate', url: e.url, state: e.state || null });
    saveSession();
    return;
  }
  navigate(e.url, { push: false, scroll: e.scroll });
}

function scrollToFragment(frag) {
  const y = call('anchor_y', frag);
  if (y >= 0) view.scrollTop = y;
}

function errorPage(url, msg, hint) {
  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  return `<!doctype html><title>Problem loading page</title><meta name="color-scheme" content="light dark"><style>body{font-family:sans-serif;margin:40px;color:#333}@media (prefers-color-scheme:dark){body{color:#ddd}}</style><body>
<h1 style="font-weight:normal;color:#b00">Problem loading page</h1><p><b>${esc(url)}</b></p><p><code>${esc(msg)}</code></p><p>${esc(hint)}</p>
<p><a href="about:home">Back to the start page</a></p>`;
}

// ------------------------------------------------------------------ sub-resources

// Identify an image from its first bytes (servers often mislabel images).
function sniffImageType(b) {
  const at = (i, ...v) => v.every((x, k) => b[i + k] === x);
  if (at(0, 0x89, 0x50, 0x4e, 0x47)) return 'image/png';
  if (at(0, 0x47, 0x49, 0x46, 0x38)) return 'image/gif';
  if (at(0, 0xff, 0xd8, 0xff)) return 'image/jpeg';
  if (at(0, 0x52, 0x49, 0x46, 0x46) && at(8, 0x57, 0x45, 0x42, 0x50)) return 'image/webp';
  if (at(4, 0x66, 0x74, 0x79, 0x70) && (at(8, 0x61, 0x76, 0x69, 0x66) || at(8, 0x61, 0x76, 0x69, 0x73))) return 'image/avif';
  if (at(0, 0x42, 0x4d)) return 'image/bmp';
  if (at(0, 0x00, 0x00, 0x01, 0x00)) return 'image/x-icon';
  const head = new TextDecoder().decode(b.subarray(0, 512)).trimStart().toLowerCase();
  if (head.startsWith('<svg') || (head.startsWith('<?xml') || head.startsWith('<!--') || head.startsWith('<!doctype svg')) && head.includes('<svg')) return 'image/svg+xml';
  return '';
}

// Animated GIF = more than one image descriptor (0x2C) after the header.
function gifFrameCount(b) {
  let n = 0;
  for (let i = 13; i < b.length - 9 && n < 2; i++) {
    if (b[i] === 0x21 && b[i + 1] === 0xf9 && b[i + 2] === 0x04 && b[i + 7] === 0x00 && b[i + 8] === 0x2c) n++;
  }
  return n;
}

// SVGs with a viewBox but no width/height have only an aspect ratio.
function svgRatio(text) {
  const m = /<svg\b[^>]*>/i.exec(text);
  if (!m) return null;
  const tag = m[0];
  const has = (a) => new RegExp('\\s' + a + '\\s*=\\s*["\']?\\s*[\\d.]+(px)?\\s*["\'\\s/>]', 'i').test(tag);
  if (has('width') && has('height')) return null;
  const vb = /viewBox\s*=\s*["']\s*[-\d.e]+[\s,]+[-\d.e]+[\s,]+([\d.e]+)[\s,]+([\d.e]+)/i.exec(tag);
  return vb ? [parseFloat(vb[1]), parseFloat(vb[2])] : [300, 150];
}

// Animated images are kept in a hidden part of the document so the host
// browser keeps advancing their frames; the canvas repaints while they show.
const imgHolder = document.createElement('div');
imgHolder.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;overflow:hidden;opacity:0.01;pointer-events:none;z-index:-1';
document.body.appendChild(imgHolder);

async function loadImage(tab, url, id) {
  const t0 = performance.now();
  try {
    const info = call('url_parse', url) === 0 ? outJSON() : null;
    let src = url, type = '', bytes = null;
    if (info && (info.scheme === 'data' || useRelay(info))) {
      const res = await fetchFollow(url, 'GET', null, '', true);
      if (res.status >= 400) throw new Error('HTTP ' + res.status);
      bytes = res.bytes;
      type = (res.contentType || '').split(';')[0].trim().toLowerCase();
      const sniffed = sniffImageType(bytes);
      if (sniffed && (!type.startsWith('image/') || type !== sniffed)) type = sniffed;
      src = URL.createObjectURL(new Blob([bytes], { type: type || 'application/octet-stream' }));
    }
    const img = new Image();
    img.decoding = 'async';
    img.src = src;
    try { await img.decode(); }
    finally { if (src !== url) URL.revokeObjectURL(src); }
    if (id !== tab.loadId) return;
    let w = img.naturalWidth, h = img.naturalHeight, mode = 1;
    const isSvg = type === 'image/svg+xml' || /\.svg(\?|#|$)/i.test(url) || url.startsWith('data:image/svg');
    if (isSvg && bytes) {
      const r = svgRatio(new TextDecoder().decode(bytes.subarray(0, 4096)));
      if (r) { [w, h] = r; mode = 2; }
    }
    if (!w || !h) { w = w || 300; h = h || 150; if (isSvg) mode = 2; }
    let drawable = img;
    const isGif = type === 'image/gif' || /\.gif(\?|#|$)/i.test(url);
    if (isGif && bytes && gifFrameCount(bytes) > 1) {
      const anim = await decodeAnimation(bytes, 'image/gif');
      if (id !== tab.loadId) return;
      if (anim) { drawable = anim; tab.animated.add(url); }
    } else if (isGif && !bytes) {
      // cross-origin GIF without bytes: let the host animate it in the DOM
      imgHolder.appendChild(img);
      tab.animated.add(url);
    }
    tab.images.set(url, drawable);
    withTab(tab, () => call('image_state', url, w, h, mode));
    jsImage(tab, url, true, w, h);
    if (!url.startsWith('data:')) netLog(tab, { url, method: 'GET', status: 200, type: 'image', size: bytes ? bytes.length : 0, ms: Math.round(performance.now() - t0) });
  } catch (e) {
    if (id !== tab.loadId) return;
    withTab(tab, () => call('image_state', url, 0, 0, 0));
    jsImage(tab, url, false, 0, 0);
    netLog(tab, { url, method: 'GET', status: 0, type: 'image', size: 0, ms: Math.round(performance.now() - t0), error: String(e && e.message || e) });
  }
  scheduleRelayout(tab);
}

// Decode every frame of an animated image with WebCodecs' ImageDecoder.
// Returns { frames: [{ bitmap, end }], total } or null if unsupported.
async function decodeAnimation(bytes, type) {
  if (typeof ImageDecoder === 'undefined') return null;
  try {
    const dec = new ImageDecoder({ data: bytes, type });
    await dec.tracks.ready;
    const count = Math.min(dec.tracks.selectedTrack.frameCount, 400);
    const frames = [];
    let t = 0;
    for (let i = 0; i < count; i++) {
      const { image } = await dec.decode({ frameIndex: i });
      const ms = Math.max(20, (image.duration || 100000) / 1000); // GIF delays under 20ms are clamped by browsers
      const bitmap = await createImageBitmap(image);
      image.close();
      t += ms;
      frames.push({ bitmap, end: t });
    }
    dec.close();
    return frames.length > 1 ? { frames, total: t, start: performance.now() } : null;
  } catch (e) { return null; }
}

// What to draw for an image URL right now (current frame for animations).
function drawableFor(url) {
  const d = T.images.get(url);
  if (!d || !d.frames) return d;
  const t = (performance.now() - d.start) % d.total;
  for (const f of d.frames) if (t < f.end) return f.bitmap;
  return d.frames[d.frames.length - 1].bitmap;
}

// Repaint ~12 times a second while an animated image is on screen.
let animTimer = 0;
function animateIfNeeded(visible) {
  if (visible && !animTimer) animTimer = setInterval(() => draw(), 50);
  if (!visible && animTimer) { clearInterval(animTimer); animTimer = 0; }
}

// ------------------------------------------------------------------ layout + paint

function scheduleRelayout(tab = T) {
  if (tab !== T) return; // background tabs lay out when they are shown
  clearTimeout(state.relayoutTimer);
  state.relayoutTimer = setTimeout(() => relayout(false), 60);
}

function relayout() {
  if (!T || T.holding) return; // keep the previous page on screen
  const w = view.clientWidth, h = view.clientHeight;
  const t0 = performance.now();
  W.layout(w, h);
  sel.runs = null;
  W.doc_info();
  const info = outJSON();
  T.docHeight = info.height; T.docWidth = info.width; T.bg = info.bg;
  spacer.style.height = Math.max(info.height, h) + 'px';
  spacer.style.width = Math.max(info.width, w) + 'px';
  T.lastLayoutMs = performance.now() - t0;
  W.pending_images();
  for (const u of outJSON()) loadImage(T, u, T.loadId);
  $('perf').textContent = `layout ${T.lastLayoutMs.toFixed(0)} ms`;
  if (state.overlay) {
    W.control_for_node(state.overlay.hit.control);
    const c = outJSON();
    if (c.x !== undefined) { Object.assign(state.overlay.hit, { x: c.x, y: c.y, w: c.w, h: c.h }); positionOverlay(); }
  }
  jsLayout(T);
  if (T.devOpen) devDirty(T);
  draw();
}

let drawQueued = false;
function draw() {
  if (drawQueued) return;
  drawQueued = true;
  requestAnimationFrame(() => { drawQueued = false; paint(); });
}

function fontSize(font) { const m = /([\d.]+)px/.exec(font); return m ? parseFloat(m[1]) : 16; }

function paint() {
  if (!T || T.holding) return;
  const dpr = window.devicePixelRatio || 1;
  const w = view.clientWidth, h = view.clientHeight;
  if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
    canvas.width = Math.round(w * dpr); canvas.height = Math.round(h * dpr);
    canvas.style.width = w + 'px'; canvas.style.height = h + 'px';
  }
  const sx = view.scrollLeft, sy = view.scrollTop;
  canvas.style.transform = `translate(${sx}px, 0)`;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.fillStyle = T.bg; ctx.fillRect(0, 0, w, h);
  ctx.translate(-sx, -sy);
  W.display_list(sy, sy + h);
  const dl = outJSON();
  ctx.textBaseline = 'alphabetic';
  let clipDepth = 0;
  let animVisible = false;
  for (const c of dl) {
    switch (c[0]) {
      case 'r': {
        ctx.fillStyle = c[5];
        if (c[6] > 0 && ctx.roundRect) { ctx.beginPath(); ctx.roundRect(c[1], c[2], c[3], c[4], Math.min(c[6], c[3] / 2, c[4] / 2)); ctx.fill(); }
        else ctx.fillRect(c[1], c[2], c[3], c[4]);
        break;
      }
      case 'b': drawBorder(c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8]); break;
      case 't': {
        const [, x, y, tw, font, color, text, deco, dcolor, ls] = c;
        ctx.font = font; ctx.fillStyle = color;
        if ('letterSpacing' in ctx) ctx.letterSpacing = ls ? ls + 'px' : '0px';
        ctx.fillText(text, x, y);
        if (deco) {
          const fs = fontSize(font), th = Math.max(1, fs / 14);
          ctx.fillStyle = dcolor;
          if (deco & 1) ctx.fillRect(x, y + Math.max(1, fs * 0.1), tw, th);
          if (deco & 2) ctx.fillRect(x, y - fs * 0.85, tw, th);
          if (deco & 4) ctx.fillRect(x, y - fs * 0.3, tw, th);
        }
        break;
      }
      case 'i': {
        const img = drawableFor(c[5]);
        if (img && c[3] > 0 && c[4] > 0) ctx.drawImage(img, c[1], c[2], c[3], c[4]);
        if (T.animated.has(c[5])) animVisible = true;
        break;
      }
      case 'g': {
        const [, x, y, bw, bh, url, ox, oy, tw, th, rx, ry] = c;
        const img = drawableFor(url);
        if (!img || tw <= 0 || th <= 0) break;
        if (T.animated.has(url)) animVisible = true;
        // visible part of the background area, further limited for repeat-x / repeat-y
        let x0 = Math.max(x, sx), y0 = Math.max(y, sy), x1 = Math.min(x + bw, sx + w), y1 = Math.min(y + bh, sy + h);
        if (!rx) { x0 = Math.max(x0, ox); x1 = Math.min(x1, ox + tw); }
        if (!ry) { y0 = Math.max(y0, oy); y1 = Math.min(y1, oy + th); }
        if (x1 <= x0 || y1 <= y0) break;
        if (!rx && !ry) {
          ctx.save(); ctx.beginPath(); ctx.rect(x0, y0, x1 - x0, y1 - y0); ctx.clip();
          ctx.drawImage(img, ox, oy, tw, th);
          ctx.restore();
          break;
        }
        // one pattern fill instead of drawing every tile
        let pat = T.patterns.get(img);
        if (!pat) { pat = ctx.createPattern(img, 'repeat'); T.patterns.set(img, pat); }
        const iw = img.naturalWidth || img.width, ih = img.naturalHeight || img.height;
        pat.setTransform(new DOMMatrix().translateSelf(ox, oy).scaleSelf(tw / iw, th / ih));
        ctx.fillStyle = pat;
        ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
        break;
      }
      case 'c': ctx.save(); ctx.beginPath(); ctx.rect(c[1], c[2], c[3], c[4]); ctx.clip(); clipDepth++; break;
      case 'p': if (clipDepth > 0) { ctx.restore(); clipDepth--; } break;
    }
  }
  while (clipDepth-- > 0) ctx.restore();
  paintFind(sy, sy + h);
  paintSelection(sy, sy + h);
  paintHighlight(ctx);
  animateIfNeeded(animVisible);
  if (state.overlay) positionOverlay();
}

function shade(color, f) {
  const m = /^#(..)(..)(..)$/.exec(color);
  if (!m) return color;
  const c = (h) => Math.max(0, Math.min(255, Math.round(parseInt(h, 16) * f))).toString(16).padStart(2, '0');
  return '#' + c(m[1]) + c(m[2]) + c(m[3]);
}

// Borders: each side is a trapezoid so corners mitre like CSS (CSS Backgrounds §4).
function drawBorder(x, y, w, h, wd, cols, styles, radius, cx = ctx) {
  const [t, r, b, l] = wd;
  if (radius > 0 && t === r && r === b && b === l && cols.every((c) => c === cols[0]) && styles.every((s) => s === styles[0]) && cx.roundRect) {
    cx.strokeStyle = cols[0]; cx.lineWidth = t;
    cx.setLineDash(styles[0] === 'dashed' ? [t * 3, t * 2] : styles[0] === 'dotted' ? [t, t] : []);
    cx.beginPath(); cx.roundRect(x + t / 2, y + t / 2, w - t, h - t, Math.max(0, radius - t / 2)); cx.stroke();
    cx.setLineDash([]);
    return;
  }
  const sides = [
    [[x, y], [x + w, y], [x + w - r, y + t], [x + l, y + t]],
    [[x + w, y], [x + w, y + h], [x + w - r, y + h - b], [x + w - r, y + t]],
    [[x + w, y + h], [x, y + h], [x + l, y + h - b], [x + w - r, y + h - b]],
    [[x, y + h], [x, y], [x + l, y + t], [x + l, y + h - b]],
  ];
  for (let i = 0; i < 4; i++) {
    const width = wd[i];
    if (width <= 0) continue;
    let col = cols[i];
    const st = styles[i];
    if (st === 'none' || st === 'hidden') continue;
    if (st === 'inset' || st === 'groove') col = (i === 0 || i === 3) ? shade(col, 0.6) : shade(col, 1.25);
    if (st === 'outset' || st === 'ridge') col = (i === 0 || i === 3) ? shade(col, 1.25) : shade(col, 0.6);
    if (st === 'dashed' || st === 'dotted') {
      cx.strokeStyle = col; cx.lineWidth = width;
      cx.setLineDash(st === 'dashed' ? [width * 3, width * 2] : [width, width]);
      cx.beginPath();
      if (i === 0) { cx.moveTo(x, y + t / 2); cx.lineTo(x + w, y + t / 2); }
      if (i === 1) { cx.moveTo(x + w - r / 2, y); cx.lineTo(x + w - r / 2, y + h); }
      if (i === 2) { cx.moveTo(x, y + h - b / 2); cx.lineTo(x + w, y + h - b / 2); }
      if (i === 3) { cx.moveTo(x + l / 2, y); cx.lineTo(x + l / 2, y + h); }
      cx.stroke(); cx.setLineDash([]);
      continue;
    }
    cx.fillStyle = col;
    const p = sides[i];
    cx.beginPath(); cx.moveTo(...p[0]); cx.lineTo(...p[1]); cx.lineTo(...p[2]); cx.lineTo(...p[3]); cx.closePath(); cx.fill();
    if (st === 'double' && width >= 3) {
      // carve out the middle third
      cx.fillStyle = T.bg;
      const k = width / 3;
      if (i === 0) cx.fillRect(x + l / 3, y + k, w - (l + r) / 3, k);
      if (i === 2) cx.fillRect(x + l / 3, y + h - 2 * k, w - (l + r) / 3, k);
      if (i === 1) cx.fillRect(x + w - 2 * k, y + t / 3, k, h - (t + b) / 3);
      if (i === 3) cx.fillRect(x + k, y + t / 3, k, h - (t + b) / 3);
    }
  }
}

// ------------------------------------------------------------------ interaction

function docPoint(ev) {
  const r = view.getBoundingClientRect();
  return [ev.clientX - r.left + view.scrollLeft, ev.clientY - r.top + view.scrollTop];
}

function isPage(t) { return t === canvas || t === spacer || t === view; }

// ------------------------------------------------------------------ text selection
// The engine exposes every painted text run; selection is a (run, offset)
// anchor/focus pair over those runs in paint order.

const sel = { runs: null, anchor: null, focus: null, dragging: false, down: null };
const selCtx = document.createElement('canvas').getContext('2d');

function runs() {
  if (!sel.runs) {
    W.text_runs();
    sel.runs = outJSON().map((r) => ({ x: r[0], y: r[1], w: r[2], font: r[3], text: r[4], ls: r[5], fs: fontSize(r[3]) }));
  }
  return sel.runs;
}

function prefixW(r, n) {
  if (n <= 0) return 0;
  if (n >= r.text.length) return r.w;
  selCtx.font = r.font;
  if ('letterSpacing' in selCtx) selCtx.letterSpacing = r.ls ? r.ls + 'px' : '0px';
  return selCtx.measureText(r.text.slice(0, n)).width;
}

function runBox(r) { return [r.y - r.fs * 0.95, r.y + r.fs * 0.3]; }

function overText(x, y) {
  for (const r of runs()) {
    const [t, b] = runBox(r);
    if (y >= t && y <= b && x >= r.x && x <= r.x + r.w) return true;
  }
  return false;
}

// Nearest character boundary to a document point.
function charAt(x, y) {
  const rs = runs();
  let best = -1, bestD = Infinity;
  for (let i = 0; i < rs.length; i++) {
    const r = rs[i];
    const [t, b] = runBox(r);
    const dy = y < t ? t - y : y > b ? y - b : 0;
    const dx = x < r.x ? r.x - x : x > r.x + r.w ? x - (r.x + r.w) : 0;
    const d = dy * 1000 + dx; // strongly prefer runs on the same line
    if (d < bestD) { bestD = d; best = i; }
  }
  if (best < 0) return null;
  const r = rs[best];
  if (x <= r.x) return { r: best, o: 0 };
  if (x >= r.x + r.w) return { r: best, o: r.text.length };
  let lo = 0, hi = r.text.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    const m = (prefixW(r, mid) + prefixW(r, mid + 1)) / 2;
    if (r.x + m < x) lo = mid + 1; else hi = mid;
  }
  return { r: best, o: lo };
}

function cmpPos(a, b) { return a.r - b.r || a.o - b.o; }

function selRange() {
  if (!sel.anchor || !sel.focus || cmpPos(sel.anchor, sel.focus) === 0) return null;
  const rs = runs();
  if (!rs.length) return null;
  const clamp = (p) => { const r = Math.min(p.r, rs.length - 1); return { r, o: Math.min(p.o, rs[r].text.length) }; };
  const a = clamp(sel.anchor), f = clamp(sel.focus);
  return cmpPos(a, f) < 0 ? [a, f] : [f, a];
}

function selectedText() {
  const range = selRange();
  if (!range) return '';
  const [s, e] = range;
  const rs = runs();
  let out = '', prev = null;
  for (let i = s.r; i <= e.r; i++) {
    const r = rs[i];
    const piece = r.text.slice(i === s.r ? s.o : 0, i === e.r ? e.o : r.text.length);
    if (prev) {
      if (Math.abs(r.y - prev.y) > prev.fs * 0.5) out += '\n';
      else if (r.x > prev.x + prev.w + 1) out += ' ';
    }
    out += piece;
    prev = r;
  }
  return out;
}

function paintSelection(y0, y1) {
  const range = selRange();
  if (!range) return;
  const [s, e] = range;
  const rs = runs();
  ctx.fillStyle = 'rgba(56, 132, 255, 0.35)';
  for (let i = s.r; i <= e.r; i++) {
    const r = rs[i];
    const [t, b] = runBox(r);
    if (b < y0 || t > y1) continue;
    const a = i === s.r ? s.o : 0, z = i === e.r ? e.o : r.text.length;
    const x0 = r.x + prefixW(r, a), x1 = r.x + prefixW(r, z);
    ctx.fillRect(x0, t, Math.max(1, x1 - x0), b - t);
  }
}

function clearSelectionSilently() { sel.anchor = sel.focus = null; sel.runs = null; sel.dragging = false; }

function clearSelection() { if (sel.anchor) { sel.anchor = sel.focus = null; draw(); } }

function selectAll() {
  const rs = runs();
  if (!rs.length) return;
  sel.anchor = { r: 0, o: 0 };
  sel.focus = { r: rs.length - 1, o: rs[rs.length - 1].text.length };
  draw();
}

function selectWord(p) {
  const t = runs()[p.r].text;
  const isW = (c) => /[\p{L}\p{N}_'’-]/u.test(c);
  let a = p.o, b = p.o;
  if (!isW(t[a] || '') && a > 0 && isW(t[a - 1])) { a--; b--; }
  while (a > 0 && isW(t[a - 1])) a--;
  while (b < t.length && isW(t[b])) b++;
  if (a === b) b = Math.min(t.length, b + 1);
  sel.anchor = { r: p.r, o: a }; sel.focus = { r: p.r, o: b };
}

function selectLine(p) {
  const rs = runs();
  const y = rs[p.r].y;
  let a = p.r, b = p.r;
  while (a > 0 && Math.abs(rs[a - 1].y - y) < 1) a--;
  while (b < rs.length - 1 && Math.abs(rs[b + 1].y - y) < 1) b++;
  sel.anchor = { r: a, o: 0 }; sel.focus = { r: b, o: rs[b].text.length };
}

async function copyText(t) {
  try { await navigator.clipboard.writeText(t); }
  catch (e) {
    const ta = document.createElement('textarea');
    ta.value = t; ta.style.position = 'fixed'; ta.style.opacity = '0';
    document.body.appendChild(ta); ta.select();
    try { document.execCommand('copy'); } catch (e2) { /* ignore */ }
    ta.remove();
  }
  status('Copied ' + (t.length > 60 ? t.length + ' characters' : '“' + t + '”'));
}

// ------------------------------------------------------------------ mouse

view.addEventListener('mousedown', (ev) => {
  if (!W || !T || T.holding || ev.button !== 0 || !isPage(ev.target)) return;
  hideMenu();
  if (state.overlay) state.overlay.el.blur();
  if (document.activeElement && document.activeElement !== document.body) document.activeElement.blur();
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  sel.down = { cx: ev.clientX, cy: ev.clientY, hit, multi: false };
  ev.preventDefault();
  if (hit.control !== undefined) return;
  const p = charAt(x, y);
  if (!p) { clearSelection(); return; }
  if (ev.detail === 2) { selectWord(p); sel.down.multi = true; draw(); return; }
  if (ev.detail >= 3) { selectLine(p); sel.down.multi = true; draw(); return; }
  if (ev.shiftKey && sel.anchor) sel.focus = p;
  else { sel.anchor = p; sel.focus = p; }
  sel.dragging = true;
  draw();
});

window.addEventListener('mousemove', (ev) => {
  if (!sel.dragging) return;
  const vr = view.getBoundingClientRect();
  if (ev.clientY > vr.bottom - 12) view.scrollTop += 24;
  else if (ev.clientY < vr.top + 12) view.scrollTop -= 24;
  const [x, y] = docPoint(ev);
  const p = charAt(x, y);
  if (p) { sel.focus = p; draw(); }
});

window.addEventListener('mouseup', (ev) => {
  if (ev.button !== 0 || !sel.down) return;
  const d = sel.down;
  sel.down = null;
  sel.dragging = false;
  const moved = Math.hypot(ev.clientX - d.cx, ev.clientY - d.cy) > 4;
  if (moved || d.multi) return; // that was a selection gesture
  if (!ev.shiftKey && d.hit.control === undefined) clearSelection();
  if (jsAlive(T)) {
    // the page's scripts see the click; the runtime performs the default action
    const [x, y] = docPoint(ev);
    jsEvent(T, { kind: 'click', target: nodeAt(x, y), x, y, button: 0, ctrl: ev.ctrlKey, shift: ev.shiftKey, alt: ev.altKey, meta: ev.metaKey });
    if (d.hit.control !== undefined && ['text', 'password', 'textarea', 'select'].includes(d.hit.kind)) openOverlay(d.hit);
    return;
  }
  if (d.hit.link) { openLink(d.hit.link, ev.ctrlKey || ev.metaKey); return; }
  if (d.hit.control !== undefined) handleControl(d.hit);
});

// Middle-click opens links in a new tab.
view.addEventListener('auxclick', (ev) => {
  if (ev.button !== 1 || !W) return;
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  if (hit.link) { ev.preventDefault(); openLink(hit.link, true); }
});

function scheduleHoverRestyle() {
  if (state.hoverQueued) return;
  state.hoverQueued = true;
  requestAnimationFrame(() => { state.hoverQueued = false; relayout(); });
}

view.addEventListener('mousemove', (ev) => {
  if (!T || T.holding) { view.style.cursor = 'progress'; return; }
  if (!W || sel.dragging) return;
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  let cursor = 'default';
  if (hit.control !== undefined) cursor = ['text', 'password', 'textarea'].includes(hit.kind) ? 'text' : 'pointer';
  else if (hit.link) cursor = 'pointer';
  else if (overText(x, y)) cursor = 'text';
  view.style.cursor = cursor;
  status(hit.link || '');
  if (jsAlive(T)) {
    const n = nodeAt(x, y);
    if (n !== T.hoverNode) { jsEvent(T, { kind: 'mouseover', target: n, from: T.hoverNode, x, y }); T.hoverNode = n; }
  }
  // :hover — only restyle when some rule depends on it and layout is cheap.
  if (W.hover(x, y) && T.lastLayoutMs < 80) scheduleHoverRestyle();
});

view.addEventListener('mouseleave', () => {
  if (!W) return;
  if (T && W.hover(-1e9, -1e9) && T.lastLayoutMs < 80) scheduleHoverRestyle();
  status('');
});

function openLink(url, newTab) {
  if (/^javascript:/i.test(url)) { if (!jsAlive(T)) status(jsEnabled ? 'This page has no running scripts' : 'JavaScript is disabled'); return; }
  if (newTab) { openTab(url, { activate: false }); return; }
  navigate(url);
}

// ------------------------------------------------------------------ context menu

const menu = document.createElement('div');
menu.id = 'ctx';
document.body.appendChild(menu);

function showMenu(items, cx, cy) {
  menu.innerHTML = '';
  for (const it of items) {
    if (it === '-') { const s = document.createElement('div'); s.className = 'sep'; menu.appendChild(s); continue; }
    const [label, fn, disabled, keys] = it;
    const b = document.createElement('button');
    b.textContent = label;
    if (keys) { const k = document.createElement('span'); k.className = 'k'; k.textContent = keys; b.appendChild(k); }
    b.disabled = !!disabled;
    b.addEventListener('click', () => { hideMenu(); fn(); });
    menu.appendChild(b);
  }
  menu.style.display = 'block';
  const r = menu.getBoundingClientRect();
  menu.style.left = Math.max(2, Math.min(cx, innerWidth - r.width - 4)) + 'px';
  menu.style.top = Math.max(2, Math.min(cy, innerHeight - r.height - 4)) + 'px';
}

function hideMenu() { menu.style.display = 'none'; }

document.addEventListener('mousedown', (e) => { if (!menu.contains(e.target)) hideMenu(); });
window.addEventListener('blur', hideMenu);

view.addEventListener('contextmenu', (ev) => {
  if (!W || !T || T.holding || !isPage(ev.target)) return;
  ev.preventDefault();
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  const items = [];
  if (hit.link) {
    items.push(['Open link', () => openLink(hit.link, false)], ['Open link in new tab', () => openLink(hit.link, true)], ['Copy link address', () => copyText(hit.link)], '-');
  }
  const text = selectedText();
  if (text) items.push(['Copy', () => copyText(text)], '-');
  items.push(
    ['Back', () => go(-1), $('back').disabled],
    ['Forward', () => go(1), $('fwd').disabled],
    ['Reload', () => $('reload').click()],
    '-',
    ['Select all', selectAll],
    ['View page source', () => openTab('view-source:' + T.url)],
    ['History', () => openTab('about:history')],
    ['Save page as…', savePage],
    '-',
    ['Inspect element', () => inspectAt(x, y)],
    ['JavaScript console' + (T.console.some((l) => l.startsWith('[error]')) ? ' (' + T.console.filter((l) => l.startsWith('[error]')).length + ' errors)' : ''), () => openDevtools('console')],
    ...(jsStateOf(T) === 'running' ? [['Pause JavaScript (F8)', () => pauseJS(T)]] : jsStateOf(T) === 'paused' ? [['Resume JavaScript (F8)', () => resumeJS(T)]] : []),
    [jsEnabled ? 'Disable JavaScript' : 'Enable JavaScript', () => setJsEnabled(!jsEnabled)],
  );
  showMenu(items, ev.clientX, ev.clientY);
});

function savePage() {
  W.page_source();
  const bytes = outBytes();
  const name = (T.url.replace(/[?#].*$/, '').split('/').filter(Boolean).pop() || 'page').replace(/[^\w.-]+/g, '_');
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([bytes], { type: 'text/html' }));
  a.download = /\.\w+$/.test(name) && !/^(about|view-source):/.test(name) ? name : name + '.html';
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 5000);
}

window.addEventListener('keydown', (e) => {
  const mod = e.ctrlKey || e.metaKey;
  if (!mod || e.key.toLowerCase() !== 'c') return;
  if (e.target === addr || (state.overlay && e.target === state.overlay.el)) return;
  const t = selectedText();
  if (t) { e.preventDefault(); copyText(t); }
});

function handleControl(hit) {
  switch (hit.kind) {
    case 'checkbox': case 'radio':
      W.toggle(hit.control); relayout(); break;
    case 'submit': doSubmit(hit.control); break;
    case 'text': case 'password': case 'textarea': case 'select':
      openOverlay(hit); break;
    default: break;
  }
}

function doSubmit(node) {
  W.submit(node);
  const s = outJSON();
  if (!s.url) return;
  if (s.method === 'POST') navigate(s.url, { method: 'POST', body: s.body, ctype: s.enctype });
  else navigate(s.url);
}

// Editing uses a native element overlaid on the canvas; its value is written
// back into the engine (which owns all form state) and the page re-laid-out.
function openOverlay(hit) {
  closeOverlay();
  let el;
  if (hit.kind === 'select') {
    el = document.createElement('select');
    for (const [v, label, sel] of hit.options) {
      const o = document.createElement('option'); o.value = v; o.textContent = label;
      if (hit.value ? v === hit.value : sel) o.selected = true;
      el.appendChild(o);
    }
  } else if (hit.kind === 'textarea') {
    el = document.createElement('textarea'); el.value = hit.value;
  } else {
    el = document.createElement('input'); el.type = hit.kind === 'password' ? 'password' : 'text'; el.value = hit.value;
  }
  el.className = 'overlay';
  state.overlay = { el, hit };
  view.appendChild(el);
  positionOverlay();
  el.focus();
  const tab = T;
  const commit = () => { W && withTab(tab, () => call('set_value', hit.control, el.value)); };
  jsEvent(tab, { kind: 'focus', target: hit.control });
  el.addEventListener('input', () => { commit(); jsEvent(tab, { kind: 'input', target: hit.control, value: el.value }); });
  el.addEventListener('change', () => {
    commit();
    if (hit.kind === 'select') { jsEvent(tab, { kind: 'input', target: hit.control, value: el.value }); closeOverlay(); relayout(); }
  });
  el.addEventListener('keydown', (e) => {
    const sent = jsEvent(tab, { kind: 'key', key: e.key, code: e.code, target: hit.control, ctrl: e.ctrlKey, shift: e.shiftKey, alt: e.altKey, meta: e.metaKey });
    // with scripts, the runtime performs implicit submission
    if (e.key === 'Enter' && hit.kind !== 'textarea') { commit(); if (!sent) { closeOverlay(); relayout(); doSubmit(hit.control); } }
    if (e.key === 'Escape') { closeOverlay(); relayout(); }
  });
  el.addEventListener('blur', () => setTimeout(() => {
    if (state.overlay && state.overlay.el === el) { commit(); closeOverlay(); relayout(); }
    jsEvent(tab, { kind: 'change', target: hit.control });
    jsEvent(tab, { kind: 'blur', target: hit.control });
  }, 100));
}

function positionOverlay() {
  const { el, hit } = state.overlay;
  el.style.left = hit.x + 'px'; el.style.top = hit.y + 'px';
  el.style.width = hit.w + 'px'; el.style.height = hit.h + 'px';
}

function closeOverlay() {
  if (state.overlay) { state.overlay.el.remove(); state.overlay = null; }
}

view.addEventListener('scroll', () => { hideMenu(); draw(); });
window.addEventListener('resize', () => { scheduleRelayout(); });
$('back').onclick = () => go(-1);
$('fwd').onclick = () => go(1);
$('reload').onclick = () => (T.loading ? stopLoading() : navigate(T.url, { push: false, scroll: view.scrollTop }));
$('home').onclick = () => navigate(homeURL());
$('nav').addEventListener('submit', (e) => { e.preventDefault(); navigate(addr.value); addr.blur(); });
view.addEventListener('scroll', () => saveSession());
let jsScrollQueued = false;
view.addEventListener('scroll', () => {
  if (!jsAlive(T) || jsScrollQueued) return;
  jsScrollQueued = true;
  requestAnimationFrame(() => { jsScrollQueued = false; jsSend(T, { type: 'scroll', y: view.scrollTop }); });
});
window.addEventListener('keydown', (e) => {
  const inField = e.target === addr || (state.overlay && e.target === state.overlay.el);
  if (e.key === 'Escape') { hideMenu(); if (T.loading && !inField) stopLoading(); }
  if (inField) return;
  const mod = e.ctrlKey || e.metaKey;
  if (jsAlive(T) && e.target !== addr && !/^(Shift|Control|Alt|Meta)$/.test(e.key)) jsEvent(T, { kind: 'key', key: e.key, code: e.code, target: -1, ctrl: e.ctrlKey, shift: e.shiftKey, alt: e.altKey, meta: e.metaKey });
  if (e.altKey && /^[1-9]$/.test(e.key)) { e.preventDefault(); const t = e.key === '9' ? tabs[tabs.length - 1] : tabs[+e.key - 1]; if (t) switchTab(t); }
  if (e.altKey && e.key.toLowerCase() === 't') { e.preventDefault(); openTab('about:home'); addr.focus(); addr.select(); }
  if (e.altKey && e.key.toLowerCase() === 'w') { e.preventDefault(); closeTab(T); }
  if (e.altKey && e.key.toLowerCase() === 'h') { e.preventDefault(); openTab('about:history'); }
  if (e.ctrlKey && (e.key === 'PageDown' || e.key === 'PageUp')) { e.preventDefault(); const i = tabs.indexOf(T) + (e.key === 'PageDown' ? 1 : -1); switchTab(tabs[(i + tabs.length) % tabs.length]); }
  if (e.altKey && e.key === 'ArrowLeft') go(-1);
  if (e.altKey && e.key === 'ArrowRight') go(1);
  if (mod && e.key.toLowerCase() === 'a') { e.preventDefault(); selectAll(); }
  if (mod && e.key.toLowerCase() === 'l') { e.preventDefault(); addr.focus(); addr.select(); }
  if (e.key === 'F5' || (mod && e.key.toLowerCase() === 'r')) { e.preventDefault(); $('reload').click(); }
});

// ------------------------------------------------------------------ boot

async function boot() {
  let bytes;
  const inline = document.getElementById('engine-wasm');
  if (inline) {
    const b64 = inline.textContent.trim();
    bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  } else {
    bytes = new Uint8Array(await (await fetch('engine.wasm')).arrayBuffer());
  }
  state.wasmBytes = bytes;
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  W = instance.exports;
  // Follow the system light/dark preference (prefers-color-scheme), live.
  W.set_dark(effectiveDark() ? 1 : 0); // theme setting or the system preference (settings.js)
  try {
    const r = await fetch('/__relay/info', { headers: { 'X-Relay': '1' } });
    const info = r.ok ? await r.json() : {};
    state.relay = info.relay === true;
    state.relayTls = info.tls === true;
  } catch (e) { state.relay = false; }
  modeEl.textContent = state.relay ? (state.relayTls ? 'HTTP(S): engine → relay' : 'HTTP: engine → relay (raw TCP)') : 'HTTP: fetch() fallback (CORS-limited)';
  modeEl.title = state.relay
    ? 'Requests are serialised and parsed by the Rust engine (RFC 9112) with its own cookie jar (RFC 6265); the local relay only pipes bytes over TCP' + (state.relayTls ? ' or TLS.' : '.')
    : 'No relay detected. http(s) pages load through the host browser\'s fetch(), which only works for servers that send CORS headers. Run the relay to browse any http:// site.';
  // Restore the previous session's tabs (lazily: only the active one loads now).
  const session = settings.startup === 'home' ? null : store.get('rwb.session', null);
  if (session && session.tabs && session.tabs.length) {
    for (const st of session.tabs) {
      const e = st.hist[st.idx] || st.hist[st.hist.length - 1];
      if (!e) continue;
      const tab = newTab(e.url);
      tab.hist = { list: st.hist.map((h) => ({ url: h.url, title: h.title, scroll: h.scroll || 0, state: h.state || null, doc: 0 })), idx: Math.min(st.idx, st.hist.length - 1) };
      tab.title = st.title || e.title || e.url;
      tab.needsLoad = true;
      tab.scroll = e.scroll || 0;
      tabs.push(tab);
    }
  }
  // A #url on the page address opens that URL (without touching host history).
  const deep = location.hash.length > 1 ? decodeURIComponent(location.hash.slice(1)) : '';
  if (deep || !tabs.length) {
    openTab(deep || homeURL());
  } else {
    renderTabs();
    switchTab(tabs[Math.max(0, Math.min(session.active, tabs.length - 1))]);
  }
}

boot().catch((e) => { status('Failed to start: ' + e); console.error(e); });
