'use strict';
// JavaScript for pages in the web build.
//
// Page scripts run on the host browser's JS engine, but never in this page's
// realm: each document gets
//   * a hidden <iframe sandbox="allow-scripts"> (no allow-same-origin, so an
//     opaque origin: no access to this page, its storage or its cookies), whose
//     Content-Security-Policy forbids every kind of network request
//     (connect-src 'none', no remote scripts, no images/frames/forms), and
//   * inside it a dedicated Worker running web/runtime.js plus the page's
//     scripts. The worker has no DOM; network, storage and messaging globals
//     are removed from it before any page code runs.
// The runtime talks to us over a MessagePort. Every message is untrusted:
// same-origin policy, CORS, cookie/storage partitioning, navigation rules and
// popup blocking are enforced here. A heartbeat detects scripts that stop
// yielding; the iframe (and with it the worker) is then removed.

const JS_TASK_LIMIT_MS = 5000;
const JS_STORAGE_QUOTA = 5 * 1024 * 1024;
const JS_MAX_INFLIGHT = 32;
let jsEnabled = (() => { try { return JSON.parse(localStorage.getItem('rwb.js') || 'true') !== false; } catch (e) { return true; } })();
let jsSeq = 0;
let lastUserInput = 0, popupUsed = false;
window.addEventListener('mousedown', () => { lastUserInput = Date.now(); popupUsed = false; }, true);
window.addEventListener('keydown', () => { lastUserInput = Date.now(); popupUsed = false; }, true);

const SANDBOX_CSP = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob:; worker-src blob:; connect-src 'none'; img-src 'none'; style-src 'none'; font-src 'none'; media-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

// Runs inside the worker (serialised with Function.prototype.toString).
function workerBootstrap() {
  'use strict';
  const real = {
    setTimeout: self.setTimeout.bind(self), clearTimeout: self.clearTimeout.bind(self), URL: self.URL,
    getRandomValues: self.crypto.getRandomValues.bind(self.crypto), Module: WebAssembly.Module, Instance: WebAssembly.Instance,
    TextEncoder: self.TextEncoder, TextDecoder: self.TextDecoder, addEventListener: self.addEventListener.bind(self),
  };
  const geval = eval;
  self.onmessage = (e) => {
    self.onmessage = null;
    const port = e.ports[0];
    const send = port.postMessage.bind(port);
    const { runtime, wasm } = e.data;
    // the engine's HTML parser (for innerHTML & co.)
    const inst = new real.Instance(new real.Module(wasm), { env: { js_measure: () => 0, js_font_metrics: () => 0 } });
    const X = inst.exports, te = new real.TextEncoder(), td = new real.TextDecoder();
    const put = (s) => { const b = te.encode(s); const p = X.alloc(b.length); new Uint8Array(X.memory.buffer, p, b.length).set(b); return [p, b.length]; };
    const parse = (html, ctx) => {
      const [hp, hn] = put(String(html)), [cp, cn] = put(String(ctx));
      X.parse_fragment(hp, hn, cp, cn);
      X.dealloc(hp, hn); X.dealloc(cp, cn);
      return td.decode(new Uint8Array(X.memory.buffer, X.out_ptr(), X.out_len()));
    };
    // report uncaught errors and rejections
    real.addEventListener('error', (ev) => { send(JSON.stringify({ op: 'error', text: String(ev.message || ev.error) })); });
    real.addEventListener('unhandledrejection', (ev) => { const r = ev.reason; send(JSON.stringify({ op: 'error', text: 'Uncaught (in promise) ' + (r && r.message !== undefined ? (r.name || 'Error') + ': ' + r.message : String(r)) })); });
    // strip every way out of the realm (CSP blocks network access as well)
    const remove = ['fetch', 'XMLHttpRequest', 'WebSocket', 'WebSocketStream', 'EventSource', 'importScripts', 'indexedDB', 'caches', 'BroadcastChannel', 'Worker', 'SharedWorker',
      'WebTransport', 'postMessage', 'close', 'onmessage', 'onmessageerror', 'FileReaderSync', 'navigator', 'location', 'requestAnimationFrame', 'cancelAnimationFrame',
      'Request', 'Response', 'Headers', 'cookieStore', 'storage', 'serviceWorker', 'MessageChannel', 'MessagePort', 'webkitRequestFileSystem', 'webkitResolveLocalFileSystemURL', 'StorageManager', 'LockManager', 'Notification'];
    for (const n of remove) {
      for (let o = self; o && o !== Object.prototype; o = Object.getPrototypeOf(o)) { try { delete o[n]; } catch (err) {} }
      try { Object.defineProperty(self, n, { value: undefined, writable: true, configurable: true }); } catch (err) {}
    }
    const host = {
      send,
      parse,
      exec(code, url) {
        try { geval(String(code) + '\n//# sourceURL=' + String(url).replace(/[\s\0]/g, '')); return ''; }
        catch (err) { return err && err.name !== undefined ? err.name + ': ' + err.message : String(err); }
      },
      resolve(b, r) { try { return (b ? new real.URL(r, b) : new real.URL(r)).href; } catch (err) { return ''; } },
      random(n) { return Array.from(real.getRandomValues(new Uint8Array(Math.min(65536, n >>> 0)))); },
    };
    const rt = geval(runtime)(host);
    let timer = 0, queued = false, paused = false;
    const backlog = [];
    // flush after the microtask queue has drained; arm the next timer
    const settle = () => {
      if (queued) return;
      queued = true;
      real.setTimeout(() => {
        queued = false;
        const d = rt.flush();
        real.clearTimeout(timer);
        if (d >= 0 && !paused) timer = real.setTimeout(() => { if (!paused) { rt.tick(); settle(); } }, Math.max(0, d - Date.now()));
      }, 0);
    };
    port.onmessage = (ev) => {
      if (ev.data === 'ping') { send('pong'); return; }
      // paused by the user: hold events and timers until resumed
      if (ev.data === 'pause') { paused = true; real.clearTimeout(timer); return; }
      if (ev.data === 'resume') { paused = false; while (backlog.length && !paused) rt.receive(backlog.shift()); settle(); return; }
      if (paused) { backlog.push(ev.data); return; }
      rt.receive(ev.data);
      settle();
    };
  };
}

const SANDBOX_DOC = `<!DOCTYPE html><meta http-equiv="Content-Security-Policy" content="${SANDBOX_CSP}"><script>
addEventListener('message', function boot(e) {
  if (e.source !== parent) return;
  removeEventListener('message', boot);
  var w = new Worker(URL.createObjectURL(new Blob(['(' + e.data.bootstrap + ')()'], { type: 'text/javascript' })));
  w.postMessage({ runtime: e.data.runtime, wasm: e.data.wasm }, [e.ports[0]]);
});
<\/script>`;

let runtimeSource = null;
async function jsRuntimeSource() {
  if (runtimeSource) return runtimeSource;
  const inline = document.getElementById('rwb-runtime');
  runtimeSource = inline ? inline.textContent : await (await fetch('runtime.js')).text();
  return runtimeSource;
}

function scriptable(url) { return /^(https?:|file:|data:)/i.test(url); }
function parseURL(u) { return call('url_parse', u) === 0 ? outJSON() : null; }
function joinURL(base, rel) { return call('url_join', base, rel) === 0 ? outStr() : null; }
function originOf(u) {
  const x = typeof u === 'string' ? parseURL(u) : u;
  if (!x || (x.scheme !== 'http' && x.scheme !== 'https')) return 'null';
  const def = x.scheme === 'https' ? 443 : 80;
  return x.scheme + '://' + x.host + (x.port !== def ? ':' + x.port : '');
}
function jsAlive(tab) { return !!(tab && tab.js && !tab.js.dead); }

function jsSend(tab, msg) { if (jsAlive(tab)) tab.js.port.postMessage(typeof msg === 'string' ? msg : JSON.stringify(msg)); }

function jsEvent(tab, ev) {
  if (!jsAlive(tab)) return false;
  ev.type = 'event';
  ev.seq = ++jsSeq;
  jsSend(tab, ev);
  return true;
}

function stopJS(tab, reason) {
  const js = tab.js;
  if (!js) return;
  js.dead = true;
  clearInterval(js.heartbeat);
  js.port.onmessage = null;
  try { js.port.close(); } catch (e) {}
  js.iframe.remove(); // terminates the worker
  if (js.readyResolve) js.readyResolve();
  if (reason) {
    tab.console.push('[error] ' + reason);
    tab.jsStopped = reason;
    showAlert(tab, reason);
  }
  if (typeof devDirty === 'function') devDirty(tab);
}

// Start the runtime for the document just loaded into `tab` (engine has its DOM).
async function startJS(tab, force) {
  if (tab.js) stopJS(tab);
  tab.js = null;
  tab.console = [];
  tab.alert = null;
  tab.hoverNode = -1;
  tab.jsReady = Promise.resolve();
  if (tab === T) showAlert(tab, null);
  if (!jsAllowed(tab.url) || !scriptable(tab.url) || !(force || withTab(tab, () => W.has_scripts()))) return;
  const u = parseURL(tab.url);
  if (!u) return;
  const origin = originOf(u);
  let readyResolve;
  tab.jsReady = new Promise((r) => (readyResolve = r));
  const ch = new MessageChannel();
  const js = { doc: tab.docId, dead: false, inflight: 0, readyResolve, lastPong: Date.now() + 3000, iframe: document.createElement('iframe'), port: ch.port1, heartbeat: 0 };
  tab.js = js;
  const cookie = (u.scheme === 'http' || u.scheme === 'https') ? (call('script_cookies', tab.url, Date.now() / 1000), outStr()) : '';
  const local = origin !== 'null' ? Object.entries(store.get('rwb.ls:' + origin, {})) : [];
  const session = origin !== 'null' ? Object.entries((tab.sessionStorage && tab.sessionStorage[origin]) || {}) : [];
  const e = tab.hist.list[tab.hist.idx];
  const start = JSON.stringify({
    type: 'start', url: tab.url, referrer: tab.referrer || '', histLen: tab.hist.list.length, state: e && e.state !== undefined ? e.state : null,
    userAgent: navigator.userAgent.replace(/\)/, '; rwb)'), platform: navigator.platform,
    viewport: { w: view.clientWidth, h: view.clientHeight, docW: view.clientWidth, docH: Math.max(tab.docHeight || 0, view.clientHeight), sx: 0, sy: tab === T ? view.scrollTop : tab.scroll, dark: effectiveDark(), dpr: devicePixelRatio },
    cookie, storage: origin !== 'null', local, session,
  });
  const snapshot = withTab(tab, () => { W.js_snapshot(); return outStr(); });
  const runtime = await jsRuntimeSource();
  if (tab.js !== js) return;
  const iframe = js.iframe;
  iframe.setAttribute('sandbox', 'allow-scripts');
  iframe.setAttribute('aria-hidden', 'true');
  iframe.style.display = 'none';
  iframe.srcdoc = SANDBOX_DOC;
  ch.port1.onmessage = (ev) => onJS(tab, js, ev.data);
  ch.port1.postMessage(start.slice(0, -1) + ',"snapshot":' + snapshot + '}');
  iframe.onload = () => {
    if (js.dead) return;
    iframe.contentWindow.postMessage({ bootstrap: workerBootstrap.toString(), runtime, wasm: state.wasmBytes }, '*', [ch.port2]);
  };
  document.body.appendChild(iframe);
  // heartbeat: a worker that does not answer for 5 s is running away
  js.heartbeat = setInterval(() => {
    if (js.dead) return;
    if (Date.now() - js.lastPong > JS_TASK_LIMIT_MS + 1000) stopJS(tab, 'A script on this page was stopped because it ran for more than 5 seconds.');
    else js.port.postMessage('ping');
  }, 1000);
}

function jsLayout(tab) {
  if (!jsAlive(tab)) return;
  W.geometry();
  const rects = outStr();
  jsSend(tab, `{"type":"layout","vw":${view.clientWidth},"vh":${view.clientHeight},"docW":${tab.docWidth || view.clientWidth},"docH":${Math.max(tab.docHeight || 0, view.clientHeight)},"dark":${effectiveDark()},"rects":${rects}}`);
}

function jsImage(tab, url, ok, w, h, all) { jsSend(tab, { type: 'images', list: [[url, ok, w, h]], all: !!all }); }

function nodeAt(x, y) { return W.node_at(x, y); }

// ---- the alert / notice bar (browser chrome, not page content)
function showAlert(tab, text) {
  tab.alert = text;
  if (tab !== T) return;
  let bar = document.getElementById('jsbar');
  if (!bar) {
    bar = document.createElement('div');
    bar.id = 'jsbar';
    bar.innerHTML = '<span></span><button title="Dismiss">×</button>';
    bar.querySelector('button').onclick = () => { if (T) T.alert = null; bar.hidden = true; };
    view.parentNode.insertBefore(bar, view);
  }
  bar.hidden = !text;
  if (text) bar.querySelector('span').textContent = text;
}

// ---- script-initiated requests: same-origin policy and CORS (Fetch §3.2, §4.8–4.9)
const FORBIDDEN_HEADER = /^(accept-charset|accept-encoding|access-control-request-headers|access-control-request-method|connection|content-length|cookie|cookie2|date|dnt|expect|host|keep-alive|origin|referer|set-cookie|te|trailer|transfer-encoding|upgrade|via|proxy-.*|sec-.*)$/i;
const SAFE_RESPONSE = ['cache-control', 'content-language', 'content-length', 'content-type', 'expires', 'last-modified', 'pragma'];
function safelistedHeader(k, v) {
  k = k.toLowerCase();
  if (k === 'accept' || k === 'accept-language' || k === 'content-language') return v.length <= 128 && !/["():<>?@[\\\]{}]/.test(v);
  if (k === 'content-type') return v.length <= 128 && /^(application\/x-www-form-urlencoded|multipart\/form-data|text\/plain)$/i.test(v.split(';')[0].trim());
  return false;
}
const hdr = (h, n) => { const x = h.find(([k]) => k.toLowerCase() === n); return x ? x[1] : null; };
function corsCheck(h, origin, creds) {
  const acao = (hdr(h, 'access-control-allow-origin') || '').trim();
  if (!acao) return "No 'Access-Control-Allow-Origin' header is present on the requested resource";
  if (acao === '*') return creds ? "'Access-Control-Allow-Origin' must not be '*' when credentials are included" : null;
  if (acao !== origin) return "'Access-Control-Allow-Origin' does not match the page's origin";
  if (creds && (hdr(h, 'access-control-allow-credentials') || '').trim() !== 'true') return "'Access-Control-Allow-Credentials' must be 'true'";
  return null;
}
const listHas = (v, item, star) => (v || '').split(',').map((s) => s.trim().toLowerCase()).some((s) => s === item.toLowerCase() || (star && s === '*'));

// One HTTP exchange through the relay with explicit header fields.
async function relayExchange(url, method, headers, body, cookies) {
  const u = parseURL(url);
  const now = Date.now() / 1000;
  if (call('http_build_ex', method, url, body || new Uint8Array(0), JSON.stringify(headers), cookies ? 1 : 0, now) !== 0) throw new Error(outStr());
  const req = outBytes();
  const r = await fetch(`/__relay?host=${encodeURIComponent(u.host)}&port=${u.port}${u.scheme === 'https' ? '&tls=1' : ''}`, { method: 'POST', headers: { 'X-Relay': '1', 'Content-Type': 'application/octet-stream' }, body: req });
  if (!r.ok) throw new Error(await r.text());
  const raw = new Uint8Array(await r.arrayBuffer());
  const st = call('http_parse_ex', raw, method, url, Date.now() / 1000, cookies ? 1 : 0);
  if (st < 0) throw new Error('Bad HTTP response: ' + outStr());
  const meta = outJSON();
  W.take_body();
  meta.body = outBytes();
  return meta;
}

async function scriptFetch(docURL, m) {
  const doc = parseURL(docURL);
  let url = joinURL(docURL, m.url);
  if (!url) throw new Error('Invalid URL');
  url = url.replace(/#.*$/, '');
  let method = String(m.method || 'GET').toUpperCase();
  if (/^(CONNECT|TRACE|TRACK)$/.test(method) || !/^[A-Za-z0-9_-]+$/.test(method)) throw new Error(`'${method}' HTTP method is unsupported`);
  let target = parseURL(url);
  if (target.scheme === 'data') {
    if (call('data_url', url) !== 0) throw new Error('Bad data: URL');
    const ct = outStr(); W.take_body();
    return { status: 200, statusText: 'OK', url, headers: [['content-type', ct]], body: outBytes(), rtype: 'basic' };
  }
  if (target.scheme !== 'http' && target.scheme !== 'https') throw new Error(`URL scheme "${target.scheme}" is not supported for script requests`);
  const origin = originOf(doc);
  let headers = (m.headers || []).filter(([k, v]) => typeof k === 'string' && typeof v === 'string' && !FORBIDDEN_HEADER.test(k) && !/[\r\n\0]/.test(v));
  let body = m.body ? Uint8Array.from(atob(m.body), (c) => c.charCodeAt(0)) : null;
  const include = m.credentials === 'include';
  if (!state.relay || (target.scheme === 'https' && !state.relayTls)) {
    // no relay: the host browser's fetch (its own CORS checks apply; never its cookies)
    if (doc.scheme === 'https' && target.scheme === 'http') throw new Error('Mixed Content: insecure request blocked');
    const r = await fetch(url, { method, headers, body: body || undefined, credentials: 'omit', mode: 'cors', redirect: m.redirect === 'manual' ? 'manual' : m.redirect === 'error' ? 'error' : 'follow' });
    const hs = []; r.headers.forEach((v, k) => hs.push([k, v]));
    return { status: r.status, statusText: r.statusText, url: r.url, headers: hs, body: new Uint8Array(await r.arrayBuffer()), rtype: originOf(r.url) === origin ? 'basic' : 'cors', redirected: r.redirected };
  }
  let tainted = false, redirected = false;
  for (let hop = 0; hop < 20; hop++) {
    target = parseURL(url);
    if (doc.scheme === 'https' && target.scheme === 'http') throw new Error(`Mixed Content: the page at '${docURL}' was loaded over HTTPS, but requested an insecure resource '${url}'. This request has been blocked.`);
    const same = origin !== 'null' && originOf(target) === origin && !tainted;
    if (!same) tainted = true;
    if (!same && m.mode === 'same-origin') throw new Error('Request mode is "same-origin" but the URL\'s origin is not the same as the request origin');
    const send = headers.slice();
    if (doc.scheme === 'http' || doc.scheme === 'https') send.push(['Referer', same ? docURL.replace(/#.*$/, '') : origin + '/']);
    const cookies = same ? m.credentials !== 'omit' : include;
    if (!same && m.mode === 'no-cors') {
      if (!/^(GET|HEAD|POST)$/.test(method)) throw new Error("'no-cors' mode only allows GET, HEAD and POST");
      try { await relayExchange(url, method, send.filter(([k, v]) => k === 'Referer' || safelistedHeader(k, v)), body, cookies); } catch (e) {}
      return { status: 0, statusText: '', url: '', headers: [], body: new Uint8Array(0), rtype: 'opaque' };
    }
    if (!same) {
      send.push(['Origin', origin]);
      const simple = /^(GET|HEAD|POST)$/.test(method) && headers.every(([k, v]) => safelistedHeader(k, v));
      if (!simple) {
        const names = [...new Set(headers.filter(([k, v]) => !safelistedHeader(k, v)).map(([k]) => k.toLowerCase()))].sort();
        const pre = [['Origin', origin], ['Access-Control-Request-Method', method]];
        if (names.length) pre.push(['Access-Control-Request-Headers', names.join(',')]);
        const p = await relayExchange(url, 'OPTIONS', pre, null, false);
        if (p.status < 200 || p.status >= 300) throw new Error(`CORS preflight did not succeed (HTTP ${p.status})`);
        const e = corsCheck(p.headers, origin, include);
        if (e) throw new Error('CORS preflight: ' + e);
        if (!/^(GET|HEAD|POST)$/.test(method) && !listHas(hdr(p.headers, 'access-control-allow-methods'), method, !include)) throw new Error(`Method ${method} is not allowed by Access-Control-Allow-Methods`);
        for (const n of names) if (!listHas(hdr(p.headers, 'access-control-allow-headers'), n, !include)) throw new Error(`Request header field ${n} is not allowed by Access-Control-Allow-Headers`);
      }
    }
    const r = await relayExchange(url, method, send, body, cookies);
    const loc = hdr(r.headers, 'location');
    if ([301, 302, 303, 307, 308].includes(r.status) && loc) {
      if (m.redirect === 'error') throw new Error('redirect mode is set to error');
      if (m.redirect === 'manual') return { status: 0, statusText: '', url, headers: [], body: new Uint8Array(0), rtype: 'opaqueredirect' };
      if (!same) { const e = corsCheck(r.headers, origin, include); if (e) throw new Error('CORS: ' + e); }
      const next = joinURL(url, loc);
      if (!next || !/^https?:/.test(next)) throw new Error('redirect to a non-HTTP(S) URL');
      if ((r.status === 303 && method !== 'HEAD') || ((r.status === 301 || r.status === 302) && method === 'POST')) { method = 'GET'; body = null; headers = headers.filter(([k]) => k.toLowerCase() !== 'content-type'); }
      url = next;
      redirected = true;
      continue;
    }
    let out = r.headers.filter(([k]) => !/^set-cookie2?$/i.test(k)).map(([k, v]) => [k.toLowerCase(), v]);
    let rtype = 'basic';
    if (!same) {
      const e = corsCheck(r.headers, origin, include);
      if (e) throw new Error('CORS: ' + e);
      const expose = (hdr(r.headers, 'access-control-expose-headers') || '').toLowerCase().split(',').map((s) => s.trim());
      const star = !include && expose.includes('*');
      out = out.filter(([k]) => SAFE_RESPONSE.includes(k) || star || expose.includes(k));
      rtype = 'cors';
    }
    return { status: r.status, statusText: r.reason, url, headers: out, body: r.body, rtype, redirected };
  }
  throw new Error('too many redirects');
}

function mayNavigate(docURL, target) {
  const t = parseURL(target), d = parseURL(docURL);
  if (!t || !d) return 'Invalid URL';
  if (t.scheme === 'http' || t.scheme === 'https') return null;
  if (t.scheme === 'file' && d.scheme === 'file') return null;
  if (t.href === 'about:blank') return null;
  return `Not allowed to navigate the top frame to a "${t.scheme}:" URL from a web page`;
}

function b64(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

function onJS(tab, js, data) {
  if (js !== tab.js || js.dead || typeof data !== 'string') return;
  if (data === 'pong') { js.lastPong = Date.now(); return; }
  js.lastPong = Date.now();
  const MUT = '{"op":"mutations","records":';
  if (data.startsWith(MUT)) {
    const r = withTab(tab, () => { call('apply_mutations', data.slice(MUT.length, -1)); return outJSON(); });
    devDirty(tab);
    if (r.title && r.title !== tab.title) { tab.title = r.title; if (tab === T) document.title = tab.title + ' — RustWasm Browser'; renderTabs(); }
    if (r.resources && r.resources.length) loadResources(tab, r.resources, tab.loadId);
    if (r.applied) { if (tab === T) sel.runs = null; scheduleRelayout(tab); }
    return;
  }
  let m;
  try { m = JSON.parse(data); } catch (e) { return; }
  const docURL = tab.url;
  const reply = (msg) => { if (tab.js === js) jsSend(tab, msg); };
  switch (m.op) {
    case 'console': case 'error': {
      const level = m.op === 'error' ? 'error' : String(m.level);
      const text = String(m.text).slice(0, 4000);
      tab.console.push('[' + level + '] ' + text);
      if (tab.console.length > 500) tab.console.shift();
      tab.devFollowEnd = true;
      devDirty(tab);
      if (level === 'error' && !tab.loading) setStatus(tab, 'JavaScript error: ' + text.split('\n')[0]);
      break;
    }
    case 'ready': if (js.readyResolve) js.readyResolve(); break;
    case 'evalResult':
      tab.console.push((m.ok ? '[result] ' : '[error] ') + String(m.text));
      tab.devFollowEnd = true;
      devDirty(tab);
      break;
    case 'inspect':
      if (tab === T && m.node >= 0) { openDevtools(''); withTab(tab, () => call('devtools_command', 'reveal/' + m.node)); tab.devReveal = true; devDirty(tab); draw(); }
      break;
    case 'clearConsole': tab.console = []; devDirty(tab); break;
    case 'status': setStatus(tab, String(m.text).slice(0, 300)); break;
    case 'script': {
      const url = joinURL(docURL, String(m.url));
      const t = url && parseURL(url), d = parseURL(docURL);
      const ok = t && (t.scheme === 'https' || t.scheme === 'data' || (t.scheme === 'http' && d.scheme !== 'https'));
      if (!ok) { tab.console.push('[error] Blocked loading script ' + m.url); reply({ type: 'script', id: m.id, ok: false }); break; }
      const t0 = performance.now();
      fetchFollow(url, 'GET', null, '', true).then(
        (r) => {
          const ok = r.status >= 200 && r.status < 300, text = dec.decode(r.bytes);
          netLog(tab, { url: r.finalUrl || url, method: 'GET', status: r.status, type: 'script', size: r.bytes.length, ms: Math.round(performance.now() - t0) });
          if (ok) (tab.scripts = tab.scripts || []).push([r.finalUrl || url, text]);
          reply({ type: 'script', id: m.id, ok, text });
        },
        (e) => { netLog(tab, { url, method: 'GET', status: 0, type: 'script', size: 0, ms: Math.round(performance.now() - t0), error: String(e && e.message || e) }); reply({ type: 'script', id: m.id, ok: false }); });
      break;
    }
    case 'fetch': {
      if (js.inflight >= JS_MAX_INFLIGHT) { reply({ type: 'fetch', id: m.id, ok: false, error: 'too many concurrent requests' }); break; }
      js.inflight++;
      const t0 = performance.now();
      scriptFetch(docURL, m).then(
        (r) => {
          netLog(tab, { url: r.url || m.url, method: String(m.method || 'GET'), status: r.status, type: 'fetch (' + r.rtype + ')', size: r.body.length, ms: Math.round(performance.now() - t0), initiator: 'script' });
          reply({ type: 'fetch', id: m.id, ok: true, status: r.status, statusText: r.statusText, url: r.url, headers: r.headers, body: b64(r.body), rtype: r.rtype, redirected: !!r.redirected });
        },
        (e) => {
          netLog(tab, { url: String(m.url), method: String(m.method || 'GET'), status: 0, type: 'fetch', size: 0, ms: Math.round(performance.now() - t0), initiator: 'script', error: String(e && e.message || e) });
          reply({ type: 'fetch', id: m.id, ok: false, error: String(e && e.message || e) });
        },
      ).finally(() => js.inflight--);
      break;
    }
    case 'cookie':
      if (/^https?:/.test(docURL) && String(m.value).length <= 4096) call('set_script_cookie', String(m.value), docURL, Date.now() / 1000);
      break;
    case 'storage': {
      const origin = originOf(docURL);
      if (origin === 'null') break;
      const key = String(m.key), value = String(m.value);
      let map;
      if (m.area === 'session') { tab.sessionStorage = tab.sessionStorage || {}; map = tab.sessionStorage[origin] = tab.sessionStorage[origin] || {}; }
      else map = store.get('rwb.ls:' + origin, {});
      if (m.action === 'set') {
        let size = key.length + value.length;
        for (const k in map) if (k !== key) size += k.length + map[k].length;
        if (size > JS_STORAGE_QUOTA) break;
        map[key] = value;
      } else if (m.action === 'remove') delete map[key];
      else if (m.action === 'clear') for (const k in map) delete map[k];
      else break;
      if (m.area !== 'session') {
        try { localStorage.setItem('rwb.ls:' + origin, JSON.stringify(map)); } catch (e) {}
        for (const t of tabs) if (t !== tab && jsAlive(t) && originOf(t.url) === origin) jsSend(t, { type: 'storage', action: m.action, key, value, url: docURL });
      }
      break;
    }
    case 'navigate': case 'done': case 'open': {
      if (m.op === 'done' && m.action !== 'navigate') break;
      const url = joinURL(docURL, String(m.url));
      if (!url) break;
      const bad = mayNavigate(docURL, url);
      if (bad) { tab.console.push('[error] ' + bad); setStatus(tab, bad); break; }
      const user = Date.now() - lastUserInput < 2000;
      if (m.op === 'open' || (m.op === 'done' && m.newTab)) {
        if (user && !popupUsed) { popupUsed = true; openTab(url, { activate: m.op === 'open', after: tab }); }
        else setStatus(tab, 'Pop-up blocked: ' + url);
      } else navigate(url, { tab, push: !m.replace });
      break;
    }
    case 'submit': {
      if (!(m.node >= 0)) break;
      const s = withTab(tab, () => { W.submit(m.node); return outJSON(); });
      if (!s.url) break;
      const bad = mayNavigate(docURL, s.url);
      if (bad) { setStatus(tab, bad); break; }
      if (s.method === 'POST') navigate(s.url, { tab, method: 'POST', body: s.body, ctype: s.enctype });
      else navigate(s.url, { tab });
      break;
    }
    case 'reload': navigate(tab.url, { tab, push: false, scroll: tab === T ? view.scrollTop : tab.scroll }); break;
    case 'go': if (tab === T) go(Math.max(-100, Math.min(100, m.delta | 0))); break;
    case 'pushState': {
      const t = parseURL(String(m.url)), d = parseURL(docURL);
      if (!t || !d) break;
      const ok = (originOf(t) !== 'null' && originOf(t) === originOf(d)) || (d.scheme === 'file' && t.scheme === 'file' && t.nofrag.split('?')[0] === d.nofrag.split('?')[0]);
      if (!ok) break;
      const st = typeof m.state === 'string' && m.state.length < 2 * 1024 * 1024 ? m.state : null;
      if (m.replace) { const e = tab.hist.list[tab.hist.idx]; if (e) { e.url = t.href; e.state = st; } }
      else { pushHistory(tab, t.href, tab.title); tab.hist.list[tab.hist.idx].state = st; }
      tab.url = t.href;
      recordVisit(t.href, tab.title);
      if (tab === T && document.activeElement !== addr) addr.value = t.href;
      saveSession();
      break;
    }
    case 'scroll': if (tab === T) view.scrollTop = +m.y || 0; break;
    case 'focus': {
      if (tab !== T || document.activeElement === addr || !(m.node >= 0)) break;
      W.control_for_node(m.node);
      const c = outJSON();
      if (['text', 'password', 'textarea'].includes(c.kind)) openOverlay(c);
      break;
    }
    case 'clipboard': if (Date.now() - lastUserInput < 2000) copyText(String(m.text)); break;
    case 'alert': {
      const d = parseURL(docURL);
      let text = String(m.text).slice(0, 500).replace(/\n/g, ' ');
      if (m.kind === 'confirm' || m.kind === 'prompt') text += `   (${m.kind} dialogs are answered “Cancel”)`;
      showAlert(tab, (d && d.scheme === 'file' ? 'This file' : (d ? d.host : 'This page')) + ' says: ' + text);
      break;
    }
  }
}

// about:console?tab=N
function consolePage(query) {
  const id = +((/(?:^|&)tab=(\d+)/.exec(query || '') || [])[1] || 0);
  const tab = tabs.find((t) => t.id === id);
  const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const rows = tab ? tab.console.map((l) => `<li class="${l.startsWith('[error]') ? 'e' : l.startsWith('[warn]') ? 'w' : ''}">${esc(l)}</li>`).join('') : '';
  return `<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>Console</title><style>body{font:13px/1.45 monospace;margin:0;padding:16px 20px}h1{font:600 15px system-ui,sans-serif;margin:0 0 10px}ul{list-style:none;padding:0;margin:0}li{padding:3px 6px;border-bottom:1px solid #8883;white-space:pre-wrap}.e{color:#c00;background:#f001}.w{color:#a60}p{color:#888;font-family:system-ui,sans-serif}</style></head><body><h1>JavaScript console — ${esc(tab ? tab.url : '')}</h1><ul>${rows}</ul>${rows ? '' : '<p>No messages.</p>'}</body></html>`;
}

function setJsEnabled(on) {
  jsEnabled = on;
  try { localStorage.setItem('rwb.js', JSON.stringify(on)); } catch (e) {}
  setStatus(T, on ? 'JavaScript enabled' : 'JavaScript disabled');
  navigate(T.url, { push: false, scroll: view.scrollTop });
}
