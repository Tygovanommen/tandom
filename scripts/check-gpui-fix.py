#!/usr/bin/env python3
"""Says whether vendor/ can go: whether the newest gpui-kit uses a GPUI release later than the one
copied there. That release should have the fix of https://github.com/zed-industries/gpui/pull/728.
Used by scripts/release.sh. Only tells, never fails: vendor/README.md has the steps."""
import json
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


try:
    main()
except Exception as error:
    print(f"Could not check whether vendor/ is still needed: {error}")
