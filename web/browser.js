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
  history: [],
  index: -1,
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
  if (info.scheme === 'http' && state.relay) {
    const req = call('http_build', method, url, body || new Uint8Array(0), ctype || '') === 0 ? outBytes() : null;
    if (!req) throw new Error(outStr());
    const r = await fetch(`/__relay?host=${encodeURIComponent(info.host)}&port=${info.port}`, {
      method: 'POST', headers: { 'X-Relay': '1', 'Content-Type': 'application/octet-stream' }, body: req,
    });
    if (!r.ok) throw new Error(await r.text());
    const raw = new Uint8Array(await r.arrayBuffer());
    if (call('http_parse', raw, method) !== 0) throw new Error('Bad HTTP response: ' + outStr());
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
  if (push) pushHistory(state.url, method === 'GET');
  state.images.clear();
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

function pushHistory(url) {
  state.history = state.history.slice(0, state.index + 1);
  state.history.push({ url, scroll: 0 });
  state.index = state.history.length - 1;
  updateNav();
}

function updateNav() {
  $('back').disabled = state.index <= 0;
  $('fwd').disabled = state.index >= state.history.length - 1;
}

function go(delta) {
  const i = state.index + delta;
  if (i < 0 || i >= state.history.length) return;
  state.history[state.index].scroll = view.scrollTop;
  state.index = i;
  updateNav();
  navigate(state.history[i].url, { push: false, scroll: state.history[i].scroll });
}

function scrollToFragment(frag) {
  const y = call('anchor_y', frag);
  if (y >= 0) view.scrollTop = y;
}

function errorPage(url, msg, hint) {
  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  return `<!doctype html><title>Problem loading page</title><body style="font-family:sans-serif;margin:40px;color:#333">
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
    if (info && (info.scheme === 'data' || (info.scheme === 'http' && state.relay))) {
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
  W.doc_info();
  const info = outJSON();
  state.docHeight = info.height; state.docWidth = info.width; state.bg = info.bg;
  spacer.style.height = Math.max(info.height, h) + 'px';
  spacer.style.width = Math.max(info.width, w) + 'px';
  $('perf').textContent = `layout ${(performance.now() - t0).toFixed(0)} ms`;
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

view.addEventListener('mousemove', (ev) => {
  if (!W) return;
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  view.style.cursor = hit.link || hit.control ? 'pointer' : 'default';
  if (hit.control && (hit.kind === 'text' || hit.kind === 'password' || hit.kind === 'textarea')) view.style.cursor = 'text';
  status(hit.link || '');
});

view.addEventListener('click', (ev) => {
  if (!W || ev.target !== canvas && ev.target !== spacer && ev.target !== view) return;
  const [x, y] = docPoint(ev);
  W.hit_test(x, y);
  const hit = outJSON();
  if (hit.link) {
    ev.preventDefault();
    if (/^javascript:/i.test(hit.link)) { status('JavaScript is not supported'); return; }
    if (ev.ctrlKey || ev.metaKey) { window.open(location.pathname + '#' + encodeURIComponent(hit.link)); return; }
    state.history[state.index] && (state.history[state.index].scroll = view.scrollTop);
    navigate(hit.link);
    return;
  }
  if (hit.control !== undefined) handleControl(hit);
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

view.addEventListener('scroll', draw);
window.addEventListener('resize', () => { scheduleRelayout(); });
$('back').onclick = () => go(-1);
$('fwd').onclick = () => go(1);
$('reload').onclick = () => navigate(state.url, { push: false, scroll: view.scrollTop });
$('home').onclick = () => navigate('about:home');
$('nav').addEventListener('submit', (e) => { e.preventDefault(); navigate(addr.value); });
window.addEventListener('keydown', (e) => {
  if (e.target === addr || (state.overlay && e.target === state.overlay.el)) return;
  if (e.altKey && e.key === 'ArrowLeft') go(-1);
  if (e.altKey && e.key === 'ArrowRight') go(1);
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
  try {
    const r = await fetch('/__relay/info', { headers: { 'X-Relay': '1' } });
    state.relay = r.ok && (await r.json()).relay === true;
  } catch (e) { state.relay = false; }
  modeEl.textContent = state.relay ? 'HTTP: engine → relay (raw TCP)' : 'HTTP: fetch() fallback (CORS-limited)';
  modeEl.title = state.relay
    ? 'http:// requests are serialised and parsed by the Rust engine (RFC 9112); the local relay only pipes bytes over TCP.'
    : 'No relay detected. http(s) pages load through the host browser\'s fetch(), which only works for servers that send CORS headers. Run the relay to browse any http:// site.';
  const start = location.hash.length > 1 ? decodeURIComponent(location.hash.slice(1)) : 'about:home';
  navigate(start);
}

boot().catch((e) => { status('Failed to start: ' + e); console.error(e); });
