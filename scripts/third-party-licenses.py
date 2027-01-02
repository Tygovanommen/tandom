#!/usr/bin/env python3
"""Writes the licences of everything that ends up in the app to one text file: the fonts and icons
in crates/app/assets, and the crates Cargo.lock has for this machine. Their terms ask for that.
Used by scripts/bundle-macos.sh; Settings -> About opens the file.
Usage: scripts/third-party-licenses.py <out-file>"""
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASSETS = os.path.join(ROOT, "crates/app/assets")
LICENCE = re.compile(r"(licen[cs]e|copying|notice|unlicense|copyright)([-_.].*)?$", re.I)
NOT_TEXT = (".rs", ".py", ".html", ".json", ".toml", ".svg")
SKIP = {"tests", "test", "benches", "examples", "fixtures", "node_modules", ".git"}
RULE = "=" * 80

# (what, where it is from, its licence files)
BUNDLED = [
    ("Inter (font)", "https://github.com/rsms/inter", ["fonts/Inter-LICENSE.txt"]),
    ("JetBrains Mono (font)", "https://github.com/JetBrains/JetBrainsMono", ["fonts/JetBrainsMono-LICENSE.txt"]),
    ("Symbols (file icons)", "https://github.com/miguelsolorio/vscode-symbols", ["file-icons/LICENSE"]),
    ("Lucide (interface icons)", "https://lucide.dev", ["icons/LICENSE-LUCIDE.txt"]),
    ("Lobe Icons (icons of the coding agents)", "https://github.com/lobehub/lobe-icons", ["icons/LICENSE-LOBE-ICONS.txt"]),
    ("Atlaskit (Jira logo)", "https://www.npmjs.com/package/@atlaskit/logo", ["extensions/LICENSE-ATLASKIT.txt"]),
]

MIT = """MIT License

Copyright (c) {holder}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def read(path):
    with open(path, encoding="utf-8", errors="replace") as file:
        return file.read().replace("\r\n", "\n").strip()


def crates():
    """The packages in the app itself: not those of other systems, of tests or of build scripts."""
    host = re.search(r"^host: (.+)$", run("rustc", "-vV"), re.M)[1]
    tree = run("cargo", "tree", "--locked", "-p", "tandom", "-e", "normal", "--target", host, "--prefix", "none", "-f", "{p}")
    used = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    meta = json.loads(run("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", host))
    vendor = os.path.join(ROOT, "vendor") + os.sep  # changed copies of crates, which have no source
    found = [p for p in meta["packages"] if (p["source"] or p["manifest_path"].startswith(vendor)) and (p["name"], "v" + p["version"]) in used]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def licence_texts(package):
    """Also of what a crate has copied in, which keeps its licence in a folder further down."""
    texts = []
    for folder, folders, files in os.walk(os.path.dirname(package["manifest_path"])):
        folders[:] = sorted(f for f in folders if f not in SKIP)
        for name in sorted(files):
            if LICENCE.match(name) and not name.endswith(NOT_TEXT):
                text = read(os.path.join(folder, name))
                if text and text not in texts:
                    texts.append(text)
    return texts


def main(out):
    parts = ["Tandom contains the work of others, listed here with their licences.\nTandom itself:\n\n" + read(os.path.join(ROOT, "LICENSE"))]
    for name, url, files in BUNDLED:
        parts.append("\n\n".join([f"{name}\n{url}", *(read(os.path.join(ASSETS, f)) for f in files)]))

    packages = crates()
    texts = {p["id"]: licence_texts(p) for p in packages}
    apache = next(t for ts in texts.values() for t in ts if "Apache License" in t and "END OF TERMS" in t)
    shared = {}  # a licence text -> the crates that have it, so that it is there once
    for p in packages:
        title = f"{p['name']} {p['version']} ({p['license'] or 'licence below'})\n{p['repository'] or 'https://crates.io/crates/' + p['name']}"
        own = texts[p["id"]]
        if not own:
            # The crate was published without its licence file: the text of the licence it names.
            holder = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in p["authors"]) or f"the {p['name']} authors"
            if "MIT" in (p["license"] or ""):
                own = [MIT.format(holder=holder)]
            elif "Apache-2.0" in (p["license"] or ""):
                own = [apache]
            else:
                sys.exit(f"{p['name']} {p['version']} has no licence file and says {p['license']}: add its text to {__file__}.")
        for text in own:
            shared.setdefault(text, []).append(title)
    # The standard library is in every Rust program.
    shared.setdefault(MIT.format(holder="The Rust Project Contributors"), []).append(
        "The Rust standard library (MIT OR Apache-2.0)\nhttps://github.com/rust-lang/rust")
    parts += ["\n".join(titles) + "\n\n" + text for text, titles in shared.items()]

    with open(out, "w", encoding="utf-8") as file:
        file.write(f"\n\n{RULE}\n\n".join(parts) + "\n")
    print(f"{out}: {len(packages)} crates, {len(BUNDLED)} fonts and icon sets")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
