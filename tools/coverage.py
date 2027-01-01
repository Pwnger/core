"""Line coverage of the working code by tests. The threshold is 90 % for every crate.
    python3 tools/coverage.py            run all tests and count
    python3 tools/coverage.py file.lcov  count from a ready report
`#[cfg(test)]` modules in src files are not counted: they are always covered and would inflate the number."""
import collections
import json
import os
import pathlib
import re
import shlex
import subprocess
import sys

# The repository it was run from: the clients call this same program as core/tools/coverage.py.
ROOT = pathlib.Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True).stdout.strip())
LIMIT = 90
report = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target/coverage.lcov"
if len(sys.argv) == 1:
    # Test suites wait for the network more than they compute: all at once they run four times faster than one by one.
    env = os.environ | {"CARGO_TARGET_DIR": str(ROOT / "target/llvm-cov-target")}
    def cargo(*args):
        return subprocess.run(["cargo", *args], cwd=ROOT, env=env, check=True, stdout=subprocess.PIPE, text=True).stdout
    env |= dict(word.split("=", 1) for word in shlex.split(cargo("llvm-cov", "show-env")) if "=" in word)
    # Together with earlier builds: their old lines would get into the report as untested.
    cargo("llvm-cov", "clean", "--workspace")
    built = map(json.loads, cargo("test", "--workspace", "--no-run", "--message-format=json").splitlines())
    tests = [m for m in built if m["reason"] == "compiler-artifact" and m["profile"]["test"] and m["executable"]]
    # The `tor` test goes to the real Tor network: without it its code would stay untested.
    # The built-in bridges are strangers' overloaded computers: their two tests are run by hand.
    # The engine and the detector of languages are checked with a real model, the smallest there is.
    LIVE = {"tor": ["--include-ignored", "--skip", "built_in"], "msgr_translate": ["--include-ignored", "--skip", "two_real"]}
    live = lambda m: LIVE.get(m["target"]["name"], [])
    if any(m["target"]["name"] == "msgr_translate" for m in tests):
        env["MSGR_MODELS"] = str(ROOT / "target/models")
        for way in [("nn", "en"), ("en", "en")]:
            subprocess.run([sys.executable, "tools/mirror.py", "--take", *way, env["MSGR_MODELS"]], cwd=ROOT, check=True)
    runs = [subprocess.Popen([m["executable"], "-q", *live(m)], cwd=pathlib.Path(m["manifest_path"]).parent, env=env) for m in tests]
    if any([run.wait() for run in runs]):
        sys.exit("tests failed")
    cargo("llvm-cov", "report", "--lcov", "--output-path", str(report))

crates = collections.defaultdict(lambda: [0, 0])
# A crate the report says nothing about has not been checked at all.
# The bridge has no logic and is measured by the tests of the Android client.
places = [p for p in ROOT.glob("crates/*/src") if p.parent.name != "bridge"] or [ROOT / "src"]
for place in places:
    crates[place.parent.name]
rows = []
for record in report.read_text().split("end_of_record"):
    name = next((l[3:] for l in record.splitlines() if l.startswith("SF:")), None)
    if not name or not any(pathlib.Path(name).is_relative_to(p) for p in places) or name.endswith(("/tests.rs", "_tests.rs", "/testkit.rs")):
        continue
    path = pathlib.Path(name).relative_to(ROOT)
    crate = path.parts[1] if path.parts[0] == "crates" else ROOT.name
    source = (ROOT / path).read_text().splitlines()
    end = next((i for i, l in enumerate(source, 1) if re.match(r"(pub(\(crate\))? )?mod tests \{", l)), len(source) + 1)
    lines = [l[3:].split(",")[:2] for l in record.splitlines() if l.startswith("DA:")]
    lines = [(int(n), int(hits)) for n, hits in lines if int(n) < end]
    missed = [n for n, hits in lines if hits == 0]
    crates[crate][0] += len(lines) - len(missed)
    crates[crate][1] += len(lines)
    rows.append((100 - 100 * len(missed) / max(len(lines), 1), len(missed), str(path), missed))

for share, count, path, missed in sorted(rows):
    if count:
        shown = " ".join(map(str, missed[:40])) if share < LIMIT else ""
        print(f"{share:5.1f} %  unchecked {count:4}  {path}  {shown}")
failed = False
for name, (hit, total) in sorted(crates.items()):
    share = 100 * hit / max(total, 1)
    failed |= share < LIMIT
    print(f"{name}: {share:.1f} % ({hit} of {total} lines){'' if share >= LIMIT else '  — below the limit'}")
sys.exit(failed)
