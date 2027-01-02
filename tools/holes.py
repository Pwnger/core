"""How a release is taken by itself: a week old, or at once if it mends a known hole."""
import json
import os
import subprocess
import sys
import urllib.request


def cargo(*args, cwd, wait="7 days", early=False):
    """Whether it has worked out with releases that are old enough. `early`: one was taken before its time, here or in the core, and
    it may need others that came with it."""
    done = subprocess.run(["cargo", *args], cwd=cwd, env=os.environ | {"CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE": wait}, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    sys.stderr.write(done.stderr)
    if early and done.returncode and "is too new" in done.stderr:
        return cargo(*args, cwd=cwd, wait="0")
    return done.returncode == 0


def holes(crates):
    """Those of the pairs of a name and a version that have one, by the database that also holds those of RustSec and GitHub."""
    crates, bad = sorted(set(crates)), set()
    # It takes a thousand questions at once.
    for some in (crates[at:at + 1000] for at in range(0, len(crates), 1000)):
        asked = {"queries": [{"package": {"ecosystem": "crates.io", "name": name}, "version": version} for name, version in some]}
        request = urllib.request.Request("https://api.osv.dev/v1/querybatch", json.dumps(asked).encode(), {"User-Agent": "deps-check/1.0"})
        with urllib.request.urlopen(request, timeout=60) as reply:
            bad |= {crate for crate, found in zip(some, json.load(reply)["results"], strict=True) if found.get("vulns")}
    return bad
