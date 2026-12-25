#!/usr/bin/env python3
"""Puts the function names back in a crash report of a release.

A released app has no names in it, so its reports only have addresses. The names are in the symbols
that scripts/build-dmg.sh keeps next to the dmg; without a second argument those of the release in
the report are downloaded from GitHub (with gh).

Usage: scripts/symbolicate.py <report> [<Tandom-macos-arm64.dSYM.zip or .dSYM>]
<report>: the text of "Copy report"/"Copy diagnostics", crash.txt, or an .ips file of macOS
("-" reads it from stdin). Needs Xcode's command line tools.

       scripts/symbolicate.py --slow <tandom.log> [<symbols>]
The same for the "slow: the interface stood still" lines of the log: the last one of each release
in it, or with <symbols> all those of that build.
"""
import json
import pathlib
import re
import subprocess
import sys
import tempfile

REPO = "Tygovanommen/tandom"
SYMBOLS = "Tandom-macos-arm64.dSYM.zip"
# Without names every function of the app is one with the only name left, the start of the file.
FRAME = re.compile(r"(0x[0-9a-f]+) - (?:<unknown>|_+mh_execute_header)")


def run(*args):
    done = subprocess.run([str(arg) for arg in args], capture_output=True, text=True)
    if done.returncode != 0:
        sys.exit(f"{args[0]} failed: {(done.stderr or done.stdout).strip()}")
    return done.stdout


def from_ips(text):
    """An .ips file in the form of our own reports."""
    head, _, body = text.partition("\n")
    try:
        head, body = json.loads(head), json.loads(body)
    except ValueError:
        return text
    images = body["usedImages"]
    own = next(ix for ix, image in enumerate(images) if image.get("path") == body["procPath"])
    lines = [
        f"Tandom {head.get('app_version')} crashed at {body.get('captureTime')}",
        f"Build: {images[own]['uuid'].upper()}",
        f"Load address: {images[own]['base']:#x}",
        " ".join(str(value) for value in body["exception"].values()),
    ]
    threads = [("Exception thrown at", body.get("lastExceptionBacktrace") or [])]
    threads += [(f"Thread {ix}{' crashed' if thread.get('triggered') else ''}", thread["frames"]) for ix, thread in enumerate(body["threads"])]
    for title, frames in threads:
        if frames:
            lines += ["", f"{title}:"]
        for ix, frame in enumerate(frames):
            image = images[frame["imageIndex"]]
            name = "<unknown>" if frame["imageIndex"] == own else f"{frame.get('symbol', '?')} ({image.get('name')})"
            lines.append(f"{ix:4}: {image['base'] + frame['imageOffset']:#x} - {name}")
    return "\n".join(lines)


def symbols_file(given, version, folder):
    if given is None:
        if version is None:
            sys.exit("The report does not say which version it is of; give the symbols as the second argument.")
        run("gh", "release", "download", f"v{version}", "--repo", REPO, "--pattern", SYMBOLS, "--dir", folder)
        given = pathlib.Path(folder) / SYMBOLS
    given = pathlib.Path(given)
    if given.suffix == ".zip":
        run("ditto", "-x", "-k", given, pathlib.Path(folder) / "symbols")
        given = pathlib.Path(folder) / "symbols"
    found = [path for path in given.glob("**/Contents/Resources/DWARF/*") if path.is_file()]
    if not found:
        sys.exit(f"No symbols in {given}.")
    return found[0]


def slow(log, given):
    """The entries in the log on a stall, which have their addresses as `tandom+0x…`."""
    entries = re.split(r"(?m)^(?=\d{4}-\d\d-\d\d )", pathlib.Path(log).read_text())
    version, found = None, {}
    for entry in entries:
        started = re.search(r"INFO  Tandom (\S+) started", entry)
        version = started[1] if started else version
        build = re.search(r"slow: .*\(build (\S+)\)", entry)
        if build:
            found.setdefault((version, build[1]), []).append(entry)
    for (version, build), entries in found.items():
        with tempfile.TemporaryDirectory() as folder:
            symbols = symbols_file(given, version, folder)
            if build not in run("dwarfdump", "--uuid", symbols):
                print(f"Skipped {len(entries)} of build {build} ({version}): these symbols are of another build.")
                continue
            text = "".join(entries if given else entries[-1:])
            offsets = re.findall(r"tandom\+(0x[0-9a-f]+)", text)
            if offsets:
                names = iter(run("atos", "-arch", "arm64", "-o", symbols, "-offset", *offsets).splitlines())
                text = re.sub(r"tandom\+0x[0-9a-f]+", lambda _: next(names), text)
            print(subprocess.run(["c++filt"], input=text, capture_output=True, text=True).stdout or text)


def main():
    if sys.argv[1:2] == ["--slow"] and len(sys.argv) in (3, 4):
        return slow(sys.argv[2], sys.argv[3] if len(sys.argv) == 4 else None)
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    text = sys.stdin.read() if sys.argv[1] == "-" else pathlib.Path(sys.argv[1]).read_text()
    text = from_ips(text)
    version = re.search(r"Tandom (\d+\.\d+\.\d+)", text)
    with tempfile.TemporaryDirectory() as folder:
        symbols = symbols_file(sys.argv[2] if len(sys.argv) == 3 else None, version and version[1], folder)
        builds = re.findall(r"^Build: (\S+)", text, re.M)
        have = run("dwarfdump", "--uuid", symbols)
        # Names from another build look right and are wrong.
        if not builds or any(build not in have for build in builds):
            sys.exit(f"These symbols are of another build.\nReport: {', '.join(builds) or 'does not say'}\nSymbols: {have.strip()}")
        out, base = [], None
        # A report can have two parts, each with a load address of its own.
        for part in re.split(r"(?m)^(?=Load address: )", text):
            base = re.match(r"Load address: (\S+)", part)
            addresses = FRAME.findall(part)
            if base and addresses:
                names = run("atos", "-arch", "arm64", "-o", symbols, "-l", base[1], *addresses).splitlines()
                # An address without a name (macOS's own code, mostly) comes back as it is.
                names = iter("(no name)" if name.startswith("0x") else name for name in names)
                part = FRAME.sub(lambda frame: f"{frame[1]} - {next(names)}", part)
            out.append(part)
    # Rust's names as they are in the source.
    print(subprocess.run(["c++filt"], input="".join(out), capture_output=True, text=True).stdout or "".join(out))


main()
