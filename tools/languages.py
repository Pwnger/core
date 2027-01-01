#!/usr/bin/env python3
"""Renews `crates/translate/languages.txt`: the languages that Firefox translates, with the sizes and hashes of their files.

  tools/languages.py           writes the list anew
  tools/languages.py --check   fails if Mozilla has released something newer
"""

import json
import re
import sys
import urllib.request
from collections import defaultdict
from pathlib import Path

LIST = Path(__file__).resolve().parent.parent / 'crates/translate/languages.txt'
SOURCE = 'https://firefox.settings.services.mozilla.com/v1/buckets/main/collections/translations-models/records'
# The beta versions of Firefox get some files earlier, and its own conditions say which.
RELEASED = ('', "env.appinfo.OS != 'Android' || env.channel != 'release'")
# The detector of languages of fastText comes with every own language: https://fasttext.cc/docs/en/language-identification.html
DETECTOR = (
    'en en detector 938013 8f3472cfe8738a7b6099e8e999c3cbfae0dcd15696aac7d7738a8039db603e83 '
    '/fasttext/supervised-models/lid.176.ftz'
)
# Every language in its own words.
NAMES = {
    'af': 'Afrikaans', 'ar': 'العربية', 'az': 'Azərbaycanca', 'be': 'Беларуская', 'bg': 'Български', 'bn': 'বাংলা',
    'bs': 'Bosanski', 'ca': 'Català', 'cs': 'Čeština', 'da': 'Dansk', 'de': 'Deutsch', 'el': 'Ελληνικά', 'en': 'English',
    'es': 'Español', 'et': 'Eesti', 'eu': 'Euskara', 'fa': 'فارسی', 'fi': 'Suomi', 'fr': 'Français', 'gl': 'Galego',
    'gu': 'ગુજરાતી', 'he': 'עברית', 'hi': 'हिन्दी', 'hr': 'Hrvatski', 'hu': 'Magyar', 'id': 'Indonesia', 'is': 'Íslenska',
    'it': 'Italiano', 'ja': '日本語', 'kn': 'ಕನ್ನಡ', 'ko': '한국어', 'lt': 'Lietuvių', 'lv': 'Latviešu', 'ml': 'മലയാളം',
    'mr': 'मराठी', 'ms': 'Melayu', 'mt': 'Malti', 'nb': 'Norsk bokmål', 'nl': 'Nederlands', 'nn': 'Norsk nynorsk',
    'pl': 'Polski', 'pt': 'Português', 'ro': 'Română', 'ru': 'Русский', 'sk': 'Slovenčina', 'sl': 'Slovenščina',
    'sq': 'Shqip', 'sr': 'Српски', 'sv': 'Svenska', 'ta': 'தமிழ்', 'te': 'తెలుగు', 'th': 'ไทย', 'tl': 'Filipino',
    'tr': 'Türkçe', 'ug': 'ئۇيغۇرچە', 'uk': 'Українська', 'ur': 'اردو', 'vi': 'Tiếng Việt', 'zh-Hans': '简体中文',
    'zh-Hant': '繁體中文',
}


def age(version: str) -> tuple[bool, int, int]:
    """A trial such as `1.0a1` is older than any release."""
    first, second, trial = re.fullmatch(r'(\d+)\.(\d+)(.*)', version).groups()
    return not trial, int(first), int(second)


def build(records: list[dict]) -> str:
    ways = defaultdict(lambda: defaultdict(dict))
    for r in records:
        ways[r['fromLang'], r['toLang']][r['version'], r.get('filter_expression', '')][r['fileType']] = r['attachment']
    lines = []
    for (source, target), versions in sorted(ways.items()):
        released = [v for v in versions if v[1] in RELEASED] or list(versions)
        files = versions[max(released, key=lambda v: age(v[0]))]
        assert set(files) in ({'model', 'lex', 'vocab'}, {'model', 'lex', 'srcvocab', 'trgvocab'}), (source, target, set(files))
        for kind in ('model', 'lex', 'vocab', 'srcvocab', 'trgvocab'):
            if kind in files:
                f = files[kind]
                assert re.fullmatch(r'[\w./-]+', f['location']) and re.fullmatch(r'[0-9a-f]{64}', f['hash'])
                lines.append(f"{source} {target} {kind} {f['size']} {f['hash']} /{f['location']}")
    used = {code for way in ways for code in way}
    assert used <= set(NAMES), f'no name for {used - set(NAMES)}'
    names = [f'{code} {NAMES[code]}' for code in sorted(used)]
    licences = 'The models are of Mozilla, under MPL-2.0; the detector is of Facebook, under CC BY-SA 3.0.'
    return '\n'.join([f'# Made by tools/languages.py. {licences}', *names, DETECTOR, *lines]) + '\n'


def main() -> None:
    with urllib.request.urlopen(SOURCE, timeout=60) as answer:
        new = build(json.load(answer)['data'])
    old = LIST.read_text(encoding='utf-8') if LIST.exists() else ''
    if '--check' in sys.argv:
        sys.exit(None if new == old else 'there are newer languages: run tools/languages.py')
    LIST.write_text(new, encoding='utf-8')
    print(f'{new.count(" model ")} directions, {"changed" if new != old else "nothing new"}')


if __name__ == '__main__':
    main()
