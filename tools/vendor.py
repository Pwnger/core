"""Is `vendor/` a set of releases from crates.io plus our changes from patches/, and nothing else?

    python3 tools/vendor.py            compare (code 1 if it differs)
    python3 tools/vendor.py 0.50.0     take this version and apply the changes
    python3 tools/vendor.py newest     the same with the newest one, if we do not have it yet. It has to be a week old: a stolen
                                       release is usually noticed by then. That is not waited for when ours has a known hole

arti-filter: `arti` 0.49 no longer asks our choice of relays. Without the change the entry nodes would be new at
every start, and excluded countries would exclude nothing. msgr-net does not build without it.
arti-expiry: the task that closes old circuits spins after the deadline and drains the battery. The line comes from
the main branch of the Tor Project; in a release after 0.49.0 the change will not apply: it is no longer needed, delete it.
arti-in-memory: the state, the list of relays and the keys stay in the memory of the process. The folder `arti` asks for
gets only empty folders and lock files, and of the lists of relays only the last one is kept. msgr-net does not build without it.
arti-ios: `sysinfo` 0.38 does not build for the iPhone with `libc` from 0.2.191 on. Delete it when `arti` takes a newer one.
arti-patience: `arti` allows a minute for a whole document, and over 64 kbit/s the list of relays never came. Now it is a
minute without a byte and ten for the whole. msgr-net does not build without it.
arti-publish: mistakes of `arti` 0.49.0. A descriptor due for one time period was not uploaded while that of the other was
fresh, and the service looked unpublished until we started Tor anew; an old upload hid a change of the introduction
points; a new list of relays could go unnoticed for an hour; descriptions of relays that came late were never used; every
upload began a series of its own; after an upload of a part the service looked as if the rest had never been uploaded; a
late failure took the place of a later success; every change in the directory put off an upload that was already due;
while one shared random value was missing, a service that everybody could reach looked unreachable."""
import datetime
import filecmp
import hashlib
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
CRATES = ["tor-circmgr", "tor-dirclient", "tor-dirmgr", "tor-hsservice", "tor-memquota", "tor-persist"]
PATCHES = ["arti-expiry.patch", "arti-filter.patch", "arti-in-memory.patch", "arti-ios.patch", "arti-patience.patch", "arti-publish.patch"]


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "deps-check/1.0"})
    with urllib.request.urlopen(request, timeout=60) as reply:
        return reply.read()


def same(a, b):
    c = filecmp.dircmp(a, b, ignore=[])
    _, differ, unread = filecmp.cmpfiles(a, b, c.common_files, shallow=False)
    bad = c.left_only + c.right_only + c.common_funny + differ + unread
    return not bad and all(same(a / d, b / d) for d in c.common_dirs)


def releases_of(name):
    return map(json.loads, fetch(f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}").splitlines())


def release(name, place):
    """The release as it is on crates.io, checked, in `place`."""
    ours = ROOT / "vendor" / name / "Cargo.toml"
    version = wanted or tomllib.loads(ours.read_text())["package"]["version"]
    releases = releases_of(name)
    crate = fetch(f"https://static.crates.io/crates/{name}/{name}-{version}.crate")
    if hashlib.sha256(crate).hexdigest() != next(r["cksum"] for r in releases if r["vers"] == version):
        sys.exit("the checksum of the release does not match")
    with tarfile.open(fileobj=io.BytesIO(crate)) as tar:
        tar.extractall(place, filter="data")
    fresh = place / name
    (place / f"{name}-{version}").rename(fresh)
    for extra in ("Cargo.lock", "Cargo.toml.orig", ".cargo_vcs_info.json"):
        (fresh / extra).unlink(missing_ok=True)
    return version


def holes(version):
    """Whether any of the crates of the Tor Project that we take has a known vulnerability."""
    taken = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    names = [p["name"] for p in taken if p["version"] == version and p["name"].startswith(("arti-", "tor-"))]
    asked = {"queries": [{"package": {"ecosystem": "crates.io", "name": name}, "version": version} for name in names]}
    request = urllib.request.Request("https://api.osv.dev/v1/querybatch", json.dumps(asked).encode(), {"User-Agent": "deps-check/1.0"})
    with urllib.request.urlopen(request, timeout=60) as reply:
        return any(found.get("vulns") for found in json.load(reply)["results"])


def locks():
    for manifest in ("Cargo.toml", "fuzz/Cargo.toml"):
        subprocess.run(["cargo", "metadata", "--format-version", "1", "--manifest-path", ROOT / manifest], check=True, stdout=subprocess.DEVNULL)


wanted = "".join(sys.argv[1:2])
needs = ROOT / "crates/net/Cargo.toml"
if wanted == "newest":
    have = re.search(r'(?m)^arti-client = \{ version = "([\d.]+)"', needs.read_text())[1]
    wait = datetime.timedelta(days=0 if holes(have) else 7)
    last = (datetime.datetime.now(datetime.timezone.utc) - wait).isoformat()
    good = [r["vers"] for r in releases_of("arti-client") if not r["yanked"] and "-" not in r["vers"] and r.get("pubtime", "") <= last]
    # Ours may be younger than a week: then there is nothing to go back to.
    wanted = max([have, *good], key=lambda v: [int(n) for n in v.split(".")])
    if wanted == have:
        # The run that took it may have been cut short.
        sys.exit(locks())
if not wanted and (extra := {p.name for p in (ROOT / "vendor").iterdir()} ^ set(CRATES)):
    sys.exit(f"unexpected or missing in vendor/: {', '.join(sorted(extra))}")
# Beside the old ones, so that putting them in place is a rename; .gitignore does not hide it if that fails.
with tempfile.TemporaryDirectory(dir=ROOT / "vendor", prefix="new-") as place:
    place = pathlib.Path(place)
    versions = [release(name, place) for name in CRATES]
    # Inside a repository git silently skips a patch made by `git diff`: its paths begin at the root. So git must not find it.
    alone = os.environ | {"GIT_CEILING_DIRECTORIES": str(ROOT / "vendor")}
    for patch in PATCHES:
        done = subprocess.run(["git", "apply", "-p1", ROOT / "patches" / patch], cwd=place, env=alone, capture_output=True, text=True)
        if done.returncode:
            sys.exit(f"{patch} did not apply, update it:\n" + done.stderr)
    for name in CRATES:
        # As Cargo does with what it takes from crates.io itself: the warnings are for the authors.
        with (place / name / "Cargo.toml").open("a") as manifest:
            manifest.write('\n[lints.rust]\nwarnings = "allow"\n')
    for name, version in zip(CRATES, versions):
        ours = ROOT / "vendor" / name
        if wanted:
            if ours.exists():
                ours.rename(place / f"old-{name}")
            (place / name).rename(ours)
        elif not same(place / name, ours):
            sys.exit(f"{name}: vendor differs from the patched release")
        print(f"{name} {version}: the crates.io release and our changes")
if wanted:
    # The crates of the Tor Project come out together, with one number.
    needs.write_text(re.sub(r'(?m)^((?:arti-client|tor-[a-z]+) = (?:\{ version = )?")[\d.]+', rf"\g<1>{wanted}", needs.read_text()))
    locks()
