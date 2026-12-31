//! Our own stickers: who and what are two bytes in a letter, and the frames are drawn here, sharp at any size.
//! The frames come from `art` through `tools/stickers.mjs`.

mod memes;

use std::io::Read;

use msgr_core::client::{Client, ClientError, Result};
use msgr_core::model::Sticker as Named;
use msgr_pack::{Frame, Player, Sticker as Told};
use resvg::{tiny_skia, usvg};

/// What a sticker is called and which emoji it goes with. The first of them stands for it in a letter; one emoji may belong to
/// several stickers.
pub struct About {
    pub name: &'static str,
    pub emoji: &'static [&'static str],
}

pub struct Set {
    pub name: &'static str,
    pub stickers: &'static [About],
}

/// Our page where people make sets of their own.
pub const MAKER: &str = "https://pwnger.github.io/stickers/";

pub const SETS: [Set; 6] = [
    Set { name: "Little devil", stickers: &DEVIL },
    Set { name: "Sages", stickers: &memes::SAGES },
    Set { name: "Pigeon", stickers: &memes::PIGEON },
    Set { name: "Black cat", stickers: &memes::BLACK_CAT },
    Set { name: "Hamster", stickers: &memes::HAMSTER },
    Set { name: "Dumpling", stickers: &memes::DUMPLING },
];

const DEVIL: [About; 20] = [
    About { name: "Like", emoji: &["👍", "👏", "💯"] },
    About { name: "Dislike", emoji: &["👎", "😒"] },
    About { name: "OK", emoji: &["👌", "👍", "✅", "🆗"] },
    About { name: "No", emoji: &["🚫", "🙅", "❌", "✋"] },
    About { name: "Facepalm", emoji: &["🤦", "🙄", "😑"] },
    About { name: "Angry", emoji: &["😡", "😠", "🤬", "😤", "👿"] },
    About { name: "Love", emoji: &["😍", "❤️", "🥰", "😘", "💕"] },
    About { name: "Laughing", emoji: &["😂", "🤣", "😆", "😄", "😁"] },
    About { name: "Crying", emoji: &["😭", "😢", "💔"] },
    About { name: "Shocked", emoji: &["😱", "😮", "😲", "🤯", "😨"] },
    About { name: "Thinking", emoji: &["🤔", "🧐", "🤨"] },
    About { name: "Hello", emoji: &["👋", "🤗"] },
    About { name: "Thank you", emoji: &["🙏", "🤝"] },
    About { name: "Party", emoji: &["🎉", "🥳", "🎂", "🎊"] },
    About { name: "Sleepy", emoji: &["😴", "💤", "🥱", "😪"] },
    About { name: "Cool", emoji: &["😎", "🔥"] },
    About { name: "Shy", emoji: &["🙈", "😳", "☺️", "🫣"] },
    About { name: "Hug", emoji: &["🤗", "❤️", "🫂"] },
    About { name: "Wink", emoji: &["😉", "😜", "😏"] },
    About { name: "Please", emoji: &["🥺", "🙏"] },
];

/// How long a frame stays, in milliseconds.
pub const FRAME_MS: u32 = 40;
/// The side of the canvas on which they are described.
const CANVAS: f32 = 512.0;
const MAX_SIDE: u32 = 1024;

const FRAMES: &[u8] = include_bytes!("frames.bin");

/// One sticker: how it stands, and the frames of its loop.
pub struct Sticker {
    text: String,
}

/// Whose it is and what it says. `None`: a newer version of the program has more of them.
pub fn open(set: u8, number: u8) -> Option<Sticker> {
    about(set, number)?;
    let before = SETS.iter().take(set.into()).map(|set| set.stickers.len()).sum::<usize>();
    let mut rest = FRAMES;
    let mut skip = before + usize::from(number);
    loop {
        let (length, after) = rest.split_first_chunk()?;
        let (packed, after) = after.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        if skip == 0 {
            let mut text = String::new();
            flate2::read::ZlibDecoder::new(packed).read_to_string(&mut text).ok()?;
            return Some(Sticker { text });
        }
        (rest, skip) = (after, skip - 1);
    }
}

impl Sticker {
    /// Frames of the loop.
    pub fn frames(&self) -> usize {
        self.text.lines().count().saturating_sub(1)
    }

    /// A frame of the loop, or how it stands: `side` × `side`, RGBA with the colours already multiplied by the alpha.
    pub fn draw(&self, frame: Option<usize>, side: u32) -> Option<Vec<u8>> {
        let line = frame.map_or(0, |n| n % self.frames().max(1) + 1);
        let (options, resolvers) = (usvg::Options::default(), usvg::Resolvers::default());
        let tree = usvg::Tree::from_str(self.text.lines().nth(line)?, &options, &resolvers).ok()?;
        let side = side.clamp(1, MAX_SIDE);
        let mut map = tiny_skia::Pixmap::new(side, side)?;
        let scale = side as f32 / CANVAS;
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut map.as_mut());
        Some(map.take())
    }
}

pub fn about(set: u8, number: u8) -> Option<&'static About> {
    SETS.get(usize::from(set))?.stickers.get(usize::from(number))
}

/// What a letter says of a sticker of ours.
pub fn named(set: u8, number: u8) -> Option<Named> {
    let emoji = about(set, number)?.emoji.first()?;
    Some(Named { set, number, emoji: (*emoji).into() })
}

/// Which set a sticker of the panel belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    /// One of `SETS`.
    Ours(u8),
    /// One that the person has added: its number in `Client::sets`.
    Kept(u64),
    /// Single ones, taken from letters. A sticker has the number of `Client::my_stickers` here, not its place in a set.
    Mine,
}

/// A set as the panel shows it.
pub struct Shelf {
    pub source: Source,
    pub name: String,
    /// The name with a part of the hash. Ours need none.
    pub full: Option<String>,
    /// Each with its number.
    pub stickers: Vec<(u64, Told)>,
}

/// The person's own single stickers, if there are any: they have no names and no emoji. Then our sets, and after them those the
/// person has added.
pub fn shelves(client: &Client) -> Result<Vec<Shelf>> {
    let mine = client.my_stickers()?.into_iter();
    let mine: Vec<_> =
        mine.map(|id| (id, Told { word: String::new(), emoji: Vec::new() })).collect();
    let single = Shelf { source: Source::Mine, name: String::new(), full: None, stickers: mine };
    let mut all: Vec<Shelf> =
        Some(single).filter(|shelf| !shelf.stickers.is_empty()).into_iter().collect();
    all.extend((0..).zip(&SETS).map(|(number, set)| ours(number, set)));
    all.extend(client.sets()?.into_iter().map(|kept| Shelf {
        source: Source::Kept(kept.id),
        name: kept.set.name,
        full: Some(kept.full),
        stickers: (0..).zip(kept.set.stickers).collect(),
    }));
    Ok(all)
}

fn ours(number: u8, set: &Set) -> Shelf {
    let told = |about: &About| Told {
        word: about.name.into(),
        emoji: about.emoji.iter().copied().map(Into::into).collect(),
    };
    let stickers = (0..).zip(set.stickers.iter().map(told)).collect();
    Shelf { source: Source::Ours(number), name: set.name.into(), full: None, stickers }
}

/// The stickers that go with this emoji and nothing else in the text, set by set. Those it stands for come first.
pub fn matching<'a>(shelves: &'a [Shelf], text: &str) -> Vec<(Source, u64, &'a Told)> {
    let Some(emoji) = msgr_emoji::find(text.trim()) else { return Vec::new() };
    let mut found = Vec::new();
    for shelf in shelves {
        for (number, sticker) in &shelf.stickers {
            if let Some(place) = sticker.emoji.iter().position(|e| e == emoji.text) {
                found.push((place > 0, (shelf.source, *number, sticker)));
            }
        }
    }
    found.sort_by_key(|(hint, _)| *hint);
    found.into_iter().map(|(_, sticker)| sticker).collect()
}

/// Sends a sticker from the panel, in answer to the letter `to` if there is one.
pub fn send(
    client: &Client,
    chat: u32,
    to: Option<u64>,
    source: Source,
    number: u64,
) -> Result<()> {
    match source {
        Source::Ours(set) => {
            let named = u8::try_from(number).ok().and_then(|number| named(set, number));
            client.send_sticker(chat, to, named.ok_or(ClientError::NotFound)?)
        }
        Source::Kept(id) => client.send_set_sticker(chat, to, id, place(number)?),
        Source::Mine => client.send_my_sticker(chat, to, number),
    }
}

fn place(number: u64) -> Result<usize> {
    usize::try_from(number).map_err(|_| ClientError::NotFound)
}

/// A sticker that is being played, ours or somebody's: it gives its frames one after another.
pub enum Moving {
    Ours { sticker: Sticker, next: usize },
    Theirs(Player),
}

impl Moving {
    /// A sticker from the panel.
    pub fn at(client: &Client, source: Source, number: u64) -> Result<Self> {
        match source {
            Source::Ours(set) => u8::try_from(number)
                .ok()
                .and_then(|number| Self::ours(set, number))
                .ok_or(ClientError::NotFound),
            Source::Kept(id) => client.set_sticker(id, place(number)?).map(Self::Theirs),
            Source::Mine => client.my_sticker(number).map(Self::Theirs),
        }
    }

    pub fn ours(set: u8, number: u8) -> Option<Self> {
        Some(Self::Ours { sticker: open(set, number)?, next: 0 })
    }

    /// How it looks when it does not move. The next frame is then the first one.
    pub fn still(&mut self, side: u32) -> Option<Frame> {
        let side = side.clamp(1, MAX_SIDE);
        match self {
            Self::Ours { sticker, next } => {
                *next = 0;
                Some(Frame { width: side, height: side, rgba: sticker.draw(None, side)?, ms: 0 })
            }
            Self::Theirs(player) => {
                player.rewind();
                let frame = player.next(side);
                player.rewind();
                frame
            }
        }
    }

    /// The next frame, no wider and no higher than `side`. `None` after the last one, and then it begins anew.
    pub fn next(&mut self, side: u32) -> Option<Frame> {
        let side = side.clamp(1, MAX_SIDE);
        match self {
            Self::Ours { sticker, next } if *next < sticker.frames() => {
                let rgba = sticker.draw(Some(*next), side)?;
                *next += 1;
                Some(Frame { width: side, height: side, rgba, ms: FRAME_MS })
            }
            Self::Ours { next, .. } => {
                *next = 0;
                None
            }
            Self::Theirs(player) => player.next(side),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_plays_to_the_end_and_again() {
        let mut ours = Moving::ours(0, 19).expect("a sticker");
        let still = ours.still(80).expect("a picture");
        assert_eq!((still.rgba.len(), still.ms), (80 * 80 * 4, 0));
        let mut round = || std::iter::from_fn(|| ours.next(80)).map(|f| f.rgba).collect::<Vec<_>>();
        let first = round();
        assert!(first.len() > 20 && first == round());
        assert!(Moving::ours(6, 0).is_none() && named(0, 20).is_none());
        assert_eq!(named(0, 0).map(|n| n.emoji), Some("👍".into()));
    }

    #[test]
    fn an_emoji_leads_to_its_stickers() {
        for (set, sticker) in SETS.iter().flat_map(|set| set.stickers.iter().map(move |s| (set, s)))
        {
            assert!(msgr_pack::is_word(sticker.name) && msgr_pack::is_word(set.name));
            for emoji in sticker.emoji {
                assert_eq!(
                    msgr_emoji::find(emoji).map(|e| e.text),
                    Some(*emoji),
                    "{}",
                    sticker.name
                );
            }
        }
        let all: Vec<Shelf> = (0..).zip(&SETS).map(|(number, set)| ours(number, set)).collect();
        let matching = |text| {
            let found = super::matching(&all, text).into_iter();
            let place = |(source, number, _)| match source {
                Source::Ours(set) => (set, number),
                _ => panic!(),
            };
            found.map(place).collect::<Vec<_>>()
        };
        // Its own ones first, then those it is only a hint for.
        assert_eq!(matching(" 👍 "), [(0, 0), (2, 0), (0, 2)]);
        assert_eq!(matching("❤"), [(3, 18), (5, 6), (0, 6), (0, 17)]);
        assert_eq!(matching("🤦🏽‍♀️"), [(0, 4), (5, 11)]);
        for nothing in ["", "да", "👍 да", "👍👍", "🍎"] {
            assert!(matching(nothing).is_empty(), "{nothing}");
        }
    }

    /// Built-in ones, a set that was added and a single one: the panel shows each, plays it and sends it.
    #[test]
    fn every_shelf_plays_and_sends() {
        use msgr_core::client::Options;
        use msgr_core::identity::Seed;
        use msgr_core::model::{Body, Kind};
        use msgr_core::sets::Pack;

        let dir = std::env::temp_dir().join(format!("msgr-shelves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // It is never run: nothing goes to any network.
        let seed = Seed::generate().unwrap();
        let client = Client::create(&dir.join("a.db"), "pw", &seed, Options::default()).unwrap();
        let (chat, _) = client.invite("Boris").unwrap();
        let last = || client.messages(chat, 1).unwrap().pop().unwrap();
        assert_eq!(shelves(&client).unwrap().len(), SETS.len());

        let mut png = std::io::Cursor::new(Vec::new());
        let red = image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 20, 20, 255]));
        red.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let (file, _) = msgr_pack::prepare(png.get_ref()).unwrap();
        let told = Told { word: "Red".into(), emoji: vec!["🔴".into()] };
        let raw = msgr_pack::Set::write("Balls", &[(told, file)]).unwrap();
        let id = client.add_set(&Pack::open(raw, None).unwrap()).unwrap();
        send(&client, chat, None, Source::Kept(id), 0).unwrap();
        assert!(matches!(last().body, Body::Media { kind: Kind::Sticker { .. }, .. }));
        let own = client.add_sticker(chat, last().seq).unwrap();
        send(&client, chat, Some(last().seq), Source::Mine, own).unwrap();
        assert!(matches!(last().body, Body::Media { kind: Kind::Sticker { .. }, .. }));
        send(&client, chat, None, Source::Ours(0), 0).unwrap();
        assert!(matches!(last().body, Body::Sticker(_)));

        // One's own come first, those that were added last.
        let all = shelves(&client).unwrap();
        assert_eq!(all.len(), SETS.len() + 2);
        let ends = [&all[0], &all[all.len() - 1]];
        assert_eq!(ends.map(|shelf| shelf.source), [Source::Mine, Source::Kept(id)]);
        assert!(all[all.len() - 1].full.as_ref().unwrap().starts_with("Balls__"));
        // Single ones have no emoji, so nothing leads to them.
        let sources: Vec<_> = matching(&all, "🔴").iter().map(|(source, ..)| *source).collect();
        assert!(sources.contains(&Source::Kept(id)) && !sources.contains(&Source::Mine));
        for (source, number) in [(Source::Mine, own), (Source::Kept(id), 0), (Source::Ours(0), 0)] {
            let mut moving = Moving::at(&client, source, number).unwrap();
            assert_eq!(moving.still(32).unwrap().width, 32);
            assert!(moving.next(32).is_some());
        }
        for (source, number) in
            [(Source::Mine, own + 1), (Source::Kept(id), 1), (Source::Ours(0), 20)]
        {
            assert!(send(&client, chat, None, source, number).is_err());
            assert!(Moving::at(&client, source, number).is_err());
        }
        drop(client);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_sticker_stands_and_moves() {
        for (set, all) in (0..).zip(&SETS) {
            for number in 0..all.stickers.len() as u8 {
                let sticker = open(set, number).expect("a sticker");
                let count = sticker.frames();
                assert!((13..=75).contains(&count), "{set}/{number}: {count} frames");
                let still = sticker.draw(None, 64).expect("a picture");
                assert_eq!(still.len(), 64 * 64 * 4);
                let seen = still.chunks(4).filter(|dot| dot[3] == 255).count();
                assert!((400..3000).contains(&seen), "{set}/{number}: {seen} dots");
                // The devil touches no edge. Of the others some look in from the side.
                let edge = |i: &usize| i % 64 == 0 || i % 64 == 63 || i / 64 == 0 || i / 64 == 63;
                let whole = (0..64 * 64).filter(edge).all(|i| still[i * 4 + 3] == 0);
                assert!(whole || set > 0, "{set}/{number}");
                let (first, middle) =
                    (sticker.draw(Some(0), 64), sticker.draw(Some(count / 3), 64));
                assert!(first.is_some() && first != middle, "{set}/{number}");
                assert_eq!(first, sticker.draw(Some(count), 64), "a loop");
            }
        }
    }

    #[test]
    fn what_a_newer_program_has_is_no_error() {
        assert!(
            open(SETS.len() as u8, 0).is_none()
                && open(0, 20).is_none()
                && open(255, 255).is_none()
        );
        // Every one of them is used to the last byte.
        let mut rest = FRAMES;
        for _ in SETS.iter().flat_map(|set| set.stickers) {
            let (length, after) = rest.split_first_chunk().expect("a length");
            rest = &after[u32::from_be_bytes(*length) as usize..];
        }
        assert!(rest.is_empty());
    }
}
