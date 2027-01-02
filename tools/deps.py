"""Is every direct dependency at the newest stable release? Exit code 1 if something is behind.
    python3 tools/deps.py           compare
    python3 tools/deps.py --take    write the newest of what scripts download into them, with the sums; the rest has Dependabot
Versions are taken from Cargo.lock (what is actually built), releases from the crates.io index.
The Android client also has them from gradle/libs.versions.toml, releases from Google Maven, Maven Central
and the Gradle catalogue. Yanked releases and pre-releases do not count.
What the scripts and the GitHub build download is marked next to the version: `# newest: <where from>`."""
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request

# The repository it was run from: the clients call this same program as core/tools/deps.py.
ROOT = pathlib.Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True).stdout.strip())


def number(version):
    return tuple(int(n) for n in re.split(r"[.+]", version)[:3])


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "deps-check/1.0"})
    # Without a token GitHub counts the questions of everybody who builds behind the same address.
    if url.startswith("https://api.github.com/") and (token := os.environ.get("GH_TOKEN")):
        request.add_unredirected_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as reply:
        return reply.read()


def tagged(name):
    """The newest release of a tool, spelled as its owner spells it."""
    if name == "torbrowser":
        return max(re.findall(r'href="(\d+(?:\.\d+)+)/"', fetch("https://dist.torproject.org/torbrowser/").decode()), key=number)
    if name.startswith("https:"):
        tags = subprocess.run(["git", "ls-remote", "--tags", "--refs", name], check=True, capture_output=True, text=True).stdout
        return max(re.findall(r"refs/tags/(?:v|go)?(\d+(?:\.\d+)+)$", tags, re.M), key=number)
    if name.startswith("flathub "):
        names = fetch(f"https://flathub.org/api/v2/runtimes").decode()
        return max(re.findall(rf"{name.split()[1]}/x86_64/(\d+(?:\.\d+)?)", names), key=lambda v: [int(n) for n in v.split(".")])
    if name == "rust":
        return re.search(r'\[pkg\.rust\]\nversion = "([\d.]+)', fetch("https://static.rust-lang.org/dist/channel-rust-stable.toml").decode())[1]
    releases = json.loads(fetch(f"https://api.github.com/repos/{name}/releases?per_page=30"))
    names = [re.sub(r"^(v|is-)(?=\d)", "", r["tag_name"]).replace("_", ".") for r in releases if not r["prerelease"] and not r["draft"]]
    # Not by the day: old branches get their fixes later than the newest one.
    return max(filter(lambda v: v[0].isdigit(), names), key=lambda v: [int(n) for n in re.findall(r"\d+", v)])


def latest(name):
    if name == "gradle":
        return json.loads(fetch("https://services.gradle.org/versions/current"))["version"]
    if ":" in name:
        group, item = name.split(":")
        for store in ("https://dl.google.com/dl/android/maven2", "https://repo1.maven.org/maven2", "https://plugins.gradle.org/m2"):
            try:
                about = fetch(f"{store}/{group.replace('.', '/')}/{item}/maven-metadata.xml").decode()
            except urllib.error.HTTPError as error:
                if error.code != 404:
                    raise
                continue
            return max(re.findall(r"<version>(\d+(?:\.\d+)+)</version>", about), key=number)
        sys.exit(f"no releases found: {name}")
    low = name.lower()
    place = {1: "1", 2: "2", 3: f"3/{low[0]}"}.get(len(low), f"{low[:2]}/{low[2:4]}")
    releases = [json.loads(line) for line in fetch(f"https://index.crates.io/{place}/{low}").splitlines()]
    return max((r["vers"] for r in releases if not r["yanked"] and "-" not in r["vers"]), key=number)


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
        found = subprocess.run(["git", "ls-remote", tool, f"refs/tags/*{want}", f"refs/tags/*{want}^{{}}"], check=True, capture_output=True, text=True).stdout
        # The last line is the commit itself when the tag is an object of its own.
        text = re.sub(r"(?m)^COMMIT=.*", f"COMMIT={found.splitlines()[-1].split()[0]}", text)
    path.write_text(text)
    print(f"{path.relative_to(ROOT)}: {tool} {have} → {want}")


tools = set()
for name in subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "*.sh", "*.yml", "*.yaml", "*.toml"], cwd=ROOT, check=True, capture_output=True, text=True).stdout.split():
    text = (ROOT / name).read_text()
    tools |= {(where, have, name) for have, where in re.findall(r"([\w.-]*\d)[\"']?,? # newest: (.+)", text)}
    tools |= {(where, have, name) for where, have in re.findall(r"uses: ([\w-]+/[\w-]+)(?:/[\w/-]+)?@[0-9a-f]{40} # v([\d.]+)", text)}
if sys.argv[1:] == ["--take"]:
    # A workflow may not change workflows, and the compiler has its own update.
    for tool, have, file in sorted(t for t in tools if t[0] != "rust" and not t[2].startswith(".github/")):
        if have != (want := tagged(tool)):
            take(tool, have, want, ROOT / file)
    sys.exit()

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
        ["cargo", "metadata", "--format-version", "1", "--manifest-path", ROOT / manifest],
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
    newest = dict(zip(direct, pool.map(latest, direct)))
    asked = sorted({where for where, _, _ in tools})
    fresh = dict(zip(asked, pool.map(tagged, asked)))
old = [(n, v, newest[n], who) for n, used in sorted(direct.items()) for v, who in sorted(used) if number(v) < number(newest[n])]
old += [(where, have, fresh[where], file) for where, have, file in sorted(tools) if have != fresh[where]]
for name, have, want, who in old:
    print(f"outdated: {name} {have} → {want} (in {who})")
print(f"direct dependencies: {len(direct)}, tools: {len(fresh)}, outdated: {len({o[0] for o in old})}")
sys.exit(bool(old))
