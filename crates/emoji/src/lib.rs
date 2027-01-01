//! The emoji people choose from: the order of Google, names and keywords of Unicode CLDR in English and Russian. The font
//! `font/PwngerEmoji.ttf` lies beside, and all of it is made by `tools/emoji/make.py`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[cfg(all(target_os = "linux", feature = "font"))]
pub mod font;

const LIST: &str = include_str!("emoji.txt");
/// What stands for the groups, in their order.
const SIGNS: [&str; 9] = ["😀", "🧑", "🐻", "🍎", "✈️", "⚽", "💡", "✅", "🏁"];

pub struct Emoji {
    pub text: &'static str,
    /// The same with other colours of the skin, as a man and as a woman.
    pub others: Vec<&'static str>,
    /// In English and in Russian: the name, and after it what else it is looked for by.
    words: [&'static str; 2],
}

pub struct Group {
    names: [&'static str; 2],
    pub sign: &'static str,
    pub all: Vec<Emoji>,
}

fn pick(both: [&'static str; 2], language: &str) -> &'static str {
    let [english, russian] = both;
    if language == "ru" { russian } else { english }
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
                let english = name.split('\t').next().unwrap_or_default();
                next();
                let sign = SIGNS.get(all.len()).copied().unwrap_or_default();
                all.push(Group { names: [english, next()], sign, all: Vec::new() });
            } else if let Some(group) = all.last_mut() {
                let (text, others) = (next(), next().split(' ').filter(|o| !o.is_empty()));
                group.all.push(Emoji { text, others: others.collect(), words: [next(), next()] });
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

/// Every emoji that has a word beginning with each of these words, in either language, whatever the program speaks.
/// Those that are called so come first.
pub fn search(text: &str) -> Vec<&'static Emoji> {
    let plain = |text: &str| text.to_lowercase().replace('ё', "е");
    let text = plain(text);
    let sought: Vec<&str> =
        text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if sought.is_empty() {
        return Vec::new();
    }
    let has = |words: &str| {
        let words = plain(words);
        let words: Vec<&str> = words.split(|c: char| !c.is_alphanumeric()).collect();
        sought.iter().all(|s| words.iter().any(|w| w.starts_with(s)))
    };
    let mut met = HashSet::new();
    let all = groups().iter().flat_map(|group| &group.all);
    // Some stand in two groups.
    let found = all.filter(|e| e.words.iter().any(|w| has(w)) && met.insert(e.text));
    let named = |e: &&Emoji| ["en", "ru"].iter().any(|language| has(e.name(language)));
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
    fn they_are_found_in_both_languages() {
        let found = |words| search(words).iter().map(|e| e.text).collect::<Vec<_>>();
        assert!(found("facepalm").contains(&"🤦"));
        assert!(found("КОТ").contains(&"🐈"));
        assert!(found("солн").contains(&"☀️"));
        assert_eq!(found("ёлка").first(), found("елка").first());
        assert!(found("красное сердце").contains(&"❤️"));
        assert!(found("").is_empty() && found("  ,").is_empty() && found("нетттакого").is_empty());
        let all = found("с");
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
    }
}
