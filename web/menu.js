'use strict';
// The main (⋮) menu and find in page for the web build.

const menubtn = document.getElementById('menubtn');
const findbar = document.getElementById('findbar');
const findinput = document.getElementById('findinput');
const findcount = document.getElementById('findcount');
const find = { open: false, matches: [], cur: 0, runsRef: null, query: '' };
const FIND_MAX = 5000;

// ---------------------------------------------------------------- ⋮ menu

function mainMenu() {
  const st = jsStateOf(T);
  const items = [
    ['New tab', () => openTab('about:home', { activate: true }), false, 'Alt+T'],
    ['Close tab', () => closeTab(T), false, 'Alt+W'],
    '-',
    ['History', () => openTab('about:history'), false, 'Alt+H'],
    ['Find in page…', openFind, false, 'Ctrl+F'],
    ['Save page as…', savePage, false, 'Ctrl+S'],
    ['View page source', () => openTab('view-source:' + T.url), false, 'Alt+U'],
    ['Select all', () => { selectAll(); draw(); }, false, 'Ctrl+A'],
    ['Reload', () => $('reload').click(), false, 'F5'],
    '-',
    ['Developer tools', () => openDevtools(''), false, 'Alt+I'],
    ['JavaScript console', () => openDevtools('console'), false, 'Alt+J'],
    ['Inspect element', () => { openDevtools(''); devPick = true; devDirty(T); }, false, 'Alt+C'],
  ];
  if (st === 'running') items.push(['Pause JavaScript', () => pauseJS(T), false, 'F8']);
  if (st === 'paused') items.push(['Resume JavaScript', () => resumeJS(T), false, 'F8']);
  items.push([jsEnabled ? 'Disable JavaScript' : 'Enable JavaScript', () => setJsEnabled(!jsEnabled)], '-', ['Settings', openSettings, false, 'Alt+,'], ['Keyboard shortcuts', () => openTab('about:shortcuts')]);
  const r = menubtn.getBoundingClientRect();
  showMenu(items, r.right, r.bottom + 4);
}
menubtn.addEventListener('click', (e) => { e.stopPropagation(); mainMenu(); });
menubtn.addEventListener('mousedown', (e) => e.stopPropagation());

function shortcutsPage() {
  const rows = [
    ['Tabs'], ['New tab', 'Alt+T'], ['Close tab', 'Alt+W'], ['Next / previous tab', 'Ctrl+PgDn / Ctrl+PgUp'], ['Go to tab 1–8 / last tab', 'Alt+1 … Alt+8 / Alt+9'], ['Open link in a new tab', 'Middle-click or Ctrl+click'],
    ['Navigation'], ['Focus the address bar', 'Ctrl+L'], ['Back / forward', 'Alt+← / Alt+→'], ['Reload', 'F5, Ctrl+R'], ['Stop loading', 'Esc'], ['History', 'Alt+H'],
    ['Page'], ['Find in page', 'Ctrl+F'], ['Next / previous match', 'Enter / Shift+Enter, F3 / Shift+F3'], ['Select all / copy', 'Ctrl+A / Ctrl+C'], ['Save page', 'Ctrl+S'], ['View source', 'Alt+U'],
    ['Developer tools'], ['Developer tools', 'Alt+I'], ['Console', 'Alt+J'], ['Inspect element', 'Alt+C'], ['Pause / resume JavaScript', 'F8'],
    ['Menu'], ['Main menu', '⋮ at the right of the toolbar'], ['Settings', 'Alt+,'],
  ];
  const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
  let h = '<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>Keyboard shortcuts</title><style>body{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}.wrap{max-width:760px;margin:0 auto;padding:28px 24px 60px}h1{font-weight:600}h2{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:26px 0 6px}table{border-collapse:collapse;width:100%}td{padding:6px 4px;border-bottom:1px solid #e9e6df}td:last-child{text-align:right;font:13px ui-monospace,monospace;color:#555}p{color:#777}@media (prefers-color-scheme: dark){body{background:#161514;color:#e7e5e1}td{border-color:#2a2825}td:last-child{color:#aaa}}</style></head><body><div class="wrap"><h1>Keyboard shortcuts</h1><p>This version runs inside another browser, which keeps Ctrl+T, Ctrl+W, F12 and similar keys for itself, so tab and tool shortcuts use Alt.</p>';
  let open = false;
  for (const [a, b] of rows) {
    if (b === undefined) { if (open) h += '</table>'; h += `<h2>${esc(a)}</h2><table>`; open = true; }
    else h += `<tr><td>${esc(a)}</td><td>${esc(b)}</td></tr>`;
  }
  return h + '</table></div></body></html>';
}

// ---------------------------------------------------------------- find in page

function placeFindbar() {
  const r = view.getBoundingClientRect();
  findbar.style.top = (r.top + 8) + 'px';
  findbar.style.right = (innerWidth - r.right + 14) + 'px';
}

function openFind() {
  find.open = true;
  findbar.hidden = false;
  placeFindbar();
  const s = typeof selectedText === 'function' ? selectedText() : '';
  if (s && !s.includes('\n') && s.length < 200) findinput.value = s;
  findinput.focus();
  findinput.select();
  findChanged();
}

function closeFind() {
  find.open = false;
  findbar.hidden = true;
  find.matches = [];
  draw();
}

// Runs are joined with single spaces so phrases wrapping across lines match; case-insensitive.
function findCompute() {
  find.matches = [];
  find.runsRef = null;
  const q = findinput.value.trim().toLowerCase();
  find.query = q;
  if (!q || !T || T.holding || !W) return;
  const rs = runs();
  find.runsRef = rs;
  let text = '';
  const map = []; // per char of text: [run, offset]
  rs.forEach((r, i) => {
    for (let o = 0; o < r.text.length; o++) {
      let c = r.text[o];
      if (/\s/.test(c)) { if (!text || text.endsWith(' ')) continue; c = ' '; }
      text += c.toLowerCase().length === 1 ? c.toLowerCase() : c;
      map.push([i, o]);
    }
    if (text && !text.endsWith(' ')) { text += ' '; map.push([i, r.text.length]); }
  });
  let i = text.indexOf(q);
  while (i >= 0 && find.matches.length < FIND_MAX) {
    const [sr, so] = map[i], [er, eo] = map[i + q.length - 1];
    find.matches.push([[sr, so], [er, eo + 1]]);
    i = text.indexOf(q, i + q.length);
  }
  if (find.cur >= find.matches.length) find.cur = 0;
}

function findCount() {
  const n = find.matches.length;
  findcount.textContent = !find.query ? '' : n ? `${find.cur + 1}/${n}${n >= FIND_MAX ? '+' : ''}` : 'No matches';
  findcount.className = find.query && !n ? 'none' : '';
}

function findReveal() {
  const m = find.matches[find.cur];
  if (!m) return;
  const r = runs()[m[0][0]];
  if (!r) return;
  const h = view.clientHeight;
  if (r.y - 30 < view.scrollTop + 50 || r.y + 10 > view.scrollTop + h) view.scrollTop = Math.max(0, r.y - h / 3);
}

function findChanged() {
  findCompute();
  const top = view.scrollTop, rs = runs();
  const i = find.matches.findIndex((m) => rs[m[0][0]] && rs[m[0][0]].y >= top);
  find.cur = i >= 0 ? i : 0;
  findReveal();
  findCount();
  draw();
}

function findStep(dir) {
  if (!find.open) { openFind(); return; }
  if (find.runsRef !== sel.runs) findCompute();
  const n = find.matches.length;
  if (!n) return;
  find.cur = (find.cur + dir + n) % n;
  findReveal();
  findCount();
  draw();
}

// called from paint(): highlight the visible matches
function paintFind(y0, y1) {
  if (!find.open || !find.query) return;
  if (find.runsRef !== sel.runs || !sel.runs) { findCompute(); findCount(); }
  const rs = runs();
  find.matches.forEach(([s, e], k) => {
    for (let i = s[0]; i <= e[0] && i < rs.length; i++) {
      const r = rs[i];
      const [t, b] = runBox(r);
      if (b < y0 || t > y1) continue;
      const a = i === s[0] ? s[1] : 0, z = i === e[0] ? e[1] : r.text.length;
      const x0 = r.x + prefixW(r, a), x1 = r.x + prefixW(r, z);
      ctx.fillStyle = k === find.cur ? 'rgba(255,150,50,.65)' : 'rgba(255,222,60,.55)';
      ctx.fillRect(x0, t, Math.max(2, x1 - x0), b - t);
    }
  });
}

findinput.addEventListener('input', findChanged);
findinput.addEventListener('keydown', (e) => {
  e.stopPropagation();
  if (e.key === 'Enter') { e.preventDefault(); findStep(e.shiftKey ? -1 : 1); }
  else if (e.key === 'Escape') { e.preventDefault(); closeFind(); }
  else if (e.key === 'F3' || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'g')) { e.preventDefault(); findStep(e.shiftKey ? -1 : 1); }
  else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') { e.preventDefault(); findinput.select(); }
});
document.getElementById('findprev').addEventListener('click', () => findStep(-1));
document.getElementById('findnext').addEventListener('click', () => findStep(1));
document.getElementById('findclose').addEventListener('click', closeFind);
window.addEventListener('resize', () => { if (find.open) placeFindbar(); });

window.addEventListener('keydown', (e) => {
  if (e.target === findinput || e.target === devinput) return;
  const mod = e.ctrlKey || e.metaKey;
  const k = e.key.toLowerCase();
  if (mod && !e.shiftKey && k === 'f') { e.preventDefault(); openFind(); return; }
  if (e.key === 'F3' || (mod && k === 'g' && find.open)) { e.preventDefault(); findStep(e.shiftKey ? -1 : 1); return; }
  if (mod && !e.shiftKey && k === 's') { e.preventDefault(); savePage(); return; }
  if (e.altKey && k === 'u') { e.preventDefault(); openTab('view-source:' + T.url); return; }
  if (e.altKey && e.key === ',') { e.preventDefault(); openSettings(); return; }
  if (e.key === 'Escape' && find.open && !devPick && document.activeElement !== addr) closeFind();
}, true);

// open Settings, reusing a tab that already shows it
function openSettings() {
  const t = tabs.find((x) => x.url.startsWith('about:settings'));
  if (t) { switchTab(t); navigate('about:settings', { tab: t, push: false }); }
  else openTab('about:settings');
}
