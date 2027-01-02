"""Known vulnerabilities, from the database that also holds those of RustSec and GitHub."""
import json
import urllib.request


def holes(crates):
    """Those of the pairs of a name and a version that have one."""
    crates, bad = sorted(set(crates)), set()
    # It takes a thousand questions at once.
    for some in (crates[at:at + 1000] for at in range(0, len(crates), 1000)):
        asked = {"queries": [{"package": {"ecosystem": "crates.io", "name": name}, "version": version} for name, version in some]}
        request = urllib.request.Request("https://api.osv.dev/v1/querybatch", json.dumps(asked).encode(), {"User-Agent": "deps-check/1.0"})
        with urllib.request.urlopen(request, timeout=60) as reply:
            bad |= {crate for crate, found in zip(some, json.load(reply)["results"], strict=True) if found.get("vulns")}
    return bad
