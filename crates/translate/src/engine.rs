//! The engine of Firefox in Rust. Its parsers stop with a panic at a file they do not know, so a file is given to it only after
//! its hash has been compared, and whatever happens inside ends here.

use std::panic::{AssertUnwindSafe, catch_unwind};

use fxtranslate::engine::Engine as Real;
use fxtranslate::segment::{BasicSegmenter, Segmenter, Span, reassemble};
use fxtranslate::shortlist::Shortlist;

use crate::Kind;

/// A sentence that does not end for so long is cut: between two pieces one can stop.
const PIECE: usize = 400;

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

    /// One line of words, as long as `still` somebody waits for it. After an error the engine is good for nothing.
    pub fn translate(
        &self,
        line: &str,
        still: &dyn Fn() -> bool,
    ) -> Result<Option<String>, Broken> {
        match &self.0 {
            Inner::Real(real) => {
                let (spans, mut out) = (pieces(line), Vec::new());
                for span in &spans {
                    if !still() {
                        return Ok(None);
                    }
                    let some = AssertUnwindSafe(|| real.translate_long(span.of(line)));
                    out.push(whole(&catch_unwind(some).map_err(|_| Broken)?));
                }
                Ok(Some(reassemble(line, &spans, &out)))
            }
            #[cfg(any(test, feature = "toy"))]
            Inner::Toy(words) => {
                let some = || words.get(line).cloned().unwrap_or_else(|| format!("[{line}]"));
                Ok(still().then(some))
            }
        }
    }
}

/// The engine stopped with a panic.
#[derive(PartialEq, Eq, Debug)]
pub struct Broken;

/// Sentences, and of a very long one its parts.
fn pieces(line: &str) -> Vec<Span> {
    let mut all = Vec::new();
    for Span { mut start, end } in BasicSegmenter.sentences(line) {
        while end - start > PIECE {
            let most = line.floor_char_boundary(start + PIECE);
            let some = line.get(start..most).unwrap_or_default();
            let blank = some.rfind(char::is_whitespace).filter(|at| *at > 0);
            let cut = blank.map_or(most, |at| start + at);
            all.push(Span { start, end: cut });
            let rest = line.get(cut..end).unwrap_or_default();
            start = end - rest.trim_start().len();
        }
        all.push(Span { start, end });
    }
    all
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
        assert_eq!(toy.translate("ahoj", &|| true).unwrap().unwrap(), "hi");
        assert_eq!(toy.translate("nic", &|| true).unwrap().unwrap(), "[nic]");
        assert_eq!(toy.translate("nic", &|| false), Ok(None));
    }

    #[test]
    fn a_line_goes_sentence_by_sentence() {
        let cut = |line: &str| -> Vec<String> {
            let all = pieces(line);
            let same: Vec<String> = all.iter().map(|span| span.of(line).to_owned()).collect();
            assert_eq!(reassemble(line, &all, &same), line);
            same
        };
        assert_eq!(cut("  Kde jsi? Doma. "), ["Kde jsi?", "Doma."]);
        assert!(cut("").is_empty() && cut(" ").is_empty());
        for (line, many) in
            [("slovo ".repeat(200), 4), ("я".repeat(1000), 5), ("a".repeat(PIECE), 1)]
        {
            let all = cut(&line);
            assert_eq!(all.len(), many);
            assert!(all.iter().all(|piece| (1..=PIECE).contains(&piece.len())));
        }
    }

    /// `MSGR_MODELS` is a directory with `nnen.model`, `nnen.lex` and `nnen.vocab`: `tools/coverage.py` brings them.
    #[ignore = "needs a model, 15 MB"]
    #[test]
    fn one_real_model_speaks() {
        let engine = real("nnen");
        let text = "Boka ligg på bordet. Har du tid?";
        let made = engine.translate(text, &|| true).unwrap().unwrap();
        assert_eq!(made, "The book is on the table. Do you have a minute?");
        assert!((5..40).contains(&engine.cost(text)));
        assert_eq!(engine.translate(text, &|| false), Ok(None));
    }

    fn real(name: &str) -> Engine {
        let dir = std::path::PathBuf::from(std::env::var_os("MSGR_MODELS").unwrap());
        let read =
            |kind, end: &str| (kind, std::fs::read(dir.join(format!("{name}.{end}"))).unwrap());
        let all = [read(Kind::Model, "model"), read(Kind::Lex, "lex"), read(Kind::Vocab, "vocab")];
        Engine::open(&all).unwrap()
    }

    /// The same directory with the files of `csen` and `enru`.
    #[ignore = "needs the models, 60 MB"]
    #[test]
    fn two_real_models_speak() {
        let (first, second) = (real("csen"), real("enru"));
        let turn = |engine: &Engine, text: &str| engine.translate(text, &|| true).unwrap().unwrap();
        let middle = turn(&first, "Ahoj, jak se máš? Přijdeš dnes večer?");
        let end = turn(&second, &middle);
        println!("{middle}\n{end}");
        assert!(middle.contains("how are you") && middle.contains("tonight"));
        assert!(end.contains("как") && end.contains("вечер") || end.contains("сегодня"));
        // What a letter costs: `tongues::AUTO` of the core rests on it.
        let story = "Včera jsme byli celý den na chalupě a večer jsme seděli u ohně. Děti si hrály \
                     s novým psem, který pořád utíkal do lesa. Zítra se vrátíme domů, protože v \
                     pondělí musím zase do práce. ";
        for times in [1, 2, 5, 10, 20] {
            let (text, began) = (story.repeat(times), std::time::Instant::now());
            let middle = turn(&first, &text);
            turn(&second, &middle);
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
            let middle = turn(&first, &text);
            let end = turn(&second, &middle);
            let (ms, sizes) = (began.elapsed().as_millis(), (middle.len(), end.len()));
            let cost = (first.cost(&text), second.cost(&middle));
            println!("from {from:x}: {ms} ms, {sizes:?} bytes, {cost:?} pieces");
        }
    }
}
