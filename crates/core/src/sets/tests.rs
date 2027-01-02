use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use msgr_pack::Sticker;

use super::*;
use crate::model::{Message, MessageStatus};
use crate::testkit::{carry, force, friends, options, outbox};

fn picture(red: u8) -> Vec<u8> {
    let mut png = Cursor::new(Vec::new());
    let image = DynamicImage::from(RgbaImage::from_pixel(70, 70, Rgba([red, 0, 0, 255])));
    image.write_to(&mut png, ImageFormat::Png).unwrap();
    msgr_pack::prepare(png.get_ref()).unwrap().0
}

fn file(name: &str) -> Vec<u8> {
    let one = |word: &str, emoji: &str, red| {
        (Sticker { word: word.into(), emoji: vec![emoji.into()] }, picture(red))
    };
    Set::write(name, &[one("Hi", "👋", 200), one("So tired", "😴", 90)]).unwrap()
}

fn last(c: &Client) -> Message {
    c.messages(1, 1).unwrap().remove(0)
}

#[test]
fn a_set_goes_from_hand_to_hand() {
    let (dir, a, b) = friends("sets");
    let pack = Pack::open(file("Black cat"), None).unwrap();
    let id = a.add_set(&pack).unwrap();
    assert_eq!(a.add_set(&pack).unwrap(), id, "the same one");
    assert!(a.add_set(&Pack::open(file("Hamster"), None).unwrap()).unwrap() > id);
    let kept = a.sets().unwrap();
    assert_eq!((kept.len(), &kept[0].full, kept[0].id), (2, &pack.full, id));
    assert!(kept[0].set == pack.set && pack.full.starts_with("Black_cat__"));

    a.send_set(1, None, &a.set(id).unwrap()).unwrap();
    carry(&a, &b);
    let got = last(&b);
    let Body::Media { kind: Kind::Set { count: 2 }, name, ready: true, .. } = &got.body else {
        panic!("{:?}", got.body)
    };
    assert_eq!(name, "Black cat");
    assert!(b.gallery(1).unwrap().is_empty() && b.sets().unwrap().is_empty());
    let theirs = b.set_in(1, got.seq).unwrap();
    assert!(theirs.full == pack.full && theirs.sticker(1).is_some() && theirs.sticker(2).is_none());
    let id = b.add_set(&theirs).unwrap();
    // It is a copy: the letter may go.
    b.remove_message(1, got.seq).unwrap();
    assert_eq!(b.set(id).unwrap().raw, pack.raw);
    assert_eq!(b.set_sticker(id, 1).unwrap().next(8).unwrap().rgba[..4], [90, 0, 0, 255]);
    b.send_set_sticker(1, None, id, 1).unwrap();
    assert!(b.send_set_sticker(1, None, id, 2).is_err());
    carry(&b, &a);
    assert!(matches!(last(&a).body, Body::Media { kind: Kind::Sticker { width: 70, .. }, .. }));
    assert!(a.sticker(1, last(&a).seq).is_ok());

    // As a file: it is sent as a set, unless its name tells of another one.
    let (name, raw) = pack.file();
    let path = dir.0.join(&name);
    std::fs::write(&path, raw).unwrap();
    a.send_path(1, None, &path).unwrap();
    assert!(matches!(last(&a).body, Body::Media { kind: Kind::Set { count: 2 }, .. }));
    let other = dir.0.join(name.replace("__", "__0"));
    std::fs::write(&other, raw).unwrap();
    std::fs::write(dir.0.join("plain.pwngerStick"), &raw[1..]).unwrap();
    for bad in [&other, &dir.0.join("plain.pwngerStick")] {
        assert_eq!(a.send_path(1, None, bad), Err(ClientError::BadSet));
    }
    b.remove_set(id).unwrap();
    assert!(b.sets().unwrap().is_empty() && b.set(id).is_err() && b.remove_set(id).is_err());
}

#[test]
fn what_the_disk_has_lost_takes_nobodys_place() {
    let (_dir, a, _b) = friends("sticker-place");
    let add = |raw: &[u8]| a.add((MINE.0, MINE.1, 1), (raw, h384(&[raw])), Kind::File, || Ok(()));
    add(&[1; 9]).unwrap();
    assert_eq!(add(&[2; 9]), Err(ClientError::TooMany));
    let (_, record) = a.db.scan::<Record>(&m::mine()).unwrap().remove(0);
    a.db.write(|t| files::drop_blob(t, record.blob)).unwrap();
    let other = add(&[2; 9]).unwrap();
    assert_eq!(a.my_stickers().unwrap(), [other]);
    // It may come back only into a free place.
    assert_eq!(add(&[1; 9]), Err(ClientError::TooMany));
    a.remove_my_sticker(other).unwrap();
    let back = add(&[1; 9]).unwrap();
    assert_eq!(a.my_stickers().unwrap(), [back]);
}

#[test]
fn a_sticker_from_a_letter_becomes_ones_own() {
    let (dir, a, b) = friends("sticker-mine");
    let (red, blue) = (picture(200), picture(90));
    for raw in [&red, &blue, &red] {
        a.send_media(1, raw.clone(), check(raw).unwrap().into()).unwrap();
    }
    carry(&a, &b);
    let seqs: Vec<_> = b.messages(1, 3).unwrap().into_iter().map(|m| m.seq).collect();
    assert!(!b.has_sticker(1, seqs[0]).unwrap());
    let first = b.add_sticker(1, seqs[0]).unwrap();
    let second = b.add_sticker(1, seqs[1]).unwrap();
    assert_eq!(
        (b.add_sticker(1, seqs[2]).unwrap(), b.my_stickers().unwrap()),
        (first, vec![first, second])
    );
    assert!(b.has_sticker(1, seqs[2]).unwrap() && b.sets().unwrap().is_empty());
    // One that the disk has spoiled may be added again.
    let record: Record = b.db.get(&m::my(second)).unwrap().unwrap();
    b.db.write(|t| t.del(&m::piece(record.blob, 0))).unwrap();
    assert!(!b.has_sticker(1, seqs[1]).unwrap() && b.add_sticker(1, seqs[1]).unwrap() == second);
    assert!(b.has_sticker(1, seqs[1]).unwrap() && b.my_stickers().unwrap().len() == 2);
    // Nothing of it stays, even when it does not say any more how long it was.
    let record: Record = b.db.get(&m::my(second)).unwrap().unwrap();
    b.db.write(|t| t.put(&m::blob(record.blob), &())).unwrap();
    assert!(!b.has_sticker(1, seqs[1]).unwrap() && b.add_sticker(1, seqs[1]).unwrap() == second);
    assert!(b.has_sticker(1, seqs[1]).unwrap() && b.my_stickers().unwrap().len() == 2);
    assert!(b.db.keys(&m::pieces(record.blob)).unwrap().is_empty());
    // Not added again at once, it keeps nobody out of the program and stops no backup.
    let record: Record = b.db.get(&m::my(second)).unwrap().unwrap();
    b.db.write(|t| t.put(&m::blob(record.blob), &())).unwrap();
    b.export_backup(&dir.0.join("copy")).unwrap();
    drop(b);
    let b = Client::open(&dir.0.join("1"), "x", options(&dir)).unwrap();
    assert!(b.db.keys(&m::pieces(record.blob)).unwrap().is_empty());
    assert!(!b.has_sticker(1, seqs[1]).unwrap() && b.add_sticker(1, seqs[1]).unwrap() == second);
    // It is a copy: the letter may go.
    b.remove_message(1, seqs[0]).unwrap();
    assert_eq!(b.my_sticker(first).unwrap().next(8).unwrap().rgba[..4], [200, 0, 0, 255]);
    b.send_my_sticker(1, None, first).unwrap();
    carry(&b, &a);
    assert!(
        a.has_sticker(1, last(&a).seq).is_ok_and(|has| !has) && a.sticker(1, last(&a).seq).is_ok()
    );
    b.remove_my_sticker(first).unwrap();
    assert!(b.my_sticker(first).is_err() && b.remove_my_sticker(first).is_err());
    // Neither a word nor what is out of sight can be added.
    b.send_text(1, "слово").unwrap();
    assert!(b.add_sticker(1, last(&b).seq).is_err());
    b.hide(1, "пароль для чата").unwrap();
    b.conceal();
    assert!(b.add_sticker(1, seqs[1]).is_err() && b.sticker(1, seqs[1]).is_err());
}

#[test]
fn nothing_wrong_is_kept() {
    let (_dir, a, b) = friends("sets-bad");
    let raw = file("Hamster");
    let kind = Kind::Set { count: 2 };
    let mut torn = raw.clone();
    // Behind the end of the second picture.
    *torn.last_mut().unwrap() = 1;
    let whole = [&raw[..], &[0; 65536]].concat();
    for (file, kind, name) in [
        (&raw, kind, "Cat"),
        (&torn, kind, "Hamster"),
        (&whole, kind, "Hamster"),
        (&whole, Kind::Set { count: 3 }, "Hamster"),
    ] {
        force(&a, file, kind, name);
        carry(&a, &b);
        carry(&b, &a);
        let bad = last(&b);
        let Body::Media { blob, ready: false, .. } = bad.body else { panic!("{name}") };
        assert!(bad.status == MessageStatus::Failed && b.media(blob).unwrap().is_none());
        assert!(b.set_in(1, bad.seq).is_err());
        assert_eq!(last(&a).status, MessageStatus::Delivered, "what is wrong with it is not told");
        assert!(outbox(&a).is_empty());
    }
    // Every part is in its place, and only the pixels are not.
    let half = (msgr_pack::HEAD + 90..raw.len()).find_map(|at| {
        let mut torn = raw.clone();
        torn[at..at + 9].fill(0xff);
        Pack::open(torn, None).ok().filter(|p| p.sticker(0).is_none())
    });
    let half = half.unwrap();
    assert_eq!(b.add_set(&half).err(), Some(ClientError::BadSet));
    // Nothing of it is shown, and it goes with the first look at it.
    force(&a, &half.raw, half.kind(), "Hamster");
    carry(&a, &b);
    let bad = last(&b);
    let Body::Media { blob, ready: true, .. } = bad.body else { panic!() };
    assert_eq!(b.set_in(1, bad.seq).err(), Some(ClientError::BadSet));
    assert!(last(&b).status == MessageStatus::Failed && b.media(blob).unwrap().is_none());
    assert!(b.sets().unwrap().is_empty());
    // One that the disk has spoiled is not shown, and the same one from elsewhere takes its place.
    let whole = Pack::open(raw.clone(), None).unwrap();
    let first = b.add_set(&whole).unwrap();
    let record: Record = b.db.get(&m::set(first)).unwrap().unwrap();
    b.db.write(|t| t.del(&m::piece(record.blob, 0))).unwrap();
    assert!(b.sets().unwrap().is_empty() && b.add_set(&half).is_err());
    let second = b.add_set(&whole).unwrap();
    assert!(b.set_sticker(second, 0).is_ok() && b.add_set(&whole) == Ok(second));
    assert_eq!(b.sets().unwrap().len(), 1);
    b.remove_set(second).unwrap();
    let loose = Attached { kind, blob: b.store(&raw).unwrap(), name: "Hamster".into(), once: true };
    assert_eq!(b.send_file(1, None, loose), Err(ClientError::BadInput), "not for one look");
}
