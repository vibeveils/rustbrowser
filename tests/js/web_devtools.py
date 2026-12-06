"""Developer tools and JS controls in the web build (headless Chrome).
Needs the relay on 8090 (--root web) and the test server on 9100.
usage: python3 tests/js/web_devtools.py [screenshot-dir]
"""
import sys, time, os
from playwright.sync_api import sync_playwright
out = sys.argv[1] if len(sys.argv) > 1 else '/tmp/wd'
os.makedirs(out, exist_ok=True)
fails = 0
def check(name, cond, detail=''):
    global fails
    print(('PASS ' if cond else 'FAIL ') + name + ('' if cond else '  — ' + str(detail)))
    fails += 0 if cond else 1
TICKS = """() => { W.js_snapshot(); const s = outStr(); const m = /\\["id","n"\\]\\],\\[\\[\\d+,3,"(\\d+)"/.exec(s); return m ? +m[1] : -1; }"""
with sync_playwright() as p:
    b = p.chromium.launch(executable_path='/usr/bin/google-chrome', args=['--no-proxy-server'])
    pg = b.new_page(viewport={'width': 1200, 'height': 860})
    errors = []
    pg.on('pageerror', lambda e: errors.append(str(e)))
    pg.goto('http://localhost:8090/')
    pg.wait_for_function('typeof W !== "undefined" && W && T && !T.loading', timeout=15000)
    pg.evaluate("navigate('http://127.0.0.1:9100/ticker.html')"); time.sleep(2.5)
    pg.keyboard.press('Alt+i'); time.sleep(0.8)
    check('Alt+I opens the developer tools', pg.evaluate('!document.getElementById("devpane").hidden && T.devOpen'))
    pg.screenshot(path=f'{out}/01-elements.png')
    # picker
    pg.keyboard.press('Alt+c'); time.sleep(0.3)
    vr = pg.evaluate('(() => { const r = view.getBoundingClientRect(); return [r.left, r.top]; })()')
    pg.mouse.move(vr[0] + 200, vr[1] + 75); time.sleep(0.4)
    pg.screenshot(path=f'{out}/02-picking.png')
    pg.mouse.click(vr[0] + 200, vr[1] + 75); time.sleep(0.6)
    sel = pg.evaluate('withTab(T, () => W.devtools_selected())')
    check('the picker selects the clicked element', sel >= 0, sel)
    pg.screenshot(path=f'{out}/03-picked.png')
    # console
    pg.keyboard.press('Alt+j'); time.sleep(0.4)
    pg.fill('#devinput', "$0.style.background = 'gold'; 6 * 7"); pg.press('#devinput', 'Enter'); time.sleep(0.8)
    pg.fill('#devinput', "document.querySelectorAll('p').length"); pg.press('#devinput', 'Enter'); time.sleep(0.8)
    pg.fill('#devinput', "nope()"); pg.press('#devinput', 'Enter'); time.sleep(0.8)
    con = pg.evaluate('T.console')
    check('console evaluates expressions in the page', '[result] 42' in con, con[-6:])
    check('console reports errors', any(l.startswith('[error] Uncaught ReferenceError') for l in con), con[-3:])
    check('$0 edits the selected element', 'gold' in pg.evaluate('(() => { W.js_snapshot(); return outStr(); })()'))
    pg.screenshot(path=f'{out}/04-console.png')
    # pause / resume
    pg.mouse.click(vr[0] + 600, vr[1] + 300)   # focus the page
    pg.keyboard.press('F8'); time.sleep(0.4)
    a = pg.evaluate(TICKS); time.sleep(1.5); b_ = pg.evaluate(TICKS)
    check('F8 pauses page scripts', a == b_ and a > 0, (a, b_))
    check('badge shows paused', 'JS ⏸' == pg.inner_text('#jsbadge'), pg.inner_text('#jsbadge'))
    pg.screenshot(path=f'{out}/05-paused.png')
    pg.keyboard.press('F8'); time.sleep(1.0)
    c = pg.evaluate(TICKS)
    check('F8 resumes page scripts', c > b_, (b_, c))
    # panel switching through the pane's own links
    xy = pg.evaluate("""(() => { const r = devnav.getBoundingClientRect(); for (let x = 0; x < r.width; x += 4) { if (devLinkAt(x, 15, true) === 'devtools:panel/network') return [r.left + x + 4, r.top + 15]; } return null; })()""")
    if xy: pg.mouse.click(xy[0], xy[1]); time.sleep(0.6)
    check('Network panel lists the requests', pg.evaluate('withTab(T, () => { W.devtools_panel(); return outStr(); })') == 'network' and len(pg.evaluate('T.network')) >= 2, pg.evaluate('T.network'))
    pg.screenshot(path=f'{out}/06-network.png')
    # JS menu
    pg.click('#jsbadge'); time.sleep(0.3)
    pg.screenshot(path=f'{out}/07-js-menu.png')
    check('JS menu offers pause/stop/block', all(t in pg.inner_text('#ctx') for t in ['Pause scripts', 'Stop scripts', 'Block JavaScript on']), pg.inner_text('#ctx'))
    pg.keyboard.press('Escape'); pg.mouse.click(vr[0] + 600, vr[1] + 300)
    pg.evaluate('stopScripts(T)'); time.sleep(0.3)
    a = pg.evaluate(TICKS); time.sleep(1.0); b_ = pg.evaluate(TICKS)
    check('Stop scripts stops the page', a == b_ and pg.inner_text('#jsbadge') == 'JS ✕', (a, b_, pg.inner_text('#jsbadge')))
    pg.evaluate('setSiteBlocked(T, true)'); time.sleep(2.0)
    check('blocking a site disables its scripts', pg.evaluate('!jsAlive(T) && jsStateOf(T) === "blocked on this site"') and pg.evaluate(TICKS) == 0)
    pg.evaluate('setSiteBlocked(T, false)'); time.sleep(2.0)
    check('unblocking runs them again', pg.evaluate('jsAlive(T)') and pg.evaluate(TICKS) > 0)
    check('no errors in the host page', not errors, errors[:3])
    b.close()
print('all passed' if not fails else f'{fails} failed')
sys.exit(1 if fails else 0)
