//! §9.8 and §9.9: a sticker, a set of them, their check and their making. Neither a network nor a database is known here: the
//! programs and the page that makes sets share this code and so cannot disagree about the rules.

use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

mod set;
mod sticker;

pub use set::{
    EXTENSION, HEAD, MOST, Set, Sticker, WORD, fits, full_name, is_sign, is_word, possible_size,
};
pub use sticker::{
    Frame, LENGTH_MS, Player, SIDES, Shape, Shot, WEIGHTS, check, film, possible, prepare, shots,
};

/// Why there is no sticker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bad {
    /// Not a picture that can be read.
    Input,
    /// Even the smallest sticker of it would be too heavy.
    TooLarge,
}

const MAX_EMOJI: usize = 40;
/// The source from a phone: up to 100 MP, otherwise a "bomb" would take all the memory.
const MAX_SOURCE_SIDE: u32 = 16_384;
const MAX_DECODE: u64 = 400 << 20;

/// Any picture of the person themselves. A mistake in a decoder must not take the program with it.
pub fn decode(raw: &[u8]) -> Option<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(raw)).with_guessed_format().ok()?;
    pixels(reader, MAX_SOURCE_SIDE)
}

/// The picture itself, turned the way it was taken, if neither of its sides is longer than `side`.
pub fn pixels(mut reader: ImageReader<Cursor<&[u8]>>, side: u32) -> Option<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(MAX_DECODE);
    reader.limits(limits);
    catch_unwind(AssertUnwindSafe(|| {
        let mut decoder = reader.into_decoder().ok()?;
        // The rotation is stored in EXIF, which we throw away: we apply it to the pixels themselves.
        let orientation = decoder.orientation().ok()?;
        // The decoder keeps to the limit only for itself.
        (decoder.total_bytes() <= MAX_DECODE).then_some(())?;
        let mut image = DynamicImage::from_decoder(decoder).ok()?;
        image.apply_orientation(orientation);
        Some(image)
    }))
    .ok()?
}

/// Characters that make up emoji, and nothing else: everyone in the group sees a reaction, and text or a change of
/// writing direction has no place there.
pub fn is_emoji(text: &str) -> bool {
    let joins = |c| matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{e0020}'..='\u{e007f}');
    let shows = |c| {
        matches!(c, '\u{1f000}'..='\u{1faff}' | '\u{2190}'..='\u{23ff}' | '\u{25a0}'..='\u{27bf}'
            | '\u{2900}'..='\u{297f}' | '\u{2b00}'..='\u{2bff}')
            || matches!(
                c,
                '\u{a9}'
                    | '\u{ae}'
                    | '\u{203c}'
                    | '\u{2049}'
                    | '\u{2122}'
                    | '\u{2139}'
                    | '\u{24c2}'
                    | '\u{3030}'
                    | '\u{303d}'
                    | '\u{3297}'
                    | '\u{3299}'
            )
    };
    // A digit in a key.
    let key = text.strip_suffix("\u{fe0f}\u{20e3}");
    key.is_some_and(|key| matches!(key.as_bytes(), [b'0'..=b'9' | b'#' | b'*']))
        || text.starts_with(shows)
            && text.len() <= MAX_EMOJI
            && text.chars().count() <= 10
            && text.chars().all(|c| joins(c) || shows(c))
}
