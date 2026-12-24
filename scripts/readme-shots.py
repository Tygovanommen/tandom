#!/usr/bin/env python3
"""Records the pictures of the README on macOS: docs/demo.gif and docs/screenshot.png.

Runs the app offscreen, with a home folder of its own, on the demo projects of
scripts/pulls-demo.sh (a pretend GitHub) and the scripted Claude of scripts/readme-claude.py.
Needs Pillow (pip install pillow). Takes under a minute after the build.

Usage: cargo build -p tandom --features driver && scripts/readme-shots.py
"""
import json, os, pathlib, re, shutil, socket, subprocess, sys, time
from PIL import Image

here = pathlib.Path(__file__).resolve().parent.parent
# resolved: /tmp is a link on macOS, and the app would show paths through it in full
demo = pathlib.Path("/tmp").resolve() / "tandom-readme"
frames_dir = demo / "frames"
GIF_WIDTH = 1200


def run(*args, cwd=None):
    return subprocess.run([str(a) for a in args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def git(repo, *args):
    return run("git", "-c", "user.name=ann", "-c", "user.email=ann@example.com", *args, cwd=repo)


def prepare():
    run(here / "scripts/pulls-demo.sh", demo)
    ticket, remotes = demo / "projects/acme/LOGIN-42", demo / "projects/.remotes"
    # the pull requests hold the login form itself; what Claude changes comes on top of it
    git(ticket / "backend", "checkout", "main", "--", "app/Models/User.php")
    rules = ticket / "backend/app/Http/Requests/LoginRequest.php"
    rules.write_text(rules.read_text().rstrip()[:-1] + "\n    public function messages(): array\n    {\n"
                     "        return ['email.email' => 'This is not an email address.'];\n    }\n}\n")
    heads = {}
    for repo, number in (("backend", 12), ("frontend", 7)):
        git(ticket / repo, "add", "-A")
        git(ticket / repo, "commit", "-q", "--amend", "-m", "LOGIN-42 Login form")
        bare = (remotes / f"{repo}.git").resolve()
        git(ticket / repo, "push", "-q", "-f", bare, "HEAD:refs/heads/feature/LOGIN-42", f"HEAD:refs/pull/{number}/head")
        heads[repo] = git(ticket / repo, "rev-parse", "HEAD")
        git(ticket / repo, "fetch", "-q", "origin")
    line = next(n for n, text in enumerate(rules.read_text().splitlines(), 1) if "email.email" in text)
    state = json.loads((demo / "state.json").read_text())
    for repo in ("backend", "frontend"):
        for pull in state["repos"][f"acme/{repo}"]:
            if pull["headRefName"] == "feature/LOGIN-42":
                pull["headRefOid"] = heads[repo]
                threads = pull["reviewThreads"]["nodes"]
                for thread in threads[:1]:
                    thread.update(path="app/Http/Requests/LoginRequest.php", line=line)
                    thread["comments"]["nodes"][0]["body"] = "Can we add a message for a missing *password* too?"
                del threads[1:]
    (demo / "state.json").write_text(json.dumps(state))


class App:
    def __init__(self):
        home = demo / "home"
        path = demo / "ws.sock"
        env = {**os.environ, "HOME": str(home), "XDG_CONFIG_HOME": str(home / ".config"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
               "TANDOM_PROJECTS_DIR": str(demo / "projects"), "FAKE_GH_STATE": str(demo / "state.json"),
               "PATH": f"{demo / 'bin'}:{os.environ['PATH']}", "WS_CLAUDE_CLI": str(here / "scripts/readme-claude.py"),
               "GPUI_KIT_DRIVER": f"socket:{path}", "GPUI_KIT_DRIVER_SIZE": "1440x900"}
        self.process = subprocess.Popen([here / "target/debug/tandom"], env=env, stdout=open(demo / "app.log", "w"), stderr=subprocess.STDOUT)
        for _ in range(100):
            try:
                self.socket = socket.socket(socket.AF_UNIX)
                self.socket.connect(str(path))
                break
            except OSError:
                time.sleep(0.1)
        else:
            sys.exit(f"the app did not start, see {demo}/app.log")
        self.reader = self.socket.makefile("r")
        self.frames = []

    def do(self, *commands):
        for command in commands:
            self.socket.sendall((command + "\n").encode())
            reply = json.loads(self.reader.readline())
            if not reply.get("ok"):
                raise RuntimeError(f"{command}: {reply}")

    def film(self, seconds):
        """Takes frames for this long, each with the moment it was taken."""
        end = time.time() + seconds
        while time.time() < end:
            started = time.time()
            file = frames_dir / f"{len(self.frames):04}.png"
            self.do(f"screenshot {file}")
            self.frames.append((started, file))
            time.sleep(max(0, 0.1 - (time.time() - started)))

    def type(self, text):
        # a few letters at a time; no piece starts or ends with a space, which the driver would drop
        for piece in re.findall(r"\S{1,2}(?:\s\S+?)*?(?!\s)", text):
            self.do(f"type {piece}")
            self.film(0.05)


def save_gif(frames, target):
    shots, lengths = [], []
    for ix, (at, file) in enumerate(frames):
        shot = Image.open(file).convert("RGB")
        shot = shot.resize((GIF_WIDTH, shot.height * GIF_WIDTH // shot.width), Image.LANCZOS)
        length = (frames[ix + 1][0] - at if ix + 1 < len(frames) else 2.5) * 1000
        if shots and shot.tobytes() == shots[-1].tobytes():
            lengths[-1] += length
        else:
            shots.append(shot)
            lengths.append(length)
    # One palette for all frames, or the colours flicker. Half of it is for the vivid colours:
    # those are few pixels, and would all turn grey next to the many shades of the background.
    vivid, plain = [], []
    for shot in shots[:: max(1, len(shots) // 12)] + shots[-1:]:
        for count, colour in shot.getcolors(shot.width * shot.height):
            (vivid if max(colour) - min(colour) > 40 else plain).extend([colour] * min(count, 60))
    colours = []
    for pixels, size in ((vivid, 128), (plain, 127)):
        strip = Image.new("RGB", (len(pixels), 1))
        strip.putdata(pixels)
        colours += strip.quantize(size, method=Image.Quantize.MEDIANCUT).getpalette()[: size * 3]
    palette = Image.new("P", (1, 1))
    palette.putpalette(colours)
    small = [shot.quantize(palette=palette, dither=Image.Dither.NONE) for shot in shots]
    small[0].save(target, save_all=True, append_images=small[1:], duration=[max(20, round(l / 10) * 10) for l in lengths],
                  loop=0, optimize=False, disposal=1)
    print(f"{target}: {len(small)} frames, {sum(lengths) / 1000:.1f} s, {target.stat().st_size / 1e6:.1f} MB")


def main():
    prepare()
    frames_dir.mkdir(parents=True)
    app = App()
    try:
        # another ticket is already being worked on
        app.do("wait 1500", "click id:ticket-switcher", "wait 300", "click id:ticket-item-2", "wait 1000", "click id:toggle-agentic-mode",
               "wait 600", "type Add a profile page", "key enter", "wait 1500",
               "click id:ticket-switcher", "wait 300", "click id:ticket-item-1", "wait 2000", 'click label:"Ask Claude, or drop files here"', "move 720 700", "wait 800")
        app.film(0.8)
        app.type("Add a remember me option to the login")
        app.film(0.4)
        app.do("key enter")
        app.film(7.5)
        shutil.copy(app.frames[-1][1], demo / "agentic.png")
        app.do("click id:commit-row-1 count=2", "move 720 890")
        app.film(3)
        shutil.copy(app.frames[-1][1], demo / "diff.png")
        app.do("click id:pull-chip")
        app.film(1.2)
        app.do("click id:pull-item-0", "move 720 890")
        app.film(3)
        shutil.copy(app.frames[-1][1], demo / "pull.png")
    finally:
        app.process.terminate()
    save_gif(app.frames, here / "docs/demo.gif")
    shutil.copy(demo / "pull.png", here / "docs/screenshot.png")


main()
