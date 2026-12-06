"""Drive the native rwb window under Xvfb with XTEST input; take screenshots.

usage: xvfb-run -s "-screen 0 1280x900x24" python3 tests/native_gui.py target/release/rwb outdir
"""
import os, subprocess, sys, time
from Xlib import X, XK, display
from Xlib.ext import xtest

rwb, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
cfg = os.path.join(out, "config")
subprocess.run(["rm", "-rf", cfg])
env = dict(os.environ, RWB_CONFIG=cfg)
d = display.Display()


def start(*args):
    p = subprocess.Popen([rwb, *args], env=env)
    time.sleep(2.5)
    # no window manager under Xvfb: give the browser window keyboard focus
    for w in d.screen().root.query_tree().children:
        attrs = w.get_attributes()
        if attrs.map_state == X.IsViewable:
            w.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()
    time.sleep(0.3)
    return p


def shot(name):
    d.sync()
    time.sleep(0.6)
    subprocess.run(["import", "-window", "root", os.path.join(out, name + ".png")])


def move(x, y):
    xtest.fake_input(d, X.MotionNotify, x=x, y=y)
    d.sync()
    time.sleep(0.05)


def click(x, y, button=1, n=1):
    move(x, y)
    for _ in range(n):
        xtest.fake_input(d, X.ButtonPress, button)
        xtest.fake_input(d, X.ButtonRelease, button)
    d.sync()
    time.sleep(0.3)


def key(name, *mods):
    codes = [d.keysym_to_keycode(XK.string_to_keysym(m)) for m in mods]
    kc = d.keysym_to_keycode(XK.string_to_keysym(name))
    for c in codes:
        xtest.fake_input(d, X.KeyPress, c)
    xtest.fake_input(d, X.KeyPress, kc)
    xtest.fake_input(d, X.KeyRelease, kc)
    for c in reversed(codes):
        xtest.fake_input(d, X.KeyRelease, c)
    d.sync()
    time.sleep(0.15)


def typ(s):
    names = {"/": "slash", ":": "colon", ".": "period", "-": "minus", "_": "underscore"}
    for ch in s:
        if ch == ":" or ch == "_" or ch.isupper():
            key(names.get(ch, ch), "Shift_L")
        else:
            key(names.get(ch, ch))


p = start("about:home")
shot("01-start")
# open the CSS showcase link in the same tab
click(240, 290)  # "CSS showcase" card (approx in 1200px wide window)
time.sleep(1.5)
shot("02-demo")
# back with Alt+Left
key("Left", "Alt_L")
time.sleep(1.0)
shot("03-back")
# new tab via Ctrl+T, type an address
key("t", "Control_L")
typ("about:tables")
key("Return")
time.sleep(1.5)
shot("04-newtab")
# right-click context menu on the page
click(600, 400, button=3)
shot("05-context")
key("Escape")
# history page via Ctrl+H
key("h", "Control_L")
time.sleep(1.5)
shot("06-history")
# select text by double-click on a word, then drag
key("1", "Control_L")
time.sleep(1)
click(260, 136, n=2)
shot("07-select-word")
# close the window (WM-less: send Ctrl+Q) and restart: session restore
key("q", "Control_L")
time.sleep(1)
p.wait(timeout=5)
print("session.json:", open(os.path.join(cfg, "session.json")).read()[:300])
p = start()
shot("08-restored")
key("q", "Control_L")
p.wait(timeout=5)
print("done")
