#!/usr/bin/env python3
"""Catalogues of translations for this repository (run from its root).

words.py                    brings every catalogue in step with the texts in the code
words.py --new de Deutsch   starts a language
words.py --check            the same without writing: fails if something is out of step or wrong

Rust: tr("English text") and every string in a function `text`, catalogues are po/<language>.po.
Android: values/strings.xml is English, values-<language>/strings.xml are translations; what is not
translated yet waits at the end of the file in comments.
Whole texts are PRIVACY.md and TERMS.md of the core with PRIVACY.<language>.md beside them, on Android
raw/<name>.md and raw-<language>/<name>.md, copied and translated by hand.
Untranslated texts are shown in English, so an incomplete language is not an error.
"""
import collections
import pathlib
import re
import sys
import unicodedata
import xml.etree.ElementTree as ET

COMPLETE = {"ru", "es", "hi", "ar", "zh", "fr", "pt", "uk", "cs", "de", "vi", "ja", "sw", "it"}  # we write these ourselves
PAPERS = {"ru"}  # with the policy and the terms; the others show them in English
STR = r'"((?:[^"\\]|\\.)*)"'
CALL = re.compile(r"(?<![\w!.])tr\(\s*" + STR + r"\s*,?\s*\)", re.S)
OTHER = re.compile(r"(?<![\w!.])(?<!fn )tr\((?!\s*" + STR + r"\s*,?\s*\)|\s*[\w.]+\.text\(\)\)|unit\))", re.S)
TEXT = re.compile(r"\n( *)(?:pub )?fn text\(.*?\n\1\}", re.S)
TODO = "    <!-- To translate:"
wrong = []


def plain(raw):
    raw = re.sub(r"\\\n\s*", "", raw)
    if odd := re.search(r'\\[^nt"\\]', raw):
        sys.exit(f"write the character itself instead of {odd[0]!r}: {raw[:60]!r}")
    return re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t"}.get(m[1], m[1]), raw, flags=re.S)


def quote(text):
    raw = text.replace("\\", "\\\\").replace('"', '\\"').replace("\t", "\\t").replace("\n", "\\n")
    lines = re.findall(r".*?\\n|.+$", raw) if "\\n" in raw[:-2] else [raw]
    return "\n".join(['""'] * (len(lines) > 1) + [f'"{line}"' for line in lines])


def texts(files, wrap):
    """Every text of the code with the files that use it."""
    found = collections.OrderedDict()
    for path in files:
        code = re.sub(r"(?m)^\s*//.*$", "", path.read_text())
        told = [m[1] for m in CALL.finditer(code)] if wrap else []
        for body in TEXT.finditer(code):
            told += re.findall(STR, body[0])
        for text in told:
            found.setdefault(plain(text), dict.fromkeys([]))[path.name] = None
        for m in OTHER.finditer(code) if wrap else ():
            wrong.append(f"{path}: tr() needs the text itself: {code[m.start():m.start() + 60]!r}")
    return found


def read(po, whole):
    """Header, then text → (translation, fuzzy)."""
    entries, head = {}, ""
    # An empty line stands between entries: the comments and the mark «fuzzy» belong to what follows them.
    for block in re.split(r"\n\s*\n", whole):
        if len(re.findall(r"(?m)^msgid\s", block)) > 1:
            wrong.append(f"{po}: no empty line between entries: {block[:50]!r}")
            continue
        lines = [l for l in block.splitlines() if l.startswith(("msg", '"'))]
        if not lines:
            continue
        m = re.match(r"msgid\s+(.*)\nmsgstr\s+(.*)$", "\n".join(lines), re.S)
        if not m:
            wrong.append(f"{po}: an entry that is not understood: {block[:50]!r}")
            continue
        key, text = (plain("".join(re.findall(STR, part))) for part in m.groups())
        if key:
            if key in entries:
                wrong.append(f"{po}: twice in the catalogue: {key[:50]!r}")
            entries[key] = (text, bool(re.search(r"(?m)^#,.*fuzzy", block)))
        else:
            head = block.rstrip("\n")
    return head, entries


assert read("", 'msgid ""\nmsgstr "x"\n')[0] == 'msgid ""\nmsgstr "x"'
assert read("", '#: a.rs\n#, fuzzy\nmsgid "a"\nmsgstr "b"\n\nmsgid "c"\nmsgstr "d"') == ("", {"a": ("b", True), "c": ("d", False)})

assert read("", 'msgid\t"a"\nmsgstr\t"b"')[1] == {"a": ("b", False)} and not wrong
read("", 'msgid "a"\nmsgstr "b"\n\nmsgid "a"\nmsgstr "c"\n\nmsgid "d"\nmsgstr[0] "e"')
read("", 'msgid\t"a"\nmsgstr\t"b"\nmsgid\t"c"\nmsgstr\t"d"')
assert len(wrong) == 3
wrong.clear()


def suspicious(text):
    """Control characters, and marks that turn a line around: they can make a text lie."""
    return [c for c in text if unicodedata.category(c) == "Cc" and c != "\n" or 0x202A <= ord(c) <= 0x202E or 0x2066 <= ord(c) <= 0x2069]


def compare(where, english, text, args):
    a, b = (collections.Counter(re.findall(args, t)) for t in (english, text))
    if a != b:
        wrong.append(f"{where}: values differ in {english[:50]!r}: {sorted(a)} and {sorted(b)}")
    if suspicious(text):
        wrong.append(f"{where}: control characters in {text[:50]!r}")


def stop():
    """Texts that were not understood look like removed ones, so nothing may be written after that."""
    if wrong:
        sys.exit("\n".join(wrong))


def create(file, text):
    if file.exists():
        sys.exit(f"{file} is already there")
    file.parent.mkdir(exist_ok=True)
    file.write_text(text)


def report(where, language, done, total):
    if done < total and language in COMPLETE:
        wrong.append(f"{where}: {total - done} texts without a translation")
    print(f"{where}: {done} of {total}")


def required(where, found):
    for language in sorted(COMPLETE - found):
        wrong.append(f"{where}: no catalogue for {language}")


def rust(place, files, wrap, new, check):
    folder = place / "po"
    found = texts(files, wrap)
    stop()
    if new:
        create(folder / f"{new[0]}.po",
            'msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n'
            f'"Language: {new[0].replace("-", "_")}\\n"\n"X-Name: {new[1]}\\n"\n')
    required(folder, {po.stem for po in folder.glob("*.po")})
    for po in sorted(folder.glob("*.po")):
        head, known = read(po, po.read_text())
        stop()
        if "X-Name: " not in head:
            wrong.append(f"{po}: no X-Name with the name of the language")
        parts = [head]
        for text, users in found.items():
            said, fuzzy = known.get(text, ("", False))
            parts.append(f"#: {' '.join(users)}\n{'#, fuzzy' * fuzzy}{chr(10) * fuzzy}msgid {quote(text)}\nmsgstr {quote(said)}")
            if said:
                compare(po, text, said, r"\{\w+\}")
        fresh = "\n\n".join(parts) + "\n"
        if fresh != po.read_text():
            if check:
                wrong.append(f"{po}: out of step with the code, run words.py")
            else:
                po.write_text(fresh)
        done = sum(1 for t in found if known.get(t, ("", 1))[0] and not known[t][1])
        report(po, po.stem, done, len(found))


ENTRY = re.compile(r"    <(string|plurals) name=\"(\w+)\"[^>]*(?<!/)>(.*?)</\1>\n", re.S)
EMPTY = re.compile(r"<(string|plurals|item)[^>]*(/>|>\s*</)")


def android(res, new, check):
    english = (res / "values/strings.xml").read_text()
    names = {m[2]: m for m in ENTRY.finditer(english) if 'translatable="false"' not in m[0]}
    if any("--" in m[0] for m in names.values()):
        wrong.append("values/strings.xml: «--» cannot stand in a comment, use a dash")
    if len(names) + english.count('translatable="false"') != len(ET.fromstring(english)):
        wrong.append("values/strings.xml: an entry the script does not understand")
    if EMPTY.search(re.sub(r"<!--.*?-->", "", english, flags=re.S)):
        wrong.append("values/strings.xml: an entry without text")
    stop()
    if new:
        create(res / ("values-" + new[0].replace("-", "-r", 1)) / "strings.xml", '<?xml version="1.0" encoding="utf-8"?>\n<resources>\n    <string name="language_tag">' + new[0] + "</string>\n</resources>\n")
    required(res, {file.parent.name[7:] for file in res.glob("values-*/strings.xml")})
    for file in sorted(res.glob("values-*/strings.xml")):
        language = file.parent.name[7:]
        old = file.read_text()
        # What the translator has put after the comment stays too.
        body = re.sub(re.escape(TODO) + r".*?-->\n?", "", old, flags=re.S).split("</resources>")[0]
        body = ENTRY.sub(lambda m: m[0] if m[2] in names else "", body)
        # What a translator has commented out is not a translation.
        live = re.sub(r"<!--.*?-->", "", body, flags=re.S)
        known = {m[2]: m for m in ENTRY.finditer(live)}
        # Two entries with one name, or one written in a way the script does not see, would pass unnoticed.
        if len(known) != len(ET.fromstring(body + "</resources>")):
            wrong.append(f"{file}: an entry without a pair, twice or not understood")
        if EMPTY.search(live):
            wrong.append(f"{file}: an entry without text")
        # By this one the core learns which language Android has chosen for the interface.
        if "language_tag" not in known or known["language_tag"][3] != language.replace("-r", "-"):
            wrong.append(f"{file}: the entry «language_tag» must say {language.replace('-r', '-')}")
        for name, m in known.items():
            args = r"%[^a-zA-Z%]*[a-zA-Z%]"
            if m[1] == "plurals":
                ours, forms = (dict(re.findall(r'quantity="(\w+)"\s*>(.*?)</item>', t, re.S)) for t in (names[name][3], m[3]))
                if "other" not in forms or "other" not in ours:
                    wrong.append(f"{file}: {name} has no form «other»")
                for text in forms.values():
                    compare(f"{file} {name}", ours.get("other", text), text, args)
            else:
                compare(f"{file} {name}", names[name][3], m[3], args)
        left = "".join(m[0] for n, m in names.items() if n not in known)
        fresh = body + (f"{TODO}\n{left}    -->\n" if left else "") + "</resources>\n"
        if fresh != old:
            if check:
                wrong.append(f"{file}: out of step with the English file, run words.py")
            else:
                file.write_text(fresh)
        report(file, language, len(known), len(names))
        for paper in sorted(res.glob("raw/*.md")):
            theirs = res / f"raw-{language}" / paper.name
            if theirs.exists() and shape(theirs) != shape(paper):
                wrong.append(f"{theirs}: not the same paragraphs as in the English text")
            if language in PAPERS or theirs.exists():
                report(theirs, language, int(theirs.exists()), 1)


def shape(paper):
    """Paragraphs and headings of a whole text: a translation that has fallen behind has others."""
    if suspicious(text := paper.read_text()):
        wrong.append(f"{paper}: control characters")
    return [re.match("#*", part)[0] for part in re.split(r"\n\s*\n", text.strip())]


def main():
    args = sys.argv[1:]
    new = args[1:3] if args[:1] == ["--new"] else None
    if args not in ([], ["--check"]) and not (new and len(args) == 3 and re.fullmatch(r"[a-z]{2,3}(-[A-Z]{2})?", new[0])):
        sys.exit(__doc__)
    check, here = args == ["--check"], pathlib.Path(".")
    if (here / "crates/words").is_dir():
        shared = ["crates/words/src/lib.rs", "crates/words/src/first.rs", "crates/words/src/tongues.rs", "crates/core/src/client.rs", "crates/net/src/net.rs"]
        rust(here / "crates/words", [here / f for f in shared], False, new, check)
        for theirs in [*here.glob("PRIVACY.*.md"), *here.glob("TERMS.*.md")]:
            if shape(theirs) != shape(here / f"{theirs.name.split('.')[0]}.md"):
                wrong.append(f"{theirs}: not the same paragraphs as in the English text")
    for place in [here, *sorted(here.glob("crates/*"))]:
        if place.name != "words" and (place / "po").is_dir():
            files = [f for f in sorted((place / "src").rglob("*.rs")) if f.name != "tests.rs"]
            rust(place, files, True, new, check)
    if (here / "app/src/main/res").is_dir():
        android(here / "app/src/main/res", new, check)
    for line in wrong:
        print(line)
    sys.exit(bool(wrong))


main()
