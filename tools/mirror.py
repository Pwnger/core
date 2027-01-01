#!/usr/bin/env python3
"""Brings our copy of the language files on Hugging Face up to `crates/translate/languages.txt`.

  tools/mirror.py           needs `huggingface_hub` and a login that may write there
  tools/mirror.py --check   fails if a file of the list is not there

Nothing is deleted: older programs ask for older files. Mozilla is asked only for what is new, and only here: its servers are for
Firefox, and the programs take everything from our copy.
"""

import hashlib
import json
import re
import sys
import tempfile
import urllib.request
from pathlib import Path

LIST = Path(__file__).resolve().parent.parent / 'crates/translate/languages.txt'
REPO = 'pwn-all/pwnger-translator'
TREE = f'https://huggingface.co/api/models/{REPO}/tree/main/main-workspace/translations-models?limit=1000'
SITE = 'https://firefox-settings-attachments.cdn.mozilla.net'
BATCH = 24
# Every file goes through the store that answers to `Range`, however small it is.
ATTRIBUTES = 'main-workspace/** filter=lfs diff=lfs merge=lfs -text\n'


def read() -> tuple[dict[str, str], list[tuple[str, str, str, int, str, str]]]:
    names, files = {}, []
    for line in LIST.read_text(encoding='utf-8').splitlines():
        if re.match(r'[\w-]+ [\w-]+ \w+ \d+ [0-9a-f]{64} /', line):
            source, target, kind, size, digest, path = line.split(' ')
            files.append((source, target, kind, int(size), digest, path[1:]))
        elif not line.startswith('#'):
            code, name = line.split(' ', 1)
            names[code] = name
    return names, files


def card(names: dict[str, str], files: list[tuple[str, str, str, int, str, str]]) -> str:
    codes = sorted({code.split('-')[0] for code in names})
    ways = {}
    for source, target, kind, size, _, path in files:
        ways.setdefault((source, target), []).append((kind, size, path))
    rows = [
        f'| {names[source]} → {names[target]} | {sum(size for _, size, _ in all) / 1e6:.0f} MB | '
        + ', '.join(f'[{kind}]({path})' for kind, _, path in all) + ' |'
        for (source, target), all in sorted(ways.items())
    ]
    return '\n'.join([
        '---', 'license: mpl-2.0', 'pipeline_tag: translation', 'tags: [translation, bergamot, marian]', 'language:',
        *(f'- "{code}"' for code in codes), '---', '', '# Translation models for Pwnger', '',
        'An unchanged copy of the models of [Firefox Translations](https://github.com/mozilla/translations) by Mozilla, under '
        'MPL-2.0. [Pwnger](https://github.com/Pwnger) downloads a language from here when a person asks for it, and translates '
        'on the device. The sizes and SHA-256 sums of all files are built into the program: '
        '[languages.txt](https://github.com/Pwnger/core/blob/main/crates/translate/languages.txt).', '',
        '| Direction | Size | Files |', '|---|---|---|', *rows, '',
    ])


def fetch(path: str, size: int, digest: str, to: Path) -> Path:
    with urllib.request.urlopen(f'{SITE}/{path}', timeout=120) as answer:
        data = answer.read(size + 1)
    assert len(data) == size and hashlib.sha256(data).hexdigest() == digest, f'something else came: {path}'
    to /= Path(path).name
    to.write_bytes(data)
    return to


def there() -> dict[str, str]:
    """What the copy has, page by page."""
    here, page = {}, TREE
    while page:
        with urllib.request.urlopen(page, timeout=60) as answer:
            here |= {f['path']: f['lfs']['oid'] for f in json.load(answer) if 'lfs' in f}
            page = (re.search(r'<([^>]+)>; rel="next"', answer.headers.get('Link', '')) or [None, None])[1]
    return here


def main() -> None:
    names, files = read()
    here = there()
    wanted = {path: (size, digest) for _, _, _, size, digest, path in files}
    missing = [(path, *what) for path, what in wanted.items() if here.get(path) != what[1]]
    if '--check' in sys.argv:
        sys.exit(f'{len(missing)} files are not there: run tools/mirror.py' if missing else None)
    from huggingface_hub import CommitOperationAdd, HfApi

    api = HfApi()
    about = [
        CommitOperationAdd('.gitattributes', ATTRIBUTES.encode()),
        CommitOperationAdd('README.md', card(names, files).encode()),
    ]
    api.create_commit(REPO, about, commit_message='The list of languages')
    for at in range(0, len(missing), BATCH):
        with tempfile.TemporaryDirectory() as folder:
            some = [CommitOperationAdd(path, fetch(path, size, digest, Path(folder))) for path, size, digest in missing[at:at + BATCH]]
            api.create_commit(REPO, some, commit_message='Files of languages')
        print(f'{min(at + BATCH, len(missing))} of {len(missing)}', flush=True)
    print(f'{len(wanted)} files are here, {len(missing)} of them new')


if __name__ == '__main__':
    main()
