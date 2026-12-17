#!/usr/bin/env python3
"""Sends driver commands to a running debug build and prints the replies.

Start the app with scripts/run-xvfb.sh (built with --features driver, GPUI_KIT_DRIVER=socket:/tmp/ws.sock).
Then:  scripts/drive.py /tmp/ws.sock 'click id:ticket-switcher' 'shot /tmp/menu.png' 'key escape'

Extra commands handled here, not by the driver:
  shot <file.png>   X11 screenshot of the app window with ImageMagick (the driver's own
                    `screenshot` is not implemented on Linux/X11 in gpui 0.3.0)
  sleep <ms>        wait in this script (the driver's `wait` needs frames to be drawn)
"""
import json, os, re, socket, subprocess, sys, time

os.environ.setdefault("DISPLAY", ":99")

path, commands = sys.argv[1], sys.argv[2:]
for _ in range(150):
    try:
        sock = socket.socket(socket.AF_UNIX); sock.connect(path); break
    except OSError:
        time.sleep(0.2)
else:
    sys.exit(f"no driver socket at {path}")
reader = sock.makefile("r")


def window_id():
    """The X11 id of the app window (its title ends with "Workspaces")."""
    tree = subprocess.run(["xwininfo", "-root", "-tree"], capture_output=True, text=True).stdout
    for line in tree.splitlines():
        match = re.match(r'\s*(0x[0-9a-f]+) "([^"]*Workspaces)"', line)
        if match:
            return match.group(1)
    return "root"


failed = False
for command in commands:
    if command.startswith("shot "):
        time.sleep(0.5)
        subprocess.run(["import", "-window", window_id(), command[5:]], check=True)
        print(f"shot -> {command[5:]}")
        continue
    if command.startswith("sleep "):
        time.sleep(int(command[6:]) / 1000)
        continue
    sock.sendall((command + "\n").encode())
    reply = reader.readline().strip()
    ok = json.loads(reply).get("ok", False) if reply else False
    failed |= not ok
    print(f"{command!r} -> {reply[:400]}")
sys.exit(1 if failed else 0)
