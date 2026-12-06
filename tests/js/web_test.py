"""Exercise page JavaScript in the *web* build with headless Chrome.

Needs: the relay (tests run it as `relay --root web --port 8090 --no-open`),
the static servers for tests/js/cases (9100) and tests/js/libs (9200), and
tests/js/secserver.py (9300).

usage: python3 tests/js/web_test.py
"""
import json, re, sys, time
from playwright.sync_api import sync_playwright

BASE = 'http://localhost:8090/'

TEXT_JS = """() => {
  W.js_snapshot();
  const snap = JSON.parse(outStr());
  const t = (n) => n[1] === 3 ? n[2] : (n[1] === 1 && ['script','style','head'].includes(n[2])) ? '' : (n[4] || []).map(t).join('');
  return t(snap.tree).replace(/\\s+/g, ' ').trim();
}"""

CLICK_JS = """(id) => {
  W.js_snapshot();
  const snap = JSON.parse(outStr());
  let found = -1;
  const walk = (n) => { if (n[1] === 1 && n[3].some(([k, v]) => k === 'id' && v === id)) found = n[0]; for (const k of n[4] || []) if (Array.isArray(k)) walk(k); };
  walk(snap.tree);
  W.geometry();
  const g = JSON.parse(outStr());
  for (let i = 0; i < g.length; i += 5) if (g[i] === found) {
    const r = view.getBoundingClientRect();
    return [r.left + g[i + 1] + Math.min(5, g[i + 3] / 2) - view.scrollLeft, r.top + g[i + 2] + Math.min(5, g[i + 4] / 2) - view.scrollTop];
  }
  return null;
}"""


def run():
    fails = 0
    with sync_playwright() as p:
        b = p.chromium.launch(executable_path='/usr/bin/google-chrome', args=['--no-proxy-server'])
        pg = b.new_page(viewport={'width': 1100, 'height': 800})
        errors = []
        pg.on('pageerror', lambda e: errors.append(str(e)))

        def load(url, wait=2.5):
            pg.evaluate('(u) => navigate(u)', url)
            time.sleep(wait)

        def check(name, cond, detail=''):
            nonlocal fails
            print(('PASS ' if cond else 'FAIL ') + name + (('  — ' + detail) if detail and not cond else ''))
            if not cond:
                fails += 1

        pg.goto(BASE)
        pg.wait_for_function('typeof W !== "undefined" && W && T && !T.loading', timeout=15000)
        host_hist = pg.evaluate('history.length')

        # library pages: render + one click
        for name, click, expect in [
            ('jquery', 'btn', ['jQuery 3.7.1', 'added-item', 'ajax=hello from json', 'clicked via jquery']),
            ('vue', 'inc', ['Vue 3 app', 'count is 1', 'double 2', 'item: c']),
            ('react', 'rbtn', ['React 18.3.1', 'clicks: 1', 'fetched: hello from json']),
            ('alpine', 'abtn', ['Alpine count: 1', 'fruit: apple']),
            ('htmx', 'hbtn', ['htmx swapped this in']),
            ('lodash', None, ['chunks=[[1,2],[3,4],[5]]', 'debounced=1']),
        ]:
            load(f'http://127.0.0.1:9200/{name}.html')
            if click:
                xy = pg.evaluate(CLICK_JS, click)
                if xy:
                    pg.mouse.click(xy[0], xy[1])
                    time.sleep(1.0)
            text = pg.evaluate(TEXT_JS)
            missing = [e for e in expect if e not in text]
            check(f'{name} works in the web build', not missing, 'missing ' + ', '.join(missing) + ' | ' + text[:300])

        # behaviour suite
        for name, expect in [('dom', ['created-by-js', 'tpl:T1 T2', 'title=Changed']), ('events', ['order=capture-doc,target,bubble-div,bubble-doc']),
                             ('timers', ['seq=micro,t0,t10,int1,int2,int3,raf', 'loaded=yes dcl=yes']), ('write', ['before WRITTEN after', 'custom:Hello, rwb'])]:
            load(f'http://127.0.0.1:9100/{name}.html')
            text = pg.evaluate(TEXT_JS)
            missing = [e for e in expect if e not in text]
            check(f'{name}.html', not missing, 'missing ' + ', '.join(missing) + ' | ' + text[:300])

        # security checks page
        load('http://127.0.0.1:9300/sec.html', 4)
        text = pg.evaluate(TEXT_JS)
        passes, fails_ = text.count('PASS '), text.count('FAIL ')
        check(f'security page: {passes} checks passed, {fails_} failed', passes >= 21 and fails_ == 0, text[:1500])
        check('page could not navigate the tab to about:history', pg.evaluate('T.url').endswith('sec.html'), pg.evaluate('T.url'))
        check('no popup tab was opened', pg.evaluate('tabs.length') == 1, str(pg.evaluate('tabs.length')))
        load('http://localhost:9300/iso.html', 2)
        text = pg.evaluate(TEXT_JS)
        check('localStorage is partitioned by origin', 'sees localStorage: null' in text, text)

        # the runtime's realm is isolated from this page
        check('the host page realm was not touched', pg.evaluate('typeof window.$ === "undefined" && typeof window.Vue === "undefined" && typeof window.React === "undefined"'))
        check('host browser history untouched', pg.evaluate('history.length') == host_hist)

        # runaway script: the heartbeat removes the worker
        load('http://127.0.0.1:9300/loop.html', 8)
        alert = pg.evaluate('T.alert')
        check('infinite loop is stopped', bool(alert) and 'stopped' in alert, str(alert))
        check('host page stays responsive', pg.evaluate('1 + 1') == 2)
        check('sandbox iframes are cleaned up', pg.evaluate('document.querySelectorAll("iframe").length') <= 1)
        check('no errors in the host page', not errors, '; '.join(errors[:5]))
        b.close()
    print('all passed' if not fails else f'{fails} failed')
    return fails


if __name__ == '__main__':
    sys.exit(1 if run() else 0)
