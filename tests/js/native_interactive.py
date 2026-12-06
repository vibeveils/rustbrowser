"""Click and type into JS pages in the native window (Xvfb + XTEST).
usage: xvfb-run -a -s "-screen 0 1280x900x24" python3 tests/js/native_interactive.py target/release/rwb /tmp/out
"""
import os, subprocess, sys, time
from Xlib import X, XK, display
from Xlib.ext import xtest
rwb, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
env = dict(os.environ, RWB_CONFIG=os.path.join(out, 'cfg'), NO_PROXY='127.0.0.1,localhost')
d = display.Display()
def focus():
    for w in d.screen().root.query_tree().children:
        if w.get_attributes().map_state == X.IsViewable:
            w.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()
def shot(n): d.sync(); time.sleep(0.8); subprocess.run(['import', '-window', 'root', os.path.join(out, n + '.png')])
def click(x, y):
    xtest.fake_input(d, X.MotionNotify, x=x, y=y); d.sync(); time.sleep(0.1)
    xtest.fake_input(d, X.ButtonPress, 1); xtest.fake_input(d, X.ButtonRelease, 1); d.sync(); time.sleep(0.5)
def key(name, *mods):
    cs = [d.keysym_to_keycode(XK.string_to_keysym(m)) for m in mods]
    k = d.keysym_to_keycode(XK.string_to_keysym(name))
    for c in cs: xtest.fake_input(d, X.KeyPress, c)
    xtest.fake_input(d, X.KeyPress, k); xtest.fake_input(d, X.KeyRelease, k)
    for c in reversed(cs): xtest.fake_input(d, X.KeyRelease, c)
    d.sync(); time.sleep(0.12)
p = subprocess.Popen([rwb, 'http://127.0.0.1:9200/vue.html'], env=env)
time.sleep(3); focus()
for _ in range(3): click(40, 168)       # "count is N" button (3 clicks)
shot('vue')
key('l', 'Control_L')
for ch in 'http://127.0.0.1:9100/write.html': key({'/': 'slash', ':': 'colon', '.': 'period'}.get(ch, ch), *(['Shift_L'] if ch == ':' else []))
key('Return'); time.sleep(2)
click(60, 172)                          # the text input
for ch in 'hello': key(ch)
shot('typing')
key('q', 'Control_L'); p.wait(timeout=5)
