'use strict';
// about:settings for the web build. The page is an ordinary form rendered by
// the engine; changes are applied only when the request carries this
// session's secret token, so a web page cannot change settings or clear
// data by linking to about:settings?….

const SETTINGS_DEFAULT = { theme: 'system', startup: 'restore', home: 'about:home' };
let settings = Object.assign({}, SETTINGS_DEFAULT, (() => { try { return JSON.parse(localStorage.getItem('rwb.settings') || '{}'); } catch (e) { return {}; } })());
const settingsToken = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');
const systemDark = matchMedia('(prefers-color-scheme: dark)');

function saveSettings() { try { localStorage.setItem('rwb.settings', JSON.stringify(settings)); } catch (e) {} }
function effectiveDark() { return settings.theme === 'dark' || (settings.theme === 'system' && systemDark.matches); }
function homeURL() { return settings.home || 'about:home'; }

// theme: the browser's own UI and the pages it renders
function applyTheme() {
  document.documentElement.classList.toggle('theme-dark', settings.theme === 'dark');
  document.documentElement.classList.toggle('theme-light', settings.theme === 'light');
  if (typeof W !== 'undefined' && W) {
    W.set_dark(effectiveDark() ? 1 : 0);
    if (T) { relayout(); if (T.devOpen) devDirty(T); }
  }
}
applyTheme();
systemDark.addEventListener('change', applyTheme);

function settingsApply(query) {
  const q = new URLSearchParams(query || '');
  if (![...q.keys()].length) return null;
  if (q.get('t') !== settingsToken) return { warn: true, text: 'That link tried to change your settings and was ignored.' };
  let note = 'Settings saved.';
  if (q.has('save')) {
    if (['system', 'light', 'dark'].includes(q.get('theme'))) settings.theme = q.get('theme');
    if (['restore', 'home'].includes(q.get('startup'))) settings.startup = q.get('startup');
    if (q.has('home')) { const h = q.get('home').trim(); settings.home = h ? (h.includes(':') ? h : 'http://' + h) : 'about:home'; }
    if (q.has('js') !== jsEnabled) { jsEnabled = q.has('js'); try { localStorage.setItem('rwb.js', JSON.stringify(jsEnabled)); } catch (e) {} }
    saveSettings();
    applyTheme();
  }
  const persistBlocked = () => { try { localStorage.setItem('rwb.jsblocked', JSON.stringify([...jsBlocked])); } catch (e) {} };
  if (q.has('block')) {
    const v = q.get('block').trim();
    const k = siteKey(v.includes('://') ? v : 'https://' + v);
    if (k) { jsBlocked.add(k); persistBlocked(); note = 'JavaScript blocked on ' + k + '.'; }
    else note = 'Enter a site such as https://example.com to block.';
  }
  if (q.has('unblock')) { jsBlocked.delete(q.get('unblock')); persistBlocked(); note = 'JavaScript allowed on ' + q.get('unblock') + '.'; }
  const clearHistory = () => { browsingHistory = []; store.set('rwb.history', []); };
  const clearCookies = () => W.clear_cookies();
  const clearStorage = () => {
    for (let i = localStorage.length - 1; i >= 0; i--) { const k = localStorage.key(i); if (k && k.startsWith('rwb.ls:')) localStorage.removeItem(k); }
    for (const t of tabs) t.sessionStorage = {};
  };
  switch (q.get('action')) {
    case 'clear-history': clearHistory(); note = 'Browsing history cleared.'; break;
    case 'clear-cookies': clearCookies(); note = 'Cookies cleared.'; break;
    case 'clear-storage': clearStorage(); note = 'Site storage cleared (local and session storage).'; break;
    case 'clear-all': clearHistory(); clearCookies(); clearStorage(); note = 'History, cookies and site storage cleared.'; break;
    case 'reset':
      settings = Object.assign({}, SETTINGS_DEFAULT); saveSettings();
      jsEnabled = true; try { localStorage.setItem('rwb.js', 'true'); } catch (e) {}
      jsBlocked.clear(); persistBlocked();
      applyTheme();
      note = 'Settings reset to their defaults.';
      break;
  }
  return { text: note };
}

function settingsPage(query) {
  const note = settingsApply(query);
  const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
  const t = settingsToken;
  const radio = (name, val, label) => `<label class="opt"><input type="radio" name="${name}" value="${val}"${settings[name] === val ? ' checked' : ''}> ${label}</label>`;
  const action = (a, label, cls) => `<form action="about:settings" method="get" class="inline"><input type="hidden" name="t" value="${t}"><input type="hidden" name="action" value="${a}"><input type="submit" value="${label}" class="btn ${cls}"></form>`;
  const blocked = jsBlocked.size
    ? '<ul class="sites">' + [...jsBlocked].map((b) => `<li><span>${esc(b)}</span> <a href="about:settings?t=${t}&amp;unblock=${encodeURIComponent(b)}">Allow</a></li>`).join('') + '</ul>'
    : '<p class="muted">No sites are blocked.</p>';
  let storageSites = 0;
  for (let i = 0; i < localStorage.length; i++) if ((localStorage.key(i) || '').startsWith('rwb.ls:')) storageSites++;
  return `<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>Settings</title><style>
body{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}
.wrap{max-width:720px;margin:0 auto;padding:28px 24px 60px}
h1{font-weight:600;margin:0 0 6px} h2{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:30px 0 8px;border-bottom:1px solid #e4e1da;padding-bottom:6px}
.note{background:#ecfdf5;border:1px solid #a7f3d0;color:#065f46;padding:8px 12px;border-radius:6px;margin:14px 0}
.note.warn{background:#fef2f2;border-color:#fecaca;color:#991b1b}
.row{margin:8px 0} .opt{margin-right:18px} .muted{color:#888;font-size:13px;margin:4px 0}
input[type=text]{vertical-align:middle;padding:6px 9px;border:1px solid #ccc;border-radius:6px;font-size:14px;width:320px}
.btn{padding:7px 14px;border:1px solid #ccc;border-radius:6px;background:#fff;color:#222;font-size:14px}
.btn.primary{background:#c2410c;border-color:#c2410c;color:#fff} .btn.danger{color:#b91c1c;border-color:#fca5a5}
.inline{display:inline-block;margin:0 8px 8px 0}
.sites{list-style:none;padding:0;margin:6px 0} .sites li{padding:5px 0;border-bottom:1px solid #eee} .sites a{color:#1d4ed8;margin-left:12px;font-size:13px}
@media (prefers-color-scheme: dark){body{background:#161514;color:#e7e5e1} h2{border-color:#34312c} .btn{background:#1f1e1c;color:#eee;border-color:#444} input[type=text]{background:#1f1e1c;color:#eee;border-color:#444} .note{background:#0f2a20;border-color:#14532d;color:#a7f3d0} .note.warn{background:#3b1414;border-color:#7f1d1d;color:#fecaca} .sites li{border-color:#2a2825} .sites a{color:#8ab4f8}}
</style></head><body><div class="wrap">
<h1>Settings</h1>
${note ? `<div class="note${note.warn ? ' warn' : ''}">${esc(note.text)}</div>` : ''}
<form action="about:settings" method="get">
<input type="hidden" name="t" value="${t}"><input type="hidden" name="save" value="1">
<h2>Appearance</h2>
<div class="row">Theme: ${radio('theme', 'system', 'System')}${radio('theme', 'light', 'Light')}${radio('theme', 'dark', 'Dark')}</div>
<p class="muted">“System” follows your device's light or dark setting. The browser's toolbar and pages that support dark mode follow this.</p>
<h2>On startup</h2>
<div class="row">${radio('startup', 'restore', 'Reopen the tabs from last time')}${radio('startup', 'home', 'Open the home page')}</div>
<div class="row">Home page: <input type="text" name="home" value="${esc(settings.home)}"></div>
<p class="muted">The ⌂ button opens this page.</p>
<h2>JavaScript</h2>
<div class="row"><label><input type="checkbox" name="js" value="1"${jsEnabled ? ' checked' : ''}> Allow sites to run JavaScript</label></div>
<p class="muted">Scripts run in an isolated sandbox. You can also pause, stop or block them from the JS button next to the address bar.</p>
<div class="row"><input type="submit" value="Save settings" class="btn primary"></div>
</form>
<h3 style="font-size:14px;margin:18px 0 4px">Sites where JavaScript is blocked</h3>
${blocked}
<form action="about:settings" method="get"><input type="hidden" name="t" value="${t}"><input type="text" name="block" placeholder="https://example.com"> <input type="submit" value="Block" class="btn"></form>
<h2>Privacy and data</h2>
<p class="muted">${browsingHistory.length} pages in history · ${W ? W.cookie_count() : 0} cookies · local storage for ${storageSites} sites</p>
<div>${action('clear-history', 'Clear browsing history', 'danger')}${action('clear-cookies', 'Clear cookies', 'danger')}${action('clear-storage', 'Clear site storage', 'danger')}${action('clear-all', 'Clear everything', 'danger')}</div>
<p class="muted">Clearing cookies signs you out of sites. Open tabs are kept.</p>
<h2>About</h2>
<p class="muted">rwb (web version) — HTML, CSS, HTTP and layout by its own Rust engine compiled to WebAssembly; page JavaScript runs in a sandboxed worker.<br>Settings, history and tabs are kept in this browser's local storage for this page.</p>
${action('reset', 'Reset settings to defaults', '')}
</div></body></html>`;
}
