use std::time::Duration;

use futures_util::future::join_all;

use super::*;
use crate::db::DbError;
use crate::model::{Download, Kind, Spot, Sticker};
use crate::places::Owner;
use crate::styled::{BOLD, Run};
use crate::testkit::{Dir, friends, people};

/// Anna's channel and its reader. The network is not started yet.
pub(crate) fn channel(name: &str) -> (Dir, Vec<Arc<Client>>, u32, u32) {
    let (dir, all) = people(name, 2);
    let own = all[0].create_channel("Новости").unwrap();
    let link = all[0].channels().unwrap()[0].link.clone();
    assert!(Client::is_channel(&link) && !Client::is_channel("msgr:2:abc"));
    let there = all[1].follow_channel(&link).unwrap();
    assert_eq!(
        all[1].follow_channel(&link).unwrap(),
        there,
        "the second subscription is the same one"
    );
    (dir, all, own, there)
}

/// Whoever holds the open app and pastes a link must not learn that the chat is here already.
#[test]
fn a_link_says_nothing_of_a_hidden_subscription() {
    let (_dir, all, own, there) = channel("hidden-reader");
    let (link, reader) = (all[0].channels().unwrap().remove(0).link, &all[1]);
    reader.hide(there, "тихий омут").unwrap();
    let second = reader.follow_channel(&link).unwrap();
    assert!(second != there && second != own);
    assert_eq!(reader.channels().unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), [second]);
    assert_eq!(reader.follow_channel(&link).unwrap(), second);
}

pub(crate) fn load(c: &Client, id: u32) -> Channel {
    c.db.get(&m::channel(id)).unwrap().unwrap()
}

/// The last post as a reader gets it.
fn newest(a: &Client, own: u32) -> (Post, Digest) {
    let c = load(a, own);
    let (public, head) = open_head(&c.read, &c.print, &page(a, own, 0).unwrap()).unwrap();
    open_page(&c.read, &public, head.last, &page(a, own, head.last as u16).unwrap()).unwrap()
}

/// It was pinned and came first; then the connection broke before the others were there.
#[test]
fn a_pinned_post_that_came_before_the_others_is_not_shown_again() {
    let (_dir, all, own, there) = channel("twice");
    all[0].send_text(own, "раз").unwrap();
    let (post, hash) = newest(&all[0], own);
    let come = || all[1].db.write(|t| show(t, there, post.clone(), &hash)).unwrap();
    assert_eq!((come(), come()), (true, false));
    assert_eq!(texts(&all[1], there), ["раз"]);
    let reader = load(&all[1], there);
    let known = |last| latest(&all[1].db, &Channel { last, ..load(&all[1], there) }).unwrap();
    // Nor is it forgotten when some of the others have come.
    assert_eq!((reader.last, known(0), known(1), known(9)), (0, post.number, post.number, 9));
    // In its turn comes another one: the owner has gone back to a copy and written anew.
    let ahead = |hash: Digest| {
        let key = m::echo(there, post.number);
        let echo = Echo { ahead: Some(hash), ..all[1].db.get(&key).unwrap().unwrap() };
        all[1].db.write(|t| t.put(&key, &echo)).unwrap();
        accept(&all[1], there, Some(vec![(post.clone(), hash)])).unwrap()
    };
    let begin = load(&all[1], there);
    let again = || all[1].db.write(|t| t.put(&m::channel(there), &begin)).unwrap();
    assert!(ahead(hash));
    again();
    let other = Bytes([1; 48]);
    all[1]
        .db
        .write(|t| {
            let key = m::echo(there, post.number);
            let echo: Echo = t.get(&key)?.unwrap();
            t.put(&key, &Echo { ahead: Some(other), ..echo })
        })
        .unwrap();
    // Also if the person has deleted it meanwhile.
    let seq = all[1].messages(there, 1).unwrap()[0].seq;
    all[1].remove_message(there, seq).unwrap();
    assert!(!accept(&all[1], there, Some(vec![(post.clone(), hash)])).unwrap());
    assert!(load(&all[1], there).broken);
}

pub(crate) fn texts(c: &Client, id: u32) -> Vec<String> {
    let text = |m: Message| match m.body {
        Body::Text(text) => text.plain(),
        Body::Media { ready, .. } => format!("файл {ready}"),
        Body::Spot(spot) => format!("место {}", spot.lat),
        Body::Sticker(sticker) => format!("стикер {}", sticker.emoji),
        _ => "?".into(),
    };
    c.messages(id, 500).unwrap().into_iter().map(text).collect()
}

/// Starts them all and waits until the condition holds.
pub(crate) async fn until(all: &[Arc<Client>], done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let run = join_all(all.iter().map(|c| c.run()));
    tokio::select! {
        _ = run => unreachable!(),
        r = tokio::time::timeout(Duration::from_secs(60), wait) => r.expect("waited in vain"),
    }
}

#[tokio::test]
async fn posts_reach_the_reader_and_only_the_owner_writes() {
    let (_dir, all, own, there) = channel("channel");
    let (a, b) = (&all[0], &all[1]);
    let bold = [Run { start: 0, end: 4, style: BOLD }];
    a.send_text(own, Styled::new("первая", &bold)).unwrap();
    let photo = Kind::Photo { width: 3, height: 4 };
    a.send_media(own, vec![7; 40_000], photo).unwrap();
    assert_eq!(b.send_text(there, "я тоже"), Err(ClientError::ReadOnly));
    assert_eq!(a.send_text(own, "я".repeat(9_000)), Err(ClientError::TooLarge));
    assert_eq!(a.send_text(own, "  "), Err(ClientError::BadInput));
    a.send_spot(own, None, Spot { lat: -5, lon: 7, accuracy: 0 }, false).unwrap();
    a.send_sticker(own, None, Sticker { set: 1, number: 2, emoji: "👌".into() }).unwrap();
    until(&all, || texts(b, there) == ["первая", "файл true", "место -5", "стикер 👌"]).await;
    let view = &b.channels().unwrap()[0];
    assert_eq!((view.name.as_str(), view.mine, view.unread), ("Новости", false, 4));
    assert!(view.online && !view.broken);
    assert_eq!(
        b.live().peer(there).refused,
        0,
        "the pause after the first failure would be twice as long"
    );
    let first = b.messages(there, 4).unwrap().remove(0).body;
    assert!(matches!(first, Body::Text(t) if t.runs() == bold));
    let Body::Media { blob, .. } = b.messages(there, 3).unwrap()[0].body else { panic!() };
    assert_eq!(b.media(blob).unwrap().unwrap(), [7; 40_000]);
    crate::testkit::read(b, there, u64::MAX);
    assert_eq!(b.channels().unwrap()[0].unread, 0);
    b.set_draft(there, "черновик").unwrap();

    // While the reader was away, more records appeared: they will get them in order and each once.
    for n in 0..20 {
        a.send_text(own, format!("{n}")).unwrap();
    }
    until(&all, || texts(b, there).len() == 24).await;
    let numbers: Vec<_> = (0..20).map(|n| n.to_string()).collect();
    assert_eq!(texts(b, there)[4..], numbers);
    // Posts stand by their numbers, whatever the clock of the owner says.
    let first = b.messages(there, 500).unwrap().remove(0);
    let key = m::message(there, first.seq);
    b.db.write::<_, DbError>(|t| t.put(&key, &Message { time_ms: u64::MAX, ..first })).unwrap();
    assert_eq!(texts(b, there)[0], "первая");
    // Counters and the queue have nothing to do with a channel.
    assert_eq!((a.status().waiting, b.status().waiting), (0, 0));

    b.remove_channel(there).unwrap();
    a.remove_channel(own).unwrap();
    for c in [a, b] {
        assert!(c.channels().unwrap().is_empty());
        for key in [m::messages(1), m::pages(1), m::uploads(), m::downloads()] {
            assert!(c.db.write::<_, DbError>(|t| t.keys(&key)).unwrap().is_empty());
        }
    }
    assert!(a.book().unwrap().logs.is_empty() && b.book().unwrap().follows.is_empty());
}

#[tokio::test]
async fn a_new_reader_starts_with_the_latest_posts() {
    let (_dir, all, own, there) = channel("latest");
    for n in 0..60 {
        all[0].send_text(own, format!("{n}")).unwrap();
    }
    until(&all, || !texts(&all[1], there).is_empty() && load(&all[1], there).last == 61).await;
    let got = texts(&all[1], there);
    assert_eq!((got.len(), got[0].as_str(), got[49].as_str()), (50, "10", "59"));
}

/// The owner deletes a post only from their own screen: it stays in the journal, and its file has to stay with it.
#[tokio::test]
async fn a_post_deleted_from_the_screen_is_still_read() {
    let (_dir, all, own, there) = channel("post-gone");
    let a = &all[0];
    a.send_media(own, vec![7; 40_000], Kind::Photo { width: 3, height: 4 }).unwrap();
    a.remove_message(own, a.messages(own, 1).unwrap()[0].seq).unwrap();
    assert!(texts(a, own).is_empty());
    until(&all, || texts(&all[1], there) == ["файл true"]).await;
    a.remove_channel(own).unwrap();
    let left = |key: &[u8]| a.db.keys(key).unwrap().len();
    assert_eq!((left(&m::blobs()), left(&m::uploads())), (0, 0));
}

/// The owner brought back an old copy of the database: there are fewer records, and then different ones at the same places.
#[tokio::test]
async fn a_log_that_changed_its_past_is_not_read_further() {
    let (_dir, all, own, there) = channel("fork");
    let (a, b) = (&all[0], &all[1]);
    a.send_text(own, "одна").unwrap();
    let copy = (load(a, own), a.db.get::<Vec<u8>>(&m::page(own, 0)).unwrap().unwrap());
    a.send_text(own, "другая").unwrap();
    until(&all, || texts(b, there).len() == 2).await;
    let before = load(b, there);
    let back = || {
        a.db.write::<_, DbError>(|t| {
            t.put(&m::channel(own), &copy.0)?;
            t.put(&m::page(own, 0), &copy.1)
        })
        .unwrap();
    };
    let reset = || b.db.write::<_, DbError>(|t| t.put(&m::channel(there), &before)).unwrap();

    back();
    until(&all, || b.channels().unwrap()[0].broken).await;
    // The same number of records, but the last one is different.
    reset();
    a.send_text(own, "не та").unwrap();
    until(&all, || b.channels().unwrap()[0].broken).await;
    // More records, but they continue something other than what we read.
    reset();
    a.send_text(own, "и ещё").unwrap();
    until(&all, || b.channels().unwrap()[0].broken).await;
    assert_eq!(texts(b, there), ["одна", "другая"]);
}

/// The head names one last post, and another one signed by the same owner lies at its place.
#[tokio::test]
async fn a_post_the_head_does_not_speak_of_is_not_taken() {
    let (_dir, all, own, there) = channel("other");
    let (a, b) = (&all[0], &all[1]);
    let before = load(a, own);
    a.send_text(own, "одна").unwrap();
    let body = Wire::Text { part: 0, parts: 1, bytes: "другая".into() };
    let other = Post { number: 2, prev: before.hash, time_ms: 5, name: before.name, body };
    let (signed, _) = sign(&owner(before.seed.as_ref().unwrap()).unwrap(), &other).unwrap();
    let signed = seal_page(&before.read, 2, signed, [1; 12]).unwrap();
    a.db.write::<_, DbError>(|t| t.put(&m::page(own, 2), &signed)).unwrap();
    until(&all, || b.channels().unwrap()[0].broken).await;
    assert!(texts(b, there).is_empty());
}

/// The owner signed the last number, for which the reader would not have enough memory. The channel does not answer,
/// the reader's program is intact, and what was read stays.
#[tokio::test]
async fn an_absurd_number_is_refused() {
    let (_dir, all, own, there) = channel("absurd");
    let (a, b) = (&all[0], &all[1]);
    a.send_text(own, "одна").unwrap();
    until(&all, || texts(b, there).len() == 1).await;
    let c = load(a, own);
    let identity = owner(c.seed.as_ref().unwrap()).unwrap();
    let head = Head { last: u32::MAX, ..sample(1) };
    let head = seal_page(&c.read, 0, sign_head(&identity, &head).unwrap(), [1; 12]).unwrap();
    a.db.write::<_, DbError>(|t| t.put(&m::page(own, 0), &head)).unwrap();
    b.live().peers.clear();
    until(&all, || !b.live().peer(there).pause().is_zero()).await;
    assert!(!b.channels().unwrap()[0].online);
    assert_eq!((load(b, there).last, texts(b, there).len()), (2, 1));
}

/// An acquaintance of the owner cannot learn from the answers of the services that they run the channel, and another reader
/// cannot learn that we read it too.
#[test]
fn nothing_ties_a_channel_to_its_owner_or_reader() {
    let (_dir, a, b) = friends("untied");
    let own = a.create_channel("Новости").unwrap();
    a.send_media(own, vec![1; 100], Kind::Voice { ms: 1 }).unwrap();
    a.send_media(1, vec![2; 100], Kind::Voice { ms: 1 }).unwrap();
    let book = a.book().unwrap();
    let (at, main) = (book.logs[0].1, book.main.unwrap());
    let on = |place| {
        let mut all: Vec<_> =
            book.names.iter().filter(|((at, _), _)| *at == place).map(|(_, o)| *o).collect();
        all.sort_by_key(|o| format!("{o:?}"));
        all
    };
    assert!(matches!(on(at)[..], [Owner::File(_), Owner::Log(id)] if id == own));
    let personal = on(main);
    assert!(personal.contains(&Owner::Reads(1)) && !personal.contains(&Owner::Log(own)));
    assert_eq!(personal.iter().filter(|o| matches!(o, Owner::File(_))).count(), 1);
    assert_eq!(book.hints.keys().filter(|(place, _)| *place == at).count(), 1);

    let there = b.follow_channel(&a.channels().unwrap()[0].link).unwrap();
    let c = load(&a, own);
    let (public, _) = open_head(&c.read, &c.print, &page(&a, own, 0).unwrap()).unwrap();
    assert!(public[..] == owner(c.seed.as_ref().unwrap()).unwrap().public()[..]);
    accept(&b, there, Some(vec![newest(&a, own)])).unwrap();
    assert_eq!(b.db.scan::<Download>(&m::downloads()).unwrap().len(), 1);
    assert!(!b.book().unwrap().names.values().any(|o| matches!(o, Owner::Wants(_))));
}

#[test]
fn forged_and_foreign_pages_are_refused() {
    let (own, other) = (owner(&key(1)).unwrap(), owner(&key(2)).unwrap());
    let body = Wire::Text { part: 0, parts: 1, bytes: "привет".into() };
    let post = Post { number: 3, prev: Bytes([4; 48]), time_ms: 5, name: "Имя".into(), body };
    let (signed, digest) = sign(&own, &post).unwrap();
    let seal = |index, plain: &[u8]| seal_page(&key(7), index, plain.to_vec(), [8; 12]).unwrap();
    let open = |public, number, page: &[u8]| open_page(&key(7), public, number, page);
    let page = seal(3, &signed);
    assert_eq!(page.len(), CHUNK);
    assert!(open(own.public(), 3, &page).unwrap() == (post.clone(), digest));
    // A foreign signature, a foreign read key, at a wrong place, truncated.
    assert!(open(other.public(), 3, &page).is_err());
    assert!(open_page(&key(9), own.public(), 3, &page).is_err());
    assert!(open(own.public(), 4, &page).is_err());
    assert!(open(own.public(), 4, &seal(4, &signed)).is_err(), "the number inside is different");
    assert!(open(own.public(), 3, &page[..page.len() - 1]).is_err());
    // Any damaged byte of a record shows through the signature.
    for at in [0, 100, SIG, SIG + 1, SIG + 5, SIG + 60, signed.len() - 1] {
        let mut bad = signed.clone();
        bad[at] ^= 1;
        assert!(open(own.public(), 3, &seal(3, &bad)).is_err(), "{at}");
    }
    let open = |page: &[u8]| open_head(&key(7), &own.fingerprint(), page);
    let head = sign_head(&own, &sample(3)).unwrap();
    assert!(open(&seal(0, &head)).unwrap().1 == sample(3));
    assert!(
        open(&seal(0, &sign_head(&other, &sample(3)).unwrap())).is_err() && open(&page).is_err()
    );
    for at in [0, IDPK, IDPK + SIG, IDPK + SIG + 61, head.len() - 1] {
        let mut bad = head.clone();
        bad[at] ^= 1;
        assert!(open(&seal(0, &bad)).is_err(), "{at}");
    }
    // What was signed as a post is not a head.
    assert!(open(&seal(0, &[&own.public()[..], &signed].concat())).is_err());

    // A kind from a future version and a text of several parts are not shown, but they do not break the chain.
    let mut raw = post.encode().unwrap();
    raw[0] = 77;
    let (unknown, len) = Post::decode(&[&raw[..], &[0; 9]].concat()).unwrap();
    assert!(unknown.body == Wire::Unknown && len == raw.len());
    // The first one is only the beginning, and nothing stands before it.
    let first = Post { number: 1, ..post.clone() };
    assert!(Post::decode(&first.encode().unwrap()).unwrap().0.body == Wire::Unknown);
    let zero = sign(&own, &Post { number: 0, ..post.clone() }).unwrap().0;
    assert!(open_page(&key(7), own.public(), 0, &seal(0, &zero)).is_err());
    let long = Wire::Text { part: 0, parts: 1, bytes: vec![b'a'; PAGE - SIG] };
    assert!(sign(&own, &Post { body: long, ..post.clone() }).is_err(), "it would not fit");
    let body = Wire::Text { part: 0, parts: 2, bytes: "при".into() };
    let mut raw = Post { body, ..post }.encode().unwrap();
    assert!(Post::decode(&raw).unwrap().0.body == Wire::Unknown);
    // Same for data of a known kind that we do not understand: the text cannot be parsed as a file.
    raw[0] = 3;
    assert!(Post::decode(&raw).unwrap().0.body == Wire::Unknown);
}

fn sample(last: u32) -> Head {
    let mut tally = Tally { views: 1000, ..Tally::default() };
    (tally.kinds[0], tally.kinds[23]) = (7, rough(u32::MAX));
    let mut tallies = vec![tally];
    tallies.resize(last.min(WINDOW) as usize, Tally::default());
    let (pins, hash) = (vec![1, last], Bytes([3; 48]));
    let pins = if last == 1 { vec![1] } else { pins };
    Head { version: 5, last, hash, reactions: true, pins, tallies }
}

#[test]
fn a_head_says_nothing_impossible() {
    let read = |head: &Head| Head::decode(&head.encode().unwrap()).map(|(head, _)| head);
    let good = sample(9);
    assert!(read(&good).unwrap() == good && good.first() == 1 && sample(99).first() == 50);
    let raw = good.encode().unwrap();
    assert_eq!(Head::decode(&[&raw[..], &[0; 9]].concat()).unwrap().1, raw.len());
    assert!((0..raw.len()).all(|len| Head::decode(&raw[..len]).is_err()));
    let pins = |pins| read(&Head { pins, ..good.clone() }).is_err();
    assert!(pins(vec![0]) && pins(vec![10]) && pins(vec![3, 3]) && pins(vec![4, 3]));
    let many = |n| read(&Head { last: 99, pins: (1..=n).collect(), ..sample(99) }).is_err();
    assert!(!many(MAX_PINS as u32) && many(MAX_PINS as u32 + 1));
    let tallies = |last, n| {
        read(&Head { last, pins: vec![], tallies: vec![Tally::default(); n], ..good.clone() })
            .is_err()
    };
    assert!(tallies(0, 0) && tallies(9, 8) && tallies(9, 10) && !tallies(9, 9));
    assert!(tallies(99, 49) && tallies(99, 51) && !tallies(99, 50));
    assert!(!tallies(65_535, 50) && tallies(65_536, 50));
    // The fullest one fits into its page.
    let tallies = vec![Tally { views: 1, kinds: [1; KINDS] }; WINDOW as usize];
    let full = Head { last: 99, pins: (1..=MAX_PINS as u32).collect(), tallies, ..good };
    let page = sign_head(&owner(&key(1)).unwrap(), &full).unwrap();
    assert!(page.len() == 13_853 && seal_page(&key(7), 0, page, [8; 12]).is_ok());
    // Kinds out of order, twice or unknown.
    for kinds in [[2, 1], [1, 1], [0, 1], [1, 25]] {
        let mut raw = raw.clone();
        (raw[76], raw[81]) = kinds.into();
        assert!(Head::decode(&raw).is_err(), "{kinds:?}");
    }
    // More exact than it is shown, or nothing at all.
    for (views, first) in [(1_001, 7), (1_000, 1_001), (1_000, 0)] {
        let mut raw = raw.clone();
        raw[71..75].copy_from_slice(&u32::to_be_bytes(views));
        raw[77..81].copy_from_slice(&u32::to_be_bytes(first));
        assert!(Head::decode(&raw).is_err(), "{views} {first}");
    }
}

/// A new reader takes the latest posts, but the very first one has nothing before it.
#[test]
fn a_beginning_has_no_past() {
    let (_dir, all, _own, there) = channel("no-past");
    let post = |number| {
        let (prev, body) = (Bytes([4; 48]), Wire::Unknown);
        Post { number, prev, time_ms: 5, name: "Имя".into(), body }
    };
    for (number, goes_on) in [(2, true), (1, false)] {
        let new = Channel { last: 0, hash: Bytes([0; 48]), broken: false, ..load(&all[1], there) };
        all[1].db.write::<_, DbError>(|t| t.put(&m::channel(there), &new)).unwrap();
        let posts = vec![(post(number), Bytes([5; 48]))];
        assert_eq!(accept(&all[1], there, Some(posts)).unwrap(), goes_on);
    }
}

fn key(b: u8) -> Key {
    Zeroizing::new([b; 32])
}

/// A chunk replaced by another reader does not spoil the file forever.
#[test]
fn a_spoiled_channel_file_is_fetched_again() {
    let (_dir, all, own, there) = channel("spoiled");
    let (a, b) = (&all[0], &all[1]);
    a.send_media(own, vec![7; 20_000], Kind::Voice { ms: 1 }).unwrap();
    accept(b, there, Some(vec![newest(a, own)])).unwrap();
    let take = |file: &[u8]| {
        let (_, d) = b.db.scan::<Download>(&m::downloads()).unwrap().remove(0);
        for (i, part) in (0..).zip(file.chunks(attachments::PLAIN)) {
            let chunk = attachments::seal_chunk(&d.key, part.to_vec(), i, d.size).unwrap();
            assert!(attachments::take(b, d.blob, i, &chunk).unwrap());
        }
    };
    take(&[8; 20_000]);
    assert_eq!(texts(b, there), ["файл false"]);
    let (_, d) = b.db.scan::<Download>(&m::downloads()).unwrap().remove(0);
    assert!(d.next_ms > crate::client::now_ms() && !d.have.contains(&true));
    take(&[7; 20_000]);
    assert_eq!(texts(b, there), ["файл true"]);
}
