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

const state = {
  relay: false,
  relayTls: false,
  hist: { idx: 0, max: 0, list: [], native: true }, // session history (mirrors window.history)
  lastLayoutMs: 0,
  url: 'about:home',
  docHeight: 0,
  docWidth: 0,
  bg: '#ffffff',
  images: new Map(), // url -> ImageBitmap|HTMLImageElement
  loadId: 0,
  relayoutTimer: 0,
  overlay: null,
};

function status(msg) { statusEl.textContent = msg || ''; }

// ------------------------------------------------------------------ network

const builtin = {
  'about:blank': '',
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
    return finishLocal(bytes, 'text/html; charset=utf-8', wantBytes);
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

// ------------------------------------------------------------------ navigation

async function navigate(url, { method = 'GET', body = null, ctype = '', push = true, scroll = 0 } = {}) {
  url = normalizeInput(url);
  const viewSource = url.startsWith('view-source:');
  const target = viewSource ? url.slice(12) : url;
  // same-document fragment navigation
  if (method === 'GET' && !viewSource && state.url && call('url_parse', target) === 0) {
    const t = outJSON();
    call('url_parse', state.url);
    const cur = outJSON();
    if (t.fragment && t.nofrag === cur.nofrag && state.loaded) {
      if (push) pushHistory(t.href);
      else replaceHistory(t.href);
      state.url = t.href; addr.value = t.href;
      scrollToFragment(t.fragment);
      return;
    }
  }
  const id = ++state.loadId;
  closeOverlay();
  status('Loading ' + target + ' …');
  addr.value = url;
  let res;
  try {
    res = await fetchFollow(target, method, body ? enc.encode(body) : null, ctype, false);
  } catch (e) {
    if (id !== state.loadId) return;
    const msg = String(e && e.message || e);
    const hint = /Failed to fetch|NetworkError|CORS/i.test(msg)
      ? (state.relay ? 'The server could not be reached.' : 'The page\'s server does not allow cross-origin requests from this page (CORS). Run the bundled relay server to browse arbitrary http:// sites.')
      : '';
    call('set_body', enc.encode(errorPage(target, msg, hint)), 'text/html; charset=utf-8');
    res = { status: 0, finalUrl: target };
  }
  if (id !== state.loadId) return;
  let finalUrl = res.finalUrl || target;
  if (viewSource) {
    W.take_body();
    call('set_body', outBytes(), 'text/plain; charset=utf-8');
  }
  state.loaded = false;
  call('load_document', viewSource ? 'view-source:' + finalUrl : finalUrl);
  const doc = outJSON();
  state.url = viewSource ? url : finalUrl;
  addr.value = state.url;
  document.title = doc.title + ' — RustWasm Browser';
  if (push) pushHistory(state.url);
  else replaceHistory(state.url, scroll);
  state.images.clear();
  clearSelection();
  relayout(true);
  view.scrollTop = scroll; view.scrollLeft = 0;
  state.loaded = true;
  await loadResources(doc.resources, id);
  if (id !== state.loadId) return;
  const frag = call('url_parse', state.url) === 0 ? outJSON().fragment : '';
  if (frag && !scroll) scrollToFragment(frag);
  status(res.status && res.status >= 400 ? `HTTP ${res.status}` : 'Done');
}

function normalizeInput(s) {
  s = s.trim();
  if (!s) return 'about:blank';
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s) && !/^[^:]+\.[a-z]{2,}:\d+/i.test(s) && !/^localhost:\d+/i.test(s)) return s;
  return 'http://' + s;
}

// Session history lives in the host page's history (pushState + #url), so the
// host browser's own back/forward buttons, keys and gestures work. If the
// History API is unavailable (e.g. a sandboxed frame) an internal list is used.
function histEntry(url, scroll = 0) { return { rwb: 1, url, idx: state.hist.idx, scroll }; }
function hashFor(url) { return '#' + encodeURIComponent(url).replace(/%3A/g, ':').replace(/%2F/g, '/'); }

function saveScroll() {
  const h = state.hist;
  if (h.list[h.idx]) h.list[h.idx].scroll = view.scrollTop;
  if (!h.native) return;
  try {
    const cur = history.state;
    if (cur && cur.rwb) history.replaceState({ ...cur, scroll: view.scrollTop }, '', location.href);
  } catch (e) { /* ignore */ }
}

function pushHistory(url) {
  saveScroll();
  const h = state.hist;
  h.idx += 1; h.max = h.idx;
  h.list.length = h.idx; h.list.push({ url, scroll: 0 });
  if (h.native) {
    try { history.pushState(histEntry(url), '', hashFor(url)); } catch (e) { h.native = false; }
  }
  updateNav();
}

function replaceHistory(url, scroll = 0) {
  const h = state.hist;
  h.list[h.idx] = { url, scroll };
  if (h.native) {
    try { history.replaceState(histEntry(url, scroll), '', hashFor(url)); } catch (e) { h.native = false; }
  }
  updateNav();
}

function updateNav() {
  $('back').disabled = state.hist.idx <= 0;
  $('fwd').disabled = state.hist.idx >= state.hist.max;
}

function go(delta) {
  const h = state.hist;
  const i = h.idx + delta;
  if (i < 0 || i > h.max) return;
  saveScroll();
  if (h.native) { history.go(delta); return; }
  h.idx = i;
  updateNav();
  navigate(h.list[i].url, { push: false, scroll: h.list[i].scroll });
}

window.addEventListener('popstate', (e) => {
  const st = e.state;
  if (st && st.rwb) {
    state.hist.idx = st.idx;
    if (st.idx > state.hist.max) state.hist.max = st.idx;
    updateNav();
    navigate(st.url, { push: false, scroll: st.scroll || 0 });
  } else if (location.hash.length > 1) {
    // the user edited the #url in the host address bar
    navigate(decodeURIComponent(location.hash.slice(1)));
  }
});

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

async function loadResources(list, id) {
  const tasks = [];
  const loadCss = async (r) => {
    try {
      const res = await fetchFollow(r.url, 'GET', null, '', true);
      if (id !== state.loadId) return;
      if (res.status >= 400) return;
      call('add_stylesheet', r.id, res.bytes, res.contentType || 'text/css');
      const more = outJSON();
      scheduleRelayout();
      await Promise.all(more.map((m) => loadCss(m)));
    } catch (e) { console.warn('css', r.url, e); }
  };
  const cssTasks = list.filter((r) => r.kind === 'css').map(loadCss);
  const imgTasks = list.filter((r) => r.kind === 'img').map((r) => loadImage(r.url, id));
  await Promise.all(cssTasks);
  if (id !== state.loadId) return;
  // background images referenced from stylesheets
  W.pending_images();
  const bgTasks = outJSON().map((u) => loadImage(u, id));
  scheduleRelayout();
  await Promise.all(imgTasks.concat(bgTasks));
}

async function loadImage(url, id) {
  try {
    let img;
    const info = call('url_parse', url) === 0 ? outJSON() : null;
    if (info && (info.scheme === 'data' || useRelay(info))) {
      const res = await fetchFollow(url, 'GET', null, '', true);
      if (res.status >= 400) throw new Error('HTTP ' + res.status);
      img = await createImageBitmap(new Blob([res.bytes], { type: res.contentType || '' }));
    } else {
      img = new Image();
      img.src = url;
      await img.decode();
    }
    if (id !== state.loadId) return;
    state.images.set(url, img);
    call('image_state', url, img.width, img.height, 1);
  } catch (e) {
    if (id !== state.loadId) return;
    call('image_state', url, 0, 0, 0);
  }
  scheduleRelayout();
}

// ------------------------------------------------------------------ layout + paint

function scheduleRelayout() {
  clearTimeout(state.relayoutTimer);
  state.relayoutTimer = setTimeout(() => relayout(false), 60);
}

function relayout() {
  const w = view.clientWidth, h = view.clientHeight;
  const t0 = performance.now();
  W.layout(w, h);
  sel.runs = null;
  W.doc_info();
  const info = outJSON();
  state.docHeight = info.height; state.docWidth = info.width; state.bg = info.bg;
  spacer.style.height = Math.max(info.height, h) + 'px';
  spacer.style.width = Math.max(info.width, w) + 'px';
  state.lastLayoutMs = performance.now() - t0;
  $('perf').textContent = `layout ${state.lastLayoutMs.toFixed(0)} ms`;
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
  const dpr = window.devicePixelRatio || 1;
  const w = view.clientWidth, h = view.clientHeight;
  if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
    canvas.width = Math.round(w * dpr); canvas.height = Math.round(h * dpr);
    canvas.style.width = w + 'px'; canvas.style.height = h + 'px';
  }
  const sx = view.scrollLeft, sy = view.scrollTop;
  canvas.style.transform = `translate(${sx}px, 0)`;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.fillStyle = state.bg; ctx.fillRect(0, 0, w, h);
  ctx.translate(-sx, -sy);
  W.display_list(sy, sy + h);
  const dl = outJSON();
  ctx.textBaseline = 'alphabetic';
  let clipDepth = 0;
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
        const img = state.images.get(c[5]);
        if (img && c[3] > 0 && c[4] > 0) ctx.drawImage(img, c[1], c[2], c[3], c[4]);
        break;
      }
      case 'g': {
        const [, x, y, bw, bh, url, ox, oy, tw, th, rx, ry] = c;
        const img = state.images.get(url);
        if (!img || tw <= 0 || th <= 0) break;
        ctx.save(); ctx.beginPath(); ctx.rect(x, y, bw, bh); ctx.clip();
        const x0 = rx ? ox - Math.ceil((ox - x) / tw) * tw : ox;
        const y0 = ry ? oy - Math.ceil((oy - y) / th) * th : oy;
        const x1 = rx ? x + bw : ox + 1, y1 = ry ? y + bh : oy + 1;
        let n = 0;
        for (let yy = y0; yy < y1 && n < 4000; yy += th) for (let xx = x0; xx < x1 && n < 4000; xx += tw, n++) ctx.drawImage(img, xx, yy, tw, th);
        ctx.restore();
        break;
      }
      case 'c': ctx.save(); ctx.beginPath(); ctx.rect(c[1], c[2], c[3], c[4]); ctx.clip(); clipDepth++; break;
      case 'p': if (clipDepth > 0) { ctx.restore(); clipDepth--; } break;
    }
  }
  while (clipDepth-- > 0) ctx.restore();
  paintSelection(sy, sy + h);
  if (state.overlay) positionOverlay();
}

function shade(color, f) {
  const m = /^#(..)(..)(..)$/.exec(color);
  if (!m) return color;
  const c = (h) => Math.max(0, Math.min(255, Math.round(parseInt(h, 16) * f))).toString(16).padStart(2, '0');
  return '#' + c(m[1]) + c(m[2]) + c(m[3]);
}

// Borders: each side is a trapezoid so corners mitre like CSS (CSS Backgrounds §4).
function drawBorder(x, y, w, h, wd, cols, styles, radius) {
  const [t, r, b, l] = wd;
  if (radius > 0 && t === r && r === b && b === l && cols.every((c) => c === cols[0]) && styles.every((s) => s === styles[0]) && ctx.roundRect) {
    ctx.strokeStyle = cols[0]; ctx.lineWidth = t;
    ctx.setLineDash(styles[0] === 'dashed' ? [t * 3, t * 2] : styles[0] === 'dotted' ? [t, t] : []);
    ctx.beginPath(); ctx.roundRect(x + t / 2, y + t / 2, w - t, h - t, Math.max(0, radius - t / 2)); ctx.stroke();
    ctx.setLineDash([]);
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
      ctx.strokeStyle = col; ctx.lineWidth = width;
      ctx.setLineDash(st === 'dashed' ? [width * 3, width * 2] : [width, width]);
      ctx.beginPath();
      if (i === 0) { ctx.moveTo(x, y + t / 2); ctx.lineTo(x + w, y + t / 2); }
      if (i === 1) { ctx.moveTo(x + w - r / 2, y); ctx.lineTo(x + w - r / 2, y + h); }
      if (i === 2) { ctx.moveTo(x, y + h - b / 2); ctx.lineTo(x + w, y + h - b / 2); }
      if (i === 3) { ctx.moveTo(x + l / 2, y); ctx.lineTo(x + l / 2, y + h); }
      ctx.stroke(); ctx.setLineDash([]);
      continue;
    }
    ctx.fillStyle = col;
    const p = sides[i];
    ctx.beginPath(); ctx.moveTo(...p[0]); ctx.lineTo(...p[1]); ctx.lineTo(...p[2]); ctx.lineTo(...p[3]); ctx.closePath(); ctx.fill();
    if (st === 'double' && width >= 3) {
      // carve out the middle third
      ctx.fillStyle = state.bg;
      const k = width / 3;
      if (i === 0) ctx.fillRect(x + l / 3, y + k, w - (l + r) / 3, k);
      if (i === 2) ctx.fillRect(x + l / 3, y + h - 2 * k, w - (l + r) / 3, k);
      if (i === 1) ctx.fillRect(x + w - 2 * k, y + t / 3, k, h - (t + b) / 3);
      if (i === 3) ctx.fillRect(x + k, y + t / 3, k, h - (t + b) / 3);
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
  if (!W || ev.button !== 0 || !isPage(ev.target)) return;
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
  // :hover — only restyle when some rule depends on it and layout is cheap.
  if (W.hover(x, y) && state.lastLayoutMs < 80) scheduleHoverRestyle();
});

view.addEventListener('mouseleave', () => {
  if (!W) return;
  if (W.hover(-1e9, -1e9) && state.lastLayoutMs < 80) scheduleHoverRestyle();
  status('');
});

function openLink(url, newTab) {
  if (/^javascript:/i.test(url)) { status('JavaScript is not supported'); return; }
  if (newTab) { window.open(location.pathname + location.search + hashFor(url), '_blank'); return; }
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
    const [label, fn, disabled] = it;
    const b = document.createElement('button');
    b.textContent = label;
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
  if (!W || !isPage(ev.target)) return;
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
    ['View page source', () => navigate('view-source:' + state.url)],
    ['Save page as…', savePage],
  );
  showMenu(items, ev.clientX, ev.clientY);
});

function savePage() {
  W.page_source();
  const bytes = outBytes();
  const name = (state.url.replace(/[?#].*$/, '').split('/').filter(Boolean).pop() || 'page').replace(/[^\w.-]+/g, '_');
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
  const commit = () => { W && call('set_value', hit.control, el.value); };
  el.addEventListener('input', commit);
  el.addEventListener('change', () => { commit(); if (hit.kind === 'select') { closeOverlay(); relayout(); } });
  el.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && hit.kind !== 'textarea') { commit(); closeOverlay(); relayout(); doSubmit(hit.control); }
    if (e.key === 'Escape') { closeOverlay(); relayout(); }
  });
  el.addEventListener('blur', () => setTimeout(() => { if (state.overlay && state.overlay.el === el) { commit(); closeOverlay(); relayout(); } }, 100));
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
$('reload').onclick = () => navigate(state.url, { push: false, scroll: view.scrollTop });
$('home').onclick = () => navigate('about:home');
$('nav').addEventListener('submit', (e) => { e.preventDefault(); navigate(addr.value); });
window.addEventListener('keydown', (e) => {
  const inField = e.target === addr || (state.overlay && e.target === state.overlay.el);
  if (e.key === 'Escape') hideMenu();
  if (inField) return;
  const mod = e.ctrlKey || e.metaKey;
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
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  W = instance.exports;
  // Follow the system light/dark preference (prefers-color-scheme), live.
  const darkMQ = window.matchMedia('(prefers-color-scheme: dark)');
  W.set_dark(darkMQ.matches ? 1 : 0);
  darkMQ.addEventListener('change', () => { W.set_dark(darkMQ.matches ? 1 : 0); relayout(); });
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
  const restored = (() => { try { return history.state && history.state.rwb ? history.state : null; } catch (e) { return null; } })();
  const start = restored ? restored.url : (location.hash.length > 1 ? decodeURIComponent(location.hash.slice(1)) : 'about:home');
  if (restored) { state.hist.idx = state.hist.max = restored.idx; }
  state.hist.list[state.hist.idx] = { url: start, scroll: 0 };
  navigate(start, { push: false, scroll: restored ? restored.scroll : 0 });
}

boot().catch((e) => { status('Failed to start: ' + e); console.error(e); });
