"""Settings page in the web build (headless Chrome; relay on 8090 with --root web)."""
import sys, time, os
from playwright.sync_api import sync_playwright
out = sys.argv[1] if len(sys.argv) > 1 else '/tmp/ws'
os.makedirs(out, exist_ok=True)
fails = 0
def check(name, cond, detail=''):
    global fails
    print(('PASS ' if cond else 'FAIL ') + name + ('' if cond else '  — ' + str(detail))); fails += 0 if cond else 1
# click the control whose attributes include all given pairs
CLICK = """(pairs) => {
  W.js_snapshot(); const snap = JSON.parse(outStr()); let found = -1;
  const walk = (n) => { if (n[1] === 1 && pairs.every(([k, v]) => n[3].some(([a, b]) => a === k && b === v))) { if (found < 0) found = n[0]; } for (const k of n[4] || []) if (Array.isArray(k)) walk(k); };
  walk(snap.tree);
  W.geometry(); const g = JSON.parse(outStr());
  for (let i = 0; i < g.length; i += 5) if (g[i] === found) { view.scrollTop = Math.max(0, g[i + 2] - 200); relayout(); const r = view.getBoundingClientRect(); return [r.left + g[i + 1] + g[i + 3] / 2, r.top + g[i + 2] + g[i + 4] / 2 - view.scrollTop]; }
  return null; }"""
TEXT = """() => { W.js_snapshot(); const s = JSON.parse(outStr()); const t = (n) => n[1] === 3 ? n[2] : (n[1] === 1 && ['script','style','head'].includes(n[2])) ? '' : (n[4] || []).map(t).join(''); return t(s.tree).replace(/\\s+/g, ' '); }"""
with sync_playwright() as p:
    b = p.chromium.launch(executable_path='/usr/bin/google-chrome', args=['--no-proxy-server'])
    ctx = b.new_context(viewport={'width': 1200, 'height': 860}, color_scheme='light')
    pg = ctx.new_page()
    errors = []; pg.on('pageerror', lambda e: errors.append(str(e)))
    pg.goto('http://localhost:8090/'); pg.wait_for_function('typeof W !== "undefined" && W && T && !T.loading', timeout=15000)
    pg.evaluate("localStorage.removeItem('rwb.settings')")
    pg.evaluate("recordVisit('http://example.com/', 'x')")
    pg.click('#menubtn'); time.sleep(0.2)
    check('menu has Settings', 'Settings' in pg.inner_text('#ctx'))
    pg.click('#ctx button:has-text("Settings")'); time.sleep(1.0)
    check('menu → Settings opens about:settings', pg.evaluate('T.url') == 'about:settings', pg.evaluate('T.url'))
    pg.screenshot(path=f'{out}/01-settings.png')
    xy = pg.evaluate(CLICK, [['name', 'theme'], ['value', 'dark']]); pg.mouse.click(*xy); time.sleep(0.3)
    xy = pg.evaluate(CLICK, [['value', 'Save settings']]); pg.mouse.click(*xy); time.sleep(1.2)
    check('saving the form applies the dark theme', pg.evaluate("settings.theme === 'dark' && document.documentElement.classList.contains('theme-dark') && effectiveDark()"))
    check('address bar shows about:settings without the token', pg.evaluate('T.url') == 'about:settings' and 'Settings saved' in pg.evaluate(TEXT), pg.evaluate('T.url'))
    pg.screenshot(path=f'{out}/02-dark.png')
    n = pg.evaluate('browsingHistory.length')
    pg.evaluate("navigate('about:settings?action=clear-history&save=1&theme=light')"); time.sleep(1.0)
    check('a link without the token is refused', pg.evaluate('browsingHistory.length') == n and n > 0 and pg.evaluate("settings.theme") == 'dark' and 'was ignored' in pg.evaluate(TEXT))
    pg.screenshot(path=f'{out}/03-forged.png')
    pg.evaluate("navigate('about:settings')"); time.sleep(0.8)
    xy = pg.evaluate(CLICK, [['name', 'block']]); pg.mouse.click(*xy); time.sleep(0.2)
    pg.keyboard.type('https://ads.example'); pg.keyboard.press('Enter'); time.sleep(1.0)
    check('blocking a site from Settings', pg.evaluate("jsBlocked.has('https://ads.example')"), pg.evaluate('[...jsBlocked]'))
    n = pg.evaluate('browsingHistory.length')
    xy = pg.evaluate(CLICK, [['value', 'Clear browsing history']]); pg.mouse.click(*xy); time.sleep(1.0)
    check('Clear browsing history works', n > 0 and pg.evaluate('browsingHistory.length') == 0, (n, pg.evaluate('browsingHistory.length')))
    pg.evaluate("settings.startup = 'home'; settings.home = 'about:demo'; saveSettings()")
    pg.reload(); pg.wait_for_function('typeof W !== "undefined" && W && T && !T.loading', timeout=15000); time.sleep(0.5)
    check('startup: open the home page', pg.evaluate('tabs.length') == 1 and pg.evaluate('T.url') == 'about:demo', (pg.evaluate('tabs.length'), pg.evaluate('T.url')))
    pg.keyboard.press('Alt+,'); time.sleep(0.8)
    check('Alt+, opens Settings', pg.evaluate('T.url') == 'about:settings')
    xy = pg.evaluate(CLICK, [['value', 'Reset settings to defaults']]); pg.mouse.click(*xy); time.sleep(1.0)
    check('reset restores defaults', pg.evaluate("settings.theme === 'system' && settings.startup === 'restore' && jsBlocked.size === 0 && !document.documentElement.classList.contains('theme-dark')"))
    check('no errors', not errors, errors[:3])
    b.close()
print('all passed' if not fails else f'{fails} failed'); sys.exit(1 if fails else 0)
