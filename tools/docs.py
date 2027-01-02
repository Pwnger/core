"""Documents in two languages must not diverge: every `name.md` here and in docs has a `name.ru.md`
with the same headings, tables, lists, code and numbers. Run: python3 tools/docs.py"""
import pathlib
import re
import subprocess
import sys

# The repository it was run from: the clients call this same program as core/tools/docs.py.
ROOT = pathlib.Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True).stdout.strip())


# The link to the same text in the other language: a line of its own.
SWITCH = re.compile(r"(?m)^\*\*(English|Русский)\*\* \| \[(English|Русский)\]\([^)]*\)$\n?")


def shape(text):
    # The link to the other language differs within a pair. Numbers are compared by digit groups: 3,45 and 3.45, 21 638 and
    # 21,638 are equal.
    text = SWITCH.sub("", text)
    text = text.replace(".ru.md", ".md").replace(".ru.svg", ".svg")
    lines = text.splitlines()
    return {
        "headings": [len(l) - len(l.lstrip("#")) for l in lines if re.match(r"#+ ", l)],
        "table rows": [l.count("|") for l in lines if l.startswith("|")],
        "list items": sum(bool(re.match(r"\s*([-*]|\d+\.) ", l)) for l in lines),
        "code blocks": text.count("```"),
        "commands": [
            re.sub(r"<[^>]*>", "<>", re.sub(r"(^|\s+)#.*", "", l))
            for block in re.findall(r"(?ms)^\s*```sh\n(.*?)```", text) for l in block.splitlines()],
        "addresses": sorted(re.findall(r"https?://[^\s)>|]+|(?<=\]\()[^)#][^)]*", text)),
        "numbers": sorted(re.findall(r"\d+", re.sub(r"https?://\S+", "", text))),
    }


failed, pairs = False, 0
ALONE = {"CONTRIBUTING.md", "SECURITY.md", "LICENSE-APP-STORE.md"}  # for those who write code, and a licence
OTHER = re.compile(r"(PRIVACY|TERMS)\.(?!ru\.)[\w-]+\.md$")  # further languages: tools/words.py
files = [f for f in [*sorted(ROOT.glob("*.md")), *sorted((ROOT / "docs").rglob("*.md"))] if f.name not in ALONE and not (f.parent == ROOT and OTHER.match(f.name))]
for en in files:
    if en.name.endswith(".ru.md"):
        if not en.with_name(en.name.replace(".ru.md", ".md")).exists():
            print(f"no English pair: {en.relative_to(ROOT)}")
            failed = True
        continue
    ru = en.with_name(en.stem + ".ru.md")
    if not ru.exists():
        print(f"no Russian pair: {en.relative_to(ROOT)}")
        failed = True
        continue
    pairs += 1
    a, b = shape(ru.read_text()), shape(en.read_text())
    for what in a:
        if a[what] != b[what]:
            failed = True
            left, right = a[what], b[what]
            if isinstance(left, list) and what in ("addresses", "numbers"):
                left, right = [x for x in left if left.count(x) > right.count(x)], [x for x in right if right.count(x) > left.count(x)]
            print(f"{ru.relative_to(ROOT)}: {what}: {str(left)[:200]} ≠ {str(right)[:200]}")
    for path, text in ((ru, ru.read_text()), (en, en.read_text())):
        for link in re.findall(r"\]\((?!https?:|#)([^)#]+)", text):
            if not (path.parent / link).exists():
                print(f"{path.relative_to(ROOT)}: broken link: {link}")
                failed = True
        # One language links to the same language; the language switch is the first line and does not count.
        for link in re.findall(r"\]\((?!https?:|#)([^)#]+)", SWITCH.sub("", text)):
            name = path.parent / link
            other = name.with_name(name.name.replace(".ru.", ".") if path is en else f"{name.stem}.ru{name.suffix}")
            if (".ru." in name.name) != (path is ru) and other.exists() and other != name:
                print(f"{path.relative_to(ROOT)}: link to the other language: {link}")
                failed = True
print("the pairs differ" if failed else f"pairs match: {pairs}")
sys.exit(failed)
