//! The emoji people choose from: the order of Google, names and keywords of Unicode CLDR in the languages of the programs.
//! The font `font/PwngerEmoji.ttf` lies beside, and all of it is made by `tools/emoji/make.py`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[cfg(all(target_os = "linux", feature = "font"))]
pub mod font;

const LIST: &str = include_str!("emoji.txt");
/// In the order of the list.
const LANGUAGES: [&str; 15] =
    ["en", "ru", "es", "hi", "ar", "zh", "fr", "pt", "uk", "cs", "de", "vi", "ja", "sw", "it"];
/// What stands for the groups, in their order.
const SIGNS: [&str; 9] = ["😀", "🧑", "🐻", "🍎", "✈️", "⚽", "💡", "✅", "🏁"];

pub struct Emoji {
    pub text: &'static str,
    /// The same with other colours of the skin, as a man and as a woman.
    pub others: Vec<&'static str>,
    /// In every language: the name, and after it what else it is looked for by.
    words: [&'static str; LANGUAGES.len()],
}

pub struct Group {
    names: [&'static str; LANGUAGES.len()],
    pub sign: &'static str,
    pub all: Vec<Emoji>,
}

/// In English where the language, or a name in it, is not there.
fn pick(all: [&'static str; LANGUAGES.len()], language: &str) -> &'static str {
    let here =
        LANGUAGES.iter().zip(all).find(|(known, name)| **known == language && !name.is_empty());
    here.map_or(all[0], |(_, name)| name)
}

impl Emoji {
    pub fn name(&self, language: &str) -> &'static str {
        pick(self.words, language).split('|').next().unwrap_or_default()
    }
}

impl Group {
    pub fn name(&self, language: &str) -> &'static str {
        pick(self.names, language)
    }
}

pub fn groups() -> &'static [Group] {
    static ALL: OnceLock<Vec<Group>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<Group> = Vec::new();
        for line in LIST.lines() {
            let mut parts = line.split('\t');
            let mut next = || parts.next().unwrap_or_default();
            // With the space: `#` alone begins the keycap.
            if let Some(name) = line.strip_prefix("# ") {
                let mut names = name.split('\t');
                let names = [(); LANGUAGES.len()].map(|()| names.next().unwrap_or_default());
                let sign = SIGNS.get(all.len()).copied().unwrap_or_default();
                all.push(Group { names, sign, all: Vec::new() });
            } else if let Some(group) = all.last_mut() {
                let (text, others) = (next(), next().split(' ').filter(|o| !o.is_empty()));
                let words = [(); LANGUAGES.len()].map(|()| next());
                group.all.push(Emoji { text, others: others.collect(), words });
            }
        }
        all
    })
}

/// An emoji by its text, also with another colour of the skin or without the sign that asks for a picture.
pub fn find(text: &str) -> Option<&'static Emoji> {
    static ALL: OnceLock<HashMap<String, &Emoji>> = OnceLock::new();
    let bare = |text: &str| text.replace('\u{fe0f}', "");
    let all = ALL.get_or_init(|| {
        let mut all = HashMap::new();
        for e in groups().iter().flat_map(|group| &group.all) {
            for text in std::iter::once(&e.text).chain(&e.others) {
                // Some stand in two groups: the first counts.
                all.entry(bare(text)).or_insert(e);
            }
        }
        all
    });
    all.get(&bare(text)).copied()
}

/// Small letters without accents: people who are in a hurry leave them out.
fn bare(text: &str) -> String {
    let marks = |c: &char| !matches!(c, '\u{300}'..='\u{36f}' | '\u{64b}'..='\u{655}');
    let letter = |c| match c {
        'đ' => 'd',
        'ة' => 'ه',
        'ى' => 'ي',
        c => c,
    };
    text.to_lowercase().nfd().filter(marks).nfc().map(letter).collect()
}

/// Signs of Hindi, Japanese and others that stand on a letter belong to its word.
fn words(text: &str) -> impl Iterator<Item = &str> {
    let all = text.split(|c: char| !c.is_alphanumeric() && !is_combining_mark(c));
    // What follows an emoji in the text is such a sign too, and no word.
    all.filter(|w| w.contains(char::is_alphanumeric))
}

/// Every emoji that has a word beginning with each of these words, in any language, whatever the program speaks.
/// Those that are called so come first.
pub fn search(text: &str) -> Vec<&'static Emoji> {
    let text = bare(text);
    let sought: Vec<&str> = words(&text).collect();
    if sought.is_empty() {
        return Vec::new();
    }
    // Chinese and Japanese have no spaces between their words.
    let solid = |s: &str| s.starts_with(|c| ('\u{3040}'..='\u{9fff}').contains(&c));
    let has = |all: &str| {
        let met = |w: &str, s: &str| w.starts_with(s) || solid(s) && w.contains(s);
        sought.iter().all(|s| words(all).any(|w| met(w, s)))
    };
    // Made once, or a phone would be at it for too long after every letter.
    static ALL: OnceLock<Vec<(&Emoji, Vec<String>)>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let all = groups().iter().flat_map(|group| &group.all);
        all.map(|e| (e, e.words.iter().map(|words| bare(words)).collect())).collect()
    });
    let mut met = HashSet::new();
    // Some stand in two groups.
    let found = all.iter().filter(|(e, words)| words.iter().any(|w| has(w)) && met.insert(e.text));
    let named = |(_, words): &&(&Emoji, Vec<String>)| {
        words.iter().any(|w| w.split('|').next().is_some_and(has))
    };
    let (first, rest): (Vec<_>, Vec<_>) = found.partition(named);
    first.into_iter().chain(rest).map(|(e, _)| *e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_is_an_emoji_with_names() {
        let all = groups();
        assert_eq!(all.len(), 9);
        assert_eq!((all[0].name("ru"), all[8].name("pl")), ("Смайлики и эмоции", "Flags"));
        assert_eq!((all[8].name("es"), all[8].name("it")), ("Banderas", "Bandiere"));
        let count: usize = all.iter().map(|g| g.all.len()).sum();
        assert_eq!(count + all.len(), LIST.lines().count());
        for group in all {
            assert!(group.all.iter().any(|e| e.text == group.sign), "{}", group.sign);
        }
        for e in all.iter().flat_map(|g| &g.all) {
            assert!(!e.text.is_empty() && !e.name("en").is_empty() && !e.name("ru").is_empty());
        }
        let keycap = all[7].all.iter().find(|e| e.text.starts_with('#')).unwrap();
        assert!(keycap.text.ends_with('\u{20e3}'));
        assert_eq!(find("👋").unwrap().others.len(), 5);
        assert!(find("👋👋").is_none());
    }

    #[test]
    fn they_are_found_in_every_language() {
        let found = |words| search(words).iter().map(|e| e.text).collect::<Vec<_>>();
        assert!(found("facepalm").contains(&"🤦"));
        assert!(found("КОТ").contains(&"🐈"));
        assert!(found("солн").contains(&"☀️"));
        assert_eq!(found("ёлка").first(), found("елка").first());
        assert!(found("красное сердце").contains(&"❤️"));
        let hearts = ["corazon rojo", "corazón", "लाल दिल", "قلب أحمر", "قلب احمر", "红心", "心"];
        let more = [
            "cœur",
            "coração",
            "серце",
            "srdce",
            "Herz",
            "trai tim",
            "trái tim đỏ",
            "ハート",
            "moyo",
            "cuore",
        ];
        for word in hearts.into_iter().chain(more) {
            assert!(found(word).contains(&"❤️"), "{word}");
        }
        assert!(found("heart ❤️").contains(&"❤️") && found("عداء").contains(&"🏃"));
        // A word is not taken apart at the signs that stand on its letters.
        for (word, sign) in [("バス", "🚌"), ("パン", "🍞"), ("बिल्ली", "🐈"), ("पार्टी", "🎉")]
        {
            let all = search(word);
            assert!(all.iter().any(|e| e.text == sign), "{word}");
            for e in all {
                assert!(
                    e.words.iter().any(|w| bare(w).contains(&bare(word))),
                    "{word}: {}",
                    e.text
                );
            }
        }
        assert!(found("").is_empty() && found("  ,").is_empty() && found("нетттакого").is_empty());
        let all = found("с");
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
    }
}
