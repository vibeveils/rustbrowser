// Runs web/runtime.js in a bare ECMAScript realm (node:vm — like the native
// app's V8 isolate) against the real engine compiled to wasm, plays the
// browser's part of the protocol, and checks the results.
//
//   node tests/js/harness.js            run all tests in tests/js/cases/*.html
//   node tests/js/harness.js file.html  run one page and print its log
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const crypto = require('crypto');

const root = path.join(__dirname, '..', '..');
const wasmBytes = fs.readFileSync(path.join(root, 'web', 'engine.wasm'));
const runtimeSrc = fs.readFileSync(path.join(root, 'web', 'runtime.js'), 'utf8');

async function engine() {
  const enc = new TextEncoder(), dec = new TextDecoder();
  let mem;
  const { instance } = await WebAssembly.instantiate(wasmBytes, { env: { js_measure: (p, n, tp, tn) => tn * 4, js_font_metrics: () => 0 } });
  const x = instance.exports;
  mem = x.memory;
  const put = (s) => { const b = typeof s === 'string' ? enc.encode(s) : s; const p = x.alloc(b.length); new Uint8Array(mem.buffer, p, b.length).set(b); return [p, b.length]; };
  const out = () => dec.decode(new Uint8Array(mem.buffer, x.out_ptr(), x.out_len()));
  return {
    x,
    call(name, ...args) {
      const flat = [];
      for (const a of args) { if (typeof a === 'string' || a instanceof Uint8Array) flat.push(...put(a)); else flat.push(a); }
      const r = x[name](...flat);
      return { r, out: out() };
    },
  };
}

async function runPage(html, url, opts = {}) {
  const E = await engine();
  E.x.set_scripting(1);
  E.call('set_body', html, 'text/html');
  E.call('load_document', url);
  E.x.layout(1000, 700);
  const log = [];
  const sent = [];
  const scripts = opts.scripts || {};
  const ctx = vm.createContext({});
  const host = {
    send: (s) => sent.push(JSON.parse(s)),
    parse: (h, c) => E.call('parse_fragment', h, c).out,
    exec: (code, u) => {
      try { vm.runInContext(code, ctx, { filename: u, timeout: 2000 }); return ''; }
      catch (e) { return (e && e.name ? e.name + ': ' + e.message : String(e)); }
    },
    resolve: (b, r) => { const res = b ? E.call('url_join', b, r) : E.call('url_parse', r); if (res.r !== 0) return ''; return b ? res.out : JSON.parse(res.out).href; },
    random: (n) => [...crypto.randomBytes(n)],
  };
  ctx.__host = host;
  const rt = vm.runInContext(runtimeSrc + '\n//# sourceURL=runtime.js', ctx)(host);
  delete ctx.__host;
  let deadline = -1;
  let lastActivity = Date.now();
  let ready = false;
  const pump = () => { deadline = rt.flush(); if (sent.length) lastActivity = Date.now(); process(); };
  const process = () => {
    while (sent.length) {
      const m = sent.shift();
      switch (m.op) {
        case 'mutations': {
          const r = JSON.parse(E.call('apply_mutations', JSON.stringify(m.records)).out);
          if (r.applied !== m.records.length) log.push('!! engine rejected ' + (m.records.length - r.applied) + ' of ' + m.records.length + ' records');
          E.x.layout(1000, 700);
          break;
        }
        case 'console': log.push(m.level + ': ' + m.text); break;
        case 'error': log.push('ERROR: ' + m.text); break;
        case 'script': {
          let t = scripts[m.url];
          if (t === undefined && opts.dir && m.url.startsWith('http://test.local/')) { try { t = fs.readFileSync(path.join(opts.dir, m.url.slice(18)), 'utf8'); } catch (e) {} }
          setImmediate(() => { rt.receive(JSON.stringify({ type: 'script', id: m.id, ok: t !== undefined, text: t || '' })); pump(); });
          break;
        }
        case 'fetch': { if (global.process.env.TRACE) console.log('fetch op', m.url);
          let f = opts.fetch && opts.fetch(m);
          if (!f && opts.dir && m.url.startsWith('http://test.local/')) { try { const b = fs.readFileSync(path.join(opts.dir, m.url.slice(18).split('?')[0])); f = { ok: true, status: 200, statusText: 'OK', url: m.url, headers: [['content-type', m.url.endsWith('.json') ? 'application/json' : 'text/html']], body: b.toString('base64') }; } catch (e) { f = { ok: true, status: 404, statusText: 'Not Found', url: m.url, headers: [], body: '' }; } }
          setImmediate(() => { rt.receive(JSON.stringify(Object.assign({ type: 'fetch', id: m.id }, f || { ok: false, error: 'no route' }))); pump(); });
          break;
        }
        case 'ready': log.push('[ready]'); ready = true; break;
        case 'loaded': log.push('[loaded]'); break;
        default: log.push('op ' + JSON.stringify(m));
      }
    }
  };
  rt.receive(JSON.stringify({ type: 'start', url, snapshot: JSON.parse(E.call('js_snapshot').out), cookie: opts.cookie || '', viewport: { w: 1000, h: 700 }, userAgent: 'rwb-test' }));
  pump();
  rt.receive(JSON.stringify({ type: 'layout', rects: JSON.parse(E.call('geometry').out), vw: 1000, vh: 700, docW: 1000, docH: 700 }));
  pump();
  rt.receive(JSON.stringify({ type: 'images', list: [], all: true }));
  pump();
  // run timers until quiet (max 3 s simulated)
  const end = Date.now() + (opts.wait || 1500);
  while (Date.now() < end) {
    await new Promise((r) => setTimeout(r, 5));
    pump();
    if (deadline >= 0 && Date.now() >= deadline) { rt.tick(); pump(); }
    const idle = deadline < 0 || deadline - Date.now() > 100;
    if (opts.events && opts.events.length && idle && ready) {
      const ev = opts.events.shift();
      const target = typeof ev.target === 'string' ? nodeBySelector(E, ev.target) : ev.target;
      rt.receive(JSON.stringify(Object.assign({ type: 'event', seq: 1 }, ev, { target })));
      pump();
    }
    if (idle && !(opts.events && opts.events.length)) { await new Promise((r) => setTimeout(r, 20)); pump(); if ((deadline < 0 || deadline - Date.now() > 100) && !sent.length && Date.now() - lastActivity > 250) break; }
  }
  // final DOM as the engine sees it
  const snap = JSON.parse(E.call('js_snapshot').out);
  return { log, snap, E, text: textOf(snap.tree) };
}

function textOf(t) {
  const [, type, name, , kids] = t;
  if (type === 3) return name;
  if (type === 1 && (name === 'script' || name === 'style' || name === 'head')) return '';
  return (kids || []).map(textOf).join('');
}
function nodeBySelector(E, idAttr) {
  const snap = JSON.parse(E.call('js_snapshot').out);
  let found = -1;
  const walk = (t) => { if (t[1] === 1 && t[3].some(([k, v]) => k === 'id' && v === idAttr)) found = t[0]; for (const k of t[4] || []) if (Array.isArray(k)) walk(k); };
  walk(snap.tree);
  return found;
}

module.exports = { runPage };

if (require.main === module) {
  (async () => {
    const files = process.argv[2] ? [process.argv[2]] : ['cases', 'libs'].flatMap((d) => fs.readdirSync(path.join(__dirname, d)).filter((f) => f.endsWith('.html') && f !== 'fragment.html').map((f) => path.join(__dirname, d, f)));
    let failed = 0;
    for (const f of files) {
      const html = fs.readFileSync(f, 'utf8');
      const expect = /<!--\s*expect:([\s\S]*?)-->/.exec(html);
      const cfgm = /<!--\s*harness:([\s\S]*?)-->/.exec(html);
      const cfg = cfgm ? eval('(' + cfgm[1] + ')') : {};
      cfg.dir = path.dirname(f);
      const r = await runPage(html, 'http://test.local/' + path.basename(f), cfg);
      const body = r.text.replace(/\s+/g, ' ').trim();
      const want = expect ? expect[1].trim().split('\n').map((s) => s.trim()).filter(Boolean) : [];
      const missing = want.filter((w) => !(w.startsWith('log:') ? r.log.some((l) => l.includes(w.slice(4).trim())) : body.includes(w)));
      const errors = r.log.filter((l) => l.startsWith('ERROR') || l.startsWith('!!'));
      const ok = !missing.length && !errors.length;
      if (!ok) failed++;
      console.log((ok ? 'PASS ' : 'FAIL ') + path.basename(f));
      if (!ok || process.argv[2]) {
        for (const m of missing) console.log('   missing: ' + m);
        for (const l of r.log) console.log('   ' + l);
        if (process.argv[2]) console.log('   text: ' + body.slice(0, 2000));
      }
    }
    console.log(failed ? failed + ' failed' : 'all passed');
    process.exit(failed ? 1 : 0);
  })();
}
