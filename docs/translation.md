# Translation

**English** | [Русский](translation.ru.md)

A new language is a new file or folder, and one line of code in the core for the policy and the terms. What a translation lacks is shown in English.

| Program | What to translate |
|---|---|
| Core: errors and the Tor log, shared by all | `crates/words/po/<language>.po` |
| Mailbox | `crates/mailbox/po/<language>.po` |
| [android-client](https://github.com/Pwnger/android-client) | `app/src/main/res/values-<language>/strings.xml`, whole texts in `raw-<language>/` |
| [linux-client](https://github.com/Pwnger/linux-client) | `crates/window/po/<language>.po`, `crates/console/po/<language>.po` |

## Begin

From the root of the repository. In the clients the script lives in the submodule `core`:

```sh
python3 tools/words.py --new de Deutsch        # the core
python3 core/tools/words.py --new de Deutsch   # a client
```

The first word is the code of the language (`de`, `uk`, `pt-BR`), the second is its name in the language itself.

## Translate

Poedit, Lokalize, Weblate or a plain editor will do. In `strings.xml` untranslated entries wait at the end of the file in the comment `To translate`: translate a line and move it out of the comment.

- Keep the words in curly brackets (`{name}`) and the signs `%1$s`, `%d`. Their order may change.
- One entry is a whole sentence.
- Commands (`/get`, `run`), names of programs and `Tor` are not translated.
- Only Android has plural forms: `one`, `few`, `many`, `other`, those your language needs.
- Android writes a language with a region its own way: for `pt-BR` the folders are `values-pt-rBR` and `raw-pt-rBR`.
- The privacy policy and the terms are whole texts, `PRIVACY.md` and `TERMS.md` in the core: translate them as `PRIVACY.<language>.md` and `TERMS.<language>.md`, paragraph by paragraph, and add a line to `PAPERS` in `crates/words/src/first.rs`, a test asks for it. The Android client keeps copies in `raw-<language>/`; while there is no copy, English is shown.
- The mark `fuzzy` means that the English text has changed. While it is there, the English one is shown.

## Check

```sh
python3 tools/words.py --check        # the core
python3 core/tools/words.py --check   # a client
```

English and Russian have to be complete, other languages do not hold a release back.

## In the code

A text for a person is written in English inside `tr("…")` or in a function `text`. After a change run `words.py` without options: it updates the catalogues. The core returns English texts, the program translates them.
