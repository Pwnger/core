//! What language a letter is in. Letters are short, and nobody can tell from «ok, díky» alone, so the languages that the person
//! has and the one the chat is mostly in weigh more than all others.

use std::panic::{AssertUnwindSafe, catch_unwind};

use fasttext::FastText;

/// Measured on 323 phrases of a few words in 51 languages: without any weight 244 are told rightly, 262 when the language is
/// among the four that are here, 297 when its chat is mostly in it, and 233 when the person has never met it.
const HERE: f32 = 3.0;
const USUAL: f32 = 10.0;
/// When all the languages of the list together are no likelier than this, it is a language that we do not have.
const OURS: f32 = 0.2;

/// Signs that are written only in the one way or only in the other, among the most frequent of both.
const SIMPLE: &str = "们这说对时会没来个为国学么过还见问话吗谢发电请进给让从开关后里爱听书买卖东车门间题样难号岁妈欢乐师习写边远钱饭现觉认识";
const FULL: &str = "們這說對時會沒來個為國學麼過還見問話嗎謝發電請進給讓從開關後裡愛聽書買賣東車門間題樣難號歲媽歡樂師習寫邊遠錢飯現覺認識";

/// The detector of the general package: a model of fastText that knows 176 languages and takes about a megabyte.
pub struct Detector {
    model: Model,
    /// The languages of the list.
    codes: Vec<String>,
}

enum Model {
    Real(Box<FastText>),
    /// Words and the languages they belong to.
    #[cfg(any(test, feature = "toy"))]
    Toy(Vec<(String, String)>),
}

impl Detector {
    /// `None`: this file is no detector.
    pub fn open(file: &[u8], codes: Vec<String>) -> Option<Self> {
        #[cfg(any(test, feature = "toy"))]
        if let Some(words) = file.strip_prefix(b"toy\n") {
            let text = String::from_utf8_lossy(words).into_owned();
            let lines = text.lines().filter_map(|line| line.split_once('='));
            let pairs = lines.flat_map(|(words, code)| split(words).map(move |w| (w, code.into())));
            return Some(Self { model: Model::Toy(pairs.collect()), codes });
        }
        let open = || FastText::load(&mut &*file).ok();
        let model = catch_unwind(AssertUnwindSafe(open)).ok()??;
        Some(Self { model: Model::Real(Box::new(model)), codes })
    }

    /// `here` are the languages at hand, and `usual` is the one the chat is mostly in. `None`: nobody can tell, or it is a
    /// language that we do not have.
    pub fn guess(&self, text: &str, here: &[&str], usual: Option<&str>) -> Option<String> {
        let mut all = self.likely(text);
        all.retain(|(code, _)| self.codes.contains(code));
        if all.iter().map(|(_, part)| part).sum::<f32>() < OURS {
            return None;
        }
        for (code, part) in &mut all {
            *part *= if here.contains(&&**code) { HERE } else { 1.0 };
            *part *= if usual == Some(code) { USUAL } else { 1.0 };
        }
        all.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(code, _)| code)
    }

    /// The language most of these texts are in.
    pub fn common(&self, texts: &[String], here: &[&str]) -> Option<String> {
        let mut all: Vec<(String, usize)> = Vec::new();
        for code in texts.iter().filter_map(|text| self.guess(text, here, None)) {
            match all.iter_mut().find(|(known, _)| *known == code) {
                Some((_, times)) => *times += 1,
                None => all.push((code, 1)),
            }
        }
        // Of two that are as frequent it is the one that all of them together look like.
        let most = all.iter().map(|(_, times)| *times).max()?;
        all.retain(|(_, times)| *times == most);
        let whole = self.guess(&texts.join(" "), here, None);
        let at = all.iter().position(|(code, _)| Some(code) == whole.as_ref()).unwrap_or_default();
        Some(all.swap_remove(at).0)
    }

    fn likely(&self, text: &str) -> Vec<(String, f32)> {
        if !text.chars().any(char::is_alphabetic) {
            return Vec::new();
        }
        match &self.model {
            Model::Real(model) => {
                // The end of a line is the end of a text here.
                let text = text.to_lowercase().replace(char::is_whitespace, " ");
                let told = catch_unwind(AssertUnwindSafe(|| model.predict(&text, 176, 0.0)));
                let code = |label: &str| match label.trim_start_matches("__label__") {
                    "no" => "nb".into(),
                    "zh" => chinese(&text).into(),
                    other => other.to_owned(),
                };
                told.unwrap_or_default().iter().map(|p| (code(&p.label), p.prob)).collect()
            }
            #[cfg(any(test, feature = "toy"))]
            Model::Toy(words) => {
                let said: Vec<String> = split(text).collect();
                let part = |code: &String| {
                    let known = |word: &&String| words.iter().any(|(w, c)| w == *word && c == code);
                    said.iter().filter(known).count() as f32 / said.len().max(1) as f32
                };
                self.codes.iter().map(|code| (code.clone(), part(code))).collect()
            }
        }
    }
}

fn chinese(text: &str) -> &'static str {
    let count = |signs: &str| text.chars().filter(|c| signs.contains(*c)).count();
    if count(FULL) > count(SIMPLE) { "zh-Hant" } else { "zh-Hans" }
}

#[cfg(any(test, feature = "toy"))]
fn split(text: &str) -> impl Iterator<Item = String> + use<> {
    let text = text.to_lowercase();
    let words = text.split(|c: char| !c.is_alphabetic()).filter(|word| !word.is_empty());
    words.map(str::to_owned).collect::<Vec<_>>().into_iter()
}

#[cfg(test)]
mod tests {
    use fasttext::args::{Args, ModelName};

    use super::*;

    fn codes() -> Vec<String> {
        ["cs", "de", "en", "nb", "ru", "zh-Hans", "zh-Hant"].map(String::from).into()
    }

    /// A detector taught here and now: the one of the general package is not in the repository.
    fn taught() -> Vec<u8> {
        let lines = [
            "__label__cs ahoj jak se máš přijdeš dnes večer nemůžu mám práci",
            "__label__no hei hvordan går det kommer du i kveld jeg må jobbe",
            "__label__ru привет как дела придёшь сегодня вечером не могу у меня работа",
            "__label__zh 你 好 吗 今 晚 来 嗎 來 我 要 工 作",
            "__label__ka გამარჯობა როგორ ხარ დღეს საღამოს მოდიხარ",
        ];
        let file = std::env::temp_dir().join(format!("msgr-guess-{}", std::process::id()));
        std::fs::write(&file, lines.join("\n").repeat(40).replace("__label__cs", "\n__label__cs"))
            .unwrap();
        let args = Args {
            input: file.clone(),
            model: ModelName::Supervised,
            dim: 8,
            epoch: 60,
            thread: 1,
            bucket: 2000,
            minn: 2,
            maxn: 4,
            min_count: 1,
            lr: 0.5,
            verbose: 0,
            ..Args::default()
        };
        let model = FastText::train(args).unwrap();
        std::fs::remove_file(file).unwrap();
        let mut out = Vec::new();
        model.save(&mut out).unwrap();
        out
    }

    #[test]
    fn a_real_model_tells_languages_apart() {
        let all = Detector::open(&taught(), codes()).unwrap();
        for (text, code) in [
            ("Jak se máš?\nPřijdeš dnes?", "cs"),
            ("Kommer du i kveld?", "nb"),
            ("Привет, как дела", "ru"),
            ("今 晚 来 吗", "zh-Hans"),
            ("今 晚 來 嗎", "zh-Hant"),
        ] {
            assert_eq!(all.guess(text, &[], None).as_deref(), Some(code), "{text}");
        }
        // A language that is not on our list, and no language at all.
        for text in ["გამარჯობა როგორ ხარ", "", "12:30", "👍"] {
            assert_eq!(all.guess(text, &["ru"], Some("cs")), None, "{text}");
        }
        let garbage = |size: usize| (0..size).map(|i| (i * 31 % 251) as u8).collect::<Vec<u8>>();
        for size in [0, 7, 500, 50_000] {
            assert!(Detector::open(&garbage(size), codes()).is_none());
        }
    }

    #[test]
    fn what_is_at_hand_weighs_more() {
        let toy = "toy\nahoj ano dnes=cs\nhallo ja heute dnes=de\nyes ahoj=en\nда=ru\n";
        let all = Detector::open(toy.as_bytes(), codes()).unwrap();
        let guess = |text: &str, here: &[&str], usual| all.guess(text, here, usual);
        assert_eq!(guess("Dnes!", &["cs", "ru"], None).as_deref(), Some("cs"));
        assert_eq!(guess("Dnes!", &["cs", "ru"], Some("de")).as_deref(), Some("de"));
        assert_eq!(guess("yes, yes, ahoj", &["cs"], None).as_deref(), Some("en"));
        assert_eq!(guess("nothing known", &["cs"], Some("cs")), None);

        let texts = |all: &[&str]| all.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
        let common = |some: &[&str]| all.common(&texts(some), &[]);
        assert_eq!(common(&["да", "ahoj ano", "👍", "ano", "yes"]).as_deref(), Some("cs"));
        assert_eq!(common(&["да", "ja ja heute"]).as_deref(), Some("de"));
        assert_eq!((common(&["👍", ""]), common(&[])), (None, None));
    }
}
