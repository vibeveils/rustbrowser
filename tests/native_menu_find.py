"""⋮ menu and find in page in the native window (Xvfb + XTEST).
usage: xvfb-run -a -s "-screen 0 1280x900x24" python3 tests/native_menu_find.py target/release/rwb /tmp/out
"""
import os, subprocess, sys, time
from Xlib import X, XK, display
from Xlib.ext import xtest
rwb, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
env = dict(os.environ, RWB_CONFIG=os.path.join(out, 'cfg'))
subprocess.run(['rm', '-rf', os.path.join(out, 'cfg')])
d = display.Display()
def focus():
    for w in d.screen().root.query_tree().children:
        if w.get_attributes().map_state == X.IsViewable:
            w.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()
def shot(n): d.sync(); time.sleep(0.6); subprocess.run(['import', '-window', 'root', os.path.join(out, n + '.png')])
def click(x, y):
    xtest.fake_input(d, X.MotionNotify, x=x, y=y); d.sync(); time.sleep(0.15)
    xtest.fake_input(d, X.ButtonPress, 1); xtest.fake_input(d, X.ButtonRelease, 1); d.sync(); time.sleep(0.5)
def key(name, *mods):
    cs = [d.keysym_to_keycode(XK.string_to_keysym(m)) for m in mods]
    k = d.keysym_to_keycode(XK.string_to_keysym(name))
    for c in cs: xtest.fake_input(d, X.KeyPress, c)
    xtest.fake_input(d, X.KeyPress, k); xtest.fake_input(d, X.KeyRelease, k)
    for c in reversed(cs): xtest.fake_input(d, X.KeyRelease, c)
    d.sync(); time.sleep(0.08)
p = subprocess.Popen([rwb, 'about:home'], env=env)
time.sleep(3); focus()
click(1178, 58); shot('01-menu')                 # ⋮
key('Escape')
key('f', 'Control_L')
for ch in 'engine': key(ch)
shot('02-find')
key('Return'); key('Return'); shot('03-find-next')
key('F3', 'Shift_L'); shot('04-find-prev')
key('Escape'); shot('05-find-closed')
click(1178, 58); time.sleep(0.3)
click(1000, 500)                                 # nothing (closes menu)
click(1178, 58); time.sleep(0.3); shot('06-menu-again')
p.terminate(); p.wait(timeout=5)
