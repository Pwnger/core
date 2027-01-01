//! §9.8: a sticker is a file of one strict form, an animated WebP that only our programs make.

use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, PoisonError};

use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder as Moving};
use image::imageops::{FilterType, crop_imm, overlay, resize};
use image::{AnimationDecoder, Frames, ImageDecoder, ImageFormat, Limits, Rgba, RgbaImage};
use image_webp::{ColorType, EncoderParams, WebPDecoder, WebPEncoder};

use crate::{Bad, decode};

/// The only sizes of a file. A mailbox sees how many pieces a file has, and could tell well-known stickers by that.
pub const WEIGHTS: [usize; 3] = [64 << 10, 128 << 10, 256 << 10];
const HEAVIEST: usize = 256 << 10;
/// The sides, in pixels.
pub const SIDES: std::ops::RangeInclusive<u16> = 64..=512;
const FRAMES: usize = 100;
/// How long a frame may last and all of them together, in ms.
const FRAME_MS: std::ops::RangeInclusive<u32> = 20..=1000;
pub const LENGTH_MS: u32 = 5000;
/// The areas of all frames together: that is what the time of a decoder depends on.
const PIXELS: u32 = 6_553_600;

/// What a letter says of its sticker. Nothing in `ms`: it does not move.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Shape {
    pub width: u16,
    pub height: u16,
    pub ms: u32,
}

/// Whether the numbers a letter tells of its sticker are possible at all.
pub fn possible(size: u32, width: u16, height: u16, ms: u32) -> bool {
    WEIGHTS.contains(&(size as usize))
        && SIDES.contains(&width)
        && SIDES.contains(&height)
        && (ms == 0 || (2 * FRAME_MS.start()..=LENGTH_MS).contains(&ms))
}

/// What is left of a file that is being read.
pub(crate) struct Bits<'a>(pub &'a [u8]);

impl<'a> Bits<'a> {
    pub fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    /// Little endian, as everything in WebP.
    pub fn number(&mut self, bytes: usize) -> Option<u32> {
        Some(self.take(bytes)?.iter().rev().fold(0, |n, b| n << 8 | u32::from(*b)))
    }

    pub fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    /// A length and as many bytes.
    pub fn text(&mut self) -> Option<String> {
        let len = self.byte()?.into();
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    /// The next part must be of this kind. What fills it up to an even length must be a zero.
    fn part(&mut self, name: &[u8; 4]) -> Option<Bits<'a>> {
        let mut rest = Bits(self.0.strip_prefix(name)?);
        let len = usize::try_from(rest.number(4)?).ok()?;
        let inside = rest.take(len)?;
        (len.is_multiple_of(2) || rest.take(1)? == [0]).then_some(())?;
        // Only now: a part that was refused must not be passed over.
        self.0 = rest.0;
        Some(Bits(inside))
    }

    pub fn is(&mut self, bytes: &[u8]) -> Option<()> {
        self.0 = self.0.strip_prefix(bytes)?;
        Some(())
    }

    pub fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

/// Reads the parts of a file and every number in them, without decoding a pixel. The decoder checks little of this itself, and
/// panics when the size inside a frame is not that of its place.
pub fn check(raw: &[u8]) -> Option<Shape> {
    let mut file = Bits(raw);
    file.is(b"RIFF")?;
    let len = usize::try_from(file.number(4)?).ok()?;
    let mut inside = Bits(file.take(len)?);
    // The rest only makes the size one of the three.
    let weight = WEIGHTS.into_iter().find(|w| len + 8 <= *w)?;
    (raw.len() == weight && file.0.iter().all(|b| *b == 0)).then_some(())?;
    inside.is(b"WEBP")?;
    let mut head = inside.part(b"VP8X")?;
    // It moves and has transparent places, nothing else.
    head.is(&[0x12, 0, 0, 0])?;
    let (width, height) = (head.number(3)? + 1, head.number(3)? + 1);
    head.end()?;
    // Here already: with larger numbers the areas below would not fit theirs.
    let side = |n: u32| u16::try_from(n).ok().filter(|n| SIDES.contains(n));
    let (wide, high) = (side(width)?, side(height)?);
    // No ground, and it is up to the program how many times it is played.
    let mut ground = inside.part(b"ANIM")?;
    ground.is(&[0; 6])?;
    ground.end()?;
    let (mut frames, mut length, mut pixels, mut timed) = (0, 0, 0, true);
    while inside.end().is_none() {
        let mut frame = inside.part(b"ANMF")?;
        let (x, y) = (frame.number(3)? * 2, frame.number(3)? * 2);
        let (w, h) = (frame.number(3)? + 1, frame.number(3)? + 1);
        let ms = frame.number(3)?;
        // It takes the place of what was there and stays.
        frame.is(&[2])?;
        let whole = (x, y, w, h) == (0, 0, width, height);
        (x + w <= width && y + h <= height && (whole || frames > 0)).then_some(())?;
        frames += 1;
        length += ms;
        pixels += w * h;
        timed &= FRAME_MS.contains(&ms);
        (frames <= FRAMES && length <= LENGTH_MS && pixels <= PIXELS).then_some(())?;
        picture(&mut frame, w, h)?;
        frame.end()?;
    }
    (if frames == 1 { length == 0 } else { frames > 1 && timed }).then_some(())?;
    Some(Shape { width: wide, height: high, ms: length })
}

/// One picture of exactly this size, in either of the two forms.
fn picture(frame: &mut Bits<'_>, w: u32, h: u32) -> Option<()> {
    if let Some(mut exact) = frame.part(b"VP8L") {
        exact.is(&[0x2f])?;
        let bits = exact.number(4)?;
        let size = (bits & 0x3fff, bits >> 14 & 0x3fff, bits >> 29);
        return (size == (w - 1, h - 1, 0)).then_some(());
    }
    if let Some(mut alpha) = frame.part(b"ALPH") {
        let form = alpha.number(1)?;
        let (packed, known) = (form & 3, form >> 6 == 0 && form >> 4 & 3 <= 1);
        let plain = packed == 0 && alpha.0.len() == (w * h) as usize;
        (known && (plain || packed == 1)).then_some(())?;
    }
    let mut lossy = frame.part(b"VP8 ")?;
    let all = lossy.0.len();
    let tag = lossy.number(3)?;
    lossy.is(&[0x9d, 0x01, 0x2a])?;
    // A key frame, and a size without any scale.
    let size = (lossy.number(2)?, lossy.number(2)?);
    (tag & 1 == 0 && (tag >> 5) as usize + 10 <= all && size == (w, h)).then_some(())
}

/// A sticker that is being played. It passed every check, or there would be none.
pub struct Player {
    decoder: WebPDecoder<Cursor<Vec<u8>>>,
    canvas: Vec<u8>,
    width: u32,
    height: u32,
}

/// A picture to be laid over others: its colours are multiplied by the alpha already.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// How long it stays. Nothing: it does not move.
    pub ms: u32,
}

impl Player {
    /// `said` is what the letter told of it. A file not `known` yet is decoded whole first, one at a time in the whole program.
    pub fn open(raw: Vec<u8>, said: Shape, known: bool) -> Option<Self> {
        (check(&raw)? == said).then_some(())?;
        let (width, height) = (u32::from(said.width), u32::from(said.height));
        let canvas = vec![0; width as usize * height as usize * 4];
        let decoder = catch_unwind(|| WebPDecoder::new(Cursor::new(raw)).ok()).ok()??;
        let mut player = Self { decoder, canvas, width, height };
        let sound = player.decoder.dimensions() == (width, height)
            && player.decoder.output_buffer_size() == Some(player.canvas.len());
        sound.then_some(())?;
        if !known {
            static ONE: Mutex<()> = Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
            for _ in 0..player.decoder.num_frames() {
                player.read()?;
            }
            player.decoder.reset_animation();
        }
        Some(player)
    }

    pub fn rewind(&mut self) {
        self.decoder.reset_animation();
    }

    /// The next frame is in `canvas` then.
    fn read(&mut self) -> Option<u32> {
        let Self { decoder, canvas, .. } = self;
        catch_unwind(AssertUnwindSafe(|| decoder.read_frame(canvas).ok())).ok()?
    }

    /// The next frame no wider and no higher than `most`. `None` after the last one: the next is then the first again.
    pub fn next(&mut self, most: u32) -> Option<Frame> {
        let Some(ms) = self.read() else {
            self.rewind();
            return None;
        };
        let image = RgbaImage::from_raw(self.width, self.height, self.canvas.clone())?;
        let image = fitted(multiplied(image), most);
        Some(Frame { width: image.width(), height: image.height(), rgba: image.into_raw(), ms })
    }
}

fn multiplied(mut image: RgbaImage) -> RgbaImage {
    for Rgba([r, g, b, a]) in image.pixels_mut() {
        for c in [r, g, b] {
            *c = ((u16::from(*c) * u16::from(*a) + 127) / 255) as u8;
        }
    }
    image
}

fn divided(mut image: RgbaImage) -> RgbaImage {
    for Rgba([r, g, b, a]) in image.pixels_mut() {
        for c in [r, g, b] {
            // Nothing is left of the colour under a place that is not seen.
            let full = (u16::from(*c) * 255 + u16::from(*a) / 2).checked_div(u16::from(*a));
            *c = full.unwrap_or(0).min(255) as u8;
        }
    }
    image
}

/// Of multiplied colours: otherwise those that are not seen would shine through at the edges.
fn fitted(image: RgbaImage, most: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let long = w.max(h);
    if long <= most {
        return image;
    }
    let side = |n: u32| (n * most / long).max(1);
    resize(&image, side(w), side(h), FilterType::Triangle)
}

/// A frame and how long it stays.
pub type Shot = (RgbaImage, u32);

/// The sides that are tried one after another until the file is light enough.
const STILL: [u32; 4] = [512, 384, 256, 128];
const LIVELY: [u32; 4] = [320, 256, 192, 128];
/// Frames that change faster are put together: 20 a second are enough.
const SOON_MS: u32 = 50;
/// While they change faster, every second one goes before the sides become small.
const QUICK_MS: usize = 100;
/// How good a photograph looks, out of a hundred, and a frame of a film: there it is worth more to be larger.
const PHOTO: u8 = 75;
const FILM: u8 = 50;
/// The largest side of a moving source: a larger one becomes a still sticker.
const SOURCE: u32 = 2048;
/// A still one with more points is made smaller before anything else.
const MANY_POINTS: u64 = 25_000_000;

/// Makes a sticker of any picture: PNG, JPEG, WebP, GIF, also of moving ones. Only the pixels of it get into the file.
pub fn prepare(raw: &[u8]) -> Result<(Vec<u8>, Shape), Bad> {
    film(shots(raw)?, HEAVIEST)
}

/// The frames of any picture, no larger than a sticker needs them. The time of the only one is nothing.
pub fn shots(raw: &[u8]) -> Result<Vec<Shot>, Bad> {
    let moved = catch_unwind(AssertUnwindSafe(|| moving(raw))).map_err(|_| Bad::Input)??;
    let mut shots = match moved {
        Some(shots) => shots,
        None => {
            let mut image = decode(raw).ok_or(Bad::Input)?;
            // With four bytes for every point a large grey picture would take all the memory. But in one with transparent
            // places the colours of what nobody sees would get into what is seen.
            let points = u64::from(image.width()) * u64::from(image.height());
            if points > MANY_POINTS && !image.color().has_alpha() {
                image = image.thumbnail(SOURCE, SOURCE);
            } else if points * 4 > crate::MAX_DECODE {
                return Err(Bad::Input);
            }
            vec![(fitted(multiplied(image.into_rgba8()), STILL[0]), 0)]
        }
    };
    for (image, _) in &mut shots {
        *image = divided(std::mem::take(image));
    }
    Ok(shots)
}

/// Makes a sticker no heavier than `most` of frames of one size.
pub fn film(shots: Vec<Shot>, most: usize) -> Result<(Vec<u8>, Shape), Bad> {
    let size = shots.first().ok_or(Bad::Input)?.0.dimensions();
    let sound = |(image, _): &Shot| image.dimensions() == size;
    let ms = shots.iter().map(|(_, ms)| u64::from(*ms)).sum::<u64>();
    if size.0.min(size.1) == 0 || ms > LENGTH_MS.into() || !shots.iter().all(sound) {
        return Err(Bad::Input);
    }
    // What stays the same is one frame: a slowed film has many of them.
    let mut last = None;
    let mut shots = join(shots, |_, _, image| last.replace(image.clone()).as_ref() == Some(image));
    // A long one is several frames, as none may last over a second.
    if shots.windows(2).all(|two| matches!(two, [(a, _), (b, _)] if a == b)) {
        shots.truncate(1);
        shots.iter_mut().for_each(|(_, ms)| *ms = 0);
    }
    for (image, _) in &mut shots {
        *image = multiplied(std::mem::take(image));
    }
    loop {
        let quick = shots.len() > 1 && (ms as usize) < QUICK_MS * shots.len();
        let sides = if shots.len() > 1 { LIVELY } else { STILL };
        // With fewer than four there is nothing to leave out.
        let first = if quick && shots.len() >= 4 { 2 } else { sides.len() };
        for side in sides.into_iter().take(first) {
            let fit = |(image, ms): &Shot| (divided(framed(fitted(image.clone(), side))), *ms);
            let shots: Vec<Shot> = shots.iter().map(fit).collect();
            if let Some(file) = write(&shots, most) {
                let shape = check(&file).ok_or(Bad::Input)?;
                return Ok((file, shape));
            }
        }
        let many = shots.len();
        if many < 4 {
            return Err(Bad::TooLarge);
        }
        // Every second frame gives its time to the one before, unless together they would last too long.
        shots = join(shots, |n, _, _| n % 2 == 1);
        if shots.len() == many {
            return Err(Bad::TooLarge);
        }
    }
}

/// Puts a frame together with the one before it where `into` says so: the picture that is there for longer stays. `into` gets
/// the number of the frame, the time of the one before and the frame.
fn join(
    shots: impl IntoIterator<Item = Shot>,
    mut into: impl FnMut(usize, u32, &RgbaImage) -> bool,
) -> Vec<Shot> {
    let mut all: Vec<Shot> = Vec::new();
    for (n, (image, ms)) in shots.into_iter().enumerate() {
        let joins = into(n, all.last().map_or(0, |(_, ms)| *ms), &image);
        match all.last_mut() {
            Some((before, last)) if joins && *last + ms <= *FRAME_MS.end() => {
                if ms > *last {
                    *before = image;
                }
                *last += ms;
            }
            _ => all.push((image, ms)),
        }
    }
    all
}

/// The frames of a picture of a kind that can move.
fn source(raw: &[u8]) -> Option<Frames<'_>> {
    let (cursor, mut limits) = (Cursor::new(raw), Limits::default());
    limits.max_image_width = Some(SOURCE);
    limits.max_image_height = Some(SOURCE);
    limits.max_alloc = Some(64 << 20);
    Some(match image::guess_format(raw).ok()? {
        ImageFormat::Gif => {
            let mut gif = GifDecoder::new(cursor).ok()?;
            gif.set_limits(limits).ok()?;
            gif.into_frames()
        }
        ImageFormat::Png => {
            let png = PngDecoder::with_limits(cursor, limits).ok()?;
            png.is_apng().ok().filter(|moves| *moves)?;
            png.apng().ok()?.into_frames()
        }
        ImageFormat::WebP => {
            let mut webp = Moving::new(cursor).ok()?;
            webp.set_limits(limits).ok()?;
            webp.has_animation().then_some(webp)?.into_frames()
        }
        _ => return None,
    })
}

/// A picture that moves, already small. Nothing: it is a still one, and may be larger.
fn moving(raw: &[u8]) -> Result<Option<Vec<Shot>>, Bad> {
    let Some(mut frames) = source(raw) else { return Ok(None) };
    let (least, most) = (*FRAME_MS.start(), *FRAME_MS.end());
    let (mut left, mut all, mut read) = (LENGTH_MS, Vec::<Shot>::new(), 0);
    while left >= least
        && let Some(frame) = frames.next()
    {
        // A damaged one is not passed off as a shorter one.
        let frame = frame.map_err(|_| Bad::Input)?;
        read += 1;
        let (num, den) = frame.delay().numer_denom_ms();
        let ms = match num / den.max(1) {
            // As browsers do: such a time means that nobody has thought of it.
            ..=10 => 100,
            ms => ms,
        };
        let ms = ms.min(left);
        left -= ms;
        let image = fitted(multiplied(frame.into_buffer()), LIVELY[0]);
        match all.last_mut() {
            // Of two short ones the picture that is there for longer stays.
            Some((before, last)) if ms.max(*last) < SOON_MS => {
                if ms > *last {
                    *before = image;
                }
                *last += ms;
            }
            // Too short for a frame: its time goes to the next one, which is there for longer.
            Some(last) if last.1 < least => *last = (image, last.1 + ms),
            _ => all.push((image, ms)),
        }
    }
    // What is left at the end of a quick one may be too short as well.
    if all.last().is_some_and(|(_, ms)| *ms < least) {
        all.pop();
    }
    if read < 2 {
        return Ok(None);
    }
    // Of several only one is there for long enough to be seen.
    if let [(_, ms)] = &mut all[..] {
        *ms = 0;
        return Ok(Some(all));
    }
    // No frame lasts over a second, so a longer one is several.
    let parts = |(image, ms): Shot| {
        let count = ms.div_ceil(most);
        (0..count).map(move |n| (image.clone(), ms / count + u32::from(n < ms % count)))
    };
    Ok(Some(all.into_iter().flat_map(parts).collect()))
}

/// Transparent places around a picture that is too narrow.
fn framed(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    let least = u32::from(*SIDES.start());
    if w.min(h) >= least {
        return image;
    }
    let mut all = RgbaImage::new(w.max(least), h.max(least));
    let (x, y) = ((all.width() - w) / 2, (all.height() - h) / 2);
    overlay(&mut all, &image, x.into(), y.into());
    all
}

/// The file, unless there is too much in it.
fn write(shots: &[Shot], most: usize) -> Option<Vec<u8>> {
    (shots.len() <= FRAMES).then_some(())?;
    let (first, _) = shots.first()?;
    // Drawings are lighter without loss, photographs with it. A single picture loses nothing if that makes no other weight.
    let unit = if shots.len() > 1 { 1 } else { WEIGHTS[0] };
    let lossy = Some(if shots.len() > 1 { FILM } else { PHOTO });
    let weight = |quality| Some((AROUND + encoded(first, quality)?.len()).div_ceil(unit));
    let exact = weight(None)? <= weight(lossy)?;
    // A film may begin with an empty picture, which says nothing about the rest.
    exact.then(|| packed(shots, most, None)).flatten().or_else(|| packed(shots, most, lossy))
}

/// What a file of one picture has besides it.
const AROUND: usize = 68;

fn packed(shots: &[Shot], most: usize, quality: Option<u8>) -> Option<Vec<u8>> {
    let (width, height) = shots.first()?.0.dimensions();
    let (mut frames, mut before, mut pixels) = (Vec::new(), None, 0);
    for (image, ms) in shots {
        let (x, y, w, h) = match before.replace(image) {
            Some(before) => changed(before, image),
            None => (0, 0, width, height),
        };
        pixels += w * h;
        let picture = encoded(&crop_imm(image, x, y, w, h).to_image(), quality)?;
        let numbers = [x / 2, y / 2, w - 1, h - 1, *ms];
        let head = numbers.iter().flat_map(|n| n.to_le_bytes().into_iter().take(3));
        let frame: Vec<u8> = head.chain([2]).chain(picture).collect();
        frames.extend(part(b"ANMF", &frame));
        if pixels > PIXELS || frames.len() > most {
            return None;
        }
    }
    let size = [width - 1, height - 1];
    let size = size.iter().flat_map(|n| n.to_le_bytes().into_iter().take(3));
    let head: Vec<u8> = [0x12, 0, 0, 0].into_iter().chain(size).collect();
    let inside = [b"WEBP", &part(b"VP8X", &head)[..], &part(b"ANIM", &[0; 6]), &frames].concat();
    let mut file = part(b"RIFF", &inside);
    file.resize(WEIGHTS.into_iter().find(|w| file.len() <= *w && *w <= most)?, 0);
    Some(file)
}

fn part(name: &[u8; 4], inside: &[u8]) -> Vec<u8> {
    let len = (inside.len() as u32).to_le_bytes();
    let filled: &[u8] = if inside.len().is_multiple_of(2) { &[] } else { &[0] };
    [&name[..], &len, inside, filled].concat()
}

/// The least place that holds everything new. Its corner is even, there is no other way to write it.
fn changed(before: &RgbaImage, now: &RgbaImage) -> (u32, u32, u32, u32) {
    let other = before.enumerate_pixels().zip(now.pixels()).filter(|((.., a), b)| a != b);
    let (mut from, mut to) = ((u32::MAX, u32::MAX), (0, 0));
    for ((x, y, _), _) in other {
        from = (from.0.min(x), from.1.min(y));
        to = (to.0.max(x), to.1.max(y));
    }
    if from.0 == u32::MAX {
        return (0, 0, 1, 1);
    }
    let (x, y) = (from.0 & !1, from.1 & !1);
    (x, y, to.0 + 1 - x, to.1 + 1 - y)
}

/// The clear places get the mean colour of the rest: a leap at their edges would weigh more than what is seen, and shine
/// through.
fn evened(mut image: RgbaImage) -> RgbaImage {
    let (mut sum, mut count) = ([0; 3], 0);
    for Rgba([r, g, b, _]) in image.pixels().filter(|p| p.0[3] > 0) {
        sum.iter_mut().zip([r, g, b]).for_each(|(all, c)| *all += u64::from(*c));
        count += 1;
    }
    let [r, g, b] = sum.map(|all| (all / count.max(1)) as u8);
    image.pixels_mut().filter(|p| p.0[3] == 0).for_each(|p| *p = Rgba([r, g, b, 0]));
    image
}

/// The parts of a WebP that hold the picture itself, without loss or with it.
fn encoded(image: &RgbaImage, quality: Option<u8>) -> Option<Vec<u8>> {
    let even = quality.map(|_| evened(image.clone()));
    let image = even.as_ref().unwrap_or(image);
    let mut out = Vec::new();
    let mut encoder = WebPEncoder::new(&mut out);
    let mut params = EncoderParams::default();
    (params.use_lossy, params.lossy_quality) = (quality.is_some(), quality.unwrap_or(0));
    encoder.set_params(params);
    encoder.encode(image, image.width(), image.height(), ColorType::Rgba8).ok()?;
    let mut file = Bits(out.get(12..)?);
    let mut picture = Vec::new();
    while file.end().is_none() {
        let name = file.0.first_chunk()?;
        let inside = file.part(name)?;
        if [b"ALPH", b"VP8 ", b"VP8L"].contains(&name) {
            picture.extend(part(name, inside.0));
        }
    }
    Some(picture)
}

#[cfg(test)]
#[path = "sticker_tests.rs"]
mod tests;
