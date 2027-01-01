//! Languages that letters are translated from, in the language of the interface: phones have such a list, computers do not.

use crate::tr;

const CODES: [&str; 60] = [
    "af", "ar", "az", "be", "bg", "bn", "bs", "ca", "cs", "da", "de", "el", "en", "es", "et", "eu",
    "fa", "fi", "fr", "gl", "gu", "he", "hi", "hr", "hu", "id", "is", "it", "ja", "kn", "ko", "lt",
    "lv", "ml", "mr", "ms", "mt", "nb", "nl", "nn", "pl", "pt", "ro", "ru", "sk", "sl", "sq", "sr",
    "sv", "ta", "te", "th", "tl", "tr", "ug", "uk", "ur", "vi", "zh-Hans", "zh-Hant",
];

/// Empty for a code that is new to us.
pub fn tongue(code: &str) -> &'static str {
    // In the order of the codes.
    fn text() -> [&'static str; 60] {
        [
            "Afrikaans",
            "Arabic",
            "Azerbaijani",
            "Belarusian",
            "Bulgarian",
            "Bangla",
            "Bosnian",
            "Catalan",
            "Czech",
            "Danish",
            "German",
            "Greek",
            "English",
            "Spanish",
            "Estonian",
            "Basque",
            "Persian",
            "Finnish",
            "French",
            "Galician",
            "Gujarati",
            "Hebrew",
            "Hindi",
            "Croatian",
            "Hungarian",
            "Indonesian",
            "Icelandic",
            "Italian",
            "Japanese",
            "Kannada",
            "Korean",
            "Lithuanian",
            "Latvian",
            "Malayalam",
            "Marathi",
            "Malay",
            "Maltese",
            "Norwegian Bokmål",
            "Dutch",
            "Norwegian Nynorsk",
            "Polish",
            "Portuguese",
            "Romanian",
            "Russian",
            "Slovak",
            "Slovenian",
            "Albanian",
            "Serbian",
            "Swedish",
            "Tamil",
            "Telugu",
            "Thai",
            "Filipino",
            "Turkish",
            "Uyghur",
            "Ukrainian",
            "Urdu",
            "Vietnamese",
            "Simplified Chinese",
            "Traditional Chinese",
        ]
    }
    CODES.iter().zip(text()).find(|(known, _)| **known == code).map_or("", |(_, name)| tr(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_of_the_list_has_a_name() {
        let all = include_str!("../../translate/languages.txt").lines().skip(1);
        let codes: Vec<&str> = all
            .map_while(|l| l.split_once(' '))
            .filter(|(_, rest)| !rest.contains('/'))
            .map(|l| l.0)
            .collect();
        assert!(
            codes.len() >= 60 && codes.iter().all(|code| !tongue(code).is_empty()),
            "{codes:?}"
        );
        assert!(tongue("xx").is_empty());
    }
}
