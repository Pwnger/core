"""Is every direct dependency at the newest stable release? Exit code 1 if something is behind.
    python3 tools/deps.py             compare
    python3 tools/deps.py --settled   the same, and a release that came out less than a week ago is not behind yet
    python3 tools/deps.py --take      write the newest of what scripts download into them, with the sums; the rest has Dependabot
    python3 tools/deps.py --crates    write the newest crates into Cargo.toml and Cargo.lock, where Dependabot cannot
Whatever writes waits for the same week: a stolen release is usually noticed by then. Only what has a known hole does not.
Versions are taken from Cargo.lock (what is actually built), releases from the crates.io index.
The Android client also has them from gradle/libs.versions.toml, releases from Google Maven, Maven Central
and the Gradle catalogue. Yanked releases and pre-releases do not count.
What the scripts and the GitHub build download is marked next to the version: `# newest: <where from>`."""
import concurrent.futures
import datetime
import email.utils
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.request

# The automatic update commits whatever has appeared.
sys.dont_write_bytecode = True
from holes import cargo, holes

# The repository it was run from: the clients call this same program as core/tools/deps.py.
ROOT = pathlib.Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True).stdout.strip())


MODE = sys.argv[1] if sys.argv[1:] else ""
NOW = datetime.datetime.now(datetime.timezone.utc)
LAST = NOW - datetime.timedelta(days=7) if MODE else NOW
# They go together with what we have changed in them: tools/vendor.py.
TOR = ("arti-", "tor-")


def number(version):
    return [int(n) for n in re.findall(r"\d+", version)]


def newest(all, last=LAST):
    """The greatest of the releases that came out before `last`: pairs of a version and what tells when."""
    for version, when in sorted(all, key=lambda r: number(r[0]), reverse=True):
        if when() <= last:
            return version
    return None


def day(text):
    """Without a date it is an old one: the index of crates.io has had them since 2025."""
    return lambda: datetime.datetime.fromisoformat(text) if text else datetime.datetime.min.replace(tzinfo=datetime.timezone.utc)


def tag_day(url, tag):
    """shortcut: this is what the author says, a server that can be asked is better when there is one for all of them."""
    with tempfile.TemporaryDirectory() as place:
        run = lambda *args: subprocess.run(["git", "-C", place, *args], check=True, capture_output=True, text=True).stdout
        run("init", "-q", "--bare")
        run("fetch", "-q", "--depth", "1", "--filter=tree:0", url, f"refs/tags/{tag}:refs/tags/{tag}")
        return datetime.datetime.fromtimestamp(int(run("for-each-ref", "--format=%(creatordate:unix)")), datetime.timezone.utc)


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "deps-check/1.0"})
    # Without a token GitHub counts the questions of everybody who builds behind the same address.
    if url.startswith("https://api.github.com/") and (token := os.environ.get("GH_TOKEN")):
        request.add_unredirected_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as reply:
        return reply.read()


def headers(url):
    request = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "deps-check/1.0"})
    with urllib.request.urlopen(request, timeout=30) as reply:
        return reply.headers


def behind(have, want):
    """`None`: nothing has come out that is old enough."""
    return want is not None and number(want) > number(have)


def tagged(name):
    """The newest release of a tool, spelled as its owner spells it."""
    if name == "torbrowser":
        listed = re.findall(r'href="(\d+(?:\.\d+)+)/".*?(\d{4}-\d\d-\d\d \d\d:\d\d)', fetch("https://dist.torproject.org/torbrowser/").decode())
        return newest((name, day(when + "Z")) for name, when in listed)
    if name.startswith("https:"):
        tags = subprocess.run(["git", "ls-remote", "--tags", "--refs", name], check=True, capture_output=True, text=True).stdout
        listed = re.findall(r"refs/tags/((?:v|go)?(\d+(?:\.\d+)+))$", tags, re.M)
        return newest((version, lambda tag=tag: tag_day(name, tag)) for tag, version in listed)
    if name.startswith("flathub "):
        # shortcut: Flathub tells no dates, so a runtime does not wait, until it does tell them.
        names = fetch("https://flathub.org/api/v2/runtimes").decode()
        return max(re.findall(rf"{name.split()[1]}/x86_64/(\d+(?:\.\d+)?)", names), key=lambda v: [int(n) for n in v.split(".")])
    if name == "rust":
        about = fetch("https://static.rust-lang.org/dist/channel-rust-stable.toml").decode()
        when = re.search(r'^date = "([\d-]+)"', about, re.M)[1]
        return newest([(re.search(r'\[pkg\.rust\]\nversion = "([\d.]+)', about)[1], day(when + "T00:00Z"))])
    releases = json.loads(fetch(f"https://api.github.com/repos/{name}/releases?per_page=30"))
    good = [(re.sub(r"^(v|is-)(?=\d)", "", r["tag_name"]).replace("_", "."), day(r["published_at"] or "9999-01-01T00:00Z")) for r in releases if not r["prerelease"] and not r["draft"]]
    # It gets into a script, and a tag may hold anything.
    return newest(r for r in good if re.fullmatch(r"(?!.*(?:rc|beta))\d[\w.-]*", r[0]))


def latest(name):
    if name == "gradle":
        good = (r for r in json.loads(fetch("https://services.gradle.org/versions/all")) if re.fullmatch(r"[\d.]+", r["version"]) and not r["broken"])
        return newest((r["version"], lambda r=r: datetime.datetime.strptime(r["buildTime"], "%Y%m%d%H%M%S%z")) for r in good)
    if ":" in name:
        group, item = name.split(":")
        for store in ("https://dl.google.com/dl/android/maven2", "https://repo1.maven.org/maven2", "https://plugins.gradle.org/m2"):
            place = f"{store}/{group.replace('.', '/')}/{item}"
            try:
                about = fetch(f"{place}/maven-metadata.xml").decode()
            except urllib.error.HTTPError as error:
                if error.code != 404:
                    raise
                continue
            came = lambda v: email.utils.parsedate_to_datetime(headers(f"{place}/{v}/{item}-{v}.pom")["Last-Modified"])
            return newest((v, lambda v=v: came(v)) for v in re.findall(r"<version>(\d+(?:\.\d+)+)</version>", about))
        sys.exit(f"no releases found: {name}")
    return crate(name)


def crate(name, like=None, last=LAST):
    """The newest one; with `like`, of those that Cargo takes in the place of that version."""
    low = name.lower()
    place = {1: "1", 2: "2", 3: f"3/{low[0]}"}.get(len(low), f"{low[:2]}/{low[2:4]}")
    releases = [json.loads(line) for line in fetch(f"https://index.crates.io/{place}/{low}").splitlines()]
    # It gets into a manifest.
    good = [(r["vers"], day(r.get("pubtime"))) for r in releases if not r["yanked"] and re.fullmatch(r"\d+\.\d+\.\d+(\+[\w.-]+)?", r["vers"])]
    return newest((r for r in good if not like or fits(r[0], like)), last)


def fits(version, like):
    """Whether Cargo takes it in the place of the other one."""
    same = next((i for i, n in enumerate(number(like)) if n), 2) + 1
    return number(version)[:same] == number(like)[:same]


def locked():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    return {(p["name"], p["version"]) for p in lock if p.get("source", "").startswith("registry")}


def crates():
    def freed(line, last):
        new = {(name, have): crate(name, have if line else None, last) for name, have in hurt}
        # Nobody goes back to an older one.
        new = {(name, have): (name, want if behind(have, want) else have) for (name, have), want in new.items()}
        bad = holes(new.values())
        return {pair for pair, now in new.items() if now not in bad}

    renew_manifests(set())
    # What only a fresh release mends does not wait for the week: in the place of the old one, or of another line.
    hurt = holes(locked())
    near = freed(True, NOW)
    hurry, jump = near - freed(True, LAST), freed(False, NOW) - freed(False, LAST) - near
    if jump:
        # By now the rest stands in the lock file: the week is lifted for the whole run of Cargo.
        renew_manifests(jump)
    # By name: a plain update would also go back to older releases of what has been taken early.
    lock = sorted(p for p in locked() if not p[0].startswith(TOR))
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        found = list(pool.map(lambda p: crate(*p, NOW if p in hurry else LAST), lock))
    ahead = {"@".join(p): (want, p in hurry) for p, want in zip(lock, found) if moves(*p, want)}
    calm = [name for name, (_, now) in ahead.items() if not now]
    if calm and not cargo("update", *calm, cwd=ROOT):
        # One that has to wait does not hold back the others.
        for name in calm:
            cargo("update", name, cwd=ROOT)
    for name, (want, now) in ahead.items():
        # Exactly the one that was looked up: another fresh one may have the same hole. If it does not fit, `cargo deny` goes on telling.
        if now:
            cargo("update", name, "--precise", want, cwd=ROOT, wait="0")


def moves(name, have, want):
    """Whether it is a step forward. Into a hole that the present one does not have it is none."""
    return behind(have, want) and (not holes({(name, want)}) or bool(holes({(name, have)})))


def renew_manifests(jump):
    """The newest releases that are old enough, and at once for the pairs of `jump`."""
    for manifest in subprocess.run(["git", "ls-files", "*Cargo.toml"], cwd=ROOT, check=True, capture_output=True, text=True).stdout.split():
        text = (ROOT / manifest).read_text()

        def renew(line):
            renamed = re.search(r'package = "([^"]+)"', line[0])
            name = renamed[1] if renamed else line[1]
            if name.startswith(TOR):
                return line[0]
            last = NOW if any(name == n and fits(have, line[3]) for n, have in jump) else LAST
            want = (crate(name, last=last) or line[3]).partition("+")[0]
            return line[1] + line[2] + (want if moves(name, line[3], want) else line[3]) + line[4]

        # Before Cargo looks at it: two versions of a library that has a half in C do not stand side by side even for a moment.
        # The version of the package itself is in another section.
        parts = re.split(r"(?m)^(?=\[)", text)
        line = re.compile(r'(?m)^([\w-]+)( = (?:\{(?![^}\n]*path = )[^}\n]*?version = )?")(\d[\d.]*)(".*)$')
        parts = [line.sub(renew, part) if re.match(r"\[.*dependencies\]", part) else part for part in parts]
        (ROOT / manifest).write_text("".join(parts))
    # Our core may already stand on something younger than a week. It took that because of a hole.
    if not cargo("update", "--workspace", cwd=ROOT, early=bool(jump) or (ROOT / "core").is_dir()):
        sys.exit("these versions do not fit together")


def take(tool, have, want, path):
    """Writes the new version into the script and the sum or the commit that stands there for it."""
    mark = f" # newest: {tool}"
    text = path.read_text().replace(have + mark, want + mark).replace(f"'{have}'{mark}", f"'{want}'{mark}")
    # One sum, or one for each kind of computer.
    sums = [(address, name, f"{name}_SUM", {}) for address, name in re.findall(r'get "([^"]+)" "\$(\w+)_SUM"', text)]
    sums += [(address, name, f"{name}_{arch}", {"arch": arch, "nfpm": short}) for address, name in re.findall(r'get "([^"]+)" (\w+) ', text)
             for arch, short in (("aarch64", "arm64"), ("x86_64", "x86_64"))]
    values = dict(re.findall(r"^(\w+)=(\S+)", text, re.M))
    for address, name, place, more in sums:
        if f"{name}={want}{mark}" in text:
            # Some spell the tag with underlines, and a script makes it itself.
            known = values | {f"{name}_TAG": want.replace(".", "_")} | more
            url = re.sub(r"\$\{?(\w+)\}?", lambda v: known[v[1]], address)
            text = re.sub(rf"(?m)^{place}=.*", f"{place}={hashlib.sha256(fetch(url)).hexdigest()}", text)
    if f"VERSION={want}{mark}\nCOMMIT=" in text:
        found = subprocess.run(["git", "ls-remote", "--tags", tool], check=True, capture_output=True, text=True).stdout
        # The last one is the commit itself when the tag is an object of its own.
        commit = re.findall(rf"(?m)^([0-9a-f]{{40}})\trefs/tags/(?:v|go)?{re.escape(want)}(?:\^{{}})?$", found)[-1]
        text = re.sub(r"(?m)^COMMIT=.*", f"COMMIT={commit}", text)
    path.write_text(text)
    print(f"{path.relative_to(ROOT)}: {tool} {have} → {want}")


tools = set()
for name in subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "*.sh", "*.yml", "*.yaml", "*.toml"], cwd=ROOT, check=True, capture_output=True, text=True).stdout.split():
    text = (ROOT / name).read_text()
    tools |= {(where, have, name) for have, where in re.findall(r"([\w.-]*\d)[\"']?,? # newest: (.+)", text)}
    tools |= {(where, have, name) for where, have in re.findall(r"uses: ([\w-]+/[\w-]+)(?:/[\w/-]+)?@[0-9a-f]{40} # v([\d.]+)", text)}
if MODE == "--take":
    # A workflow may not change workflows, and the compiler has its own update.
    for tool, have, file in sorted(t for t in tools if t[0] != "rust" and not t[2].startswith(".github/")):
        if behind(have, want := tagged(tool)):
            take(tool, have, want, ROOT / file)
    sys.exit()
if MODE == "--crates":
    sys.exit(crates())

direct = {}
catalog = ROOT / "gradle/libs.versions.toml"
if catalog.exists():
    listed = tomllib.loads(catalog.read_text())
    used = [(entry["module"], entry) for entry in listed["libraries"].values()]
    used += [(f"{entry['id']}:{entry['id']}.gradle.plugin", entry) for entry in listed["plugins"].values()]
    for name, entry in used:
        # Without a number: the shared list (BOM) gives it, and that list is checked itself.
        if ref := entry.get("version"):
            direct[name] = {(ref if isinstance(ref, str) else listed["versions"][ref["ref"]], "gradle")}
    wrapper = (ROOT / "gradle/wrapper/gradle-wrapper.properties").read_text()
    direct["gradle"] = {(re.search(r"gradle-([\d.]+)-", wrapper)[1], "gradle")}
for manifest in filter(lambda m: (ROOT / m).exists(), ["Cargo.toml", "fuzz/Cargo.toml", "tools/emoji/pics/Cargo.toml"]):
    raw = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--manifest-path", ROOT / manifest],
        check=True, capture_output=True).stdout
    meta = json.loads(raw)
    packages = {p["id"]: p for p in meta["packages"]}
    members = set(meta["workspace_members"])
    for node in meta["resolve"]["nodes"]:
        if node["id"] in members:
            for dep in node["deps"]:
                p = packages[dep["pkg"]]
                # What we patch lies in vendor/ and has no source, but it is a release too.
                if p["source"] or "/vendor/" in p["manifest_path"]:
                    direct.setdefault(p["name"], set()).add((p["version"], packages[node["id"]]["name"]))

with concurrent.futures.ThreadPoolExecutor(8) as pool:
    fits = dict(zip(direct, pool.map(latest, direct)))
    asked = sorted({where for where, _, _ in tools})
    fresh = dict(zip(asked, pool.map(tagged, asked)))
old = [(n, v, fits[n], who) for n, used in sorted(direct.items()) for v, who in sorted(used) if behind(v, fits[n])]
old += [(where, have, fresh[where], file) for where, have, file in sorted(tools) if behind(have, fresh[where])]
for name, have, want, who in old:
    print(f"outdated: {name} {have} → {want} (in {who})")
print(f"direct dependencies: {len(direct)}, tools: {len(fresh)}, outdated: {len({o[0] for o in old})}")
sys.exit(bool(old))
