//! Texts with emphasis and links. Kotlin and Swift count places in units of UTF-16, the core in bytes.

use std::iter::repeat_n;

use msgr_core::styled::{self, BOLD, HIDDEN, ITALIC, Run, STRIKE, Styled, UNDERLINE};

#[derive(uniffi::Record)]
pub struct Words {
    pub text: String,
    #[uniffi(default = [])]
    pub marks: Vec<Mark>,
}

/// How a part of a text looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, uniffi::Record)]
pub struct Mark {
    pub start: i32,
    pub end: i32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Covered until somebody touches it.
    pub hidden: bool,
}

/// A part of a text that opens something.
#[derive(uniffi::Record)]
pub struct Address {
    pub start: i32,
    pub end: i32,
    /// Exactly what will be opened.
    pub address: String,
    /// The name of the site in its own alphabet, if the address spells it with Latin letters.
    pub name: Option<String>,
    /// Ours: an invitation or a channel. No browser is needed for it.
    pub own: bool,
}

/// For every byte of a text and for its end, how many units of UTF-16 come before it.
fn units(text: &str) -> Vec<i32> {
    let (mut all, mut at) = (Vec::with_capacity(text.len() + 1), 0);
    for c in text.chars() {
        all.extend(repeat_n(at, c.len_utf8()));
        at += if c.len_utf16() == 1 { 1 } else { 2 };
    }
    all.push(at);
    all
}

pub fn addresses(text: &Styled) -> Vec<Address> {
    let plain = text.plain();
    let links = styled::links(&plain);
    // Most texts have none.
    let units = if links.is_empty() { Vec::new() } else { units(&plain) };
    let at = |byte: usize| units.get(byte).copied().unwrap_or_default();
    let address = |l: styled::Link| Address {
        start: at(l.start),
        end: at(l.end),
        address: l.address,
        name: l.name,
        own: l.own,
    };
    links.into_iter().map(address).collect()
}

impl From<Styled> for Words {
    fn from(styled: Styled) -> Self {
        let (text, runs) = (styled.plain(), styled.runs());
        let units = if runs.is_empty() { Vec::new() } else { units(&text) };
        let at = |byte: usize| units.get(byte).copied().unwrap_or_default();
        let mark = |r: Run| Mark {
            start: at(r.start),
            end: at(r.end),
            bold: r.style & BOLD != 0,
            italic: r.style & ITALIC != 0,
            underline: r.style & UNDERLINE != 0,
            strike: r.style & STRIKE != 0,
            hidden: r.style & HIDDEN != 0,
        };
        Self { text, marks: runs.into_iter().map(mark).collect() }
    }
}

impl From<Words> for Styled {
    fn from(words: Words) -> Self {
        let units = units(&words.text);
        let at = |unit: i32| units.partition_point(|u| *u < unit);
        let run = |m: Mark| {
            let has = |on: bool, style| if on { style } else { 0 };
            let style = has(m.bold, BOLD)
                | has(m.italic, ITALIC)
                | has(m.underline, UNDERLINE)
                | has(m.strike, STRIKE)
                | has(m.hidden, HIDDEN);
            Run { start: at(m.start), end: at(m.end), style }
        };
        let runs: Vec<_> = words.marks.into_iter().map(run).collect();
        Self::new(&words.text, &runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_counted_in_the_units_of_the_app() {
        let mark = |start, end| Mark {
            start,
            end,
            bold: true,
            italic: false,
            underline: false,
            strike: true,
            hidden: true,
        };
        // A smile takes four bytes and two units.
        let words =
            Words { text: "🌧 дождь: a.com".into(), marks: vec![mark(0, 2), mark(3, 8)] };
        let styled = Styled::from(words);
        let link = addresses(&styled).remove(0);
        assert_eq!((link.start, link.end, link.address.as_str()), (10, 15, "https://a.com/"));
        let back = Words::from(styled);
        assert_eq!(back.text, "🌧 дождь: a.com");
        assert_eq!(back.marks, [mark(0, 2), mark(3, 8)]);
        // Places outside the text and the wrong way round change nothing.
        let wild = Words { text: "я".into(), marks: vec![mark(-5, 0), mark(9, 3), mark(1, 90)] };
        assert!(Styled::from(wild).runs().is_empty());
    }
}
