#!/usr/bin/env python3
"""Asks an X11 window to close, like the close button of a window manager does (WM_DELETE_WINDOW).
Usage: scripts/x11-close.py <window id>      (used by verify-ui.sh; Xvfb runs without a window manager)
"""
import ctypes, sys
X = ctypes.CDLL("libX11.so.6")
X.XOpenDisplay.restype = ctypes.c_void_p
X.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
X.XInternAtom.restype = ctypes.c_ulong
class ClientMessage(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
                ("format", ctypes.c_int), ("data", ctypes.c_long * 5)]
class XEvent(ctypes.Union):
    _fields_ = [("xclient", ClientMessage), ("pad", ctypes.c_long * 24)]
d = X.XOpenDisplay(None)
win = int(sys.argv[1])
ev = XEvent()
ev.xclient.type = 33
ev.xclient.window = win
ev.xclient.message_type = X.XInternAtom(d, b"WM_PROTOCOLS", 0)
ev.xclient.format = 32
ev.xclient.data[0] = X.XInternAtom(d, b"WM_DELETE_WINDOW", 0)
X.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
X.XSendEvent(d, win, 0, 0, ctypes.byref(ev))
X.XFlush.argtypes = [ctypes.c_void_p]
X.XFlush(d)
