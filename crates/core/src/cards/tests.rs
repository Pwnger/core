use std::sync::Arc;

use super::*;
use crate::content::Content;
use crate::db::DbError;
use crate::model::{Download, Outgoing, Upload};
use crate::testkit::{carry, change, contact, friends, options, outbox as queue};

fn picture(red: u8) -> Vec<u8> {
    let image = image::RgbImage::from_fn(700, 400, |x, _| image::Rgb([red, x as u8, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn meet(a: &Client, b: &Client) {
    for _ in 0..3 {
        carry(a, b);
        carry(b, a);
    }
}

fn told_of(c: &Client) -> Vec<u32> {
    let raw = |i: Outgoing| match i.payload {
        m::Payload::Content { raw, .. } => number(&raw),
        m::Payload::Handshake { .. } => None,
    };
    queue(c).into_iter().filter_map(|(_, i)| raw(i)).collect()
}

fn view(c: &Client) -> (String, Option<Face>) {
    let v = c.contacts().unwrap().remove(0);
    (v.about, v.photo)
}

fn blobs(c: &Client) -> usize {
    c.db.keys(&m::blobs()).unwrap().len()
}

#[test]
fn a_new_photo_and_description_reach_those_who_know_us() {
    let (_dir, a, b) = friends("card");
    a.set_about("  Вперёд\nи\tвверх ").unwrap();
    a.set_photo(Some(&picture(200))).unwrap();
    assert_eq!(told_of(&a), [a.card().unwrap().number], "the former letter is replaced");
    meet(&a, &b);
    let ours = a.card().unwrap().photo.unwrap();
    let (about, theirs) = view(&b);
    let theirs = theirs.unwrap();
    assert_eq!((about.as_str(), theirs.since), ("Вперёд и вверх", ours.since));
    let photo = b.media(theirs.blob).unwrap().unwrap();
    assert!(a.shows_file(ours.blob).unwrap() && b.shows_file(theirs.blob).unwrap());
    assert!(!b.shows_file(theirs.blob + 1).unwrap());
    assert_eq!(Some(&photo), a.media(ours.blob).unwrap().as_ref());
    let shown = crate::media::open_photo(&photo).unwrap();
    assert_eq!((shown.width, shown.height), (u32::from(FACE), u32::from(FACE)));
    // It is confirmed, and nothing is said twice.
    assert!(told_of(&a).is_empty() && a.db.keys(&m::uploads()).unwrap().is_empty());
    assert_eq!(contact(&a).carded, a.card().unwrap().number);
    places::renew(&a, crate::client::today()).unwrap();
    assert!(told_of(&a).is_empty());
    assert!(b.messages(1, 9).unwrap().is_empty(), "the chat says nothing about it");

    // Another text: the photo is known and does not go again.
    a.set_about("Вверх").unwrap();
    carry(&a, &b);
    assert!(b.db.keys(&m::downloads()).unwrap().is_empty());
    assert_eq!(view(&b), ("Вверх".into(), Some(theirs)));
    meet(&a, &b);
    // Another photo: the former one is shown until the new one is here, and then nothing is left of it.
    a.set_photo(Some(&picture(10))).unwrap();
    meet(&a, &b);
    let new = view(&b).1.unwrap();
    assert!(new.blob != theirs.blob && b.media(new.blob).unwrap().unwrap() != photo);
    assert_eq!((blobs(&a), blobs(&b)), (1, 1));
    a.set_photo(None).unwrap();
    meet(&a, &b);
    assert_eq!((view(&b), blobs(&a), blobs(&b)), (("Вверх".into(), None), 0, 0));
    assert_eq!(a.set_photo(Some(&[1, 2, 3])), Err(ClientError::BadInput));
    b.set_photo(Some(&picture(1))).unwrap();
    b.set_about("Б").unwrap();
    meet(&b, &a);
    a.remove_contact(1).unwrap();
    assert_eq!(blobs(&a), 0, "their photo goes with them");
}

/// The disk has spoiled our own photo: it is gone, and we can still say who we are.
#[test]
fn a_spoiled_photo_of_ours_does_not_stop_the_rest() {
    let (dir, a, b) = friends("card-spoiled");
    a.set_photo(Some(&picture(200))).unwrap();
    meet(&a, &b);
    let Card { number, photo, .. } = a.card().unwrap();
    assert!(view(&b).1.is_some());
    a.db.write(|t| t.put(&m::blob(photo.unwrap().blob), &())).unwrap();
    drop(a);
    let a = Arc::new(Client::open(&dir.0.join("0"), "x", options(&dir)).unwrap());
    assert!(a.card().is_ok_and(|card| card.photo.is_none() && card.number > number));
    a.set_about("снова здесь").unwrap();
    meet(&a, &b);
    assert_eq!(view(&b), ("снова здесь".into(), None));
}

/// The photo has not come for two weeks. When they say the same again, we still want it.
#[test]
fn a_photo_that_did_not_come_is_taken_the_next_time() {
    let (_dir, a, b) = friends("card-late");
    a.set_photo(Some(&picture(1))).unwrap();
    let letters = |from: &Arc<Client>, to: &Client| {
        let mut all = crate::offline::parse_bundle(&from.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        to.import_bundle(&crate::testkit::bundle(&all)).unwrap();
    };
    letters(&a, &b);
    letters(&b, &a);
    assert_eq!(told_of(&a).len(), 1, "without the photo it is not confirmed");
    assert!(view(&b).1.is_none() && contact(&b).card.coming.is_some());
    // Said again under another name while we still wait: the old file is not looked for any more.
    let again = |a: &Client| {
        let all = queue(a);
        a.db.write::<_, DbError>(|t| {
            for (key, u) in t.scan::<Upload>(&m::uploads())? {
                assert!(u.message == 0);
                t.del(&key)?;
            }
            all.iter().try_for_each(|(key, _)| t.del(key))
        })
        .unwrap();
        a.live().outbox.clear();
        a.db.write(|t| tell(a, t, &contact(a))).unwrap();
    };
    again(&a);
    letters(&a, &b);
    let all = b.db.scan::<Download>(&m::downloads()).unwrap();
    assert_eq!((all.len(), blobs(&b)), (1, 1));
    // Given up on this side, then said once more.
    b.db.write(|t| {
        let mut c = contact(&b);
        attachments::forget(t, all[0].1.blob)?;
        assert!(missed(t, &mut c, all[0].1.blob).unwrap());
        c.save(t)
    })
    .unwrap();
    again(&a);
    meet(&a, &b);
    assert!(view(&b).1.is_some());
}

/// A photo that is not what was said, or not a photo that a program of ours could make, is thrown away, and the former one stays.
#[test]
fn a_broken_photo_is_not_waited_for() {
    let (_dir, a, b) = friends("card-broken");
    a.set_photo(Some(&picture(9))).unwrap();
    meet(&a, &b);
    let former = view(&b).1.unwrap();
    let number = a.card().unwrap().number;
    let good = prepare_face(&picture(1)).unwrap();
    slip(&a, number + 1, &good, true);
    meet(&a, &b);
    slip(&a, number + 2, &picture(2), false);
    meet(&a, &b);
    assert_eq!(view(&b), ("a".into(), Some(former)));
    assert!(told_of(&a).is_empty() && b.db.keys(&m::downloads()).unwrap().is_empty());
    assert_eq!(blobs(&b), 1);
    // The answer to it got lost: the same letter is answered once more, and nothing is loaded again.
    slip(&a, number + 3, &picture(3), false);
    let again = queue(&a);
    meet(&a, &b);
    assert!(told_of(&a).is_empty() && contact(&b).acks.is_empty());
    a.db.write::<_, DbError>(|t| again.iter().try_for_each(|(key, i)| t.put(key, i))).unwrap();
    carry(&a, &b);
    assert!(b.db.keys(&m::downloads()).unwrap().is_empty());
    assert!(!contact(&b).acks.is_empty());
    slip(&a, number + 4, &good, false);
    meet(&a, &b);
    let new = view(&b).1.unwrap();
    assert_eq!((b.media(new.blob).unwrap().unwrap(), new.since), (good, 1));
}

/// Says that this file is our photo, whatever is in it.
fn slip(a: &Arc<Client>, number: u32, file: &[u8], lie: bool) {
    let blob = a.new_file().unwrap();
    a.write_file(blob, 0, file).unwrap();
    let kind = Kind::Photo { width: 1, height: 1 };
    let whole = a.hashed(blob, kind).unwrap();
    a.db.write::<_, ClientError>(|t| {
        t.put(&m::blob(blob), &Blob { loose: false, ..whole })?;
        let mut u = File::new(t, 0, kind, blob, "")?.send(t.next(m::COUNTER)?, 1, 1)?;
        if lie {
            u.hash = msgr_net::crypto::Bytes([1; 48]);
        }
        t.put(&m::upload(u.id), &u)?;
        let photo = Some(m::media_content(&u));
        let said = Profile { number, since: 1, about: "a".into(), name: String::new(), photo };
        let mark = Mark { message: None, upload: Some(u.id), ..a.mark(1)? };
        a.enqueue_as(t, 1, vec![Wire::Profile(said)], &mark)
    })
    .unwrap();
}

/// Whoever was not named here is shown under the first name they give themselves; a later one is only told.
#[test]
fn a_name_of_their_own() {
    let (_dir, a, b) = crate::testkit::setup("card-name");
    a.set_name(" Анна\nМария Константиновна ").unwrap();
    let named = |c: &Client| {
        let v = c.contacts().unwrap().remove(0);
        (v.name, v.calls)
    };
    let (_, link) = a.invite("Борис").unwrap();
    assert_eq!(b.join(&link, " \u{202e}"), Err(ClientError::BadInput));
    b.join(&link, " ").unwrap();
    assert_eq!(named(&b), ("? 1".into(), None));
    // Saved as it stood on the screen, a stand-in is not a name.
    b.rename(1, "? 1").unwrap();
    assert_eq!(b.db.get::<Contact>(&m::contact(1)).unwrap().unwrap().name, "");
    b.set_name("Боря").unwrap();
    meet(&a, &b);
    meet(&a, &b);
    assert_eq!(named(&b), ("Анна Мария Конст".into(), None));
    assert_eq!(named(&a), ("Борис".into(), Some("Боря".into())), "ours is the one that counts");
    let lines = |c: &Client| {
        let all = c.messages(1, 9).unwrap().into_iter();
        all.map(|l| if let Body::Called(name) = l.body { name } else { panic!() })
            .collect::<Vec<_>>()
    };
    assert!(lines(&a).is_empty() && lines(&b).is_empty(), "the first name is no news");
    // It could be the name and the photo of somebody else whom we know.
    a.set_name("Мама").unwrap();
    b.set_name("").unwrap();
    meet(&a, &b);
    assert_eq!(named(&b), ("Анна Мария Конст".into(), Some("Мама".into())));
    assert_eq!((lines(&b), lines(&a)), (vec!["Мама".to_owned()], vec![]));
    assert_eq!(named(&a).1, None);
    b.rename(1, "Мама").unwrap();
    assert_eq!(named(&b), ("Мама".into(), None));
    // In a group the name typed there is offered at first, and then ours.
    assert_eq!((a.my_name().unwrap().as_deref(), b.my_name().unwrap()), (Some("Мама"), None));
    // The sign of a verified contact is not a part of anybody's name.
    a.set_name("Анна 🔒✅ ✔️🛡️").unwrap();
    assert_eq!(a.card().unwrap().name, "Анна");
    a.set_name("Анна ❤️").unwrap();
    assert_eq!(a.card().unwrap().name, "Анна ❤️");
    // A new name that comes too late does not stay with somebody who is left only for a group.
    change(&a, |c| c.hidden = true);
    let before = crate::testkit::contact(&a).name;
    a.rename(1, "Долги").unwrap();
    assert_eq!(crate::testkit::contact(&a).name, before);
}

#[test]
fn only_those_we_know_are_told() {
    let (_dir, a, b) = friends("card-known");
    change(&a, |c| c.via = Some(9));
    a.set_about("Для своих").unwrap();
    assert!(told_of(&a).is_empty(), "met in a group, not a word said yet");
    change(&a, |c| c.verified = true);
    places::renew(&a, crate::client::today()).unwrap();
    assert_eq!(told_of(&a).len(), 1);
    // The code was compared by mistake: neither we nor those who carry it nearby say anything any more.
    let carried = || crate::offline::parse_bundle(&a.export_bundle().unwrap()).unwrap().len();
    let before = carried();
    a.verify(1, false, Vec::new()).unwrap();
    assert!(told_of(&a).is_empty() && carried() < before);
    a.verify(1, true, Vec::new()).unwrap();
    meet(&a, &b);
    assert_eq!(view(&b).0, "Для своих");
    // They think of us as of a contact, and to us they are only from a group: it is there when we open the chat.
    change(&b, |c| c.hidden = true);
    a.set_about("Ещё").unwrap();
    meet(&a, &b);
    assert!(b.contacts().unwrap().is_empty() && told_of(&a).is_empty());
    b.show_contact(1).unwrap();
    assert_eq!(view(&b).0, "Ещё");
}

/// An old one that comes late changes nothing.
#[test]
fn the_latest_word_counts() {
    let (_dir, a, b) = friends("card-order");
    let say = |number, about: &str| {
        let (about, name) = (about.into(), String::new());
        let said = Profile { number, since: 0, about, name, photo: None };
        let raw = Content { id: [0; 16], time_ms: 1, body: Wire::Profile(said.clone()) };
        assert_eq!(super::number(&raw.encode().unwrap()), Some(number));
        a.db.write(|t| a.enqueue(t, 1, vec![Wire::Profile(said)])).unwrap();
        carry(&a, &b);
        view(&b).0
    };
    assert_eq!(say(5, "новое"), "новое");
    assert_eq!(say(4, "старое"), "новое");
    assert_eq!(say(5, "то же"), "новое");
}

/// The photo it was about is no longer here: a letter that nobody may get any more must not hold up the others.
#[test]
fn a_replaced_photo_leaves_no_letter() {
    let (_dir, a, b) = friends("card-stale");
    a.set_photo(Some(&picture(1))).unwrap();
    change(&a, |c| c.via = Some(9));
    a.set_photo(Some(&picture(2))).unwrap();
    assert!(told_of(&a).is_empty() && a.db.keys(&m::uploads()).unwrap().is_empty());
    a.send_text(1, "привет").unwrap();
    meet(&a, &b);
    assert_eq!(crate::testkit::texts(&b), ["привет"]);
}

/// Nearby the pieces of a photo may come before the letter that names them.
#[test]
fn a_photo_that_overtakes_its_letter_is_put_together() {
    let (_dir, a, b) = friends("card-pieces");
    a.set_photo(Some(&picture(1))).unwrap();
    let all = crate::offline::parse_bundle(&a.export_bundle().unwrap()).unwrap();
    let (pieces, letters): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.kind == 3);
    assert!(!pieces.is_empty());
    b.import_bundle(&crate::testkit::bundle(&pieces)).unwrap();
    b.import_bundle(&crate::testkit::bundle(&letters)).unwrap();
    assert!(view(&b).1.is_some());
}

/// Whoever is blocked does not learn our new name and photo; unblocked, they get what we say then.
#[test]
fn what_we_say_of_ourselves_stops_at_a_block() {
    let (_dir, a, b) = friends("card-blocked");
    a.set_photo(Some(&picture(1))).unwrap();
    assert_eq!(told_of(&a).len(), 1);
    a.block(1, true).unwrap();
    assert!(told_of(&a).is_empty() && a.db.keys(&m::uploads()).unwrap().is_empty());
    a.set_photo(Some(&picture(2))).unwrap();
    places::renew(&a, crate::client::today()).unwrap();
    assert!(told_of(&a).is_empty());
    a.block(1, false).unwrap();
    assert_eq!(told_of(&a), [a.card().unwrap().number]);
    meet(&a, &b);
    assert!(view(&b).1.is_some());
}
