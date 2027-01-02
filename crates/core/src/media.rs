//! §10: photos and voice. Only a newly created file goes out: no EXIF, no coordinates, no camera name. Pictures from others are
//! parsed by safe Rust with size limits.

use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::imageops::FilterType;
use image::{
    DynamicImage, ImageBuffer, ImageDecoder, ImageFormat, ImageReader, Limits, Pixel, Rgba,
    imageops,
};
use zeroize::Zeroizing;

use crate::client::{ClientError, Result};
use crate::files::SMALL;
use crate::model::Kind;

const MAX_SIDE: u32 = 2048;
/// While it is being changed a photo is larger than what is sent: something has to be left after a cut.
const DRAFT_SIDE: u32 = 3072;
/// The side of the photo of a person.
pub const FACE: u16 = 512;

pub const VOICE_RATE: u32 = 16_000;
/// 20 ms.
pub const VOICE_FRAME: usize = 320;
const FRAME_MS: u32 = 20;
const VOICE_BITS: i32 = 16_000;
const MAX_VOICE_FRAMES: usize = 5 * 60 * 50;
/// The longest recording that can be sent, in samples.
pub const MAX_SAMPLES: usize = MAX_VOICE_FRAMES * VOICE_FRAME;
/// Bigger than a shot of any good camera.
pub const MAX_PICTURE: usize = 64 << 20;

/// A file a person has picked, unless it is bigger than `max` bytes: otherwise it would take all the memory.
pub fn read_most(path: &Path, max: usize) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    // Counts what was really read: the declared size may be wrong.
    let file = crate::files::open_file(path)?;
    file.take(max as u64 + 1).read_to_end(&mut raw).map_err(crate::files::disk)?;
    if raw.len() > max { Err(ClientError::TooLarge) } else { Ok(raw) }
}

/// Any picture of the person themselves.
fn decode(raw: &[u8]) -> Result<DynamicImage> {
    msgr_pack::decode(raw).ok_or(ClientError::BadInput)
}

/// A photo from somebody. Ours are always JPEG: the decoders of other forms are none of a stranger's business, and that of
/// animated WebP panics on a file made for it.
fn received(raw: &[u8]) -> Result<DynamicImage> {
    let reader = ImageReader::with_format(Cursor::new(raw), ImageFormat::Jpeg);
    msgr_pack::pixels(reader, MAX_SIDE).ok_or(ClientError::BadInput)
}

/// Prepares a photo for sending: rotation, downscaling, a new JPEG without metadata.
pub fn prepare_photo(raw: &[u8]) -> Result<(Vec<u8>, Kind)> {
    ready(on_paper(decode(raw)?))
}

/// The same for a photo that has been changed on the screen.
pub fn prepare_picture(changed: Picture) -> Result<(Vec<u8>, Kind)> {
    let rgba = image::RgbaImage::from_raw(changed.width, changed.height, changed.rgba);
    ready(on_paper(rgba.ok_or(ClientError::BadInput)?.into()))
}

fn ready(mut image: DynamicImage) -> Result<(Vec<u8>, Kind)> {
    if image.width().min(image.height()) == 0 {
        return Err(ClientError::BadInput);
    }
    if image.width().max(image.height()) > MAX_SIDE {
        image = image.resize(MAX_SIDE, MAX_SIDE, FilterType::Triangle);
    }
    let side = |n: u32| u16::try_from(n).map_err(|_| ClientError::Internal);
    let kind = Kind::Photo { width: side(image.width())?, height: side(image.height())? };
    Ok((to_jpeg(&image, SMALL)?, kind))
}

/// The middle of a picture for the photo of a person: `FACE` × `FACE`, JPEG without metadata.
pub fn prepare_face(raw: &[u8]) -> Result<Vec<u8>> {
    let small = match on_paper(decode(raw)?) {
        DynamicImage::ImageRgb8(image) => middle(&image).into(),
        image => middle(&image.into_rgba8()).into(),
    };
    to_jpeg(&small, 64 << 10)
}

/// The middle square is only looked at: cut out, it could take as much memory as the whole picture once more. And a long
/// strip made as high as the photo would take gigabytes.
fn middle<P>(image: &ImageBuffer<P, Vec<u8>>) -> ImageBuffer<P, Vec<u8>>
where
    P: Pixel<Subpixel = u8> + 'static,
{
    let (width, height) = image.dimensions();
    let (least, side) = (width.min(height), u32::from(FACE));
    let square = imageops::crop_imm(image, (width - least) / 2, (height - least) / 2, least, least);
    imageops::resize(&*square, side, side, FilterType::Triangle)
}

/// JPEG has no transparency: without white paper beneath, colours that were rubbed out would show again. Before the picture
/// is made smaller: afterwards they would shine through at the edges.
fn on_paper(image: DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return image;
    }
    let mut image = image.into_rgba8();
    for Rgba([r, g, b, a]) in image.pixels_mut() {
        let (full, paper) = (u16::from(*a), 255 * (255 - u16::from(*a)));
        for c in [r, g, b] {
            *c = ((u16::from(*c) * full + paper) / 255) as u8;
        }
        *a = 255;
    }
    image.into()
}

/// Whether this is what `prepare_face` makes: one plain JPEG of that size and nothing else in the file. Somebody else's
/// program could send anything, and it is looked at here before anybody sees it.
pub fn is_face(raw: &[u8]) -> bool {
    // Without a look at the kind by itself: the decoders of other pictures are not even asked.
    let decode = || {
        let mut decoder = JpegDecoder::new(Cursor::new(raw)).ok()?;
        let mut limits = Limits::default();
        limits.max_alloc = Some(8 << 20);
        (decoder.dimensions() == (FACE.into(), FACE.into())).then_some(())?;
        decoder.set_limits(limits).ok()?;
        DynamicImage::from_decoder(decoder).ok()
    };
    // A mistake in the decoder must not take the program with it.
    let image = || catch_unwind(AssertUnwindSafe(decode)).ok().flatten();
    bare(raw).is_some() && matches!(image(), Some(DynamicImage::ImageRgb8(_)))
}

/// A baseline JPEG with nothing but what it takes to draw it: no notes, no place, no preview, no other picture behind it.
fn bare(raw: &[u8]) -> Option<()> {
    let mut rest = raw.strip_prefix(&[0xff, 0xd8])?;
    loop {
        let (&[0xff, marker, a, b], _) = rest.split_first_chunk()? else { return None };
        let len = usize::from(u16::from_be_bytes([a, b]));
        match marker {
            // The head of a JFIF file, in its place and without the small picture it could hold.
            0xe0 if rest.len() + 2 == raw.len()
                && len == 16
                && rest.get(4..9)? == b"JFIF\0"
                && rest.get(16..18)? == [0, 0] => {}
            0xc0 | 0xc4 | 0xdb | 0xda => {}
            _ => return None,
        }
        rest = rest.get(len.checked_add(2)?..)?;
        if marker == 0xda {
            // In the picture itself this byte is always followed by zero.
            let end = rest.array_windows().position(|[a, b]| *a == 0xff && *b != 0)?;
            return (rest.get(end..)? == [0xff, 0xd9]).then_some(());
        }
    }
}

fn to_jpeg(image: &image::DynamicImage, most: usize) -> Result<Vec<u8>> {
    let rgb = image.to_rgb8();
    for quality in [82, 65, 45, 25] {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, quality)
            .encode_image(&rgb)
            .map_err(|_| ClientError::Internal)?;
        if out.len() <= most {
            return Ok(out);
        }
    }
    Err(ClientError::TooLarge)
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// RGBA, 4 bytes per pixel, no padding.
    pub rgba: Vec<u8>,
}

/// A received photo, to be shown.
pub fn open_photo(raw: &[u8]) -> Result<Picture> {
    let rgba = received(raw)?.into_rgba8();
    Ok(Picture { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

/// A photo of our own as it is before it is changed and sent, turned the way it was taken.
pub fn draft_photo(raw: &[u8]) -> Result<Picture> {
    let image = on_paper(decode(raw)?);
    let fits = image.width().max(image.height()) <= DRAFT_SIDE;
    let side = DRAFT_SIDE;
    let image = if fits { image } else { image.resize(side, side, FilterType::Triangle) };
    let rgba = image.into_rgba8();
    Ok(Picture { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

/// A smaller one for a list, where many of them are kept in memory at once.
pub fn preview_photo(raw: &[u8], side: u32) -> Result<Picture> {
    let image = received(raw)?;
    let fits = image.width().max(image.height()) <= side;
    let rgba = if fits { image } else { image.thumbnail(side, side) }.into_rgba8();
    Ok(Picture { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

/// Voice compressed while it is being spoken: mono, 16 kHz. The bit rate is constant, otherwise the size
/// would tell what the speech is like.
pub struct Speech {
    encoder: opus::Encoder,
    /// Less than a frame, waits for the rest.
    rest: Vec<i16>,
    frames: usize,
}

impl Speech {
    pub fn new() -> Result<Self> {
        let bad = |_| ClientError::Internal;
        let voip = opus::Application::Voip;
        let mut encoder =
            opus::Encoder::new(VOICE_RATE, opus::Channels::Mono, voip).map_err(bad)?;
        encoder.set_bitrate(opus::Bitrate::Bits(VOICE_BITS)).map_err(bad)?;
        encoder.set_vbr(false).map_err(bad)?;
        Ok(Self { encoder, rest: Vec::new(), frames: 0 })
    }

    /// The next bytes of the file. `TooLarge` once the longest message is over.
    pub fn add(&mut self, samples: &[i16]) -> Result<Vec<u8>> {
        self.rest.extend_from_slice(samples);
        let whole = self.rest.len() / VOICE_FRAME * VOICE_FRAME;
        let ready: Vec<i16> = self.rest.drain(..whole).collect();
        let mut out = Vec::new();
        let mut packet = [0; 255];
        for frame in ready.as_chunks::<VOICE_FRAME>().0 {
            if self.frames == MAX_VOICE_FRAMES {
                // The end of what fits is not lost: the next call says that it is over.
                return if out.is_empty() { Err(ClientError::TooLarge) } else { Ok(out) };
            }
            self.frames += 1;
            let n = self.encoder.encode(frame, &mut packet).map_err(|_| ClientError::Internal)?;
            out.push(u8::try_from(n).map_err(|_| ClientError::Internal)?);
            out.extend_from_slice(packet.get(..n).unwrap_or_default());
        }
        Ok(out)
    }

    /// The last frame, filled up with silence.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let short = self.rest.len().next_multiple_of(VOICE_FRAME) - self.rest.len();
        self.add(&vec![0; short])
    }
}

/// Packs a whole recording.
pub fn encode_voice(samples: &[i16]) -> Result<(Vec<u8>, Kind)> {
    if samples.is_empty() || samples.len() > MAX_SAMPLES {
        return Err(ClientError::TooLarge);
    }
    let mut speech = Speech::new()?;
    let mut out = speech.add(samples)?;
    out.extend(speech.finish()?);
    let ms = u32::try_from(samples.len() as u64 * 1000 / u64::from(VOICE_RATE)).unwrap_or(0);
    Ok((out, Kind::Voice { ms }))
}

/// The part of a voice message between two moments. Frames are taken as they are, not compressed again.
pub fn trim_voice(raw: &[u8], from_ms: u32, to_ms: u32) -> Result<(Vec<u8>, Kind)> {
    let (mut out, mut at, mut ms, mut rest) = (Vec::new(), 0, 0, raw);
    while let Some((len, tail)) = rest.split_first() {
        // A recording cut off by a crash may end in the middle of a frame.
        let Some((packet, tail)) = tail.split_at_checked(usize::from(*len)) else { break };
        rest = tail;
        if at >= from_ms && at < to_ms {
            out.push(*len);
            out.extend_from_slice(packet);
            ms += FRAME_MS;
        }
        at += FRAME_MS;
    }
    if out.is_empty() { Err(ClientError::BadInput) } else { Ok((out, Kind::Voice { ms })) }
}

pub fn decode_voice(raw: &[u8]) -> Result<Zeroizing<Vec<i16>>> {
    let mut decoder =
        opus::Decoder::new(VOICE_RATE, opus::Channels::Mono).map_err(|_| ClientError::Internal)?;
    let (mut frames, mut rest) = (0, raw);
    while let Some((len, tail)) = rest.split_first() {
        rest = tail.get(usize::from(*len)..).ok_or(ClientError::BadInput)?;
        frames += 1;
    }
    if frames * VOICE_FRAME > MAX_SAMPLES {
        return Err(ClientError::TooLarge);
    }
    // All at once: a vector that grows leaves pieces of the sound behind.
    let mut out = Zeroizing::new(Vec::with_capacity(frames * VOICE_FRAME));
    rest = raw;
    while let Some((len, tail)) = rest.split_first() {
        let (packet, tail) =
            tail.split_at_checked(usize::from(*len)).ok_or(ClientError::BadInput)?;
        rest = tail;
        // A packet of another duration does not fit into a 20 ms buffer, and the decoder returns an error.
        let mut frame = Zeroizing::new([0; VOICE_FRAME]);
        let n = decoder.decode(packet, &mut frame[..], false).map_err(|_| ClientError::BadInput)?;
        // A shorter one fits, but then the length on the screen would be wrong.
        if n != VOICE_FRAME {
            return Err(ClientError::BadInput);
        }
        out.extend_from_slice(&frame[..]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 40×20 JPEG with EXIF: orientation 6 (90° to the right), camera and coordinates.
    fn photo_with_exif() -> Vec<u8> {
        let img = image::RgbImage::from_fn(40, 20, |x, _| {
            if x < 20 { image::Rgb([250, 0, 0]) } else { image::Rgb([0, 0, 250]) }
        });
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 95).encode_image(&img).unwrap();
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        // Make = "SECRETCAM\0" at offset 38; Orientation = 6.
        tiff.extend(b"\x0f\x01\x02\0\x0a\0\0\0\x26\0\0\0");
        tiff.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0");
        tiff.extend([0; 4]);
        tiff.extend(b"SECRETCAM\0");
        let body = [b"Exif\0\0", &tiff[..]].concat();
        let len = (body.len() as u16 + 2).to_be_bytes();
        [&jpeg[..2], &[0xff, 0xe1], &len, &body, &jpeg[2..]].concat()
    }

    #[test]
    fn a_file_that_never_ends_is_not_read_whole() {
        let (dir, ..) = crate::testkit::setup("endless");
        let path = dir.0.join("big");
        std::fs::File::create(&path).unwrap().set_len(1 << 33).unwrap();
        assert_eq!(read_most(&path, 1000).err(), Some(ClientError::TooLarge));
        assert_eq!(read_most(Path::new("/dev/zero"), 1000).err(), Some(ClientError::NotFound));
        assert_eq!(read_most(Path::new("/nowhere"), 9).err(), Some(ClientError::NotFound));
    }

    #[test]
    fn a_photo_is_changed_as_it_was_taken() {
        let draft = draft_photo(&photo_with_exif()).unwrap();
        assert_eq!((draft.width, draft.height), (20, 40), "turned already");
        let top = draft.rgba.iter().take(3).copied().collect::<Vec<_>>();
        let (sent, kind) = prepare_picture(draft).unwrap();
        assert_eq!(kind, Kind::Photo { width: 20, height: 40 });
        let shown = open_photo(&sent).unwrap();
        assert!(top.iter().zip(&shown.rgba).all(|(a, b)| a.abs_diff(*b) < 12), "{top:?}");
        let mut big = Vec::new();
        let wide = image::RgbImage::new(4000, 100);
        JpegEncoder::new_with_quality(&mut big, 50).encode_image(&wide).unwrap();
        let draft = draft_photo(&big).unwrap();
        assert_eq!((draft.width, draft.height), (3072, 77));
        assert_eq!(prepare_picture(draft).unwrap().1, Kind::Photo { width: 2048, height: 51 });
        for (width, height, len) in [(2, 2, 15), (0, 0, 0)] {
            let bad = Picture { width, height, rgba: vec![0; len] };
            assert_eq!(prepare_picture(bad).err(), Some(ClientError::BadInput));
        }
        assert_eq!(draft_photo(b"no").err(), Some(ClientError::BadInput));
    }

    #[test]
    fn metadata_is_gone_but_rotation_is_kept() {
        let source = photo_with_exif();
        let has = |data: &[u8], s: &[u8]| data.windows(s.len()).any(|w| w == s);
        assert!(has(&source, b"SECRETCAM"));
        let (out, kind) = prepare_photo(&source).unwrap();
        assert_eq!(kind, Kind::Photo { width: 20, height: 40 }, "rotation applied");
        for tag in [&b"SECRETCAM"[..], b"Exif", b"\xff\xe1"] {
            assert!(!has(&out, tag));
        }
        let small = preview_photo(&out, 10).unwrap();
        assert_eq!((small.width, small.height, small.rgba.len()), (5, 10, 200));
        let shown = open_photo(&out).unwrap();
        assert_eq!((shown.width, shown.height), (20, 40));
        assert!(shown.rgba[0] > 200 && shown.rgba[2] < 60, "red on top");
        assert!(shown.rgba[shown.rgba.len() - 2] > 200, "blue at the bottom");
    }

    #[test]
    fn only_a_bare_photo_of_its_size_is_a_face() {
        let square = |side| {
            DynamicImage::from(image::RgbImage::from_fn(side, side, |x, y| {
                image::Rgb([x as u8, y as u8, (x * y) as u8])
            }))
        };
        let png = |image: &DynamicImage| {
            let mut out = Vec::new();
            image.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        let face = prepare_face(&png(&square(700))).unwrap();
        assert!(is_face(&face));
        // Notes of any kind before the picture, another one after it, a cut, another size, another format, no colours.
        let with = |kind: u8| [&face[..2], &[0xff, kind, 0, 6], b"note", &face[2..]].concat();
        for kind in [0xe1, 0xe2, 0xec, 0xee, 0xfe] {
            assert!(open_photo(&with(kind)).is_ok() && !is_face(&with(kind)), "{kind:x}");
        }
        // Neither is a head that says it is one but holds something else, stands twice or not in its place.
        let head = &face[2..20];
        assert_eq!(&head[..4], [0xff, 0xe0, 0, 16]);
        assert!(!is_face(&[&face[..2], head, &face[2..]].concat()));
        for at in [6, 18] {
            let mut other = face.clone();
            other[at] ^= 1;
            assert!(!is_face(&other), "{at}");
        }
        assert!(!is_face(&[&face[..], &face].concat()) && !is_face(&[&face[..], b"\0"].concat()));
        assert!(!is_face(&face[..face.len() / 2]) && !is_face(&face[..face.len() - 2]));
        assert!(!is_face(&to_jpeg(&square(511), SMALL).unwrap()));
        assert!(!is_face(&png(&square(512))) && !is_face(&[]));
        let mut gray = Vec::new();
        JpegEncoder::new(&mut gray).encode_image(&square(512).to_luma8()).unwrap();
        assert!(!is_face(&gray));
        for at in (2..face.len()).step_by(97) {
            let mut torn = face.clone();
            torn[at] ^= 0x55;
            is_face(&torn);
        }
    }

    #[test]
    fn transparent_becomes_white_and_keeps_nothing_hidden() {
        let hidden = image::RgbaImage::from_fn(40, 40, |x, _| {
            image::Rgba(if x < 20 { [200, 0, 0, 0] } else { [0, 0, 0, 255] })
        });
        let mut png = Vec::new();
        hidden.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let shown = open_photo(&prepare_photo(&png).unwrap().0).unwrap();
        assert!(shown.rgba[..3].iter().all(|c| *c > 240), "{:?}", &shown.rgba[..3]);
        assert!(shown.rgba[39 * 4..39 * 4 + 3].iter().all(|c| *c < 15), "black stays black");
        // Made smaller, the edge between the two is grey: nothing of the red shines through.
        let side = DRAFT_SIDE + 1001;
        let wide = image::RgbaImage::from_fn(side, 8, |x, _| {
            image::Rgba(if x % 7 < 4 { [200, 0, 0, 0] } else { [0, 0, 0, 255] })
        });
        png.clear();
        wide.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let draft = draft_photo(&png).unwrap();
        assert_eq!(draft.width, DRAFT_SIDE);
        assert!(draft.rgba.as_chunks().0.iter().all(|[r, g, b, a]| r == g && g == b && *a == 255));
    }

    #[test]
    fn large_and_hostile_pictures() {
        let big = DynamicImage::new_rgb8(5000, 100);
        let mut png = Vec::new();
        big.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert_eq!(prepare_photo(&png).unwrap().1, Kind::Photo { width: 2048, height: 41 });
        assert!(open_photo(&png).is_err(), "the recipient does not accept big ones");
        for bad in [&b""[..], b"\xff\xd8\xff", b"GIF89a", &png[..100]] {
            assert!(prepare_photo(bad).is_err());
        }
        // A PNG bomb: the header promises 60000×60000.
        let mut bomb = png.clone();
        bomb[16..24].copy_from_slice(&[0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60]);
        assert!(prepare_photo(&bomb).is_err());
    }

    #[test]
    fn voice_round_trip_has_constant_size() {
        let tone = |f: f32| -> Vec<i16> {
            (0..VOICE_RATE).map(|i| ((i as f32 * f).sin() * 9000.0) as i16).collect()
        };
        let (loud, kind) = encode_voice(&tone(0.2)).unwrap();
        let (quiet, _) = encode_voice(&vec![0; VOICE_RATE as usize]).unwrap();
        assert_eq!(kind, Kind::Voice { ms: 1000 });
        assert_eq!(loud.len(), quiet.len(), "silence is no shorter than speech");
        assert_eq!(loud.len(), 50 * 41);
        let back = decode_voice(&loud).unwrap();
        assert_eq!(back.len(), VOICE_RATE as usize);
        let energy = |s: &[i16]| s.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        let ratio = energy(&back) / energy(&tone(0.2));
        assert!((0.5..1.5).contains(&ratio), "{ratio}");
        assert!(decode_voice(&loud[..loud.len() - 1]).is_err());
        let half = (opus::Encoder::new(VOICE_RATE, opus::Channels::Mono, opus::Application::Voip)
            .unwrap())
        .encode_vec(&[0; VOICE_FRAME / 2], 100)
        .unwrap();
        assert!(
            decode_voice(&[&[half.len() as u8], &half[..]].concat()).is_err(),
            "a half of a frame"
        );
        assert!(encode_voice(&[]).is_err());
    }

    #[test]
    fn voice_grows_as_it_is_spoken_and_is_cut_without_loss() {
        // Two seconds and a part of a frame.
        let samples: Vec<i16> = (0..VOICE_RATE * 2 + 90).map(|i| (i % 300) as i16 * 40).collect();
        let (whole, _) = encode_voice(&samples).unwrap();
        let mut speech = Speech::new().unwrap();
        let mut live: Vec<u8> = samples.chunks(777).flat_map(|c| speech.add(c).unwrap()).collect();
        live.extend(speech.finish().unwrap());
        assert_eq!((live.len(), speech.finish().unwrap().len()), (101 * 41, 0));
        assert_eq!(live, whole);
        // The middle, the end that was not written to its end, and nothing at all.
        let (part, kind) = trim_voice(&whole, 500, 1500).unwrap();
        assert_eq!((part.len(), kind), (50 * 41, Kind::Voice { ms: 1000 }));
        assert_eq!(part, whole[25 * 41..75 * 41]);
        let (torn, kind) = trim_voice(&whole[..99 * 41 + 7], 0, u32::MAX).unwrap();
        assert_eq!((torn.len(), kind), (99 * 41, Kind::Voice { ms: 1980 }));
        assert!(decode_voice(&torn).is_ok());
        for nothing in [trim_voice(&whole, 900, 900), trim_voice(&[], 0, 9), trim_voice(&[9], 0, 9)]
        {
            assert!(nothing.is_err());
        }
        let minute = vec![0; VOICE_RATE as usize * 60];
        let mut speech = Speech::new().unwrap();
        for _ in 0..4 {
            speech.add(&minute).unwrap();
        }
        let long = speech.add(&[&minute[..], &minute[..VOICE_FRAME * 7]].concat()).unwrap();
        assert_eq!(long.len(), 50 * 60 * 41);
        assert_eq!(speech.add(&minute).err(), Some(ClientError::TooLarge));
    }
}
