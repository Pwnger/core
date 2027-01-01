#!/usr/bin/env python3
"""Builds PwngerEmoji.ttf and emoji.txt from pinned sources; the same bytes every time.

usage: nice python3 -I make.py CACHE OUT

CACHE  downloads (about 250 MB) and build files, may be deleted afterwards
OUT    gets PwngerEmoji.ttf, emoji.txt and LICENSES/

Needs Python 3.11+, git and cargo. The pictures are packed by the crate in pics/ next to this file.

PwngerEmoji.ttf is the font for FreeType (GTK, CBDT/CBLC) and for AndroidX EmojiCompat ("meta" table).
emoji.txt: "# <name>\t<name>…" starts a group, then one line for each emoji:
<emoji>\t<alternatives separated by spaces>\t<name|keywords>\t<name|keywords>…
with a name in every one of LANGUAGES, in their order.
Google's order has 36 emoji in two groups. The keycap # starts with "#" too, but not with "# ".
"""
import collections
import hashlib
import json
import pathlib
import shutil
import struct
import subprocess
import sys
import types
import urllib.request

LANGUAGES = ("en", "ru", "es", "hi", "ar", "zh", "fr", "pt", "uk", "cs", "de", "vi", "ja", "sw", "it")

# Name: (repository, commit, files). git itself checks the content against the commit.
REPOS = {
    "noto": ("https://github.com/googlefonts/noto-emoji", "3f09871afd5de7289104b2feb6192f5c196af32a",
             ["/LICENSE", "/3D/png/128/", "/third_party/region-flags/LICENSE"]),
    "compat": ("https://github.com/googlefonts/emojicompat", "cd8fdce5e0483b0481af14f905702dda80bf06f9",
               ["/LICENSE", "/src/"]),
    "order": ("https://github.com/googlefonts/emoji-metadata", "173b9b26e8fcbcbe64e1ecbf073a21a96b95c6b1",
              ["/LICENSE", "/emoji_18_0_ordering.json"]),
    # CLDR 49.1.0
    "cldr": ("https://github.com/unicode-org/cldr-json", "72ac80309c11b63a0a67f64211ac10274fa49bf7",
             ["/LICENSE", *(f"/cldr-json/cldr-annotations{kind}-full/annotations{kind.title()[1:]}/{lang}/"
                            for kind in ("", "-derived") for lang in LANGUAGES)]),
}
# The fonts are in git LFS, so not in the clone. Only the tables of this one are used, not its pictures.
FILES = {
    "watch.ttf": ("https://media.githubusercontent.com/media/googlefonts/noto-emoji/"
                  "3f09871afd5de7289104b2feb6192f5c196af32a/3D/fonts/Noto-3D-watch.ttf",
                  "d5934469c144a951d26be9ae7173a702a6231418e18bfb395fbda3683891838c"),
    "emoji-test.txt": ("https://unicode.org/Public/18.0.0/emoji/emoji-test.txt",
                       "8f3735cda1f92a779d78af67cf86066bb1f07143dc22f2ac29394d9bc57ab21a"),
    "emoji-data.txt": ("https://unicode.org/Public/18.0.0/ucd/emoji/emoji-data.txt",
                       "80d00f8e616a0ef27fd6b8de3b758c06383b5d917e2977709578e68baf733bf1"),
    "fonttools-4.69.1-py3-none-any.whl": (
        "https://files.pythonhosted.org/packages/43/ef/3575cacafe63d7d78b639e815bb3637cd0a66c6365efc5aed636a92cdb12/"
        "fonttools-4.69.1-py3-none-any.whl", "20e9dfac71694d9eeae48bb53c877bdf43b914794d69a769940728a1929cc835"),
    "flatbuffers-26.12.11-py3-none-any.whl": (
        "https://files.pythonhosted.org/packages/e6/7f/bcc7654037a71c703a330be75a85a76b0b548c8d0edbfe092a662d268724/"
        "flatbuffers-26.12.11-py3-none-any.whl", "d66fbef33012bcb895eed8254f91ced8c3d5ef4ed6019ae3fe96195edd53e6b3"),
}
LICENSES = {
    "OFL-1.1-noto-emoji.txt": "noto/LICENSE",
    "Apache-2.0.txt": "compat/LICENSE",
    "region-flags.txt": "noto/third_party/region-flags/LICENSE",
    "Unicode-3.0-cldr.txt": "cldr/LICENSE",
}
# By language; the English names are Google's.
GROUPS = {
    "ru": ["Смайлики и эмоции", "Люди", "Животные и природа", "Еда и напитки", "Путешествия и места",
           "Занятия и события", "Предметы", "Символы", "Флаги"],
    "es": ["Caras y emociones", "Personas", "Animales y naturaleza", "Comida y bebida", "Viajes y lugares",
           "Actividades y eventos", "Objetos", "Símbolos", "Banderas"],
    "hi": ["चेहरे और भावनाएँ", "लोग", "जानवर और प्रकृति", "खाना-पीना", "यात्रा और जगहें",
           "गतिविधियाँ और आयोजन", "चीज़ें", "चिह्न", "झंडे"],
    "ar": ["الوجوه والمشاعر", "الأشخاص", "الحيوانات والطبيعة", "الطعام والشراب", "السفر والأماكن",
           "الأنشطة والمناسبات", "الأشياء", "الرموز", "الأعلام"],
    "zh": ["笑脸与情感", "人物", "动物与自然", "食物与饮料", "旅行与地点", "活动与节日", "物品", "符号", "旗帜"],
    "fr": ["Visages et émotions", "Personnes", "Animaux et nature", "Nourriture et boissons", "Voyages et lieux",
           "Activités et événements", "Objets", "Symboles", "Drapeaux"],
    "pt": ["Rostos e emoções", "Pessoas", "Animais e natureza", "Comida e bebida", "Viagens e lugares",
           "Atividades e eventos", "Objetos", "Símbolos", "Bandeiras"],
    "uk": ["Смайлики та емоції", "Люди", "Тварини та природа", "Їжа та напої", "Подорожі та місця",
           "Заняття та події", "Предмети", "Символи", "Прапори"],
    "cs": ["Obličeje a emoce", "Lidé", "Zvířata a příroda", "Jídlo a pití", "Cestování a místa",
           "Aktivity a události", "Předměty", "Symboly", "Vlajky"],
    "de": ["Gesichter und Gefühle", "Personen", "Tiere und Natur", "Essen und Trinken", "Reisen und Orte",
           "Aktivitäten und Ereignisse", "Gegenstände", "Symbole", "Flaggen"],
    "vi": ["Khuôn mặt và cảm xúc", "Con người", "Động vật và thiên nhiên", "Đồ ăn và thức uống", "Du lịch và địa điểm",
           "Hoạt động và sự kiện", "Đồ vật", "Biểu tượng", "Cờ"],
    "ja": ["顔と感情", "人物", "動物と自然", "食べ物と飲み物", "旅行と場所", "アクティビティとイベント", "物", "記号", "旗"],
    "sw": ["Nyuso na hisia", "Watu", "Wanyama na mazingira", "Vyakula na vinywaji", "Safari na maeneo",
           "Shughuli na matukio", "Vitu", "Alama", "Bendera"],
    "it": ["Faccine ed emozioni", "Persone", "Animali e natura", "Cibo e bevande", "Viaggi e luoghi",
           "Attività ed eventi", "Oggetti", "Simboli", "Bandiere"],
}
KEYWORDS = 8

# The strike: 128 px pictures at 109 px per em, as in every Noto Color Emoji.
PPEM, SIZE, ADVANCE, ASCENT = 109, 128, 136, 101


def run(*args):
    subprocess.run([str(a) for a in args], check=True)


def download(cache):
    for name, (url, commit, paths) in REPOS.items():
        path = cache / name
        run("git", "init", "-q", path)
        git = ("git", "-C", path)
        if subprocess.run([*map(str, git), "cat-file", "-e", commit], stderr=subprocess.DEVNULL).returncode:
            run(*git, "config", "remote.origin.url", url)
            run(*git, "fetch", "-q", "--depth=1", "--filter=blob:none", "origin", commit)
        run(*git, "sparse-checkout", "set", "--no-cone", *paths)
        run(*git, "-c", "advice.detachedHead=false", "checkout", "-q", "--force", commit)
    for name, (url, digest) in FILES.items():
        path = cache / name
        if not path.exists():
            with urllib.request.urlopen(url, timeout=60) as source:
                path.write_bytes(source.read())
        if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            path.unlink()
            sys.exit(f"{name}: wrong SHA-256")


def plain(sequence):
    """Without U+FE0F, as in the names of the pictures and in the font."""
    return tuple(c for c in sequence if c != 0xFE0F)


def fully_qualified(cache):
    lines = (cache / "emoji-test.txt").read_text("utf-8").splitlines()
    rows = [line.split("#")[0].split(";") for line in lines]
    return [plain(int(c, 16) for c in r[0].split()) for r in rows if len(r) == 2 and r[1].strip() == "fully-qualified"]


def default_emoji(cache):
    found = set()
    for line in (cache / "emoji-data.txt").read_text("utf-8").splitlines():
        codes, _, kind = line.split("#")[0].partition(";")
        if kind.strip() == "Emoji_Presentation":
            first, _, last = codes.strip().partition("..")
            found.update(range(int(first, 16), int(last or first, 16) + 1))
    return found


def pictures(cache):
    crate = pathlib.Path(__file__).resolve().parent / "pics"
    run("cargo", "build", "-q", "--release", "--locked", "-j6", "--manifest-path", crate / "Cargo.toml",
        "--target-dir", cache / "target")
    packed = cache / "packed"
    shutil.rmtree(packed, ignore_errors=True)
    run(cache / "target/release/pics", cache / "noto/3D/png/128", packed)
    names = sorted(packed.glob("emoji_u*.png"))
    return {tuple(int(c, 16) for c in p.stem.removeprefix("emoji_u").split("_")): p.read_bytes() for p in names}


def bitmap_tables(font, images):
    """CBDT and CBLC with one strike; a glyph without a picture has a length of zero."""
    ids = {font.getGlyphID(name): png for name, png in images.items()}
    first, last = min(ids), max(ids)
    data, offsets = bytearray(struct.pack(">HH", 2, 0)), []
    for glyph in range(first, last + 1):
        offsets.append(len(data) - 4)
        if png := ids.get(glyph):
            data += struct.pack(">BBbbBI", SIZE, SIZE, (ADVANCE - SIZE) // 2, ASCENT, ADVANCE, len(png)) + png
    offsets.append(len(data) - 4)
    lines = struct.pack(">bbB9x", ASCENT, ASCENT - SIZE, ADVANCE)
    index = struct.pack(">HHIHHI", first, last, 8, 1, 17, 4) + struct.pack(f">{len(offsets)}I", *offsets)
    head = struct.pack(">HHI", 2, 0, 1) + struct.pack(">IIII", 56, len(index), 1, 0) + lines * 2
    return {"CBDT": bytes(data), "CBLC": head + struct.pack(">HHBBBb", first, last, PPEM, PPEM, 32, 1) + index}


def rename(font):
    names = font["name"]
    keep = {i: names.getDebugName(i) for i in (0, 13, 14)}
    names.names = []
    font["head"].fontRevision = 1.0
    font["OS/2"].achVendID = "PWNG"
    for i, text in {
        **keep,
        1: "Pwnger Emoji",
        2: "Regular",
        3: "Pwnger Emoji 1.000",
        4: "Pwnger Emoji",
        5: f"Version 1.000;noto-emoji:{REPOS['noto'][1][:12]}",
        6: "PwngerEmoji",
        10: "Modified from Noto Color Emoji (3D) by Google: smaller pictures, EmojiCompat metadata.",
    }.items():
        names.setName(text, i, 3, 1, 0x409)


def build_font(cache, pngs, target):
    from fontTools.ttLib import TTFont, newTable
    from fontTools.ttLib.tables.DefaultTable import DefaultTable

    # emojicompat wants one function of nototools; its data would be another 10 MB.
    stub = types.ModuleType("nototools.unicode_data")
    stub.get_presentation_default_emoji = lambda found=default_emoji(cache): found
    stub.is_regional_indicator = None
    sys.modules["nototools"] = types.ModuleType("nototools")
    sys.modules["nototools.unicode_data"] = stub
    from emojicompat.compat_metadata import emoji_compat_metadata
    from emojicompat.flatbuffer import FlatbufferList

    font = TTFont(cache / "watch.ttf", recalcTimestamp=False)
    font.cfg["fontTools.ttLib.tables.otBase:USE_HARFBUZZ_REPACKER"] = False  # other bytes where it is installed
    cmap = next(t for t in font["cmap"].tables if t.format == 12).cmap
    code = {glyph: c for c, glyph in cmap.items()}
    subtables = (getattr(s, "ExtSubTable", s) for l in font["GSUB"].table.LookupList.Lookup for s in l.SubTable)
    ligatures = {(code[start], *(code[g] for g in lig.Component)): lig
                 for s in subtables if s.LookupType == 4 for start, ligs in s.ligatures.items() for lig in ligs}
    glyphs = {(c,): glyph for c, glyph in cmap.items()} | {k: lig.LigGlyph for k, lig in ligatures.items()}

    # Five pictures of blond women are there twice, once under a name with a wrong order.
    images = {glyphs[k]: png for k, png in pngs.items() if k in glyphs}
    expected = {name for name, g in next(iter(font["sbix"].strikes.values())).glyphs.items() if g.graphicType}
    assert set(images) == expected, "the pictures and the font are of different versions"

    # A digit with U+FE0F and nothing after it goes to the emoji font too, which has only empty glyphs for the digits.
    # The text would lose it, so it is drawn as the keycap. EmojiCompat is better off not knowing the digits.
    keycaps = {glyphs[(d,)]: pngs[(d, 0x20E3)] for d in range(0x30, 0x3A)}

    # The same picture is stored once: both sequences get the first glyph.
    owner = {}
    same = {name: owner.setdefault(png, name) for name, png in images.items()}
    assert not {n for n, first in same.items() if n != first} & set(code), "only ligatures can be redirected"
    for lig in ligatures.values():
        lig.LigGlyph = same.get(lig.LigGlyph, lig.LigGlyph)
    drawn = {k: same[name] for k, name in glyphs.items() if name in same}

    entries = tuple(e for e in emoji_compat_metadata() if e.codepoints in drawn)
    known = {e.codepoints for e in entries}
    lost = [k for k in fully_qualified(cache) if k not in known]
    assert not lost, f"no picture or no metadata: {lost}"
    cmap.update({e.identifier: drawn[e.codepoints] for e in entries})

    # CBDT needs no outlines, and Google's CBDT fonts for Android have none.
    for tag in ("sbix", "glyf", "loca"):
        del font[tag]
    source = "-".join(REPOS[r][1] for r in ("noto", "compat"))
    tables = bitmap_tables(font, keycaps | {n: png for n, png in images.items() if same[n] == n})
    for tag, data in tables.items():
        font[tag] = DefaultTable(tag)
        font[tag].data = data
    font["meta"] = newTable("meta")
    font["meta"].data = {"Emji": bytes(FlatbufferList.from_compat_entries(entries, source).toflatbytes())}
    rename(font)
    font.save(target)
    print(f"{len(font.getGlyphOrder())} glyphs, {len(owner) + len(keycaps)} pictures, {len(entries)} EmojiCompat entries, "
          f"{target.stat().st_size} bytes")
    return set(drawn)


def words(cache, lang):
    """Emoji -> name and keywords, those first that more emoji have; words of the name are left out."""
    found = {}
    for kind, folder in (("annotations", "cldr-annotations-full"), ("annotationsDerived", "cldr-annotations-derived-full")):
        path = cache / "cldr/cldr-json" / folder / kind / lang / "annotations.json"
        found |= json.loads(path.read_text("utf-8"))[kind]["annotations"]
    found = {plain(map(ord, k)): (v["tts"][0].lower(), [w.lower() for w in v.get("default", [])])
             for k, v in found.items() if "tts" in v}
    count = collections.Counter(w for _, keys in found.values() for w in keys)

    def line(sequence):
        # Some languages know nothing of the newest ones yet: the program says the English name then.
        name, keys = found.get(sequence, ("", []))
        spaced = " " + "".join(c if c.isalnum() else " " for c in name) + " "
        keys = {w.replace("ё", "е"): w for w in keys if f" {w} " not in spaced}.values()
        result = "|".join([name, *sorted(keys, key=lambda w: -count[w])[:KEYWORDS]])
        assert "\t" not in result and "\n" not in result
        return result

    return line


def build_list(cache, drawn, target):
    said = [words(cache, lang) for lang in LANGUAGES]
    groups = json.loads((cache / "order/emoji_18_0_ordering.json").read_text("utf-8"))
    lines = []
    for group, *names in zip(groups, *(GROUPS[lang] for lang in LANGUAGES[1:]), strict=True):
        lines.append("\t".join([f"# {group['group']}", *names]))
        for emoji in group["emoji"]:
            base = emoji["base"]
            if plain(base) in drawn:
                others = [a for a in emoji["alternates"] if a != base and plain(a) in drawn]
                lines.append("\t".join(["".join(map(chr, base)), " ".join("".join(map(chr, a)) for a in others),
                                        *(words_of(plain(base)) for words_of in said)]))
    target.write_text("\n".join(lines) + "\n", "utf-8", newline="\n")
    print(f"{len(lines) - len(groups)} emoji in {len(groups)} groups, {target.stat().st_size} bytes")


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    cache, out = (pathlib.Path(a).resolve() for a in sys.argv[1:])
    cache.mkdir(parents=True, exist_ok=True)
    (out / "LICENSES").mkdir(parents=True, exist_ok=True)
    download(cache)
    sys.path[:0] = [str(cache / n) for n in FILES if n.endswith(".whl")] + [str(cache / "compat/src")]
    drawn = build_font(cache, pictures(cache), out / "PwngerEmoji.ttf")
    build_list(cache, drawn, out / "emoji.txt")
    for name, path in LICENSES.items():
        shutil.copyfile(cache / path, out / "LICENSES" / name)


if __name__ == "__main__":
    main()
