//! The engine of Firefox in Rust. Its parsers stop with a panic at a file they do not know, so a file is given to it only after
//! its hash has been compared, and whatever happens inside ends here.

use std::panic::{AssertUnwindSafe, catch_unwind};

use fxtranslate::engine::Engine as Real;
use fxtranslate::shortlist::Shortlist;

use crate::Kind;

/// One way between two languages, about 60 MB of memory.
pub struct Engine(Inner);

enum Inner {
    Real(Box<Real>),
    #[cfg(any(test, feature = "toy"))]
    Toy(std::collections::HashMap<String, String>),
}

impl Engine {
    /// `None`: these files are no model.
    pub fn open(files: &[(Kind, Vec<u8>)]) -> Option<Self> {
        let file = |kind| files.iter().find(|file| file.0 == kind).map(|file| &file.1[..]);
        let model = file(Kind::Model)?;
        #[cfg(any(test, feature = "toy"))]
        if let Some(words) = model.strip_prefix(b"toy\n") {
            let text = String::from_utf8_lossy(words).into_owned();
            let pairs = text.lines().filter_map(|line| line.split_once('='));
            return Some(Self(Inner::Toy(pairs.map(|(a, b)| (a.into(), b.into())).collect())));
        }
        let both = file(Kind::Vocab);
        let (source, target) = (file(Kind::Source).or(both)?, file(Kind::Target).or(both)?);
        let lex = file(Kind::Lex)?;
        let open = || {
            let engine = Real::from_bytes(model, source, target).ok()?;
            Some(engine.with_shortlist(Shortlist::from_bytes(lex)))
        };
        let real = catch_unwind(AssertUnwindSafe(open)).ok()??;
        Some(Self(Inner::Real(Box::new(real))))
    }

    /// How much work a line is, in pieces of words: a letter of nonsense has several times as many as one of the same size
    /// that says something. Costs nothing itself.
    pub fn cost(&self, line: &str) -> usize {
        match &self.0 {
            Inner::Real(real) => {
                catch_unwind(AssertUnwindSafe(|| real.src_ids(line).len())).unwrap_or(usize::MAX)
            }
            #[cfg(any(test, feature = "toy"))]
            Inner::Toy(_) => line.split_whitespace().count(),
        }
    }

    /// One line of words. After a `None` the engine is good for nothing.
    pub fn translate(&self, line: &str) -> Option<String> {
        match &self.0 {
            Inner::Real(real) => {
                catch_unwind(AssertUnwindSafe(|| real.translate_long(line))).ok().map(|s| whole(&s))
            }
            #[cfg(any(test, feature = "toy"))]
            Inner::Toy(words) => {
                Some(words.get(line).cloned().unwrap_or_else(|| format!("[{line}]")))
            }
        }
    }
}

/// A sign that the model has no word for goes through it byte by byte, `<0xF0><0x9F>…`: here it becomes a sign again.
fn whole(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((first, tail)) = rest.split_first() {
        let digits = rest.strip_prefix(b"<0x").and_then(|s| s.split_at_checked(3));
        let byte = digits.filter(|(hex, _)| hex.ends_with(b">")).and_then(|(hex, after)| {
            let hex = str::from_utf8(hex.split_last()?.1).ok()?;
            Some((u8::from_str_radix(hex, 16).ok()?, after))
        });
        let (now, after) = byte.unwrap_or((*first, tail));
        out.push(now);
        rest = after;
    }
    // Half of a sign is none.
    String::from_utf8_lossy(&out).replace('\u{fffd}', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_come_out_whole() {
        assert_eq!(whole("да <0xF0><0x9F><0x91><0x8D>!"), "да 👍!");
        assert_eq!(whole("<0xF0><0x9F> x <0x> <0xZZ> <"), " x <0x> <0xZZ> <");
        assert_eq!(whole("обычный"), "обычный");
    }

    #[test]
    fn a_wrong_file_is_refused_and_not_fatal() {
        let garbage = |size: usize| (0..size).map(|i| (i * 31 % 251) as u8).collect::<Vec<u8>>();
        for size in [0, 1, 7, 64, 5000] {
            let all = [Kind::Model, Kind::Lex, Kind::Vocab].map(|kind| (kind, garbage(size)));
            assert!(Engine::open(&all).is_none(), "{size}");
            assert!(Engine::open(&all[..2]).is_none());
        }
        let toy = (Kind::Model, b"toy\nahoj=hi\n".to_vec());
        let toy = Engine::open(&[toy]).unwrap();
        assert_eq!(toy.translate("ahoj").unwrap(), "hi");
        assert_eq!(toy.translate("nic").unwrap(), "[nic]");
    }

    /// `MSGR_MODELS` is a directory with `csen.model`, `csen.lex`, `csen.vocab` and the same of `enru`.
    #[ignore = "needs the models, 60 MB"]
    #[test]
    fn two_real_models_speak() {
        let dir = std::path::PathBuf::from(std::env::var_os("MSGR_MODELS").unwrap());
        let open = |name: &str| {
            let read =
                |kind, end: &str| (kind, std::fs::read(dir.join(format!("{name}.{end}"))).unwrap());
            let all =
                [read(Kind::Model, "model"), read(Kind::Lex, "lex"), read(Kind::Vocab, "vocab")];
            Engine::open(&all).unwrap()
        };
        let (first, second) = (open("csen"), open("enru"));
        let middle = first.translate("Ahoj, jak se máš? Přijdeš dnes večer?").unwrap();
        let end = second.translate(&middle).unwrap();
        println!("{middle}\n{end}");
        assert!(middle.contains("how are you") && middle.contains("tonight"));
        assert!(end.contains("как") && end.contains("вечер") || end.contains("сегодня"));
        // What a letter costs: `tongues::AUTO` of the core rests on it.
        let story = "Včera jsme byli celý den na chalupě a večer jsme seděli u ohně. Děti si hrály \
                     s novým psem, který pořád utíkal do lesa. Zítra se vrátíme domů, protože v \
                     pondělí musím zase do práce. ";
        for times in [1, 2, 5, 10, 20] {
            let (text, began) = (story.repeat(times), std::time::Instant::now());
            let middle = first.translate(&text).unwrap();
            second.translate(&middle).unwrap();
            let (ms, cost) = (began.elapsed().as_millis(), first.cost(&text));
            println!("{} bytes, {cost} pieces and {}: {ms} ms", text.len(), second.cost(&middle));
        }
        // What nobody would write: signs the model does not know, no blanks, no ends of sentences.
        let mut seed = 7_u32;
        let mut odd = |from: u32, many: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            char::from_u32(from + (seed >> 8) % many).unwrap_or(' ')
        };
        for (from, many) in [(0x20, 0x5f), (0x20, 0x2000), (0x4e00, 0x5000), (0x1_2000, 0x400)] {
            let mut text = String::new();
            while text.len() < 2040 {
                text.push(odd(from, many));
            }
            let began = std::time::Instant::now();
            let middle = first.translate(&text).unwrap();
            let end = second.translate(&middle).unwrap();
            let (ms, sizes) = (began.elapsed().as_millis(), (middle.len(), end.len()));
            let cost = (first.cost(&text), second.cost(&middle));
            println!("from {from:x}: {ms} ms, {sizes:?} bytes, {cost:?} pieces");
        }
    }
}
