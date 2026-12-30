#!/usr/bin/env python3
"""隔離環境の X 画面へキー入力を送る。使い方: keys.py F2 ctrl+a z z Return"""
import sys
from Xlib import X, XK, display
from Xlib.ext import xtest

d = display.Display()
mods = {"ctrl": "Control_L", "shift": "Shift_L", "alt": "Alt_L"}
for combo in sys.argv[1:]:
    codes = [d.keysym_to_keycode(XK.string_to_keysym(mods.get(k, k))) for k in combo.split("+")]
    for c in codes:
        xtest.fake_input(d, X.KeyPress, c)
    for c in reversed(codes):
        xtest.fake_input(d, X.KeyRelease, c)
    d.sync()
