//! What language a letter is in. Letters are short, and nobody can tell from «ok, díky» alone: so the question is only which of
//! a few languages fits best, and in doubt it is the one the person has named for this chat.

use whatlang::{Detector, Lang, Script, detect_script};

use crate::MIDDLE;

/// Below this the detector knows no better than the person. Measured on 104 short phrases in 13 languages, with every pair
/// of them: 1.5 % of the letters stay as they are, and what is taken for another language hardly changes.
const SURE: f64 = 0.2;

/// The language to translate from: `usual`, English or one of `others`. `None`: it is already `own`, or nothing here fits.
pub fn guess<'a>(
    text: &str,
    own: &str,
    usual: Option<&'a str>,
    others: &[&'a str],
) -> Option<&'a str> {
    let script = detect_script(text)?;
    let usual = usual.filter(|code| writes(code, script) && *code != own);
    let mut among: Vec<&str> =
        [own, MIDDLE].into_iter().filter(|code| writes(code, script)).collect();
    among.extend(usual.iter().chain(others).filter(|code| writes(code, script)));
    let known: Vec<Lang> = among.iter().filter_map(|code| known(code)).collect();
    let info = Detector::with_allowlist(known.clone()).detect(text).filter(|_| !known.is_empty());
    let sure = info.filter(|info| info.confidence() >= SURE || among.len() == 1);
    let found =
        sure.and_then(|info| among.iter().find(|code| self::known(code) == Some(info.lang())));
    // Some languages the detector has never heard of, and then it takes their letters for those of a neighbour.
    let strange = usual.filter(|code| self::known(code).is_none());
    let free = || whatlang::detect(text).filter(|info| info.is_reliable()).map(|info| info.lang());
    let found = match (strange, found) {
        (Some(code), Some(other)) if free() != self::known(other) => Some(code),
        (_, Some(code)) => Some(*code),
        (_, None) => usual.or_else(|| others.iter().copied().find(|code| writes(code, script))),
    }?;
    if found == own {
        return None;
    }
    if found == MIDDLE {
        return Some(MIDDLE);
    }
    usual.iter().chain(others).copied().find(|code| *code == found)
}

/// Whether people write this language so.
fn writes(code: &str, script: Script) -> bool {
    use Script::{
        Arabic, Bengali, Cyrillic, Devanagari, Greek, Gujarati, Hangul, Hebrew, Hiragana, Kannada,
        Katakana, Latin, Malayalam, Mandarin, Tamil, Telugu, Thai,
    };
    let all: &[Script] = match code {
        "be" | "bg" | "ru" | "uk" => &[Cyrillic],
        "sr" => &[Cyrillic, Latin],
        "ar" | "fa" | "ug" | "ur" => &[Arabic],
        "hi" | "mr" => &[Devanagari],
        "bn" => &[Bengali],
        "el" => &[Greek],
        "gu" => &[Gujarati],
        "he" => &[Hebrew],
        "ja" => &[Hiragana, Katakana, Mandarin],
        "kn" => &[Kannada],
        "ko" => &[Hangul],
        "ml" => &[Malayalam],
        "ta" => &[Tamil],
        "te" => &[Telugu],
        "th" => &[Thai],
        "zh-Hans" | "zh-Hant" => &[Mandarin],
        _ => &[Latin],
    };
    all.contains(&script)
}

fn known(code: &str) -> Option<Lang> {
    Some(match code {
        "af" => Lang::Afr,
        "ar" => Lang::Ara,
        "az" => Lang::Aze,
        "be" => Lang::Bel,
        "bg" => Lang::Bul,
        "bn" => Lang::Ben,
        "ca" => Lang::Cat,
        "cs" => Lang::Ces,
        "da" => Lang::Dan,
        "de" => Lang::Deu,
        "el" => Lang::Ell,
        "en" => Lang::Eng,
        "es" => Lang::Spa,
        "et" => Lang::Est,
        "fa" => Lang::Pes,
        "fi" => Lang::Fin,
        "fr" => Lang::Fra,
        "gu" => Lang::Guj,
        "he" => Lang::Heb,
        "hi" => Lang::Hin,
        "hr" => Lang::Hrv,
        "hu" => Lang::Hun,
        "id" => Lang::Ind,
        "it" => Lang::Ita,
        "ja" => Lang::Jpn,
        "kn" => Lang::Kan,
        "ko" => Lang::Kor,
        "lt" => Lang::Lit,
        "lv" => Lang::Lav,
        "ml" => Lang::Mal,
        "mr" => Lang::Mar,
        "nb" => Lang::Nob,
        "nl" => Lang::Nld,
        "pl" => Lang::Pol,
        "pt" => Lang::Por,
        "ro" => Lang::Ron,
        "ru" => Lang::Rus,
        "sk" => Lang::Slk,
        "sl" => Lang::Slv,
        "sr" => Lang::Srp,
        "sv" => Lang::Swe,
        "ta" => Lang::Tam,
        "te" => Lang::Tel,
        "th" => Lang::Tha,
        "tl" => Lang::Tgl,
        "tr" => Lang::Tur,
        "uk" => Lang::Ukr,
        "ur" => Lang::Urd,
        "vi" => Lang::Vie,
        "zh-Hans" | "zh-Hant" => Lang::Cmn,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalogue;

    #[test]
    fn the_language_of_a_letter_is_found_among_a_few() {
        let chat = |text: &str| guess(text, "ru", Some("cs"), &["de"]);
        for text in
            ["Ahoj, jak se máš?", "Kde jsi?", "jo jasně", "Zítra mám volno, pojedeme do hor?"]
        {
            assert_eq!(chat(text), Some("cs"), "{text}");
        }
        assert_eq!(chat("I will be there in five minutes, wait for me please"), Some("en"));
        assert_eq!(chat("Ich komme morgen nicht, weil ich arbeiten muss"), Some("de"));
        // Our own, or nothing that could be read: these stay as they are.
        for text in ["Привет, как дела?", "", "12:30", "👍", "שלום", "🙂 …"]
        {
            assert_eq!(chat(text), None, "{text}");
        }
        // The same letters as ours: without doubt ours, and in doubt theirs.
        assert_eq!(guess("Завтра я свободен, поедем в горы?", "ru", Some("uk"), &[]), None);
        assert_eq!(guess("Добре, дякую", "ru", Some("uk"), &[]), Some("uk"));
        // Asked about one letter of a chat for which nothing was named.
        assert_eq!(guess("Ahoj, jak se máš?", "ru", None, &["de", "cs"]), Some("cs"));
        assert_eq!(guess("こんにちは、元気ですか", "en", None, &["zh-Hans", "ja"]), Some("ja"));
        assert_eq!(guess("你今天晚上来吗？", "en", None, &["zh-Hans", "ja"]), Some("zh-Hans"));
        assert_eq!(guess("How are you? I will be there soon", "en", Some("cs"), &[]), None);
        // The detector knows no Galician and no Icelandic, and the person does.
        assert_eq!(guess("Onde estás? Chego en cinco minutos", "en", Some("gl"), &[]), Some("gl"));
        assert_eq!(
            guess("Hvar ertu? Ég kem eftir fimm mínútur", "de", Some("is"), &[]),
            Some("is")
        );
        assert_eq!(
            guess("I will be there in five minutes, wait for me please", "ru", Some("is"), &[]),
            Some("en")
        );
    }

    #[test]
    fn every_language_of_the_list_has_an_alphabet() {
        let latin = |name: &str| detect_script(name) == Some(Script::Latin);
        for language in Catalogue::default().languages {
            let script = detect_script(&language.name).unwrap();
            assert!(writes(&language.code, script), "{} {script:?}", language.code);
            assert_eq!(
                writes(&language.code, Script::Latin),
                latin(&language.name) || language.code == "sr"
            );
        }
    }
}
