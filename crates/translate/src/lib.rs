//! Translation on the device: which languages there are, the engine that runs the models of Firefox, and what
//! language a letter is in. Nothing here touches the disk or the network.

mod engine;
mod guess;
mod near;

use serde::{Deserialize, Serialize};

pub use engine::{Broken, Engine};
pub use guess::Detector;
pub use near::{near, ours};

/// Between this language and each of the others there is a way, and between two others there is none but through it.
pub const MIDDLE: &str = "en";

const LIST: &str = include_str!("../languages.txt");

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Language {
    pub code: String,
    /// As its own people call it.
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Model,
    /// The likely words, which makes the work several times shorter.
    Lex,
    /// Both of its languages have the same words.
    Vocab,
    Source,
    Target,
    /// Tells languages apart. Comes with one's own language.
    Detector,
}

/// A file of one way: what may be downloaded and how it is known.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Listed {
    pub way: String,
    pub kind: Kind,
    pub size: u32,
    /// SHA-256.
    pub hash: [u8; 32],
    pub path: String,
}

pub struct Catalogue {
    pub languages: Vec<Language>,
    files: Vec<Listed>,
}

/// How the way from one language to another is called.
pub fn way(from: &str, to: &str) -> String {
    format!("{from} {to}")
}

impl Default for Catalogue {
    fn default() -> Self {
        Self::read(LIST)
    }
}

impl Catalogue {
    /// A line that is not understood is left out: the list is ours, and a test reads it whole.
    pub fn read(list: &str) -> Self {
        let (mut languages, mut files) = (Vec::new(), Vec::new());
        for line in list.lines().filter(|line| !line.starts_with('#')) {
            if let Some(file) = listed(line) {
                files.push(file);
            } else if let Some((code, name)) = line.split_once(' ') {
                languages.push(Language { code: code.into(), name: name.into() });
            }
        }
        languages.sort_by_key(|language| language.name.to_lowercase());
        Self { languages, files }
    }

    /// What is downloaded for a way; for the one into one's own language that is the general package, and there is one for
    /// English too. Nothing: there is no such way.
    pub fn files(&self, from: &str, to: &str) -> Vec<&Listed> {
        let way = way(from, to);
        let all = self.files.iter().filter(|file| file.way == way);
        let detector = self.files.iter().find(|file| file.kind == Kind::Detector);
        let detector = detector.filter(|d| from == MIDDLE && d.way != way);
        let mut all: Vec<&Listed> = all.collect();
        if !all.is_empty() {
            all.splice(0..0, detector);
        }
        all
    }

    pub fn size(&self, from: &str, to: &str) -> Option<u32> {
        Some(self.files(from, to).iter().map(|file| file.size).sum()).filter(|sum| *sum > 0)
    }
}

fn listed(line: &str) -> Option<Listed> {
    let mut words = line.split(' ');
    let way = way(words.next()?, words.next()?);
    let kind = match words.next()? {
        "model" => Kind::Model,
        "lex" => Kind::Lex,
        "vocab" => Kind::Vocab,
        "srcvocab" => Kind::Source,
        "trgvocab" => Kind::Target,
        "detector" => Kind::Detector,
        _ => return None,
    };
    let size = words.next()?.parse().ok()?;
    let digits = words.next()?;
    let mut hash = [0; 32];
    for (at, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(digits.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    Some(Listed { way, kind, size, hash, path: words.next()?.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_read_whole() {
        let all = Catalogue::default();
        assert_eq!(all.languages.len() + all.files.len() + 1, LIST.lines().count());
        assert!(all.languages.len() >= 59);
        for language in &all.languages {
            let (code, name) = (language.code.as_str(), &language.name);
            assert!(!name.is_empty());
            if code == MIDDLE {
                continue;
            }
            // Every language can at least be read.
            let files = all.files(code, MIDDLE);
            let kinds: Vec<Kind> = files.iter().map(|file| file.kind).collect();
            let split = [Kind::Model, Kind::Lex, Kind::Source, Kind::Target];
            assert!(kinds == [Kind::Model, Kind::Lex, Kind::Vocab] || kinds == split, "{code}");
            let size = all.size(code, MIDDLE).unwrap();
            assert!((10 << 20..80 << 20).contains(&size), "{code} {size}");
            assert!(files.iter().all(|file| file.path.starts_with('/') && file.size < 64 << 20));
        }
        assert_eq!(all.size("cs", "ru"), None);
        let first = |to: &str| all.files(MIDDLE, to).first().map(|file| file.kind);
        assert_eq!((first("ru"), first("en")), (Some(Kind::Detector), Some(Kind::Detector)));
        assert!(all.size(MIDDLE, "en") < Some(1 << 20) && all.size(MIDDLE, "ru") > Some(10 << 20));
        assert_eq!((first("mt"), first("xx")), (None, None));
        let made = format!("cs en lex 7 {} /x\n", "ab".repeat(32));
        let read = Catalogue::read(&made);
        let [file] = &read.files[..] else { panic!("{made}") };
        assert_eq!(
            (file.kind, file.size, file.hash, &*file.path),
            (Kind::Lex, 7, [0xab; 32], "/x")
        );
    }
}
