#!/usr/bin/env python3
"""Sends driver commands to a running debug build and prints the replies.

Start the app with:  GPUI_KIT_DRIVER=socket:/tmp/ws.sock target/debug/workspaces   (built with --features driver)
Then:                scripts/drive.py /tmp/ws.sock 'click label:"New ticket"' 'type TEST-1'
A command starting with "shot " takes an X11 screenshot of the window with ImageMagick (the driver's
own `screenshot` command is not implemented on Linux/X11 in gpui 0.3.0).
"""
import json, socket, subprocess, sys, time

path, commands = sys.argv[1], sys.argv[2:]
for _ in range(100):
    try:
        sock = socket.socket(socket.AF_UNIX); sock.connect(path); break
    except OSError:
        time.sleep(0.2)
else:
    sys.exit(f"no driver socket at {path}")
reader = sock.makefile("r")
failed = False
for command in commands:
    if command.startswith("shot "):
        time.sleep(0.5)
        subprocess.run(["import", "-window", "Workspaces", command[5:]], check=True)
        print(f"shot -> {command[5:]}")
        continue
    sock.sendall((command + "\n").encode())
    reply = reader.readline().strip()
    ok = json.loads(reply).get("ok", False) if reply else False
    failed |= not ok
    print(f"{command!r} -> {reply[:300]}")
sys.exit(1 if failed else 0)
