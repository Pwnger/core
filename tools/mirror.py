#!/usr/bin/env python3
"""Brings our copy of the language files on Hugging Face up to `crates/translate/languages.txt`.

  tools/mirror.py                       needs `huggingface_hub` and a login that may write there
  tools/mirror.py --check               fails if a file of the list is not there
  tools/mirror.py --take nn en folder   brings the files of a way from our copy, for tests

Nothing is deleted: older programs ask for older files. The authors are asked only for what is new, and only here: the servers of
Mozilla are for Firefox, and the programs take everything from our copy.
"""

import hashlib
import json
import re
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

LIST = Path(__file__).resolve().parent.parent / 'crates/translate/languages.txt'
REPO = 'pwn-all/pwnger-translator'
COPY = f'https://huggingface.co/{REPO}/resolve/main'
TREE = f'https://huggingface.co/api/models/{REPO}/tree/main'
# The first folder of a path is where its file is from.
SITES = {
    'main-workspace': 'https://firefox-settings-attachments.cdn.mozilla.net',
    'fasttext': 'https://dl.fbaipublicfiles.com',
}
BATCH = 24
# Every file goes through the store that answers to `Range`, however small it is.
ATTRIBUTES = ''.join(f'{folder}/** filter=lfs diff=lfs merge=lfs -text\n' for folder in SITES)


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
        if kind == 'detector':
            detector = f'[{Path(path).name}]({path})'
            continue
        ways.setdefault((source, target), []).append((kind, size, path))
    rows = [
        f'| {names[source]} → {names[target]} | {sum(size for _, size, _ in all) / 1e6:.0f} MB | '
        + ', '.join(f'[{kind}]({path})' for kind, _, path in all) + ' |'
        for (source, target), all in sorted(ways.items())
    ]
    return '\n'.join([
        '---', 'license: other', 'license_name: mpl-2.0-and-cc-by-sa-3.0', 'license_link: '
        f'https://huggingface.co/{REPO}#licences', 'pipeline_tag: translation', 'tags: [translation, bergamot, marian]', 'language:',
        *(f'- "{code}"' for code in codes), '---', '', '# Translation models for Pwnger', '',
        'Unchanged copies of the models of [Firefox Translations](https://github.com/mozilla/translations) and of the language '
        'detector of [fastText](https://fasttext.cc/docs/en/language-identification.html). [Pwnger](https://github.com/Pwnger) downloads a language from here when a person asks for it, and translates '
        'on the device. The sizes and SHA-256 sums of all files are built into the program: '
        '[languages.txt](https://github.com/Pwnger/core/blob/main/crates/translate/languages.txt).', '',
        '## Licences', '',
        '- `main-workspace/`: Mozilla, [MPL-2.0](https://www.mozilla.org/en-US/MPL/2.0/)',
        f'- `fasttext/`: {detector} by Facebook AI Research, [CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/). '
        'A. Joulin, E. Grave, P. Bojanowski, T. Mikolov, *Bag of Tricks for Efficient Text Classification*; A. Joulin, E. Grave, '
        'P. Bojanowski, M. Douze, H. Jégou, T. Mikolov, *FastText.zip: Compressing text classification models*', '',
        '## Directions', '',
        '| Direction | Size | Files |', '|---|---|---|', *rows, '',
    ])


def fetch(path: str, size: int, digest: str, to: Path, copy: bool = False) -> Path:
    with urllib.request.urlopen(f'{COPY if copy else SITES[path.split("/")[0]]}/{path}', timeout=120) as answer:
        data = answer.read(size + 1)
    assert len(data) == size and hashlib.sha256(data).hexdigest() == digest, f'something else came: {path}'
    to.write_bytes(data)
    return to


def there() -> dict[str, str]:
    """What the copy has, page by page."""
    here = {}
    for folder in SITES:
        page = f'{TREE}/{folder}?limit=1000&recursive=true'
        while page:
            try:
                answer = urllib.request.urlopen(page, timeout=60)
            except urllib.error.HTTPError as e:
                if e.code != 404:
                    raise
                break
            with answer:
                here |= {f['path']: f['lfs']['oid'] for f in json.load(answer) if 'lfs' in f}
                page = (re.search(r'<([^>]+)>; rel="next"', answer.headers.get('Link', '')) or [None, None])[1]
    return here


def main() -> None:
    names, files = read()
    if '--take' in sys.argv:
        source, target, folder = sys.argv[2:]
        Path(folder).mkdir(parents=True, exist_ok=True)
        for way_from, way_to, kind, size, digest, path in files:
            to = Path(folder) / f'{source}{target}.{kind}'
            if (way_from, way_to) == (source, target) and not (to.exists() and hashlib.sha256(to.read_bytes()).hexdigest() == digest):
                fetch(path, size, digest, to, copy=True)
        return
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
            some = [CommitOperationAdd(path, fetch(path, size, digest, Path(folder) / Path(path).name)) for path, size, digest in missing[at:at + BATCH]]
            api.create_commit(REPO, some, commit_message='Files of languages')
        print(f'{min(at + BATCH, len(missing))} of {len(missing)}', flush=True)
    print(f'{len(wanted)} files are here, {len(missing)} of them new')


if __name__ == '__main__':
    main()
