use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, DynamicImage};

use super::*;

/// A ball that goes from left to right. `noise` makes it a photograph.
fn ball(side: u32, n: u32, noise: bool) -> RgbaImage {
    let at = (side / 4 + n * side / 40, side / 2);
    RgbaImage::from_fn(side, side, |x, y| {
        let inside = x.abs_diff(at.0).pow(2) + y.abs_diff(at.1).pow(2) < (side / 5).pow(2);
        let grain =
            |k: u32| ((x * 7919) ^ (y * 104_729) ^ (n * k)).wrapping_mul(2_654_435_761) >> 26;
        match (inside, noise) {
            (_, true) => Rgba([grain(3) as u8 + 90, grain(5) as u8 + 20, 60, 255]),
            (true, _) => Rgba([230, 40, 60, 255]),
            // Something is hidden under the clear place.
            (false, _) => Rgba([1, 2, 3, 0]),
        }
    })
}

fn gif(side: u32, frames: u32, ms: u32, noise: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = GifEncoder::new_with_speed(&mut out, 30);
    encoder.set_repeat(Repeat::Infinite).unwrap();
    let delay = Delay::from_numer_denom_ms(ms, 1);
    let frame = |n| image::Frame::from_parts(ball(side, n, noise), 0, 0, delay);
    encoder.encode_frames((0..frames).map(frame)).unwrap();
    drop(encoder);
    out
}

fn png(image: RgbaImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    DynamicImage::from(image).write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn frames(file: &[u8]) -> Vec<Frame> {
    let mut player = Player::open(file.to_vec(), check(file).unwrap(), false).unwrap();
    let all: Vec<Frame> = std::iter::from_fn(|| player.next(512)).collect();
    // And again from the beginning.
    assert_eq!(player.next(512).unwrap().rgba, all[0].rgba);
    all
}

#[test]
fn every_picture_becomes_the_same_strict_file() {
    let (still, kind) = prepare(&png(ball(700, 0, false))).unwrap();
    assert_eq!((still.len(), kind), (WEIGHTS[0], Shape { width: 512, height: 512, ms: 0 }));
    let shown = frames(&still);
    assert_eq!((shown.len(), shown[0].width, shown[0].ms), (1, 512, 0));
    assert_eq!(shown[0].rgba[..4], [0; 4], "nothing is left under a clear place");
    let middle = (256 * 512 + 128) * 4;
    assert_eq!(shown[0].rgba[middle..middle + 4], [230, 40, 60, 255]);
    let mut player = Player::open(still, kind, true).unwrap();
    let small = player.next(160).unwrap();
    assert_eq!((small.width, small.height, small.rgba.len()), (160, 160, 160 * 160 * 4));

    let (file, kind) = prepare(&gif(200, 12, 100, false)).unwrap();
    assert_eq!(kind, Shape { width: 200, height: 200, ms: 1200 });
    let shown = frames(&file);
    assert!(shown.len() == 12 && shown.iter().all(|f| f.ms == 100));
    // Each of them is what the source showed at that moment, and not a mix of two.
    for (n, frame) in shown.iter().enumerate() {
        let at = (200 / 4 + n * 200 / 40 + 100 * 200) * 4;
        assert_eq!((frame.rgba[at + 3], frame.rgba[3]), (255, 0), "{n}");
        assert!(frame.rgba[at] > 200);
    }
    // Two hundred frames in no time become five seconds of twenty a second, and a heavy one becomes smaller.
    let (_, Shape { width, ms, .. }) = prepare(&gif(64, 200, 0, false)).unwrap();
    assert_eq!((width, ms), (64, 5000));
    let (heavy, kind) = prepare(&gif(400, 24, 30, true)).unwrap();
    let Shape { width, ms, .. } = kind;
    assert!(width < 400 && (700..=720).contains(&ms), "{width} {ms}");
    assert!(frames(&heavy).len() > 5);
    // Too narrow a picture gets clear places around, and one frame of a GIF does not move.
    let line = RgbaImage::from_pixel(900, 9, Rgba([9, 9, 9, 255]));
    let (_, kind) = prepare(&png(line)).unwrap();
    assert_eq!(kind, Shape { width: 512, height: 64, ms: 0 });
    let (_, kind) = prepare(&gif(80, 1, 100, false)).unwrap();
    assert_eq!(kind, Shape { width: 80, height: 80, ms: 0 });
    assert_eq!(
        prepare(&gif(700, 1, 100, false)).unwrap().1,
        Shape { width: 512, height: 512, ms: 0 }
    );
    // Sixty frames a second keep their pace, and the last of them alone is too short for a frame.
    let quick: Vec<Shot> = (0..61).map(|n| (ball(64, n / 4, false), 16)).collect();
    let quick = write(&quick, HEAVIEST).unwrap();
    assert_eq!((check(&quick), prepare(&quick).unwrap().1.ms), (None, 960));
    // A frame that is there for long stays, whatever short one is before it; and no time is lost.
    let times = |ms: &[u32]| {
        let all: Vec<Shot> = (0..).zip(ms).map(|(n, ms)| (ball(64, n * 3, false), *ms)).collect();
        let (file, kind) = prepare(&write(&all, HEAVIEST).unwrap()).unwrap();
        (kind.ms, frames(&file).iter().map(|f| f.ms).collect::<Vec<_>>())
    };
    assert_eq!(times(&[16, 1000]), (0, vec![0]), "one picture");
    for stays in [40, 1000] {
        let blank = vec![(RgbaImage::new(64, 64), 16), (ball(64, 9, false), stays)];
        let (seen, _) = prepare(&write(&blank, HEAVIEST).unwrap()).unwrap();
        assert!(frames(&seen)[0].rgba.iter().any(|byte| *byte != 0), "the one that is seen");
    }
    assert_eq!(times(&[16, 1000, 500]), (1516, vec![508, 508, 500]));
    assert_eq!(times(&[20, 980, 500]), (1500, vec![20, 980, 500]));
    assert_eq!(times(&[3000, 1000, 2000]), (5000, vec![1000; 5]));
    // A damaged one is not a shorter one.
    let whole = gif(200, 12, 100, false);
    assert!(prepare(&whole[..whole.len() / 2]).is_err());
    // What it has made is a picture like any other.
    assert_eq!(prepare(&file).unwrap().1, Shape { width: 200, height: 200, ms: 1200 });
    for bad in [&b""[..], b"GIF89a", b"RIFF\0\0\0\0WEBP", &file[..300]] {
        assert!(prepare(bad).is_err());
    }
}

#[test]
fn frames_of_a_film_become_a_sticker_of_the_asked_weight() {
    // Five seconds of a photograph, twenty a second. A slowed film shows every frame twice.
    let long: Vec<Shot> = (0..60).map(|n| (ball(200, n / 2, true), 50)).collect();
    let mut sides = Vec::new();
    for most in WEIGHTS {
        let (file, shape) = film(long.clone(), most).unwrap();
        assert!(file.len() <= most && shape.ms == 3000);
        sides.push(shape.width);
    }
    assert!(sides.is_sorted(), "{sides:?}");
    // An empty beginning does not decide for all the rest.
    let grain = |n: u32, x: u32, y: u32| {
        let k = (x ^ (y << 8) ^ (n << 16)).wrapping_mul(2_654_435_761);
        let k = (k ^ (k >> 15)).wrapping_mul(2_246_822_519) >> 24;
        Rgba([(60 + x / 2 + k / 16) as u8, (60 + y / 2 + k % 16) as u8, 90, 255])
    };
    let street = (0..8).map(|n| (RgbaImage::from_fn(200, 200, |x, y| grain(n, x, y)), 100));
    let clear = [(RgbaImage::new(200, 200), 100)].into_iter().chain(street);
    let shape = film(clear.collect(), HEAVIEST).unwrap().1;
    assert_eq!((shape.width, shape.ms), (200, 900));
    let slow = film((0..8).map(|n| (ball(64, n / 4, false), 50)).collect(), HEAVIEST).unwrap().0;
    assert_eq!(frames(&slow).iter().map(|f| f.ms).collect::<Vec<_>>(), [200, 200]);
    // More frames than there may be: of two the one that is there for longer stays.
    let long = [(ball(64, 0, false), 20), (ball(64, 20, false), 980)];
    let quick = (0..100).map(|n| (ball(64, n % 7, false), if n % 2 == 0 { 20 } else { 50 }));
    let shown = frames(&film(long.iter().cloned().chain(quick).collect(), HEAVIEST).unwrap().0);
    let same = |a: &[u8], b: &RgbaImage| a.iter().zip(b.iter()).all(|(a, b)| a.abs_diff(*b) < 90);
    assert_eq!((shown.len() <= 100, shown[0].ms), (true, 1000));
    assert!(same(&shown[0].rgba, &long[1].0) && !same(&shown[0].rgba, &long[0].0));
    // Nothing moves: one picture.
    let same = vec![(ball(64, 0, false), 500); 4];
    assert_eq!(film(same, HEAVIEST).unwrap().1.ms, 0);
    let one = |side| (ball(side, 0, false), 1);
    for bad in [vec![], vec![one(64), one(65)], vec![(RgbaImage::new(0, 9), 0)]] {
        assert_eq!(film(bad, HEAVIEST), Err(Bad::Input));
    }
    assert_eq!(film(vec![(ball(64, 0, false), u32::MAX); 2], HEAVIEST), Err(Bad::Input));
    // Frames of a whole second cannot be put together: if they are too heavy, there is an end to trying.
    let seconds = (0..5).map(|n| (ball(64, n, true), 1000)).collect();
    assert_eq!(film(seconds, 1000), Err(Bad::TooLarge));
}

/// `frames` in the smallest file they fit in.
fn file(head: &[u8], frames: &[Vec<u8>]) -> Vec<u8> {
    let inside = [b"WEBP", &part(b"VP8X", head)[..], &part(b"ANIM", &[0; 6]), &frames.concat()];
    let mut file = part(b"RIFF", &inside.concat());
    file.resize(WEIGHTS.into_iter().find(|w| file.len() <= *w).unwrap(), 0);
    file
}

fn head(w: u8, h: u8) -> [u8; 10] {
    [0x12, 0, 0, 0, w - 1, 0, 0, h - 1, 0, 0]
}

fn frame([x, y, w, h]: [u8; 4], ms: u8, flags: u8, picture: &[u8]) -> Vec<u8> {
    let numbers = [x / 2, 0, 0, y / 2, 0, 0, w - 1, 0, 0, h - 1, 0, 0, ms, 0, 0, flags];
    part(b"ANMF", &[&numbers[..], picture].concat())
}

#[test]
fn nothing_else_is_a_sticker() {
    let picture =
        |w, h, lossy| encoded(&crop_imm(&ball(128, 0, false), 0, 30, w, h).to_image(), lossy);
    let (exact, lossy) = (picture(80, 64, None).unwrap(), picture(80, 64, Some(75)).unwrap());
    let whole = |picture: &[u8]| frame([0, 0, 80, 64], 0, 2, picture);
    let moved = |flags, ms| frame([0, 0, 80, 64], ms, flags, &exact);
    let at = |place: [u8; 4]| {
        frame(place, 50, 2, &picture(place[2].into(), place[3].into(), None).unwrap())
    };
    for good in [
        file(&head(80, 64), &[whole(&exact)]),
        file(&head(80, 64), &[whole(&lossy)]),
        file(&head(80, 64), &[moved(2, 50), at([10, 4, 70, 60])]),
    ] {
        let kind = check(&good).unwrap();
        assert!(Player::open(good, kind, false).is_some());
    }
    let good = file(&head(80, 64), &[whole(&exact)]);
    // A longer, a shorter one, something behind the end or between the parts.
    assert!(check(&good[..good.len() - 2]).is_none() && check(&[]).is_none());
    assert!(check(&[&good[..], &[0; 65536]].concat()).is_none());
    let mut behind = good.clone();
    *behind.last_mut().unwrap() = 1;
    assert!(check(&behind).is_none());
    let note = part(b"EXIF", b"here");
    let odd = [&b"VP8L"[..], &[5, 0, 0, 0], &[0x2f, 79, 0, 0, 0], &[1]].concat();
    for (why, bad) in [
        ("a note", file(&head(80, 64), &[whole(&exact), note.clone()])),
        ("a note in a frame", file(&head(80, 64), &[whole(&[&exact[..], &note].concat())])),
        ("a part badly filled up", file(&head(80, 64), &[whole(&[&odd[..], &lossy].concat())])),
        ("no frames", file(&head(80, 64), &[])),
        ("too small", file(&head(80, 63), &[frame([0, 0, 80, 63], 0, 2, &exact)])),
        ("other flags", file(&[0x1e, 0, 0, 0, 79, 0, 0, 63, 0, 0], &[whole(&exact)])),
        ("a still with a time", file(&head(80, 64), &[moved(2, 50)])),
        ("no time", file(&head(80, 64), &[moved(2, 50), moved(2, 0)])),
        ("too short a time", file(&head(80, 64), &[moved(2, 50), moved(2, 19)])),
        ("blended", file(&head(80, 64), &[moved(2, 50), moved(0, 50)])),
        ("cleared", file(&head(80, 64), &[moved(2, 50), moved(3, 50)])),
        ("only a part first", file(&head(80, 64), &[at([10, 4, 70, 60]), moved(2, 50)])),
        ("outside", file(&head(80, 64), &[moved(2, 50), at([12, 4, 70, 60])])),
        ("too long", file(&head(80, 64), &vec![moved(2, 250); 21])),
        ("too many", file(&head(80, 64), &vec![moved(2, 20); 101])),
        ("another size inside", file(&head(82, 64), &[frame([0, 0, 82, 64], 0, 2, &exact)])),
        ("another size inside, lossy", file(&head(82, 64), &[frame([0, 0, 82, 64], 0, 2, &lossy)])),
    ] {
        assert!(check(&bad).is_none(), "{why}");
    }
    // The areas of such a picture would not fit their number.
    let huge = [0x12, 0, 0, 0, 255, 255, 255, 255, 255, 255];
    let numbers = [&[0; 6][..], &[255; 6], &[50, 0, 0, 2], &exact].concat();
    assert!(check(&file(&huge, &[part(b"ANMF", &numbers)])).is_none());
    // Every number says something: no byte of the parts can be another one, except in the pixels.
    for at in 0..62 {
        let mut torn = good.clone();
        torn[at] ^= 1;
        assert!(
            check(&torn).is_none_or(|k| Some(k) != check(&good)) || (54..58).contains(&at),
            "{at}"
        );
    }
    // Right parts with a wrong picture in them are found out before anything is drawn.
    let kind = check(&good).unwrap();
    let mut cut = good.clone();
    cut[70..].fill(0);
    let len = good[4..8].to_vec();
    cut[4..8].copy_from_slice(&len);
    assert!(Player::open(cut, kind, false).is_none());
    assert!(Player::open(good, Shape { width: 80, height: 64, ms: 1 }, true).is_none());
}

/// This file takes `image-webp` 0.2.5 down: the picture in the frame is larger than the frame. Nobody but the person themselves
/// can make our programs open such a thing.
#[test]
fn a_decoder_that_falls_takes_nothing_with_it() {
    let large = encoded(&ball(64, 0, true), Some(75)).unwrap();
    let from = large.windows(4).position(|w| w == b"VP8 ").unwrap();
    let alpha = part(b"ALPH", &[0; 1 + 16 * 16]);
    let evil =
        file(&head(64, 64), &[frame([0, 0, 16, 16], 50, 0, &[&alpha, &large[from..]].concat())]);
    let len = u32::from_le_bytes(evil[4..8].try_into().unwrap()) as usize + 8;
    let evil = &evil[..len];
    let read = || {
        let mut decoder = WebPDecoder::new(Cursor::new(evil)).unwrap();
        decoder.read_frame(&mut [0; 64 * 64 * 4]).is_ok()
    };
    assert!(
        catch_unwind(read).is_err(),
        "repaired there: this test and `media::received` can be simpler"
    );
    // Our own choice from the disk is refused, and the program goes on.
    assert!(decode(evil).is_none());
    assert!(prepare(evil).is_err());
}
