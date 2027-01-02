//! What every program says at its first start.

use crate::{ENGLISH, NOW, tr};
use std::sync::PoisonError;

/// What a person agrees to. The texts lie in the program: to read them, no page on the net is asked for.
#[derive(Clone, Copy)]
pub enum Paper {
    Privacy,
    Terms,
}

/// Where complaints, reports of abuse and questions of security are taken. It stands in the papers too.
pub const COMPLAINTS: &str = "abuse-pwnger@pwn-all.com";

/// Languages with the policy and the terms in them.
const PAPERS: &[(&str, [&str; 2])] = &[
    (ENGLISH, [include_str!("../../../PRIVACY.md"), include_str!("../../../TERMS.md")]),
    ("ru", [include_str!("../../../PRIVACY.ru.md"), include_str!("../../../TERMS.ru.md")]),
];

impl Paper {
    pub fn title(self) -> &'static str {
        fn text() -> [&'static str; 2] {
            ["Privacy policy", "Terms of use"]
        }
        let [privacy, terms] = text();
        tr(self.of([privacy, terms]))
    }

    /// Markdown with headings and plain paragraphs only. English until somebody translates it.
    pub fn read(self) -> &'static str {
        let now = NOW.read().unwrap_or_else(PoisonError::into_inner).tag;
        let of = |tag| PAPERS.iter().find(|(known, _)| *known == tag).map(|(_, papers)| *papers);
        of(now).or_else(|| of(ENGLISH)).map_or("", |papers| self.of(papers))
    }

    fn of(self, [privacy, terms]: [&'static str; 2]) -> &'static str {
        match self {
            Self::Privacy => privacy,
            Self::Terms => terms,
        }
    }
}

pub fn slogan() -> &'static str {
    fn text() -> &'static str {
        "Talk without a middleman"
    }
    tr(text())
}

pub fn consent() -> &'static str {
    fn text() -> &'static str {
        "By going on you confirm that you are 16 or older and accept the terms and the privacy policy. There is no warranty, and you alone are responsible for what you do and for obeying the law."
    }
    tr(text())
}

/// What a person gets here and, marked `false`, what they will miss: a title and a sentence.
pub fn facts() -> [(bool, &'static str, &'static str); 9] {
    fn text() -> [(bool, &'static str, &'static str); 9] {
        [
            (true, "No ads", "There is no advertising in the app and no place for it."),
            (true, "No tracking", "No analytics, no counters, no reports of what you do."),
            (
                true,
                "No personal data collected",
                "No phone number, no e-mail, no account. Only your contacts see your profile.",
            ),
            (
                true,
                "No centre",
                "There is no main server: devices find each other through the Tor network.",
            ),
            (
                true,
                "Military-class encryption",
                "Algorithms of CNSA 2.0, the set for US state secrets. Nobody independent has audited the app yet.",
            ),
            (
                false,
                "Slower than usual",
                "The way through Tor is longer: messages, and files above all, can take noticeably more time.",
            ),
            (
                false,
                "Uses more battery",
                "There is no push server of somebody else: the device itself stays connected and waits for messages.",
            ),
            (
                false,
                "Uses more data",
                "Tor and encryption add their own, and a little goes out even in silence. You may notice it on a limited plan.",
            ),
            (
                false,
                "Few people here yet",
                "You will hardly find friends here: invite each of them with a link.",
            ),
        ]
    }
    text().map(|(good, title, about)| (good, tr(title), tr(about)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SHARED;

    /// Whoever adds a language is told here where the policy and the terms go.
    #[test]
    fn papers_are_plain_and_in_languages_we_have() {
        for (tag, _) in PAPERS {
            let known = SHARED.iter().any(|(known, _)| known == tag);
            assert!(known || *tag == ENGLISH, "no language for the papers in {tag}");
        }
        // Only what the programs know how to show.
        for text in PAPERS.iter().flat_map(|(_, papers)| papers) {
            assert!(!text.contains("](") && !text.contains("**"));
            assert!(text.contains(COMPLAINTS));
        }
    }
}
