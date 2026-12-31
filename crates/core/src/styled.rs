//! A text with emphasis: bold, italic, underlined, struck through, hidden until it is touched, and nothing else. It is one
//! string with the marks that IRC has long used for this: every mark switches its style on or off. Links are not marked: they
//! are found in what is read.

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::content::unseen;
use crate::{channels, invite};

/// Which styles a piece of a text has, as bits.
pub type Style = u8;
pub const BOLD: Style = 1;
pub const ITALIC: Style = 2;
pub const UNDERLINE: Style = 4;
pub const STRIKE: Style = 8;
pub const HIDDEN: Style = 16;

const MARKS: [(char, Style); 5] = [
    ('\u{2}', BOLD),
    ('\u{1d}', ITALIC),
    ('\u{1f}', UNDERLINE),
    ('\u{1e}', STRIKE),
    ('\u{16}', HIDDEN),
];
/// Stands for every sign of a hidden part.
const VEIL: char = '▒';
/// More signs or lines than this push everything else off the screen, and only the beginning is shown.
const LONG: (usize, usize) = (1200, 24);
const HEAD: (usize, usize) = (800, 14);
/// Every change of style costs the screen time. A text with more of them stays, and loses its styles, but hidden words hide it whole.
const MAX_TURNS: usize = 500;
const MAX_LINKS: usize = 100;
const MAX_LINK: usize = 8192;
/// An invitation and a channel. A link to a mailbox is not here: opened by a tap, it would change our settings.
const OWN: [&str; 2] = [invite::PREFIX, channels::PREFIX];

/// Only one spelling of the same text is possible inside. There is no `Display` on purpose: a mark must not reach a screen
/// or a search because somebody forgot about it.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Styled(String);

/// From one byte of `Styled::plain` to another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

impl Styled {
    /// With the marks, as it lies in a letter. All that is not a text is thrown out.
    pub fn read(raw: &str) -> Self {
        letters(raw).collect()
    }

    /// Where runs overlap, their styles add up.
    pub fn new(plain: &str, runs: &[Run]) -> Self {
        let style = |at: usize| {
            let here = runs.iter().filter(|r| (r.start..r.end).contains(&at));
            here.fold(0, |all, r| all | r.style)
        };
        plain.char_indices().map(|(at, c)| (c, style(at))).collect()
    }

    /// As it lies in a letter.
    pub(crate) fn raw(&self) -> &str {
        &self.0
    }

    /// All the words, the hidden ones too: only for a place where the person has uncovered them.
    pub fn plain(&self) -> String {
        letters(&self.0).map(|(c, _)| c).collect()
    }

    /// The words for a quote, a list of chats, a notification: what is hidden stays hidden there. As many signs as `plain`.
    pub fn veiled(&self) -> String {
        let veil = |(c, style): (char, Style)| {
            if style & HIDDEN != 0 && !c.is_whitespace() { VEIL } else { c }
        };
        letters(&self.0).map(veil).collect()
    }

    /// `**Typed so**`, words are hidden, and the asterisks go. Those of a formula or of a program stay: outside of the pair
    /// stands no letter, inside of it no blank.
    #[must_use]
    pub fn hide_marked(&self) -> Self {
        let all: Vec<_> = self.letters().collect();
        let sign = |at: usize| all.get(at).map(|(c, _)| *c);
        let pair = |at: usize| sign(at) == Some('*') && sign(at + 1) == Some('*');
        let outside = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '*');
        let inside = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace() && c != '*');
        let before = |at: usize| at.checked_sub(1).and_then(sign);
        let opens = |at: usize| pair(at) && outside(before(at)) && inside(sign(at + 2));
        let closes = |at: usize| pair(at) && inside(before(at)) && outside(sign(at + 2));
        let (mut out, mut at) = (Vec::with_capacity(all.len()), 0);
        // The last place where a pair closes: without it a text of asterisks alone would be read to its end each time.
        let last = (0..all.len()).rev().find(|at| closes(*at)).unwrap_or_default();
        while let Some(letter) = all.get(at) {
            let end = if opens(at) { (at + 3..=last).find(|end| closes(*end)) } else { None };
            if let Some(words) = end.and_then(|end| all.get(at + 2..end)) {
                out.extend(words.iter().map(|(c, style)| (*c, style | HIDDEN)));
                at += words.len() + 4;
                continue;
            }
            out.push(*letter);
            at += 1;
        }
        out.into_iter().collect()
    }

    /// Every sign with its style.
    pub fn letters(&self) -> impl Iterator<Item = (char, Style)> {
        letters(&self.0)
    }

    /// The parts that have a style, in their order.
    pub fn runs(&self) -> Vec<Run> {
        runs(self.letters())
    }

    /// Without spaces and empty lines at its ends.
    #[must_use]
    pub fn trim(&self) -> Self {
        self.letters().skip_while(|(c, _)| c.is_whitespace()).collect::<Self>().trim_end()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The beginning of a long text, for a chat: the rest is shown when the person asks. `None`: it is not long.
    pub fn head(&self) -> Option<Self> {
        let all: Vec<_> = self.letters().collect();
        let within = |(signs, lines): (usize, usize)| {
            let mut ends = all.iter().enumerate().filter(|(_, (c, _))| *c == '\n');
            ends.nth(lines - 1).map_or(all.len(), |(at, _)| at).min(signs)
        };
        if within(LONG) == all.len() {
            return None;
        }
        let most = within(HEAD);
        // Not in the middle of a word, unless it is a very long one.
        let some = all.get(..=most)?;
        let space = some.iter().rposition(|(c, _)| c.is_whitespace());
        let end = space.filter(|at| at + 100 > most).unwrap_or(most);
        Some(some.iter().take(end).copied().collect::<Self>().trim_end())
    }

    fn trim_end(self) -> Self {
        let mut all: Vec<_> = self.letters().collect();
        while all.pop_if(|(c, _)| c.is_whitespace()).is_some() {}
        all.into_iter().collect()
    }
}

impl FromIterator<(char, Style)> for Styled {
    fn from_iter<T: IntoIterator<Item = (char, Style)>>(text: T) -> Self {
        let (mut out, mut now, mut turns) = (String::new(), 0, 0);
        let kept = |c: char| !c.is_control() || matches!(c, '\n' | '\t');
        for (c, style) in text.into_iter().filter(|(c, _)| kept(*c)) {
            if style != now {
                out.extend(MARKS.iter().filter(|m| (style ^ now) & m.1 != 0).map(|m| m.0));
                (now, turns) = (style, turns + 1);
            }
            out.push(c);
        }
        let whole = Self(out);
        if turns <= MAX_TURNS {
            return whole;
        }
        // Nothing that was hidden may come to light.
        let style = whole.letters().fold(0, |all, (_, style)| all | style & HIDDEN);
        Self::new(&whole.plain(), &[Run { start: 0, end: usize::MAX, style }])
    }
}

/// What a person or a program gives as an ordinary text.
impl<T: AsRef<str>> From<T> for Styled {
    fn from(plain: T) -> Self {
        plain.as_ref().chars().map(|c| (c, 0)).collect()
    }
}

/// The same words and no emphasis.
impl<T: AsRef<str> + ?Sized> PartialEq<T> for Styled {
    fn eq(&self, plain: &T) -> bool {
        self.0 == plain.as_ref()
    }
}

fn letters(raw: &str) -> impl Iterator<Item = (char, Style)> {
    let mut now = 0;
    raw.chars().filter_map(move |c| match MARKS.iter().find(|m| m.0 == c) {
        Some((_, style)) => {
            now ^= style;
            None
        }
        None => Some((c, now)),
    })
}

pub fn runs(letters: impl Iterator<Item = (char, Style)>) -> Vec<Run> {
    let (mut runs, mut at): (Vec<Run>, _) = (Vec::new(), 0);
    for (c, style) in letters {
        let end = at + c.len_utf8();
        match runs.last_mut().filter(|r| r.end == at && r.style == style) {
            Some(run) => run.end = end,
            None => runs.push(Run { start: at, end, style }),
        }
        at = end;
    }
    runs.retain(|r| r.style != 0);
    runs
}

/// A part of a text that opens something.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Link {
    /// Bytes of the text.
    pub start: usize,
    pub end: usize,
    /// Exactly what will be opened, and this is what the person has to see before that.
    pub address: String,
    /// The name of the site in its own alphabet, if the address spells it with Latin letters.
    pub name: Option<String>,
    /// Ours: an invitation or a channel.
    pub own: bool,
}

/// Without `https://` or `www.` only these make a link: a full stop without a space after it is not an address. No endings
/// that files have, and none that are English words.
const ENDINGS: [&str; 44] = [
    "ai", "app", "ar", "au", "biz", "br", "by", "ca", "ch", "cloud", "cn", "co", "com", "cz", "de",
    "dev", "edu", "es", "eu", "fi", "fr", "gov", "info", "io", "jp", "kr", "kz", "net", "news",
    "nl", "online", "org", "pl", "pt", "ru", "se", "site", "su", "tr", "tv", "ua", "uk", "us",
    // .рф
    "xn--p1ai",
];

/// These lead nowhere from a browser or into the person's own network.
const NOWHERE: [&str; 8] =
    ["arpa", "home", "i2p", "internal", "lan", "local", "localhost", "onion"];

/// What of a text can be opened. The text is somebody else's: only sites and our own links, no addresses in numbers, no names
/// and passwords, nothing that a browser would read otherwise than a person.
pub fn links(plain: &str) -> Vec<Link> {
    // These two only join letters or parts of an emoji, and without them the address would be another one.
    let joins = |c| matches!(c, '\u{200c}' | '\u{200d}');
    let edge = |c: char| {
        c.is_whitespace()
            || unseen(c) && !joins(c)
            || "<>\"`|«»“”„，。、；：！？（）【】《》「」『』،؛؟।".contains(c)
    };
    let words = plain.split(edge).filter(|word| word.contains(['.', ':']));
    // `split` gives parts of the text itself, so their places are known.
    let place = |word: &str| word.as_ptr().addr() - plain.as_ptr().addr();
    words.filter_map(|word| found(word, place(word))).take(MAX_LINKS).collect()
}

fn found(word: &str, at: usize) -> Option<Link> {
    let opens = |c: char| "([{'*,;:=–—".contains(c);
    let sign = |c: char| opens(c) || !c.is_ascii() && !c.is_alphanumeric();
    let whole = word.len() - word.trim_start_matches(sign).len();
    let low = word.to_ascii_lowercase();
    let known = OWN.iter().chain(&["https://", "http://", "www."]);
    // Not in the middle of something else. Some alphabets put no space before it, and people forget it after a full stop.
    let begins = |from: &usize| {
        let (before, rest) = low.split_at_checked(*from).unwrap_or_default();
        let after =
            |c| opens(c) || !c.is_ascii() || rest.starts_with("http") && ".!?)]}".contains(c);
        *from > whole && before.chars().next_back().is_none_or(after)
    };
    let inside = known.filter_map(|start| low.find(start)).filter(begins).min();
    // An address may hold another one in its path, and then it goes first. The name of a site does not.
    let nested =
        inside.and_then(|from| low.get(..from)).is_some_and(|b| b.contains(['/', '?', '#']));
    let order = if nested { [Some(whole), inside] } else { [inside, Some(whole)] };
    order.into_iter().flatten().find_map(|from| link(word.get(from..)?, at + from))
}

/// The link that begins where `rest` does, at the byte `start` of the text.
fn link(rest: &str, start: usize) -> Option<Link> {
    if let Some(prefix) = OWN.iter().find(|prefix| rest.starts_with(**prefix)) {
        let last = |c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c));
        let code = rest.strip_prefix(*prefix)?.split(last).next()?;
        let address = Some(format!("{prefix}{code}")).filter(|a| a.len() <= MAX_LINK)?;
        if code.is_empty() {
            return None;
        }
        return Some(Link { start, end: start + address.len(), address, name: None, own: true });
    }
    // The words after it may stand without a space too.
    let ascii = rest.find(|c: char| !c.is_ascii()).unwrap_or(rest.len());
    let (shorter, words) = rest.split_at_checked(ascii)?;
    // Unless `@` follows: then it was no site but a login.
    let login = words.split(['/', '?', '#']).next().is_some_and(|words| words.contains('@'));
    let shorter = (!login).then_some(shorter);
    [Some(rest), shorter].into_iter().flatten().map(without_end).find_map(|written| {
        let (address, name) = site(written)?;
        Some(Link { start, end: start + written.len(), address, name, own: false })
    })
}

/// The full stop belongs to the sentence, and a closing bracket to what was opened before the link.
fn without_end(link: &str) -> &str {
    let count = |c: char| link.matches(c).count();
    // Counted once: a long row of brackets must not cost its square.
    let mut spare = [('(', ')'), ('[', ']'), ('{', '}')]
        .map(|(open, close)| (close, count(close).saturating_sub(count(open))));
    link.trim_end_matches(|c| match spare.iter_mut().find(|(close, _)| *close == c) {
        Some((_, 0)) => false,
        Some((_, left)) => {
            *left -= 1;
            true
        }
        None => ".,;:!?'*…’–—".contains(c),
    })
}

fn site(written: &str) -> Option<(String, Option<String>)> {
    let low = written.to_ascii_lowercase();
    let scheme = ["https://", "http://"].iter().find(|s| low.starts_with(**s));
    let rest = written.get(scheme.map_or(0, |s| s.len())..)?;
    // A browser takes what stands before `@` for a login and `\` for `/`.
    let site = rest.split(['/', '?', '#']).next()?;
    // It also skips slashes that are too many, and what follows them would be the site.
    if site.is_empty() || site.ends_with(':') || site.contains('@') || written.contains('\\') {
        return None;
    }
    let url = Url::parse(&format!("{}{rest}", scheme.unwrap_or(&"https://"))).ok()?;
    let Some(Host::Domain(host)) = url.host() else { return None };
    let host = host.strip_suffix('.').unwrap_or(host);
    let (_, ending) = host.rsplit_once('.')?;
    let real = ending.starts_with("xn--") || ending.chars().all(|c| c.is_ascii_alphabetic());
    // A browser would try even such a name as `a.com,b.org`.
    let usual = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
    let name = url::quirks::domain_to_unicode(host);
    // A sign at the beginning is a dash or an emoji of the sentence, not a letter of a name.
    let words = name.split('.').all(|part| part.starts_with(char::is_alphanumeric));
    if !words || !host.replace('.', "").chars().all(usual) || !real || NOWHERE.contains(&ending) {
        return None;
    }
    if scheme.is_none() && !low.starts_with("www.") && !ENDINGS.contains(&ending) {
        return None;
    }
    // `.com` with the next word glued to it is another ending, which does not exist.
    let last = name.rsplit('.').next()?;
    let glued = |rest: &str| rest.starts_with(|c: char| !c.is_ascii());
    if ENDINGS.iter().any(|ending| last.strip_prefix(ending).is_some_and(glued)) {
        return None;
    }
    let name = Some(name).filter(|name| name != host);
    Some(url.to_string()).filter(|a| a.len() <= MAX_LINK).map(|address| (address, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_survive_the_way_and_have_one_spelling() {
        let plain = "Встреча в 7, не в 8 🌧";
        let bold = Run { start: 0, end: 14, style: BOLD };
        let both = Run { start: 7 * 2 + 3, end: 21, style: BOLD | STRIKE };
        let text = Styled::new(plain, &[bold, both]);
        assert_eq!((text.plain(), text.runs()), (plain.to_owned(), vec![bold, both]));
        assert_eq!(Styled::read(text.raw()), text);
        // Marks that change nothing, that were left open and that somebody put side by side.
        for (raw, one) in [
            ("a\u{2}\u{2}b", "ab"),
            ("\u{2}ab\u{2}", "\u{2}ab"),
            ("\u{1d}\u{2}ab\u{1f}", "\u{2}\u{1d}ab"),
            ("\u{2}a\u{1d}\u{2}\u{2}b", "\u{2}a\u{1d}b"),
        ] {
            assert_eq!(Styled::read(raw).raw(), one, "{raw:?}");
        }
    }

    #[test]
    fn only_a_text_stays_of_a_text() {
        let raw = "\u{1b}[31ma\0\u{7}\u{9b}b\r\n\tc\u{2}d";
        let text = Styled::read(raw);
        assert_eq!(text.raw(), "[31mab\n\tc\u{2}d");
        assert_eq!(text.plain(), "[31mab\n\tcd");
        // Typed or pasted, a mark is not a mark.
        assert_eq!(Styled::from("a\u{2}b").raw(), "ab");
        assert!(Styled::read("\u{2}\u{1d}").is_empty());

        let many = |n: usize| (0..n).map(|_| "\u{2}я").collect::<String>();
        assert_eq!(Styled::read(&many(MAX_TURNS)).runs().len(), MAX_TURNS / 2);
        let flat = Styled::read(&many(MAX_TURNS + 1));
        assert_eq!((flat.runs().len(), flat.plain().chars().count()), (0, MAX_TURNS + 1));
        let secret = Styled::from(&*"**я** **ты** ".repeat(MAX_TURNS / 2)).hide_marked();
        let whole = Run { start: 0, end: secret.plain().len(), style: HIDDEN };
        assert_eq!(secret.runs(), [whole]);
    }

    #[test]
    fn a_long_text_begins_with_a_part_of_itself() {
        let head = |text: &str| Styled::from(text).head().map(|head| head.plain());
        let words = |n: usize| "слово ".repeat(n);
        assert_eq!(head(&words(200)), None);
        assert_eq!(head(&words(201)), Some(words(133).trim_end().to_owned()));
        // By lines too, even if they are short, and a word without an end is cut.
        let lines = |n: usize| "да\n".repeat(n);
        assert_eq!(head(&lines(23)), None);
        assert_eq!(head(&lines(25)), Some(lines(14).trim_end().to_owned()));
        assert_eq!(head(&"щ".repeat(5000)), Some("щ".repeat(800)));
        let bold = Run { start: 0, end: 5000, style: BOLD };
        let head = Styled::new(&"b".repeat(5000), &[bold]).head().unwrap();
        assert_eq!(head.runs(), [Run { end: 800, ..bold }]);
    }

    #[test]
    fn hidden_words_stay_hidden_where_they_are_only_mentioned() {
        let hide = |text: &str| {
            let text = Styled::from(text).hide_marked();
            (text.plain(), text.veiled())
        };
        let same = |text: &str| (text.to_owned(), text.to_owned());
        assert_eq!(
            hide("чтобы **этот текст** понимаешь?"),
            ("чтобы этот текст понимаешь?".into(), "чтобы ▒▒▒▒ ▒▒▒▒▒ понимаешь?".into())
        );
        assert_eq!(hide("(**a**), **b**!"), ("(a), b!".into(), "(▒), ▒!".into()));
        for text in
            ["2**3**4", "f(*args, **kwargs)", "a ** b ** c", "****", "** a**", "**a", "***a***"]
        {
            assert_eq!(hide(text), same(text), "{text}");
        }
        let bold = Styled::read("**да \u{2}нет**");
        let runs = bold.hide_marked().runs();
        assert_eq!(runs.iter().map(|r| r.style).collect::<Vec<_>>(), [HIDDEN, BOLD | HIDDEN]);
        // A letter full of beginnings must not take a second to read.
        assert_eq!(hide(&"**a ".repeat(4000)), same(&"**a ".repeat(4000)));
    }

    #[test]
    fn spaces_go_from_the_ends_and_styles_stay() {
        let text = Styled::read(" \u{2} \nда, \u{2}нет\u{1d} \n").trim();
        assert_eq!(text.raw(), "\u{2}да, \u{2}нет");
        assert!(Styled::read("\u{1f} \n ").trim().is_empty());
    }

    fn all(text: &str) -> Vec<(String, String)> {
        let written = |l: &Link| text.get(l.start..l.end).unwrap().to_owned();
        links(text).into_iter().map(|l| (written(&l), l.address)).collect()
    }

    #[test]
    fn links_are_found_where_a_person_sees_them() {
        for (text, written, address) in [
            ("смотри https://a.org/x?y=1#z.", "https://a.org/x?y=1#z", "https://a.org/x?y=1#z"),
            (
                "(см. www.site.рф/путь)",
                "www.site.рф/путь",
                "https://www.site.xn--p1ai/%D0%BF%D1%83%D1%82%D1%8C",
            ),
            ("github.com/Pwnger, да", "github.com/Pwnger", "https://github.com/Pwnger"),
            ("HTTP://A.ORG!", "HTTP://A.ORG", "http://a.org/"),
            ("https://a.org/b_(c)", "https://a.org/b_(c)", "https://a.org/b_(c)"),
            ("«https://a.org»", "https://a.org", "https://a.org/"),
            ("([{https://a.org/(b).]})", "https://a.org/(b)", "https://a.org/(b)"),
            ("вот:msgr:2:AbC_-9.", "msgr:2:AbC_-9", "msgr:2:AbC_-9"),
            ("msgrch:1:AbC: канал", "msgrch:1:AbC", "msgrch:1:AbC"),
            // One address inside another.
            (
                "a.com/?q=https://b.org/",
                "a.com/?q=https://b.org/",
                "https://a.com/?q=https://b.org/",
            ),
            ("mywww.a.com", "mywww.a.com", "https://mywww.a.com/"),
            ("сайт:https://a.org", "https://a.org", "https://a.org/"),
            ("👉https://a.org", "https://a.org", "https://a.org/"),
            ("Сайт—www.a.org", "www.a.org", "https://www.a.org/"),
            ("‘a.com’", "a.com", "https://a.com/"),
            ("www.foo(https://a.org)", "https://a.org", "https://a.org/"),
            ("请看www.site.pro", "www.site.pro", "https://www.site.pro/"),
            ("👉github.com/x", "github.com/x", "https://github.com/x"),
            ("https://a.com👍", "https://a.com", "https://a.com/"),
            ("访问https://www.a.com查看", "https://www.a.com", "https://www.a.com/"),
            ("https://a.com.—это", "https://a.com", "https://a.com/"),
            (
                "https://a.vermögensberater",
                "https://a.vermögensberater",
                "https://a.xn--vermgensberater-ctb/",
            ),
            ("1)https://a.org", "https://a.org", "https://a.org/"),
            ("см.https://a.org/x", "https://a.org/x", "https://a.org/x"),
            ("看https://a.org/x，好", "https://a.org/x", "https://a.org/x"),
            (
                "a.com/👩\u{200d}💻",
                "a.com/👩\u{200d}💻",
                "https://a.com/%F0%9F%91%A9%E2%80%8D%F0%9F%92%BB",
            ),
        ] {
            assert_eq!(all(text), [(written.to_owned(), address.to_owned())], "{text}");
        }
        assert_eq!(links("https://пример.рф")[0].name.as_deref(), Some("пример.рф"));
        // Letters of another alphabet that look like Latin ones.
        assert_eq!(links("https://аpple.com")[0].address, "https://xn--pple-43d.com/");
        assert_eq!(all("a.com b.org\nc.net").len(), 3);
        assert_eq!(links(&"a.com ".repeat(MAX_LINKS + 5)).len(), MAX_LINKS);
        assert_eq!(links("свой msgrch:1:Ab и a.com").iter().filter(|l| l.own).count(), 1);
    }

    #[test]
    fn what_could_deceive_or_harm_is_not_a_link() {
        for text in [
            "javascript:alert(1)//a.com",
            "intent://a.com#Intent;end",
            "file:///etc/passwd",
            "https://bank.com@evil.org/",
            "https://@evil.org",
            "https://bank.comé@evil.org/",
            "https:///bank.com@evil.org/",
            "//bank.com@evil.org",
            "/bank.com@evil.org",
            "https:/bank.com",
            "https:\\\\evil.org",
            "https://bank.com\\@evil.org",
            "http://127.0.0.1/",
            "http://0x7f.1/",
            "http://2130706433/",
            "http://[::1]/",
            "http://localhost:8080",
            "http://router.lan/",
            "http://abcdefgh.onion/",
            "anna@mail.ru",
            "user@www.site.com",
            "README.md и main.rs",
            "a.com,b.org",
            "wait...com",
            "com.a.app://settings",
            "https://a..com",
            "msgr:2:",
            "Готово.Дальше",
            "e.g. v1.2.3 7.30",
            "https://",
            "www.",
            "...",
            ":",
        ] {
            assert_eq!(all(text), [], "{text}");
        }
        // It ends where something invisible stands, and nothing after that is opened.
        assert_eq!(all("https://a.org/\u{202e}gro.b//:sptth")[0].1, "https://a.org/");
        // The square of this would take a minute.
        assert!(links(&format!("a.{}", ")".repeat(1 << 18))).is_empty());
    }
}
