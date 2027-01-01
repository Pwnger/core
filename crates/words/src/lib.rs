//! Texts of the programs in other languages. The English text is the key; everything else comes from
//! gettext catalogues `po/<language>.po` that are built into the program. What has no translation yet
//! stays in English.

pub mod first;
pub mod tongues;

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

/// Languages and their catalogues, as `build.rs` collects them.
pub type Files = &'static [(&'static str, &'static str)];
type Book = HashMap<&'static str, &'static str>;

/// Texts that several programs share.
pub const SHARED: Files = include!(concat!(env!("OUT_DIR"), "/po.rs"));
pub const ENGLISH: &str = "en";

struct Now {
    tag: &'static str,
    book: Option<&'static Book>,
    /// What has been chosen before. `tr` gives texts for good, so they are never freed, only used again.
    read: Vec<(&'static str, &'static Book)>,
}

static NOW: RwLock<Now> = RwLock::new(Now { tag: ENGLISH, book: None, read: Vec::new() });

/// Languages of a program with their own names, English first.
pub fn languages(files: Files) -> Vec<(&'static str, &'static str)> {
    let named = files.iter().map(|(tag, po)| {
        let name = po.lines().find_map(|l| l.strip_prefix("\"X-Name: ")?.strip_suffix("\\n\""));
        (*tag, name.unwrap_or(tag))
    });
    std::iter::once((ENGLISH, "English")).chain(named).collect()
}

/// The closest language we have: `pt_BR.UTF-8` finds `pt-BR`, then `pt`, then any other `pt-…`.
pub fn closest(files: Files, wanted: &str) -> &'static str {
    let wanted = wanted.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
    let same = |tag: &str| files.iter().map(|f| f.0).find(|t| t.eq_ignore_ascii_case(tag));
    let first = wanted.split('-').next().unwrap_or_default();
    if first.eq_ignore_ascii_case(ENGLISH) {
        return ENGLISH;
    }
    let kin = || {
        let kin = |t: &&str| t.split('-').next().is_some_and(|t| t.eq_ignore_ascii_case(first));
        files.iter().map(|f| f.0).find(kin)
    };
    let mut tag = wanted.as_str();
    loop {
        if let Some(found) = same(tag) {
            return found;
        }
        match tag.rsplit_once('-') {
            Some((shorter, _)) => tag = shorter,
            None => return kin().unwrap_or(ENGLISH),
        }
    }
}

/// The language the system asks console programs to speak.
pub fn system() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

/// Texts already on the screen do not change.
pub fn choose(files: Files, tag: &'static str) {
    let mut now = NOW.write().unwrap_or_else(PoisonError::into_inner);
    if now.tag == tag {
        return;
    }
    now.tag = tag;
    now.book = now.read.iter().find(|(known, _)| *known == tag).map(|(_, book)| *book);
    if now.book.is_none() && tag != ENGLISH {
        let mut book = Book::new();
        for (_, po) in SHARED.iter().chain(files).filter(|f| f.0 == tag) {
            read(po, &mut book);
        }
        let book = &*Box::leak(Box::new(book));
        now.read.push((tag, book));
        now.book = Some(book);
    }
}

pub fn tr(text: &str) -> &str {
    let book = NOW.read().unwrap_or_else(PoisonError::into_inner).book;
    book.and_then(|b| b.get(text).copied()).unwrap_or(text)
}

/// A contact whom the person has not named and who has not said what to call them.
pub fn nameless(id: u32) -> String {
    // `tools/words.py` finds the shared texts by this name.
    fn text() -> &'static str {
        "New contact {id}"
    }
    fill(tr(text()), &[("id", &id.to_string())])
}

/// Puts values into a translated sentence, each `{name}` once: braces inside a value mean nothing.
pub fn fill(text: &str, values: &[(&str, &str)]) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let found = after.split_once('}').and_then(|(name, tail)| {
            values.iter().find(|v| v.0 == name).map(|(_, value)| (*value, tail))
        });
        if let Some((value, tail)) = found {
            out.push_str(value);
            rest = tail;
        } else {
            out.push('{');
            rest = after;
        }
    }
    out + rest
}

/// Units are written so that no language needs plural forms.
fn text(seconds: u32) -> (u32, &'static str) {
    match seconds {
        s if s.is_multiple_of(604_800) => (s / 604_800, "{count} wk"),
        s if s.is_multiple_of(86_400) => (s / 86_400, "{count} d"),
        s if s.is_multiple_of(3600) => (s / 3600, "{count} h"),
        s if s.is_multiple_of(60) => (s / 60, "{count} min"),
        s => (s, "{count} s"),
    }
}

/// How long: «5 min».
pub fn span(seconds: u32) -> String {
    let (count, unit) = text(seconds);
    fill(tr(unit), &[("count", &count.to_string())])
}

/// The part of the gettext format that translators' programs write for texts without plurals.
/// Translations marked `fuzzy` are not checked by anyone yet, so they are not shown.
fn read(po: &'static str, book: &mut Book) {
    let (mut key, mut text) = (String::new(), String::new());
    let (mut fuzzy, mut in_key) = (false, false);
    let mut done = |key: &mut String, text: &mut String, fuzzy: &mut bool| {
        let (key, text) = (std::mem::take(key), std::mem::take(text));
        if !std::mem::take(fuzzy) && !key.is_empty() && !text.is_empty() {
            book.insert(key.leak(), text.leak());
        }
    };
    let mut marked = false;
    for line in po.lines() {
        let part = if let Some(part) = line.strip_prefix("msgid ") {
            done(&mut key, &mut text, &mut fuzzy);
            (fuzzy, in_key) = (std::mem::take(&mut marked), true);
            part
        } else if let Some(part) = line.strip_prefix("msgstr ") {
            in_key = false;
            part
        } else {
            marked |= line.starts_with("#,") && line.contains("fuzzy");
            line
        };
        let Some(part) = part.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else { continue };
        let to = if in_key { &mut key } else { &mut text };
        let mut letters = part.chars();
        while let Some(c) = letters.next() {
            to.push(match c {
                '\\' => match letters.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    other => other.unwrap_or('\\'),
                },
                c => c,
            });
        }
    }
    done(&mut key, &mut text, &mut fuzzy);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first::{Paper, consent, facts, slogan};

    const FILES: Files = &[
        ("pt-BR", "msgid \"\"\nmsgstr \"\"\n\"Language: pt_BR\\n\"\n\"X-Name: Português\\n\"\n"),
        (
            "ru",
            concat!(
                "msgid \"\"\nmsgstr \"X-Name: no\\n\"\n\n",
                "#: chat.rs\nmsgid \"Hello, {name}\"\nmsgstr \"{name}, привет\"\n\n",
                "msgid \"\"\n\"two \"\n\"lines\\n\\\"x\\\"\"\nmsgstr \"\"\n\"две \"\n\"строки\\n\\\\\"\n\n",
                "#, fuzzy\nmsgid \"Not checked\"\nmsgstr \"Не то\"\n\n",
                "msgid \"Later\"\nmsgstr \"\"\n\n#~ msgid \"Gone\"\n#~ msgstr \"Нет\"\n",
            ),
        ),
    ];

    #[test]
    fn a_language_is_found() {
        for (wanted, got) in [
            ("ru_RU.UTF-8", "ru"),
            ("pt_BR@euro", "pt-BR"),
            ("PT", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("en_GB.UTF-8", "en"),
            ("de_DE", "en"),
            ("C", "en"),
            ("", "en"),
        ] {
            assert_eq!(closest(FILES, wanted), got, "{wanted}");
        }
        assert_eq!(languages(FILES)[..2], [("en", "English"), ("pt-BR", "Português")]);
    }

    #[test]
    fn our_own_languages_are_there() {
        assert_eq!(languages(SHARED).len(), 15);
        for (wanted, got) in [
            ("es_MX.UTF-8", "es"),
            ("hi_IN", "hi"),
            ("ar_EG.UTF-8", "ar"),
            ("zh_CN.UTF-8", "zh"),
            ("zh-Hans", "zh"),
            ("zh_TW", "zh"),
            ("pt_PT.UTF-8", "pt"),
            ("uk_UA", "uk"),
            ("sw-TZ", "sw"),
        ] {
            assert_eq!(closest(SHARED, wanted), got, "{wanted}");
        }
    }

    /// The language is one for the whole process, so everything about it is in one test.
    #[test]
    fn texts_are_translated() {
        assert_eq!((tr("Later"), span(300)), ("Later", "5 min".to_owned()));
        let first = || {
            let (one, two) = (Paper::Privacy, Paper::Terms);
            let mut all =
                vec![slogan(), consent(), one.title(), two.title(), one.read(), two.read()];
            all.extend(facts().iter().flat_map(|(_, title, about)| [*title, *about]));
            all
        };
        let english = first();
        for (language, _) in SHARED {
            choose(FILES, language);
            // The policy and the terms themselves are in English and Russian only.
            let here = first().into_iter().zip(&english);
            assert!(here.enumerate().all(|(i, (new, old))| new != *old || i == 4 || i == 5));
        }
        choose(FILES, "ru");
        assert!(english.iter().zip(first()).all(|(old, new)| *old != new && !new.is_empty()));
        assert_eq!(tr("two lines\n\"x\""), "две строки\n\\");
        for same in ["Not checked", "Later", "Gone", "Unknown"] {
            assert_eq!(tr(same), same);
        }
        // A name that looks like a placeholder stays a name.
        let hello = fill(tr("Hello, {name}"), &[("name", "{name}"), ("other", "!")]);
        assert_eq!(hello, "{name}, привет");
        assert_eq!(fill("{a} {b} {", &[("a", "1")]), "1 {b} {");
        for (seconds, words) in [(300, "5 мин"), (3600, "1 ч"), (604_800, "1 нед."), (45, "45 с")]
        {
            assert_eq!(span(seconds), words);
        }
        assert_eq!(nameless(7), "Новый контакт 7");
        let first = tr("Hello, {name}").as_ptr();
        choose(FILES, ENGLISH);
        assert_eq!(tr("Hello, {name}"), "Hello, {name}");
        choose(FILES, "ru");
        assert_eq!(tr("Hello, {name}").as_ptr(), first, "read twice");
    }
}
