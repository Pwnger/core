//! The emoji people choose from: the order of Google, names and keywords of Unicode CLDR in the languages of the programs.
//! The font `font/PwngerEmoji.ttf` lies beside, and all of it is made by `tools/emoji/make.py`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[cfg(all(target_os = "linux", feature = "font"))]
pub mod font;

const LIST: &str = include_str!("emoji.txt");
/// In the order of the list.
const LANGUAGES: [&str; 6] = ["en", "ru", "es", "hi", "ar", "zh"];
/// What stands for the groups, in their order.
const SIGNS: [&str; 9] = ["😀", "🧑", "🐻", "🍎", "✈️", "⚽", "💡", "✅", "🏁"];

pub struct Emoji {
    pub text: &'static str,
    /// The same with other colours of the skin, as a man and as a woman.
    pub others: Vec<&'static str>,
    /// In every language: the name, and after it what else it is looked for by.
    words: [&'static str; 6],
}

pub struct Group {
    names: [&'static str; 6],
    pub sign: &'static str,
    pub all: Vec<Emoji>,
}

/// In English where the language, or a name in it, is not there.
fn pick(all: [&'static str; 6], language: &str) -> &'static str {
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
                let names = [(); 6].map(|()| names.next().unwrap_or_default());
                let sign = SIGNS.get(all.len()).copied().unwrap_or_default();
                all.push(Group { names, sign, all: Vec::new() });
            } else if let Some(group) = all.last_mut() {
                let (text, others) = (next(), next().split(' ').filter(|o| !o.is_empty()));
                let words = [(); 6].map(|()| next());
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

/// People who are in a hurry leave such marks out.
fn bare(c: char) -> char {
    match c {
        'ё' => 'е',
        'á' => 'a',
        'é' => 'e',
        'í' => 'i',
        'ó' => 'o',
        'ú' | 'ü' => 'u',
        'أ' | 'إ' | 'آ' => 'ا',
        'ة' => 'ه',
        'ى' => 'ي',
        c => c,
    }
}

/// Every emoji that has a word beginning with each of these words, in any language, whatever the program speaks.
/// Those that are called so come first.
pub fn search(text: &str) -> Vec<&'static Emoji> {
    let text: String = text.to_lowercase().chars().map(bare).collect();
    let sought: Vec<&str> =
        text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if sought.is_empty() {
        return Vec::new();
    }
    // Chinese has no spaces between its words.
    let solid = |s: &str| s.starts_with(|c| ('\u{3400}'..='\u{9fff}').contains(&c));
    // The list is in small letters already.
    let has = |words: &str| {
        let words: String = words.chars().map(bare).collect();
        let words: Vec<&str> = words.split(|c: char| !c.is_alphanumeric()).collect();
        let met = |w: &str, s: &str| w.starts_with(s) || solid(s) && w.contains(s);
        sought.iter().all(|s| words.iter().any(|w| met(w, s)))
    };
    let mut met = HashSet::new();
    let all = groups().iter().flat_map(|group| &group.all);
    // Some stand in two groups.
    let found = all.filter(|e| e.words.iter().any(|w| has(w)) && met.insert(e.text));
    let named = |e: &&Emoji| LANGUAGES.iter().any(|language| has(e.name(language)));
    let (mut first, rest): (Vec<_>, Vec<_>) = found.partition(named);
    first.extend(rest);
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_is_an_emoji_with_names() {
        let all = groups();
        assert_eq!(all.len(), 9);
        assert_eq!((all[0].name("ru"), all[8].name("de")), ("Смайлики и эмоции", "Flags"));
        assert_eq!((all[8].name("es"), all[8].name("zh")), ("Banderas", "旗帜"));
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
        for word in ["corazon rojo", "corazón", "लाल दिल", "قلب أحمر", "قلب احمر", "红心", "心"]
        {
            assert!(found(word).contains(&"❤️"), "{word}");
        }
        assert!(found("").is_empty() && found("  ,").is_empty() && found("нетттакого").is_empty());
        let all = found("с");
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
    }
}
