"""⋮ menu and find in page in the web build (headless Chrome; relay on 8090 with --root web)."""
import sys, time
from playwright.sync_api import sync_playwright
out = sys.argv[1] if len(sys.argv) > 1 else '/tmp/wm'
import os; os.makedirs(out, exist_ok=True)
fails = 0
def check(name, cond, detail=''):
    global fails
    print(('PASS ' if cond else 'FAIL ') + name + ('' if cond else '  — ' + str(detail))); fails += 0 if cond else 1
with sync_playwright() as p:
    b = p.chromium.launch(executable_path='/usr/bin/google-chrome', args=['--no-proxy-server'])
    pg = b.new_page(viewport={'width': 1200, 'height': 860})
    errors = []; pg.on('pageerror', lambda e: errors.append(str(e)))
    pg.goto('http://localhost:8090/'); pg.wait_for_function('typeof W !== "undefined" && W && T && !T.loading', timeout=15000)
    pg.click('#menubtn'); time.sleep(0.3)
    txt = pg.inner_text('#ctx')
    check('menu lists the shortcut actions', all(t in txt for t in ['History', 'Find in page', 'Developer tools', 'Inspect element', 'JavaScript console', 'Keyboard shortcuts']), txt)
    check('menu shows shortcut hints', 'Ctrl+F' in txt and 'Alt+I' in txt, txt)
    pg.screenshot(path=f'{out}/01-menu.png')
    pg.click('#ctx button:has-text("Find in page")'); time.sleep(0.2)
    check('menu item opens the find bar', pg.evaluate('find.open && document.activeElement === findinput'))
    pg.keyboard.type('engine'); time.sleep(0.4)
    n = pg.evaluate('find.matches.length')
    check('find counts matches', n >= 3 and pg.inner_text('#findcount') == f'1/{n}', (n, pg.inner_text('#findcount')))
    pg.keyboard.press('Enter'); pg.keyboard.press('Enter'); time.sleep(0.2)
    check('Enter moves to the next match', pg.inner_text('#findcount') == f'3/{n}', pg.inner_text('#findcount'))
    pg.keyboard.press('Shift+Enter'); time.sleep(0.2)
    check('Shift+Enter goes back', pg.inner_text('#findcount') == f'2/{n}', pg.inner_text('#findcount'))
    pg.screenshot(path=f'{out}/02-find.png')
    pg.fill('#findinput', 'zzzqqq'); time.sleep(0.3)
    check('no matches is reported', pg.inner_text('#findcount') == 'No matches')
    pg.keyboard.press('Escape'); time.sleep(0.2)
    check('Esc closes the find bar', pg.evaluate('!find.open && findbar.hidden'))
    pg.mouse.click(600, 400); pg.keyboard.press('Control+f'); time.sleep(0.2)
    check('Ctrl+F opens find', pg.evaluate('find.open'))
    pg.keyboard.press('Escape')
    for label, expect in [('History', 'about:history'), ('Keyboard shortcuts', 'about:shortcuts')]:
        pg.click('#menubtn'); time.sleep(0.2); pg.click(f'#ctx button:has-text("{label}")'); time.sleep(1.0)
        check(f'menu → {label}', pg.evaluate('T.url').startswith(expect), pg.evaluate('T.url'))
    pg.screenshot(path=f'{out}/03-shortcuts.png')
    pg.click('#menubtn'); time.sleep(0.2); pg.click('#ctx button:has-text("Developer tools")'); time.sleep(0.6)
    check('menu → Developer tools', pg.evaluate('T.devOpen'))
    check('no errors', not errors, errors[:3])
    b.close()
print('all passed' if not fails else f'{fails} failed'); sys.exit(1 if fails else 0)
