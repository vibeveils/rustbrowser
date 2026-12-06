"""Drive devtools and JS controls in the native window (Xvfb + XTEST).
usage: xvfb-run -a -s "-screen 0 1280x900x24" python3 tests/js/native_devtools.py target/release/rwb /tmp/out
"""
import os, subprocess, sys, time
from Xlib import X, XK, display
from Xlib.ext import xtest
rwb, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
env = dict(os.environ, RWB_CONFIG=os.path.join(out, 'cfg'), NO_PROXY='127.0.0.1,localhost')
subprocess.run(['rm', '-rf', os.path.join(out, 'cfg')])
d = display.Display()
def focus():
    for w in d.screen().root.query_tree().children:
        if w.get_attributes().map_state == X.IsViewable:
            w.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()
def shot(n): d.sync(); time.sleep(0.7); subprocess.run(['import', '-window', 'root', os.path.join(out, n + '.png')])
def move(x, y): xtest.fake_input(d, X.MotionNotify, x=x, y=y); d.sync(); time.sleep(0.25)
def click(x, y, b=1):
    move(x, y)
    xtest.fake_input(d, X.ButtonPress, b); xtest.fake_input(d, X.ButtonRelease, b); d.sync(); time.sleep(0.5)
NAMES = {'/': 'slash', ':': 'colon', '.': 'period', ' ': 'space', '(': 'parenleft', ')': 'parenright', '=': 'equal', "'": 'apostrophe', '*': 'asterisk', ';': 'semicolon', '$': 'dollar', '0': '0', '"': 'quotedbl', '_': 'underscore', '-': 'minus', '+': 'plus', ',': 'comma'}
SHIFTED = set(':()*$"_+')
def key(name, *mods):
    cs = [d.keysym_to_keycode(XK.string_to_keysym(m)) for m in mods]
    k = d.keysym_to_keycode(XK.string_to_keysym(name))
    for c in cs: xtest.fake_input(d, X.KeyPress, c)
    xtest.fake_input(d, X.KeyPress, k); xtest.fake_input(d, X.KeyRelease, k)
    for c in reversed(cs): xtest.fake_input(d, X.KeyRelease, c)
    d.sync(); time.sleep(0.06)
def typ(s):
    for ch in s:
        if ch.isupper(): key(ch, 'Shift_L')
        elif ch in SHIFTED: key(NAMES[ch], 'Shift_L')
        else: key(NAMES.get(ch, ch))
p = subprocess.Popen([rwb, 'http://127.0.0.1:9100/ticker.html'], env=env)
time.sleep(3); focus()
key('F12'); time.sleep(1)
shot('01-elements')
key('c', 'Control_L', 'Shift_L')       # picker
move(200, 160); shot('02-picking')
click(200, 160); time.sleep(0.6)       # select the hovered element
shot('03-picked')
key('j', 'Control_L', 'Shift_L'); time.sleep(0.4)
typ("$0.style.background = 'gold'; 6 * 7"); key('Return'); time.sleep(0.8)
typ("document.querySelectorAll('p')"); key('Return'); time.sleep(0.8)
typ("nope()"); key('Return'); time.sleep(0.8)
shot('04-console')
key('F8'); time.sleep(0.3); shot('05-paused-a'); time.sleep(1.5); shot('06-paused-b')
key('F8'); time.sleep(1.0); shot('07-resumed')
click(1154, 58); time.sleep(0.4); shot('08-js-menu')     # JS badge → menu
key('Escape')
click(215, 538); time.sleep(0.6); shot('09-network')     # "Network" in the panel bar
# pause in the middle of an endless loop: the watchdog must not fire while paused
key('l', 'Control_L'); typ('http://127.0.0.1:9300/loop.html'); key('Return'); time.sleep(2.5)
key('F8'); time.sleep(6.5); shot('10-loop-paused')
click(1154, 58); time.sleep(0.4); shot('11-loop-menu')
key('Escape')
key('F8'); time.sleep(6.5); shot('12-loop-killed')         # resumed: stopped after 5 s more
key('q', 'Control_L'); p.wait(timeout=5)
