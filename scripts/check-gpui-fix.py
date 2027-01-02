#!/usr/bin/env python3
"""Says whether vendor/ can go: whether the newest gpui-kit uses a GPUI release later than the one
copied there. That release should have the fix of https://github.com/zed-industries/gpui/pull/728.
Also whether the newest gpui-component has the crash on deeply nested files fixed (docs/KNOWN_ISSUES.md).
Used by scripts/release.sh. Only tells, never fails: vendor/README.md has the steps."""
import io
import json
import tarfile
import urllib.request

COPIED = "0.3.0"


def get(path):
    request = urllib.request.Request(f"https://crates.io/api/v1/crates/{path}", headers={"User-Agent": "gpui-fix-check"})
    with urllib.request.urlopen(request, timeout=10) as reply:
        return json.load(reply)


def main():
    kit = get("gpui-kit")["crate"]["max_stable_version"]
    needs = next(d["req"] for d in get(f"gpui-kit/{kit}/dependencies")["dependencies"] if d["crate_id"] == "gpui" and d["kind"] == "normal")
    if needs.lstrip("=^~ ") == COPIED:
        print(f"vendor/ is still needed: gpui-kit {kit} uses GPUI {COPIED}.")
    else:
        print(f"NOTE: gpui-kit {kit} uses GPUI {needs}. vendor/ can probably go, see vendor/README.md.")


def folds():
    version = get("gpui-component")["crate"]["max_stable_version"]
    request = urllib.request.Request(f"https://static.crates.io/crates/gpui-component/gpui-component-{version}.crate", headers={"User-Agent": "gpui-fix-check"})
    with urllib.request.urlopen(request, timeout=60) as reply, tarfile.open(fileobj=io.BytesIO(reply.read())) as crate:
        source = crate.extractfile(f"gpui-component-{version}/src/highlighter/input_adapter.rs").read().decode()
    # the function that calls itself for every level
    if "collect(child, text, rows, ranges)" in source:
        print(f"Known issue: gpui-component {version} still crashes on files nested thousands of levels deep, see docs/KNOWN_ISSUES.md.")
    else:
        print(f"NOTE: gpui-component {version} seems to have the crash on deeply nested files fixed. Update gpui-kit, see docs/KNOWN_ISSUES.md.")


try:
    main()
except Exception as error:
    print(f"Could not check whether vendor/ is still needed: {error}")
try:
    folds()
except Exception as error:
    print(f"Could not check the crash on deeply nested files (docs/KNOWN_ISSUES.md): {error}")
