"""Settings in the native window (Xvfb + XTEST): ⋮ → Settings, choose Dark, save.
usage: xvfb-run -a -s "-screen 0 1280x900x24" python3 tests/native_settings.py target/release/rwb /tmp/out
"""
import os, subprocess, sys, time, json
from Xlib import X, XK, display
from Xlib.ext import xtest
rwb, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
cfg = os.path.join(out, 'cfg'); subprocess.run(['rm', '-rf', cfg])
env = dict(os.environ, RWB_CONFIG=cfg)
d = display.Display()
def focus():
    for w in d.screen().root.query_tree().children:
        if w.get_attributes().map_state == X.IsViewable: w.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()
def shot(n): d.sync(); time.sleep(0.6); subprocess.run(['import', '-window', 'root', os.path.join(out, n + '.png')])
def click(x, y):
    xtest.fake_input(d, X.MotionNotify, x=x, y=y); d.sync(); time.sleep(0.15)
    xtest.fake_input(d, X.ButtonPress, 1); xtest.fake_input(d, X.ButtonRelease, 1); d.sync(); time.sleep(0.5)
p = subprocess.Popen([rwb, 'about:home'], env=env)
time.sleep(3); focus()
click(1178, 58); time.sleep(0.3); shot('01-menu')
# "Settings" is the third item from the bottom of the ⋮ menu: find it by scanning is overkill; use the shortcut instead
xtest.fake_input(d, X.KeyPress, 27)  # Escape (keycode may differ; fall back below)
xtest.fake_input(d, X.KeyRelease, 27)
k = lambda n: d.keysym_to_keycode(XK.string_to_keysym(n))
for code in (k('Control_L'), k('comma')): xtest.fake_input(d, X.KeyPress, code)
for code in (k('comma'), k('Control_L')): xtest.fake_input(d, X.KeyRelease, code)
d.sync(); time.sleep(1.2)
shot('02-settings')
click(495, 230)      # Theme: Dark
click(300, 590)      # Save settings
time.sleep(1.0)
shot('03-dark')
p.terminate(); p.wait(timeout=5)
print(json.load(open(os.path.join(cfg, 'settings.json'))))
