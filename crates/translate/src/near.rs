//! Which language of the list a person speaks, and if there is none, which ones people of their language mostly understand.

use crate::{Language, MIDDLE};

/// The language of the list that a system calls `pt_BR.UTF-8`, `zh-Hant-TW` or `no`.
pub fn ours<'a>(all: &'a [Language], tag: &str) -> Option<&'a str> {
    let tag = tag.split(['.', '@']).next()?.replace('_', "-").to_lowercase();
    let first = tag.split('-').next()?;
    let has = |part: &&str| tag.split('-').any(|p| p == *part);
    let full = ["hant", "tw", "hk", "mo"].iter().any(has) && !has(&"hans");
    let code = match first {
        "zh" | "cmn" if !full => "zh-Hans",
        "yue" if has(&"hans") => "zh-Hans",
        "zh" | "cmn" | "yue" => "zh-Hant",
        "no" => "nb",
        "iw" => "he",
        "in" => "id",
        "fil" => "tl",
        other => other,
    };
    all.iter().map(|language| &*language.code).find(|known| *known == code)
}

/// For languages that nobody translates yet: those that many of their speakers have learned or can read, the closest first.
/// English stands at the end for everybody.
pub fn near(tag: &str) -> Vec<&'static str> {
    let first = tag.split(['-', '_', '.', '@']).next().unwrap_or_default().to_lowercase();
    let mut all: Vec<&str> = match &*first {
        "kk" | "ky" | "uz" | "tk" => &["ru", "tr"][..],
        "tg" => &["ru", "fa"],
        "hy" | "ka" | "tt" | "ba" | "cv" | "ce" | "os" | "mn" | "sah" | "kv" | "udm" => &["ru"],
        "mk" => &["bg", "sr"],
        "sh" | "cnr" => &["sr", "hr"],
        "rue" => &["uk", "sk"],
        "hsb" | "dsb" | "gsw" | "nds" | "bar" => &["de"],
        "lb" => &["de", "fr"],
        "fy" | "li" => &["nl"],
        "yi" => &["he", "de"],
        "rm" => &["de", "it"],
        "fur" | "sc" | "scn" | "vec" | "lmo" | "nap" | "pms" => &["it"],
        "oc" => &["ca", "fr"],
        "co" => &["it", "fr"],
        "mt" => &["it"],
        "br" | "wa" | "ht" | "wo" | "ln" | "mg" | "ff" | "bm" | "rn" => &["fr"],
        "ast" | "an" | "qu" | "ay" | "gn" | "nah" => &["es"],
        "fo" | "nn" => &["nb", "da"],
        "se" => &["nb", "sv", "fi"],
        "jv" | "su" | "min" | "ace" | "ban" => &["id"],
        "ceb" | "ilo" | "war" | "hil" | "pam" | "bcl" => &["tl"],
        "pa" | "sd" => &["ur", "hi"],
        "ne" | "bho" | "mai" | "sa" | "doi" | "or" | "ks" => &["hi"],
        "kok" => &["mr", "hi"],
        "as" => &["bn", "hi"],
        "si" => &["ta"],
        "ps" => &["ur", "fa"],
        "ku" | "kmr" => &["tr", "ar"],
        "ckb" => &["ar", "fa"],
        "am" | "ti" | "so" | "ber" | "kab" => &["ar"],
        "lo" => &["th"],
        "km" => &["th", "vi"],
        "bo" | "wuu" | "hak" | "nan" => &["zh-Hans"],
        _ => &[],
    }
    .to_vec();
    all.push(MIDDLE);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalogue;

    #[test]
    fn the_name_of_a_system_is_understood() {
        let all = Catalogue::default().languages;
        for (tag, code) in [
            ("ru_RU.UTF-8", "ru"),
            ("pt-BR", "pt"),
            ("zh-Hant-TW", "zh-Hant"),
            ("zh_HK", "zh-Hant"),
            ("zh-CN", "zh-Hans"),
            ("zh-Hans-HK", "zh-Hans"),
            ("yue", "zh-Hant"),
            ("yue-Hans-CN", "zh-Hans"),
            ("no", "nb"),
            ("iw-IL", "he"),
            ("fil", "tl"),
            ("EN", "en"),
        ] {
            assert_eq!(ours(&all, tag), Some(code), "{tag}");
        }
        for tag in ["", "C", "kk-KZ", "POSIX"] {
            assert_eq!(ours(&all, tag), None, "{tag}");
        }
    }

    /// What we offer can be chosen, and what can be had is not offered a neighbour.
    #[test]
    fn there_is_always_something_near() {
        let all = Catalogue::default();
        let source = include_str!("near.rs").split("match &*first").nth(1).unwrap();
        let source = source.split(".to_vec()").next().unwrap();
        let named = source.lines().filter_map(|line| line.split_once("=>"));
        let mut many = 0;
        for tag in named.flat_map(|(tags, _)| tags.split('"').skip(1).step_by(2)) {
            // Some can be read, but nothing is turned into them.
            let into = ours(&all.languages, tag).and_then(|code| all.size(MIDDLE, code));
            assert_eq!(into, None, "{tag}");
            let near = near(tag);
            assert!(near.len() > 1 && near.ends_with(&[MIDDLE]), "{tag}");
            assert!(near.iter().all(|code| all.size(MIDDLE, code).is_some()), "{tag} {near:?}");
            many += 1;
        }
        assert!(many > 70);
        assert_eq!((near("kk_KZ.UTF-8"), near("xx")), (vec!["ru", "tr", "en"], vec!["en"]));
    }
}
