use image::codecs::gif::GifEncoder;
use image::{Rgba, RgbaImage};

use super::*;
use crate::model::Message;
use crate::testkit::{carry, force, friends, outbox};

/// Three frames of a square that changes its colour.
fn gif() -> Vec<u8> {
    let mut out = Vec::new();
    let frame =
        |n: u8| image::Frame::new(RgbaImage::from_pixel(100, 100, Rgba([n * 90, 9, 9, 255])));
    GifEncoder::new(&mut out).encode_frames((0..3u8).map(frame)).unwrap();
    out
}

fn last(c: &Client) -> Message {
    c.messages(1, 1).unwrap().remove(0)
}

#[test]
fn ours_are_only_named() {
    let (_dir, a, b) = friends("sticker-own");
    let sticker = Sticker { set: 1, number: 200, emoji: "🙏".into() };
    a.send_sticker(1, None, sticker.clone()).unwrap();
    carry(&a, &b);
    assert_eq!(last(&b).body, Body::Sticker(sticker.clone()));
    b.react(1, last(&b).seq, "🔥").unwrap();
    b.send_sticker(1, Some(last(&b).seq), sticker.clone()).unwrap();
    carry(&b, &a);
    assert!(last(&a).quote.is_some() && last(&a).body.is_letter());
    assert_eq!(a.messages(1, 2).unwrap()[0].reactions[0].emoji, "🔥");
    let bad = Sticker { emoji: "x".into(), ..sticker };
    assert_eq!(a.send_sticker(1, None, bad), Err(ClientError::BadInput));
}

#[test]
fn others_are_checked_on_both_sides() {
    let (_dir, a, b) = friends("sticker-file");
    let (file, shape) = msgr_pack::prepare(&gif()).unwrap();
    let kind = Kind::from(shape);
    a.send_media(1, file.clone(), kind).unwrap();
    carry(&a, &b);
    let got = last(&b);
    let mut player = b.sticker(1, got.seq).unwrap();
    assert_eq!(std::iter::from_fn(|| player.next(64)).count(), 3);
    assert!(b.gallery(1).unwrap().is_empty(), "a sticker is not a photo");
    // What our side does not send.
    let other = Kind::from(Shape { ms: 200, ..shape });
    let mut late = file.clone();
    *late.last_mut().unwrap() = 1;
    for (file, kind) in
        [(&file, other), (&late, kind), (&vec![7; 65536], kind), (&vec![7; 9], kind)]
    {
        assert_eq!(a.send_media(1, file.clone(), kind), Err(ClientError::BadInput));
    }
    assert_eq!(a.answer_media(1, None, file.clone(), kind, true), Err(ClientError::BadInput));

    // Somebody has changed their program and sends it all the same.
    let force = |file: &[u8], kind| {
        force(&a, file, kind, "");
        carry(&a, &b);
        carry(&b, &a);
    };
    let erased = |msg: &Message| {
        let Body::Media { blob, ready, .. } = msg.body else { panic!() };
        !ready && msg.status == MessageStatus::Failed && b.media(blob).unwrap().is_none()
    };
    for (file, kind) in [(&late, kind), (&file, other)] {
        force(file, kind);
        let bad = last(&b);
        assert!(erased(&bad) && b.sticker(1, bad.seq).is_err());
        assert_eq!(last(&a).status, MessageStatus::Delivered, "what is wrong with it is not told");
        assert!(outbox(&a).is_empty());
    }
    // The parts of this one are right, and only a decoder can tell that the picture is not.
    let half = (100..file.len()).find(|at| {
        let mut torn = file.clone();
        torn[*at..*at + 40].fill(0xff);
        check(&torn) == Some(shape) && Player::open(torn, shape, false).is_none()
    });
    let mut torn = file.clone();
    torn[half.unwrap()..half.unwrap() + 40].fill(0xff);
    force(&torn, kind);
    let bad = last(&b);
    assert!(matches!(bad.body, Body::Media { ready: true, .. }), "nobody has looked at it yet");
    assert_eq!(b.sticker(1, bad.seq).err(), Some(ClientError::BadInput));
    assert!(erased(&last(&b)));
}
