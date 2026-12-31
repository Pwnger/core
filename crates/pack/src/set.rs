//! §9.9: a set of stickers in one file. Nothing in it is packed, so it cannot become larger than it is, and it says nothing but
//! what the table below holds. The same contents always make the same bytes.

use std::ops::Range;

use crate::sticker::{Bits, WEIGHTS, check};

pub const EXTENSION: &str = "pwngerStick";
/// The name of the form and its version.
const MAGIC: &[u8] = b"pwngerStick\x01";
/// The table before the pictures.
pub const HEAD: usize = 8192;
/// Stickers in a set. With the lightest pictures the file still fits a mailbox.
const MANY: usize = 30;
/// The heaviest file.
pub const MOST: usize = HEAD + MANY * (256 << 10);
/// Letters in the name of a set and in the word of a sticker.
pub const WORD: usize = 16;
const EMOJI: usize = 5;
const UNIT: usize = 64 << 10;
/// Digits of the hash in the name of a file.
const DIGITS: usize = 30;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Sticker {
    /// By this it is found.
    pub word: String,
    /// What it goes with.
    pub emoji: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Set {
    pub name: String,
    pub stickers: Vec<Sticker>,
    places: Vec<Range<usize>>,
}

/// Latin letters, digits and single spaces between them: no room for an address or for a letter that looks like another one.
pub fn is_word(text: &str) -> bool {
    let plain = |word: &str| !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric());
    text.len() <= WORD && text.split(' ').all(plain)
}

/// An emoji exactly as it stands in the list of the programs: what only looks like one could carry words or something unseen.
pub fn is_sign(text: &str) -> bool {
    msgr_emoji::find(text).is_some_and(|known| known.text == text)
}

/// Whether a letter can tell the truth about a set of `count` stickers in `size` bytes.
pub fn possible_size(count: u16, size: u32) -> bool {
    let (count, units) = (usize::from(count), (size as usize).saturating_sub(HEAD) / UNIT);
    (1..=MANY).contains(&count)
        && (count..=4 * count).contains(&units)
        && size as usize == HEAD + units * UNIT
}

impl Set {
    /// Reads a whole file and checks everything but the pixels.
    pub fn read(raw: &[u8]) -> Option<Self> {
        let set = Self::table(raw.get(..HEAD)?)?;
        let whole = set.places.last()?.end == raw.len();
        let sound =
            |place: &Range<usize>| raw.get(place.clone()).is_some_and(|p| check(p).is_some());
        (whole && set.places.iter().all(sound)).then_some(set)
    }

    /// Reads the first `HEAD` bytes: what is in the set and where its pictures lie.
    pub fn table(head: &[u8]) -> Option<Self> {
        let mut rest = Bits(head);
        rest.is(MAGIC)?;
        let count = usize::from(rest.byte()?);
        let name = rest.text()?;
        (head.len() == HEAD && (1..=MANY).contains(&count) && is_word(&name)).then_some(())?;
        let mut set = Self { name, stickers: Vec::new(), places: Vec::new() };
        let mut end = HEAD;
        for _ in 0..count {
            let weight = usize::from(rest.byte()?) * UNIT;
            let word = rest.text()?;
            let emoji = (0..rest.byte()?).map(|_| rest.text()).collect::<Option<Vec<_>>>()?;
            let new = set.stickers.iter().all(|s| !s.word.eq_ignore_ascii_case(&word));
            let twice = emoji.iter().enumerate().any(|(n, e)| emoji.iter().take(n).any(|o| o == e));
            (WEIGHTS.contains(&weight) && is_word(&word) && new).then_some(())?;
            let known = (1..=EMOJI).contains(&emoji.len()) && emoji.iter().all(|e| is_sign(e));
            (known && !twice).then_some(())?;
            set.stickers.push(Sticker { word, emoji });
            set.places.push(end..end + weight);
            end += weight;
        }
        rest.0.iter().all(|b| *b == 0).then_some(set)
    }

    /// Where the picture of a sticker lies in the file.
    pub fn place(&self, number: usize) -> Option<Range<usize>> {
        self.places.get(number).cloned()
    }

    /// The file of a set, or nothing if it breaks any of the rules.
    pub fn write(name: &str, stickers: &[(Sticker, Vec<u8>)]) -> Option<Vec<u8>> {
        let mut out = [MAGIC, &[u8::try_from(stickers.len()).ok()?]].concat();
        let text = |out: &mut Vec<u8>, text: &str| {
            out.push(u8::try_from(text.len()).ok()?);
            out.extend_from_slice(text.as_bytes());
            Some(())
        };
        text(&mut out, name)?;
        for (sticker, picture) in stickers {
            out.push(u8::try_from(picture.len() / UNIT).ok()?);
            text(&mut out, &sticker.word)?;
            out.push(u8::try_from(sticker.emoji.len()).ok()?);
            sticker.emoji.iter().try_for_each(|e| text(&mut out, e))?;
        }
        (out.len() <= HEAD).then(|| out.resize(HEAD, 0))?;
        stickers.iter().for_each(|(_, picture)| out.extend_from_slice(picture));
        Self::read(&out)?;
        Some(out)
    }
}

fn digits(hash: &[u8]) -> String {
    hash.iter().take(DIGITS / 2).map(|b| format!("{b:02x}")).collect()
}

/// The name of a set with a part of the SHA-384 of its file: `Black_cat__3f0c…`.
pub fn full_name(name: &str, hash: &[u8]) -> String {
    format!("{}__{}", name.replace(' ', "_"), digits(hash))
}

/// Whether the digits in the name of a file, if there are any, are those of its contents.
pub fn fits(file: &str, hash: &[u8]) -> bool {
    let told = file.rsplit_once("__").and_then(|(_, rest)| rest.get(..DIGITS));
    let told = told.filter(|told| told.bytes().all(|b| b.is_ascii_hexdigit()));
    told.is_none_or(|told| told.eq_ignore_ascii_case(&digits(hash)))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

    use super::*;
    use crate::{Player, prepare};

    fn picture(red: u8) -> Vec<u8> {
        let mut png = Cursor::new(Vec::new());
        let image = DynamicImage::from(RgbaImage::from_pixel(70, 70, Rgba([red, 0, 0, 255])));
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        prepare(png.get_ref()).unwrap().0
    }

    fn sticker(word: &str, emoji: &[&str]) -> Sticker {
        Sticker { word: word.into(), emoji: emoji.iter().map(|e| (*e).into()).collect() }
    }

    #[test]
    fn a_set_is_read_as_it_was_written() {
        let all = [
            (sticker("Hi", &["👋", "🐹"]), picture(200)),
            (sticker("So tired", &["😴"]), picture(100)),
        ];
        let file = Set::write("Black cat", &all).unwrap();
        assert_eq!(file.len(), HEAD + 2 * UNIT);
        let set = Set::read(&file).unwrap();
        assert_eq!((&set.name[..], &set.stickers[1]), ("Black cat", &all[1].0));
        let second = &file[set.place(1).unwrap()];
        assert!(second == all[1].1 && set.place(2).is_none());
        assert!(Player::open(second.to_vec(), check(second).unwrap(), false).is_some());
        assert_eq!(Set::table(&file[..HEAD]), Some(set.clone()));
        // Another file with the same contents does not exist: each byte of the table says something.
        for at in 0..HEAD {
            let mut other = file[..HEAD].to_vec();
            other[at] ^= 1;
            assert_ne!(Set::table(&other), Some(set.clone()), "{at}");
        }
        assert!(possible_size(2, file.len() as u32) && !possible_size(3, file.len() as u32));
        assert!(!possible_size(0, HEAD as u32) && !possible_size(2, file.len() as u32 + 1));
        assert!(possible_size(30, MOST as u32) && !possible_size(31, MOST as u32));
    }

    #[test]
    fn nothing_else_is_a_set() {
        let good =
            || vec![(sticker("Hi", &["👋"]), picture(9)), (sticker("No", &["🚫"]), picture(8))];
        let file = Set::write("Hamster", &good()).unwrap();
        for bad in [&file[..file.len() - 1], &file[..HEAD], &[], &[&file[..], &[0]].concat()] {
            assert!(Set::read(bad).is_none());
        }
        for at in [0, 11, 12, HEAD - 1, HEAD, HEAD + UNIT, file.len() - 1] {
            let mut torn = file.clone();
            torn[at] ^= 0x40;
            assert!(Set::read(&torn).is_none(), "{at}");
        }
        for name in
            ["", " a", "a ", "a  b", "Хомяк", "a/b", "a.b", "a\nb", "a_b", "seventeen letters"]
        {
            assert!(!is_word(name) && Set::write(name, &good()).is_none(), "{name}");
            let mut all = good();
            all[1].0.word = name.into();
            assert!(Set::write("Hamster", &all).is_none(), "{name}");
        }
        assert!(is_word("sixteen letters1") && is_word("T 1000"));
        for emoji in [
            &[][..],
            &["x"],
            &["👋", "👋"],
            &["👋 "],
            &["👍", "👎", "👌", "🙏", "🔥", "🎉"],
            &[""],
            &["❤"],
            &["👋🏽"],
            &["ⓋⒺⓇ"],
            &["👋\u{e0041}"],
        ] {
            let mut all = good();
            all[1].0 = sticker("No", emoji);
            assert!(Set::write("Hamster", &all).is_none(), "{emoji:?}");
        }
        let mut twice = good();
        twice[1].0.word = "hI".into();
        assert!(Set::write("Hamster", &twice).is_none(), "one word for two");
        let mut torn = good();
        torn[1].1[0] = b'r';
        assert!(Set::write("Hamster", &torn).is_none() && Set::write("Hamster", &[]).is_none());
        let many = |n| {
            (0..n).map(|i| (sticker(&format!("S{i}"), &["👋"]), picture(9))).collect::<Vec<_>>()
        };
        assert!(
            Set::write("Hamster", &many(30)).is_some_and(|f| f.len() < 2 << 20)
                && Set::write("Hamster", &many(31)).is_none()
        );
    }

    #[test]
    fn the_digits_of_a_name_tell_its_file() {
        let hash: Vec<u8> = (0x10..0x40).collect();
        let name = full_name("Black cat", &hash);
        assert_eq!(name, "Black_cat__101112131415161718191a1b1c1d1e");
        for good in [
            format!("{name}.pwngerStick"),
            format!("{name} (1).pwngerStick"),
            format!("/tmp/{}", name.to_uppercase()),
            "Black cat.pwngerStick".into(),
            "a__b.pwngerStick".into(),
        ] {
            assert!(fits(&good, &hash), "{good}");
        }
        assert!(!fits(&name.replace("1e", "1f"), &hash));
    }
}
