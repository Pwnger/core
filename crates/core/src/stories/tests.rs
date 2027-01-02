use std::sync::Arc;
use std::time::Instant;

use msgr_net::crypto::Key;
use msgr_net::local::Local;
use msgr_net::mailbox::Mailbox as Store;
use msgr_net::net::{Net, onion};
use msgr_net::pass::{Terms, issue};
use msgr_net::store::{CHUNK, ENVELOPE};
use msgr_net::text::encode_link;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use zeroize::Zeroizing;

use super::*;
use crate::content::WATCHED;
use crate::identity::Seed;
use crate::model::Message;
use crate::places::Owner;
use crate::testkit::{
    Dir, carry, change, contact, friends, options, outbox as queue, people, texts,
};

const VIDEO: Kind = Kind::Video { width: 480, height: 640, ms: 60_000 };

fn file(c: &Client, data: &[u8], kind: Kind) -> Attached {
    let blob = c.new_file().unwrap();
    c.write_file(blob, 0, data).unwrap();
    Attached { kind, blob, name: String::new(), once: false }
}

fn publish(c: &Client, data: &[u8]) {
    c.publish_story(&file(c, data, VIDEO)).unwrap();
}

fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

/// A mailbox, and the link to so many megabytes in it. The next one here is the same after a restart.
fn mailbox(dir: &Dir, megabytes: u32) -> (Arc<Store>, JoinHandle<()>, String) {
    let (key, address): (Key, Key) = (Zeroizing::new([1; 32]), Zeroizing::new([2; 32]));
    let pass = issue(&key, Terms { until: u32::MAX, megabytes, serial: 1 }).unwrap();
    let link = [&onion(&address)[..], &pass].concat();
    let (store, net) = (Store::new(key, 64 << 20), Net::Local(Local::new(dir.0.join("net"))));
    let own = store.clone();
    let task = tokio::spawn(async move {
        tokio::join!(net.run(), own.serve(&net, &address));
    });
    (store, task, encode_link("msgrbox:1:", Zeroizing::new(link)).to_string())
}

fn start(c: &Arc<Client>) -> JoinHandle<()> {
    let c = c.clone();
    tokio::spawn(async move { c.run().await })
}

async fn stop(task: JoinHandle<()>) {
    task.abort();
    let _ = task.await;
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(60), "waited in vain: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn mine(c: &Client) -> Mine {
    c.my_stories().unwrap().pop().unwrap()
}

fn theirs(c: &Client) -> Option<Theirs> {
    c.stories().unwrap().pop()
}

fn state(c: &Client) -> Option<Loaded> {
    theirs(c).map(|s| s.state)
}

fn row(c: &Client) -> (Vec<u8>, Story) {
    c.db.scan(&m::stories()).unwrap().pop().unwrap()
}

fn row_of(c: &Client) -> (Vec<u32>, Vec<u32>) {
    let a: m::Audience = c.db.get(m::AUDIENCE).unwrap().unwrap();
    (a.people, a.aside)
}

fn tale_row(c: &Client) -> (Vec<u8>, Tale) {
    c.db.scan(&m::tales_all()).unwrap().pop().unwrap()
}

/// The letters about our stories have been confirmed.
fn heard(c: &Client) -> bool {
    c.my_stories().unwrap().iter().all(|s| s.told)
        && !queue(c).iter().any(|(_, i)| outbox::kind(i) == Some(STORY))
}

fn no_leavings(c: &Client) -> bool {
    c.db.keys(&m::leaving_all()).unwrap().is_empty()
}

/// Tells about a story without a network.
fn say(c: &Client) {
    tell(c, row(c).1.file.id).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_story_lies_in_the_mailbox_and_is_loaded_only_when_it_is_opened() {
    let (dir, a, b) = friends("story");
    let (store, post, link) = mailbox(&dir, 50);
    let (ta, tb) = (start(&a), start(&b));
    // Said to somebody who is not here yet, the news would come a minute later.
    until("both are here", || a.contacts().unwrap()[0].online).await;
    a.set_addresses(Some(&link), true).unwrap();
    // More than a file that mailboxes take.
    let video = bytes(files::SMALL + 100_000);
    publish(&a, &video);
    assert_eq!((mine(&a).people, mine(&a).told), (1, false));
    until("it is told of", || theirs(&b).is_some()).await;
    let all = usize::from(attachments::count(video.len() as u32));
    assert_eq!((mine(&a).placed, mine(&a).told), (Some((all, all)), true));
    let s = theirs(&b).unwrap();
    assert_eq!((s.contact, s.kind, s.size as usize, s.seen), (1, VIDEO, video.len(), false));
    // Nobody has asked for it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&b), Some(Loaded::No));
    assert!(b.db.scan::<Download>(&m::downloads()).unwrap().is_empty());
    assert_eq!(b.watch_story(1, &s.id), Ok(()));
    assert!(!theirs(&b).unwrap().seen, "nothing has been shown yet");

    // The phone of the author is off, and the story is there all the same.
    until("the word about it is confirmed", || heard(&a)).await;
    until("they know where it lies", || contact(&b).place.mailbox.is_some()).await;
    stop(ta).await;
    b.open_story(1, &s.id).unwrap();
    until("it is loaded", || matches!(state(&b), Some(Loaded::Ready(_)))).await;
    let Some(Loaded::Ready(blob)) = state(&b) else { panic!() };
    assert_eq!(b.read_file(blob, 0, u32::MAX).unwrap(), video);
    assert!(store.load().0 > video.len(), "it is there for the others too");
    for _ in 0..2 {
        b.watch_story(1, &s.id).unwrap();
    }
    b.answer_story(1, &s.id, " красиво ", false).unwrap();
    b.answer_story(1, &s.id, "🔥", true).unwrap();
    assert_eq!(b.answer_story(1, &s.id, "ого", true), Err(ClientError::BadInput));

    let ta = start(&a);
    until("the answers have come", || texts(&a).len() == 2).await;
    until("and the view", || mine(&a).seen.len() == 1).await;
    let seen = mine(&a).seen;
    assert!(seen[0].0 == 1 && (mine(&a).time_ms..=now_ms()).contains(&seen[0].1));
    // Each side shows its own copy.
    let about = |c: &Client| {
        let all = c.messages(1, 9).unwrap().into_iter();
        all.map(|m| (m.story.unwrap(), m.scene.map(|s| s.blob))).collect::<Vec<_>>()
    };
    let expected =
        |blob| [false, true].map(|reaction| (About { id: s.id, reaction }, blob)).to_vec();
    assert_eq!(about(&a), expected(Some(mine(&a).blob)));
    assert_eq!(about(&b), expected(Some(blob)));

    // Taken back, it is gone everywhere, and the answers stay without a picture.
    a.drop_story(mine(&a).seq).unwrap();
    assert!(a.my_stories().unwrap().is_empty());
    until("it is gone from the other side", || theirs(&b).is_none()).await;
    until("and from the mailbox", || no_leavings(&a)).await;
    assert!(store.load().0 < 200_000);
    assert_eq!((about(&a), about(&b)), (expected(None), expected(None)));
    assert_eq!(b.open_story(1, &s.id), Err(ClientError::NotFound));
    for c in [&a, &b] {
        assert!(c.db.scan::<Blob>(&m::blobs()).unwrap().is_empty());
    }
    for task in [ta, tb, post] {
        stop(task).await;
    }
}

/// The mailbox keeps everything in memory. When it starts anew, the story comes back to it, and so do the letters that lay
/// there for somebody without a mailbox.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_restarted_mailbox_has_lost_comes_back() {
    let (dir, a, b) = friends("story-restart");
    let (_, post, link) = mailbox(&dir, 1);
    let (ta, tb) = (start(&a), start(&b));
    // Said to somebody who is not here yet, the news would come a minute later.
    until("both are here", || a.contacts().unwrap()[0].online).await;
    a.set_addresses(Some(&link), true).unwrap();
    publish(&a, &bytes(50_000));
    until("it is told of", || theirs(&b).is_some()).await;
    until("all is confirmed", || heard(&a)).await;
    until("they know where it lies", || contact(&b).place.mailbox.is_some()).await;
    stop(tb).await;
    a.send_text(1, "заберёшь потом").unwrap();
    until("the letter lies there", || {
        a.messages(1, 1).unwrap()[0].status == m::MessageStatus::Sent
    })
    .await;
    let before = row(&a).1.born;
    stop(post).await;
    // It has been away for so long that the next attempt would be hours later.
    let (key, mut s) = row(&a);
    (s.file.tries, s.file.next_ms) = (30, now_ms() + 3_600_000);
    a.db.write(|t| t.put(&key, &s)).unwrap();
    let (store, post, _) = mailbox(&dir, 1);
    until("the story is there again", || {
        let s = row(&a).1;
        s.born != before && s.file.left.is_empty()
    })
    .await;
    until("and so is the letter", || {
        let goes = |i: &outbox::Meta| i.message.is_some() && i.next_ms <= now_ms();
        store.load().0 >= 4 * CHUNK + ENVELOPE && !a.live().outbox.values().any(goes)
    })
    .await;
    stop(ta).await;
    let tb = start(&b);
    let id = theirs(&b).unwrap().id;
    b.open_story(1, &id).unwrap();
    until("both have come", || {
        matches!(state(&b), Some(Loaded::Ready(_))) && texts(&b) == ["заберёшь потом"]
    })
    .await;
    stop(tb).await;
    stop(post).await;
}

/// Without a mailbox the phone gives the story out itself. As soon as it lies in a mailbox, it does not any more.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_mailbox_the_story_comes_from_the_phone() {
    let (dir, a, b) = friends("story-phone");
    let (ta, tb) = (start(&a), start(&b));
    let photo = bytes(70_000);
    a.publish_story(&file(&a, &photo, Kind::Photo { width: 3, height: 4 })).unwrap();
    assert!(mine(&a).placed.is_none());
    until("it is told of", || theirs(&b).is_some()).await;
    let id = theirs(&b).unwrap().id;
    b.open_story(1, &id).unwrap();
    until("it is loaded", || matches!(state(&b), Some(Loaded::Ready(_)))).await;
    let seq = mine(&a).seq;
    assert!(serve(&a, seq, 0).is_some());
    // The number of the file opens it only while the chat may be seen.
    let Some(Loaded::Ready(blob)) = state(&b) else { panic!() };
    assert!(a.shows_file(mine(&a).blob).unwrap() && b.shows_file(blob).unwrap());
    b.hide(1, "тайна тайна").unwrap();
    assert!(!b.shows_file(blob).unwrap());
    let (_, post, link) = mailbox(&dir, 1);
    a.set_addresses(Some(&link), true).unwrap();
    until("it lies in the mailbox", || serve(&a, seq, 0).is_none()).await;
    assert_eq!(mine(&a).placed, Some((5, 5)));
    // The mailbox is away: the phone helps out again.
    stop(post).await;
    until("the phone gives it out", || serve(&a, seq, 0).is_some()).await;
    stop(ta).await;
    stop(tb).await;
}

/// A mailbox without room for the story does not keep it from those who can come to us. And what cannot be found is said to
/// be missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_story_that_cannot_be_found_waits_for_the_person() {
    let (dir, a, b) = friends("story-full");
    let (_, post, link) = mailbox(&dir, 1);
    let (ta, tb) = (start(&a), start(&b));
    // Said to somebody who is not here yet, the news would come a minute later.
    until("both are here", || a.contacts().unwrap()[0].online).await;
    a.set_addresses(Some(&link), true).unwrap();
    // Two of these fit into three eighths of a megabyte, the third does not.
    (0..3).for_each(|_| publish(&a, &[7; 10 * attachments::PLAIN]));
    until("all are told of", || b.stories().unwrap().len() == 3).await;
    assert!(a.my_stories().unwrap().iter().any(|s| s.placed.unwrap().0 == 0 && s.told));
    stop(ta).await;
    stop(post).await;
    let id = theirs(&b).unwrap().id;
    b.open_story(1, &id).unwrap();
    until("it is given up", || {
        // Two minutes are too long for a test. Again and again: news of the author begins them anew.
        b.db.write::<_, DbError>(|t| {
            // Written once more in the middle of a search, it would make that one count for nothing.
            let ago = now_ms() - 120_000;
            let begun = |d: &Download| !d.held && d.created_ms > ago;
            for (key, d) in t.scan::<Download>(&m::downloads())?.into_iter().filter(|d| begun(&d.1))
            {
                t.put(&key, &Download { created_ms: ago, next_ms: 0, ..d })?;
            }
            Ok(())
        })
        .unwrap();
        state(&b) == Some(Loaded::Failed)
    })
    .await;
    b.open_story(1, &id).unwrap();
    assert!(matches!(state(&b), Some(Loaded::Comes { here: 0, .. })), "once more");
    // The author is back: what the person has asked for comes by itself.
    until("they are known to be away", || !b.live().peer(1).answered()).await;
    b.db.write::<_, DbError>(|t| {
        for (key, d) in t.scan::<Download>(&m::downloads())? {
            t.put(&key, &Download { held: true, tries: 5, next_ms: u64::MAX / 2, ..d })?;
        }
        Ok(())
    })
    .unwrap();
    let ta = start(&a);
    until("it is loaded", || matches!(state(&b), Some(Loaded::Ready(_)))).await;
    stop(ta).await;
    stop(tb).await;
}

#[test]
fn what_is_no_story_is_not_published() {
    let (_dir, a, _b) = friends("story-limits");
    let video = |ms| Kind::Video { width: 1, height: 1, ms };
    let publish = |data: &[u8], kind| a.publish_story(&file(&a, data, kind));
    assert_eq!(publish(&[1], video(MAX_MS + 1)), Err(ClientError::BadInput));
    assert_eq!(publish(&[1], Kind::Voice { ms: 1 }), Err(ClientError::BadInput));
    assert_eq!(publish(&vec![1; MAX_STORY + 1], video(1)), Err(ClientError::TooLarge));
    let once = Attached { once: true, ..file(&a, &[1], video(1)) };
    assert_eq!(a.publish_story(&once), Err(ClientError::BadInput));
    let twice = file(&a, &[1], video(1));
    a.publish_story(&twice).unwrap();
    assert_eq!(a.publish_story(&twice), Err(ClientError::BadInput), "it has an owner");
    for _ in 1..MAX_ALIVE {
        publish(&[1], Kind::Circle { ms: MAX_MS }).unwrap();
    }
    assert_eq!(publish(&[1], video(1)), Err(ClientError::TooMany));
    a.set_audience(false, &[], &[]).unwrap();
    a.drop_story(mine(&a).seq).unwrap();
    assert_eq!(publish(&[1], video(1)), Err(ClientError::NoReaders));
    assert_eq!(a.drop_story(999), Err(ClientError::NotFound));
}

/// Whatever comes under the name of a story is accepted, or it would come again for two weeks, but not all of it is kept.
#[test]
fn a_story_from_the_net_is_checked() {
    let (_dir, a, b) = friends("story-net");
    let now = now_ms();
    let send = |size, ms, time_ms| {
        let hash = msgr_net::crypto::Bytes([0; 48]);
        let media = Media {
            kind: crate::content::MediaKind::Circle,
            once: false,
            key: Zeroizing::new([1; 32]),
            size,
            hash,
            duration_ms: ms,
            width: 0,
            height: 0,
            name: String::new(),
        };
        let mark = Mark { time_ms, ..a.mark(1).unwrap() };
        a.db.write(|t| a.enqueue_as(t, 1, vec![Wire::Story(media)], &mark)).unwrap();
        for _ in 0..2 {
            carry(&a, &b);
            carry(&b, &a);
        }
        assert!(queue(&a).iter().all(|(_, i)| i.once), "it is confirmed whatever it is");
        b.stories().unwrap().len()
    };
    assert_eq!(send(0, 1, now), 0, "empty");
    assert_eq!(send(MAX_STORY as u32 + 1, 1, now), 0, "too big");
    assert_eq!(send(1, MAX_MS + 1, now), 0, "too long");
    assert_eq!(send(1, 1, now - DAY_MS), 0, "too old");
    assert_eq!(send(1, 1, now + DAY_MS), 1);
    assert!(theirs(&b).unwrap().time_ms <= now_ms(), "not from the future");
    let many: Vec<_> = (0..2 * MAX_ALIVE).map(|_| send(1, 1, now)).collect();
    assert_eq!(many[2 * MAX_ALIVE - 2..], [2 * MAX_ALIVE; 2]);
    // Those whose day is over take nobody's place, swept away or not.
    b.db.write::<_, DbError>(|t| {
        let all = t.scan::<Tale>(&m::tales_all())?;
        all.into_iter().try_for_each(|(key, s)| t.put(&key, &Tale { time_ms: now - DAY_MS, ..s }))
    })
    .unwrap();
    assert_eq!(send(1, 1, now), 1);
}

#[test]
fn a_day_later_nothing_is_left() {
    let (_dir, a, b) = friends("story-day");
    publish(&a, &bytes(20_000));
    say(&a);
    carry(&a, &b);
    assert_eq!(sweep(&b).unwrap(), Some(tale_row(&b).1.time_ms + DAY_MS));
    b.open_story(1, &theirs(&b).unwrap().id).unwrap();
    let age = |c: &Client, by: i64| {
        c.db.write::<_, DbError>(|t| {
            for (key, s) in t.scan::<Story>(&m::stories())? {
                let time_ms = now_ms().saturating_add_signed(by);
                t.put(&key, &Story { time_ms, lies: Vec::new(), ..s })?;
            }
            for (key, s) in t.scan::<Tale>(&m::tales_all())? {
                t.put(&key, &Tale { time_ms: now_ms().saturating_add_signed(by), ..s })?;
            }
            Ok(())
        })
        .unwrap();
    };
    // The clock was ahead when it came and has been put right: it does not stay longer for that.
    for c in [&a, &b] {
        age(c, 3 * DAY_MS as i64);
        assert!(sweep(c).unwrap().is_none());
        assert!(sweep(c).unwrap().is_some_and(|due| due <= now_ms() + DAY_MS));
        age(c, -(DAY_MS as i64));
        // Not shown even before it is swept away.
        assert!(c.stories().unwrap().is_empty() && c.my_stories().unwrap().is_empty());
        assert_eq!(sweep(c).unwrap(), None);
        assert!(c.db.scan::<Story>(&m::stories()).unwrap().is_empty());
        assert!(c.db.scan::<Tale>(&m::tales_all()).unwrap().is_empty());
        assert!(c.db.scan::<Blob>(&m::blobs()).unwrap().is_empty());
        assert!(c.db.scan::<Download>(&m::downloads()).unwrap().is_empty());
    }
    // It ended by itself: nobody has to be told.
    assert!(queue(&a).iter().all(|(_, i)| outbox::kind(i) != Some(crate::content::ENOUGH)));
}

#[test]
fn a_story_taken_back_does_not_come() {
    let (_dir, a, b) = friends("story-back");
    publish(&a, &[1; 100]);
    say(&a);
    // Nobody could have seen it yet: not a word about it.
    a.drop_story(mine(&a).seq).unwrap();
    assert!(queue(&a).is_empty());
    publish(&a, &[2; 100]);
    say(&a);
    let late = a.export_bundle().unwrap();
    a.drop_story(mine(&a).seq).unwrap();
    // The news that it is over comes first.
    carry(&a, &b);
    b.import_bundle(&late).unwrap();
    assert!(b.stories().unwrap().is_empty());
    // It came under one number of a person, and the word that it is over under another.
    publish(&a, &[3; 100]);
    say(&a);
    carry(&a, &b);
    let id = theirs(&b).unwrap().id;
    b.db.write(|t| {
        Contact { id: 2, ..Contact::load(t, 1)?.unwrap() }.save(t)?;
        crate::attachments::enough(&b, t, 2, &id, &mut After::default())
    })
    .unwrap();
    assert!(b.stories().unwrap().is_empty());
    let marked = |t: &mut Tx<'_>| t.has(&m::seen(&m::who(2, None), &t.name(&id)?));
    assert!(b.db.write::<_, DbError>(marked).unwrap(), "nor does it come back under the other one");
}

/// The clock was ahead and has been put right: the parts of a film stand as they did.
#[test]
fn a_clock_put_right_does_not_mix_the_parts() {
    let (_dir, a, _b) = friends("story-clock");
    (1..=3).for_each(|n| publish(&a, &[n; 100]));
    let order = || a.my_stories().unwrap().iter().map(|s| s.seq).collect::<Vec<_>>();
    let before = order();
    // All of them were ahead, or only the last one.
    for first in [0, 2] {
        let now = now_ms();
        a.db.write::<_, DbError>(|t| {
            for (n, (key, s)) in (0..).zip(t.scan::<Story>(&m::stories())?) {
                let ahead = if n < first { 0 } else { 3 * DAY_MS };
                t.put(&key, &Story { time_ms: now + n + ahead, ..s })?;
            }
            Ok(())
        })
        .unwrap();
        sweep(&a).unwrap();
        let times = a.my_stories().unwrap().iter().map(|s| s.time_ms).collect::<Vec<_>>();
        assert!(times.windows(2).all(|t| t[0] < t[1]) && times.iter().all(|t| *t <= now_ms()));
        assert_eq!((order(), before.len()), (before.clone(), 3));
    }
}

/// Only those who were shown the story are counted, each of them once, at a time that could have been.
#[test]
fn views_are_counted_once() {
    let (_dir, a, _b) = friends("story-views");
    publish(&a, &[1; 100]);
    let (id, time) = (row(&a).1.id, mine(&a).time_ms);
    let watch = |contact, id: &MessageId, at| {
        a.db.write(|t| watched(t, contact, id, at, &mut After::default())).unwrap();
        mine(&a).seen
    };
    assert!(watch(2, &id, time).is_empty() && watch(1, &[7; 16], time).is_empty());
    let seen = watch(1, &id, time - 1);
    assert!(seen[0].1 >= time, "not before it was published");
    assert_eq!(watch(1, &id, time), seen);
}

#[test]
fn nothing_of_the_stories_gets_into_a_backup() {
    let (dir, a, b) = friends("story-copy");
    for (from, to) in [(&a, &b), (&b, &a)] {
        publish(from, &bytes(20_000));
        say(from);
        carry(from, to);
    }
    a.open_story(1, &theirs(&a).unwrap().id).unwrap();
    let list = a.put_list(None, "Семья", &[1]).unwrap();
    a.set_audience(false, &[], &[list]).unwrap();
    a.set_about("Я").unwrap();
    let copy = dir.0.join("copy");
    a.export_backup(&copy).unwrap();
    assert!(a.stories().unwrap().len() == 1 && a.my_stories().unwrap().len() == 1);
    let seed = Seed::from_words(&a.words("x").unwrap()).unwrap();
    let new = Client::restore(&dir.0.join("new"), "y", &seed, &copy, options(&dir)).unwrap();
    assert!(new.stories().unwrap().is_empty() && new.my_stories().unwrap().is_empty());
    assert!(new.db.scan::<Blob>(&m::blobs()).unwrap().is_empty());
    assert!(new.db.scan::<Download>(&m::downloads()).unwrap().is_empty());
    let brief = |i: &Outgoing| {
        matches!(outbox::kind(i), Some(STORY | crate::content::WATCHED | crate::content::PROFILE))
    };
    assert!(!queue(&new).iter().any(|(_, i)| brief(i)));
    assert_eq!(
        (new.lists().unwrap(), new.audience().unwrap()),
        (a.lists().unwrap(), a.audience().unwrap())
    );
    assert_eq!(new.card().unwrap().about, "Я");
    // They have not answered us yet, but the letter about a story can wait for that.
    assert!(contact(&new).restored && new.readers().unwrap() == [1]);
    new.set_audience(true, &[], &[]).unwrap();
    assert_eq!(new.readers().unwrap(), [1]);
}

/// Anna and `count` - 1 people whom only she knows. Their numbers with her are 1, 2…
fn company(name: &str, count: usize) -> (Dir, Vec<Arc<Client>>) {
    let (dir, all) = people(name, count);
    for other in &all[1..] {
        let (_, link) = all[0].invite("Друг").unwrap();
        other.join(&link, "Анна").unwrap();
        for _ in 0..4 {
            carry(&all[0], other);
            carry(other, &all[0]);
        }
    }
    (dir, all)
}

#[test]
fn the_person_chooses_who_sees_the_stories() {
    let (_dir, all) = company("audience", 5);
    let a = &all[0];
    let readers = || {
        let mut all = a.readers().unwrap();
        all.sort_unstable();
        all
    };
    let change = |id, f: fn(&mut Contact)| {
        a.db.write::<_, DbError>(|t| {
            let mut c = Contact::load(t, id)?.unwrap();
            f(&mut c);
            c.save(t)
        })
        .unwrap();
    };
    a.invite("Ещё не ответил").unwrap();
    assert_eq!(readers(), [1, 2, 3, 4], "everybody who has become a contact");
    let family = a.put_list(None, " Семья ", &[1, 2, 2, 77]).unwrap();
    assert_eq!(
        a.lists().unwrap()[0],
        m::List { id: family, name: "Семья".into(), people: vec![1, 2] }
    );
    a.set_audience(false, &[4], &[family, 99]).unwrap();
    assert_eq!(
        a.audience().unwrap(),
        m::Audience { all: false, people: vec![4], lists: vec![family], ..Default::default() }
    );
    assert_eq!(readers(), [1, 2, 4]);
    a.set_audience(true, &[4], &[family]).unwrap();
    assert_eq!(readers(), [3]);
    // Those whom a list kept away do not begin to see the stories because the list is gone.
    a.put_list(Some(family), "Родня", &[1]).unwrap();
    assert_eq!(readers(), [2, 3]);
    a.drop_list(family).unwrap();
    assert_eq!((readers(), a.audience().unwrap().people), (vec![2, 3], vec![1, 4]));
    assert_eq!(a.drop_list(family), Err(ClientError::NotFound));
    assert_eq!(a.put_list(Some(family), "Родня", &[1]), Err(ClientError::NotFound));

    // Somebody from a common group is no contact until we have written to them or compared the codes.
    a.set_audience(true, &[], &[]).unwrap();
    change(1, |c| c.via = Some(50));
    change(2, |c| (c.via, c.verified) = (Some(50), true));
    change(3, |c| c.hidden = true);
    assert_eq!(readers(), [2, 4]);
    a.set_audience(false, &[1, 3], &[]).unwrap();
    assert_eq!(readers(), [1], "named by the person");
    // The same person once more, and that time they have not answered yet.
    let load = |id| a.db.get::<Contact>(&m::contact(id)).unwrap().unwrap();
    let save = |c: Contact| a.db.write::<_, DbError>(|t| c.save(t)).unwrap();
    let (inviter, before) = (load(1).peer.unwrap(), load(3));
    let stage = Stage::Joining { secret: Default::default(), inviter, pending: None };
    save(Contact { peer: Some(inviter), hidden: false, stage, ..load(3) });
    a.set_audience(false, &[3], &[]).unwrap();
    assert_eq!(readers(), [1], "the story goes to them, and the screen has to say so");
    save(before);
    a.set_audience(true, &[], &[]).unwrap();
    // A line in the chat that says who has set the timer is no letter.
    a.set_timer(1, 3600).unwrap();
    assert_eq!(readers(), [2, 4]);
    a.send_text(1, "привет").unwrap();
    assert_eq!(readers(), [1, 2, 4]);
    let last = a.messages(1, 1).unwrap()[0].seq;
    a.remove_message(1, last).unwrap();
    assert_eq!(readers(), [1, 2, 4], "deleted, it was written all the same");

    // A hidden chat is neither counted nor lost.
    let work = a.put_list(None, "Работа", &[1, 2]).unwrap();
    a.set_audience(false, &[2, 4], &[]).unwrap();
    a.hide(2, "тайна тайна").unwrap();
    a.conceal();
    assert_eq!((readers(), a.audience().unwrap().people), (vec![4], vec![4]));
    assert_eq!(a.lists().unwrap()[0].people, [1]);
    a.put_list(Some(work), "Работа", &[]).unwrap();
    a.set_audience(false, &[1, 4], &[]).unwrap();
    a.reveal("тайна тайна").unwrap();
    assert_eq!((readers(), a.lists().unwrap()[0].people.clone()), (vec![1, 2, 4], vec![2]));
    // The other way round and back: one kept away from the stories does not begin to see them unnoticed.
    a.set_audience(true, &[2, 4], &[]).unwrap();
    a.conceal();
    a.set_audience(false, &[4], &[]).unwrap();
    assert_eq!(row_of(a), (vec![4], vec![2]), "nor is it shown to them, as to those who are named");
    assert_eq!(a.audience().unwrap().aside, [0; 0]);
    a.set_audience(true, &[4], &[]).unwrap();
    a.reveal("тайна тайна").unwrap();
    assert_eq!((readers(), row_of(a)), (vec![1], (vec![2, 4], vec![])));
    // Kept away by a list that is written anew while it is in force: not let in either by what was chosen long before.
    a.put_list(Some(work), "Работа", &[]).unwrap();
    a.set_audience(false, &[2, 4], &[]).unwrap();
    a.conceal();
    a.set_audience(true, &[], &[work]).unwrap();
    assert_eq!(row_of(a).1, [2]);
    a.reveal("тайна тайна").unwrap();
    a.put_list(Some(work), "Работа", &[2]).unwrap();
    assert_eq!(row_of(a).1, [0; 0]);
    // Named among the few by the person themselves: the old exception is over.
    a.set_audience(false, &[2, 4], &[]).unwrap();
    a.conceal();
    a.set_audience(true, &[], &[]).unwrap();
    assert_eq!(row_of(a), (vec![], vec![2]), "nor are they kept away from the stories for all");
    a.reveal("тайна тайна").unwrap();
    a.set_audience(true, &[2, 4], &[]).unwrap();
    // Marked while the chat was there, written when it no longer was.
    a.put_list(Some(work), "Работа", &[1]).unwrap();
    a.conceal();
    a.put_list(Some(work), "Работа", &[1, 2]).unwrap();
    assert_eq!(a.lists().unwrap()[0].people, [1]);
    a.reveal("тайна тайна").unwrap();
    assert_eq!(a.lists().unwrap()[0].people, [1, 2]);

    // They get the stories like everybody else, and what they have seen is shown only together with the chat.
    a.set_audience(false, &[1, 2], &[]).unwrap();
    a.conceal();
    publish(a, &[1; 100]);
    let id = row(a).1.id;
    for contact in [1, 2] {
        a.db.write(|t| watched(t, contact, &id, now_ms(), &mut After::default())).unwrap();
    }
    let count = || (mine(a).people, mine(a).seen.len());
    assert_eq!((count(), row(a).1.to.len()), ((1, 1), 2));
    a.reveal("тайна тайна").unwrap();
    assert_eq!(count(), (2, 2));
    a.drop_story(mine(a).seq).unwrap();
    a.set_audience(false, &[2], &[]).unwrap();
    a.conceal();
    let photo = file(a, &[1], VIDEO);
    assert_eq!(a.publish_story(&photo), Err(ClientError::NoReaders), "as if there were nobody");
    a.reveal("тайна тайна").unwrap();
    a.set_audience(false, &[1, 2, 4], &[]).unwrap();

    // Whoever is removed is gone from everywhere, and will not hear of a story that waits.
    publish(a, &[1; 100]);
    say(a);
    assert_eq!(mine(a).people, 3);
    a.remove_contact(2).unwrap();
    assert_eq!((mine(a).people, a.lists().unwrap()[0].people.clone()), (2, vec![1]));
    assert_eq!(a.audience().unwrap().people, [1, 4]);
    assert!(queue(a).iter().all(|(_, i)| i.contact != 2));
    // The same person under two numbers: what was chosen outlives the one that goes.
    a.db.write::<_, DbError>(|t| {
        let peer = Contact::load(t, 1)?.unwrap().peer;
        Contact { peer, ..Contact::load(t, 4)?.unwrap() }.save(t)
    })
    .unwrap();
    a.set_audience(false, &[1], &[]).unwrap();
    a.hide(1, "тайна тайна").unwrap();
    a.conceal();
    a.set_audience(true, &[], &[]).unwrap();
    assert_eq!(row_of(a), (vec![], vec![1]));
    a.set_audience(true, &[], &[work]).unwrap();
    assert_eq!(row_of(a), (vec![], vec![]), "kept away by a list since then");
    a.reveal("тайна тайна").unwrap();
    a.set_audience(false, &[1], &[]).unwrap();
    a.conceal();
    a.set_audience(true, &[4], &[]).unwrap();
    assert_eq!(
        row_of(a),
        (vec![4], vec![]),
        "allowed before under the other number, which is hidden"
    );
    a.reveal("тайна тайна").unwrap();
    a.unhide(1).unwrap();
    a.set_audience(true, &[], &[]).unwrap();
    let then = a.who_sees().unwrap();
    // One that is out already goes on for the number that is left.
    a.publish_all(&[file(a, &[1; 100], VIDEO)], None, &then).unwrap();
    say(a);
    assert_eq!(a.db.scan::<Story>(&m::stories()).unwrap().last().unwrap().1.to, [4]);
    a.set_audience(true, &[4], &[]).unwrap();
    a.db.write(|t| outbox::heard(a, t, 4, 7, |_| true)).unwrap();
    a.remove_contact(4).unwrap();
    let last = a.db.scan::<Story>(&m::stories()).unwrap().pop().unwrap().1;
    assert_eq!(last.to, [1]);
    let told = queue(a).into_iter().filter(|(_, i)| tells(i, &last.id));
    assert_eq!(
        told.map(|(_, i)| (i.contact, i.sealed_ms)).collect::<Vec<_>>(),
        [(1, 7)],
        "the letter about it may not have gone yet: it goes there, and so does the word that it is over"
    );
    assert_eq!((a.audience().unwrap().people, a.readers().unwrap().contains(&1)), (vec![1], false));
    a.set_audience(true, &[], &[]).unwrap();
    a.publish_all(&[file(a, &[1; 100], VIDEO)], None, &then).unwrap();
    assert_eq!(mine(a).people, 1, "chosen under the number that is gone");
    for _ in 0..99 {
        a.put_list(None, "Ещё", &[]).unwrap();
    }
    assert_eq!(a.put_list(None, "Лишний", &[]), Err(ClientError::TooMany));
}

/// The one who was removed takes their stories along.
#[test]
fn a_removed_contact_leaves_no_story() {
    let (_dir, a, b) = friends("story-removed");
    publish(&a, &bytes(20_000));
    say(&a);
    carry(&a, &b);
    let id = theirs(&b).unwrap().id;
    b.open_story(1, &id).unwrap();
    b.answer_story(1, &id, "ого", false).unwrap();
    // It is only being loaded: there is nothing to show with the answer.
    let last: Message = b.messages(1, 1).unwrap().remove(0);
    assert!(last.story.is_some() && last.scene.is_none());
    b.remove_contact(1).unwrap();
    assert!(b.stories().unwrap().is_empty());
    for prefix in [m::tales_all(), m::blobs(), m::downloads(), vec![b'a']] {
        assert!(b.db.keys(&prefix).unwrap().is_empty());
    }
}

/// A film as it is told of, with a name made of `n`.
fn film(n: u8) -> Media {
    Media {
        kind: crate::content::MediaKind::Video,
        once: false,
        key: Zeroizing::new([n; 32]),
        size: 100,
        hash: msgr_net::crypto::Bytes([n; 48]),
        duration_ms: 1000,
        width: 9,
        height: 9,
        name: String::new(),
    }
}

/// A person under two numbers, and the one that reaches them is hidden: the story goes there, and the screen speaks of the
/// other one. Under the number in sight they may hear nothing any more.
#[test]
fn a_story_goes_to_the_number_that_works() {
    let (_dir, a, _b) = friends("story-number");
    let twin = Contact { id: 2, made: u64::MAX, ..contact(&a) };
    // Back through a common group after losing the database: still ours, and only the new number reaches them.
    let back = Contact { via: Some(9), written: false, ..twin.clone() };
    a.db.write::<_, DbError>(|t| back.save(t)).unwrap();
    assert_eq!(a.readers().unwrap(), [2]);
    // To the eye they are only somebody from a group: as a reader they would tell of the hidden chat.
    a.hide(1, "тихий омут").unwrap();
    for all in [true, false] {
        a.reveal("тихий омут").unwrap();
        a.set_audience(all, if all { &[] } else { &[1] }, &[]).unwrap();
        assert_eq!(a.readers().unwrap(), [2]);
        a.conceal();
        assert!(a.readers().unwrap().is_empty());
        let story = a.publish_story(&file(&a, &[2; 100], VIDEO));
        assert!(matches!(story, Err(ClientError::NoReaders)));
    }
    a.reveal("тихий омут").unwrap();
    a.unhide(1).unwrap();
    a.set_audience(true, &[], &[]).unwrap();
    a.db.write::<_, DbError>(|t| twin.save(t)).unwrap();
    a.hide(2, "тайна тайна").unwrap();
    a.conceal();
    assert_eq!(a.readers().unwrap(), [1], "one fewer would tell that there is another number");
    publish(&a, &[1; 100]);
    let (_, s) = a.db.scan::<Story>(&m::stories()).unwrap().remove(0);
    assert_eq!(s.to, [2]);
    a.db.write(|t| watched(t, 2, &s.id, now_ms(), &mut After::default())).unwrap();
    let who = || (mine(&a).people, mine(&a).seen.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    assert_eq!(who(), (1, vec![1]));
    a.reveal("тайна тайна").unwrap();
    assert_eq!(who(), (1, vec![2]));
    a.conceal();
    // Somebody from a common group is no reader of what is meant for everybody, and is not named as one. What was published
    // before stays as it was.
    change(&a, |c| (c.via, c.written) = (Some(9), false));
    assert_eq!((a.readers().unwrap(), who()), (vec![], (1, vec![1])));
    change(&a, |c| c.via = None);
    // An invitation that has run out reaches nobody, however late it was made.
    let prekey = crate::handshake::Prekey::inviter(&a.identity, 1).unwrap();
    let stage = Stage::Invited { secret: Default::default(), prekey, answered: None };
    let old = Contact { id: 3, restored: true, stage: stage.clone(), ..contact(&a) };
    let out = Contact { id: 4, made: u64::MAX, stage, ..contact(&a) };
    let all = [contact(&a), old, out].map(|c| (0, c));
    assert_eq!(audience::same(&all, &[contact(&a)], &contact(&a)), Some(3));
    a.reveal("тайна тайна").unwrap();
    a.remove_contact(2).unwrap();
    a.db.write::<_, DbError>(|t| {
        Contact { id: 5, made: 1, ..all[2].1.clone() }.save(t)?;
        Contact { id: 4, created_day: 0, ..all[2].1.clone() }.save(t)
    })
    .unwrap();
    for (gone, left) in [(1, vec![5]), (5, vec![])] {
        a.remove_contact(gone).unwrap();
        let (_, s) = a.db.scan::<Story>(&m::stories()).unwrap().remove(0);
        assert_eq!(s.to, left);
    }
}

/// A film longer than a minute is published in parts, and the last of them may come first.
#[test]
fn parts_of_a_film_stand_in_their_order() {
    let (_dir, _a, b) = friends("story-parts");
    let (c, now) = (contact(&b), now_ms());
    // The last one is told of once more, under another number of the same person.
    let twin = Contact { id: 2, ..contact(&b) };
    b.db.write::<_, DbError>(|t| twin.save(t)).unwrap();
    for (n, c) in [(1_u8, &c), (0, &c), (0, &twin)] {
        let media = film(n);
        // By a clock that runs ahead, so that both are of the same moment here.
        let content = (&[n; 16], now + 600_000 + u64::from(n));
        b.db.write(|t| came(t, c, content, media, vec![], &mut After::default())).unwrap();
    }
    assert_eq!(b.stories().unwrap().iter().map(|s| s.id[0]).collect::<Vec<_>>(), [0, 1]);
}

fn change_second(b: &Client) {
    let twin = Contact { id: 2, hidden: true, ..contact(b) };
    b.db.write::<_, DbError>(|t| twin.save(t)).unwrap();
}

/// Their author may have deleted the number of ours that the story came to, and tells of it under another one.
#[test]
fn a_story_told_of_twice_is_seen_once() {
    let (_dir, _a, b) = friends("story-twice");
    let c = contact(&b);
    let twin = Contact { id: 2, hidden: true, ..contact(&b) };
    b.db.write::<_, DbError>(|t| twin.save(t)).unwrap();
    let tell = |c: &Contact| {
        let content = (&[5; 16], now_ms());
        b.db.write(|t| came(t, c, content, film(5), vec![], &mut After::default())).unwrap();
        b.db.scan::<Tale>(&m::tales_all())
            .unwrap()
            .iter()
            .map(|(_, s)| s.contact)
            .collect::<Vec<_>>()
    };
    assert_eq!((tell(&twin), theirs(&b).is_none()), (vec![2], true), "only a group needs this one");
    assert_eq!(tell(&c), [1], "it comes out of the shade");
    b.show_contact(2).unwrap();
    assert_eq!(tell(&Contact { hidden: false, ..twin }), [1], "and stays");
    let (key, s) = tale_row(&b);
    let blob = Some(file(&b, &bytes(9), Kind::Photo { width: 9, height: 9 }).blob);
    b.db.write::<_, DbError>(|t| t.put(&key, &Tale { blob, ..s.clone() })).unwrap();
    // That only a group needs it here, its author does not know: for them it may be the only one.
    change_second(&b);
    b.watch_story(1, &s.id).unwrap();
    b.watch_story(1, &s.id).unwrap();
    assert_eq!(queue(&b).iter().map(|(_, i)| i.contact).collect::<Vec<_>>(), [1, 2]);
}

/// It comes out of the shade with what has been loaded and seen of it, and each step into the light counts.
#[test]
fn a_story_out_of_the_shade_keeps_its_file() {
    let (_dir, _a, b) = friends("story-shade");
    let [open, locked, group] = [(1, false), (2, false), (3, true)].map(|(id, hidden)| Contact {
        id,
        hidden,
        ..contact(&b)
    });
    b.db.write::<_, DbError>(|t| locked.save(t).and_then(|()| group.save(t))).unwrap();
    b.hide(2, "пароль от чата").unwrap();
    let tell = |c: &Contact| {
        let content = (&[5; 16], now_ms());
        b.db.write(|t| came(t, c, content, film(5), vec![], &mut After::default())).unwrap();
        tale_row(&b)
    };
    assert_eq!([&group, &locked, &group].map(|c| tell(c).1.contact), [3, 2, 2]);
    let (key, s) = tale_row(&b);
    let blob = file(&b, &bytes(9), Kind::Photo { width: 9, height: 9 }).blob;
    b.db.write::<_, DbError>(|t| t.put(&key, &Tale { blob: Some(blob), seen: true, ..s })).unwrap();
    let s = tell(&open).1;
    assert_eq!((s.contact, s.blob, s.seen), (1, Some(blob), true));
    assert_eq!(&b.read_file(blob, 0, 9).unwrap()[..], bytes(9));
}

/// On a test stand the pauses are short; with the real one it is what §15 promises.
#[test]
fn a_view_is_told_of_after_a_real_pause() {
    for _ in 0..200 {
        assert!((20_000..100_000).contains(&linger(Duration::from_secs(15)).unwrap()));
    }
    assert!(linger(Duration::ZERO).is_ok() && linger(Duration::MAX).is_ok());
}

/// A recording for a story waits for a decision, also after a restart, and leaves its place when it goes.
#[test]
fn a_recording_waits_to_become_a_story() {
    let (_dir, a, _b) = friends("story-draft");
    let whole = file(&a, &bytes(20_000), Kind::Circle { ms: 9000 });
    a.attach(OURS, Some(whole.clone())).unwrap();
    assert_eq!(a.attached(OURS).unwrap().unwrap().blob, whole.blob);
    // Only a part of it goes: the rest is dropped.
    let part = file(&a, &bytes(9000), Kind::Circle { ms: 4000 });
    a.publish_made(&part, Some(whole.blob), &a.who_sees().unwrap()).unwrap();
    assert!(a.attached(OURS).unwrap().is_none() && !a.db.has(&m::blob(whole.blob)).unwrap());
    // All of it goes: a new recording does not touch it.
    let next = file(&a, &bytes(8000), Kind::Circle { ms: 3000 });
    a.attach(OURS, Some(next.clone())).unwrap();
    a.publish_story(&next).unwrap();
    a.attach(OURS, Some(file(&a, &bytes(70), Kind::Circle { ms: 1000 }))).unwrap();
    a.attach(OURS, None).unwrap();
    let mine = a.my_stories().unwrap();
    assert_eq!(mine.iter().map(|s| s.blob).collect::<Vec<_>>(), [part.blob, next.blob]);
    assert_eq!(a.media(next.blob).unwrap().unwrap(), bytes(8000));
}

/// Whoever is only in a group with us writes to us and publishes a story: the story comes first.
#[test]
fn a_story_that_overtakes_the_first_letter_is_not_lost() {
    let (_dir, a, b) = friends("story-first");
    change(&b, |c| (c.hidden, c.via) = (true, Some(9)));
    publish(&a, &[1; 100]);
    say(&a);
    carry(&a, &b);
    assert!(b.stories().unwrap().is_empty(), "there is no chat with them yet");
    a.send_text(1, "привет").unwrap();
    carry(&a, &b);
    assert_eq!(b.stories().unwrap().len(), 1);
}

/// Without a network the person learns in two minutes too that the story does not come.
#[tokio::test]
async fn an_offline_story_is_given_up_in_time() {
    let (_dir, a, b) = friends("story-offline");
    publish(&a, &[1; 100]);
    say(&a);
    carry(&a, &b);
    let id = theirs(&b).unwrap().id;
    b.open_story(1, &id).unwrap();
    assert!(!attachments::step(&b).await.unwrap() && !b.connected());
    assert_eq!(step(&b).await.unwrap(), Some(PAUSE));
    assert!(matches!(state(&b), Some(Loaded::Comes { .. })));
    let (key, d) = b.db.scan::<Download>(&m::downloads()).unwrap().remove(0);
    let age = |by: u64| {
        let d = Download { created_ms: now_ms() - by, ..d.clone() };
        b.db.write(|t| t.put(&key, &d)).unwrap();
    };
    age(100_000);
    assert!(step(&b).await.unwrap().unwrap() <= Duration::from_secs(20));
    age(120_000);
    step(&b).await.unwrap();
    assert_eq!(state(&b), Some(Loaded::Failed));
    // The network is here, and the person still wants it. Looked for in vain then, it is left alone.
    let net = online(&b).await;
    attachments::step(&b).await.unwrap();
    assert!(matches!(state(&b), Some(Loaded::Comes { .. })));
    age(120_000);
    attachments::step(&b).await.unwrap();
    assert!(matches!(state(&b), Some(Loaded::Comes { .. })), "the author has not been called yet");
    let mut news = b.events();
    attachments::step(&b).await.unwrap();
    assert_eq!(state(&b), Some(Loaded::Failed));
    assert_eq!(news.try_recv().unwrap(), Event::Stories, "the screen does not know it otherwise");
    crate::outbox::expire(&b).unwrap();
    attachments::step(&b).await.unwrap();
    assert_eq!(state(&b), Some(Loaded::Failed), "the hourly tidying is no reason to look again");
    stop(net).await;
}

/// The mailbox of the author has just not answered: it is asked again as soon as it may be, not a minute later. And what
/// their phone has begun to give, it goes on giving, though it was not to be reached for the letters.
#[tokio::test]
async fn a_story_waits_no_longer_than_its_mailbox() {
    let (dir, a, b) = friends("story-rest");
    let (_, post, link) = mailbox(&dir, 1);
    a.set_addresses(Some(&link), true).unwrap();
    carry(&a, &b);
    publish(&a, &bytes(300_000));
    say(&a);
    carry(&a, &b);
    b.open_story(1, &theirs(&b).unwrap().id).unwrap();
    let load = || b.db.scan::<Download>(&m::downloads()).unwrap().remove(0);
    let at = a.book().unwrap().mailbox.as_ref().unwrap().at;
    b.live().peer(1).next = Some(Instant::now() + Duration::from_secs(1800));
    b.live().mail_apart.insert(at, (1, Instant::now() + Duration::from_secs(9)));
    let net = online(&b).await;
    attachments::step(&b).await.unwrap();
    let left = load().1.next_ms - now_ms();
    assert!((5_000..=9_000).contains(&left), "{left}");

    let (key, mut d) = load();
    let phone =
        |d: &Download| attachments::sources(&b, d).unwrap().iter().any(|(_, mailbox)| !mailbox);
    assert!(phone(&d), "it is their turn after the first round");
    d.tries = 0;
    assert!(!phone(&d));
    d.have[0] = true;
    assert!(phone(&d));
    d.tries = 2;
    assert!(phone(&d), "two failures in a row are no reason to leave them");
    d.tries = 0;
    // The first round comes when the time is over. It may have been spent on the mailbox alone: there is one more.
    b.live().peer(1).next = None;
    (d.have[0], d.next_ms, d.created_ms) = (false, 0, now_ms() - 130_000);
    b.db.write(|t| t.put(&key, &d)).unwrap();
    for (tries, over) in [(1, false), (2, true)] {
        attachments::step(&b).await.unwrap();
        assert_eq!((load().1.tries, state(&b) == Some(Loaded::Failed)), (tries, over));
    }
    // The mailbox takes the call and says nothing: it is over in time all the same.
    b.live().mail_apart.clear();
    d.have[0] = false;
    (d.tries, d.next_ms, d.created_ms) = (3, 0, now_ms() - 118_000);
    b.db.write(|t| t.put(&key, &d)).unwrap();
    stop(post).await;
    let mute = Arc::new(Net::Local(Local::new(dir.0.join("net"))));
    let mut calls = mute.listen(&Zeroizing::new([2; 32]));
    let own = mute.clone();
    let run = tokio::spawn(async move { own.run().await });
    let short = Duration::from_millis(200);
    while mute.dial(&at, None).await.is_err() || timeout(short, calls.recv()).await.is_err() {
        tokio::time::sleep(short).await;
    }
    let (mut news, mut asked) = (b.events(), Vec::new());
    tokio::join!(
        async { timeout(Duration::from_secs(10), attachments::step(&b)).await.unwrap().unwrap() },
        async {
            while let Ok(Some(call)) = timeout(Duration::from_secs(3), calls.recv()).await {
                asked.push(call);
            }
        },
    );
    assert!(!asked.is_empty());
    assert_eq!(state(&b), Some(Loaded::Failed));
    assert_eq!(news.try_recv().unwrap(), Event::Stories);
    // It turned out to be silent while others waited for their turn to call: they do not call any more.
    b.live().mail_apart.clear();
    let places = b.dials.acquire_many(crate::client::DIALS as u32).await.unwrap();
    let all = attachments::sources(&b, &d).unwrap();
    let to = all.iter().find(|(_, mailbox)| *mailbox).unwrap().0.apart();
    let ask = Request::ChunkGet { id: [0; 32], index: 0 };
    let (answer, ()) = tokio::join!(b.request(&to, &ask, || ()), async {
        b.live().mail_apart.insert(at, (1, Instant::now() + Duration::from_secs(9)));
        drop(places);
    });
    assert!(answer.is_err());
    assert!(timeout(short, calls.recv()).await.is_err());
    // Others call for so long, and then the mailbox is silent for so long, that nothing would be left for the author.
    b.live().mail_apart.clear();
    b.live().peer(1).next = None;
    (d.tries, d.held, d.next_ms, d.created_ms) = (0, false, 0, now_ms());
    b.db.write(|t| t.put(&key, &d)).unwrap();
    let places = b.dials.acquire_many(crate::client::DIALS as u32).await.unwrap();
    tokio::time::pause();
    let (done, ()) = tokio::join!(attachments::step(&b), async {
        tokio::time::sleep(Duration::from_secs(70)).await;
        drop(places);
    });
    tokio::time::resume();
    assert!(done.unwrap() && b.live().peer(1).next.is_some(), "the author has not been called");
    assert!(b.live().mail_apart.contains_key(&at), "it would take as long the next time");
    stop(run).await;
    stop(net).await;
}

/// Only its network, and nothing that would work by itself.
async fn online(c: &Arc<Client>) -> JoinHandle<()> {
    let own = c.clone();
    let task = tokio::spawn(async move { own.net.run().await });
    until("there is a network", || c.connected()).await;
    task
}

/// A piece of a story from the phone of its author is no meeting: to go to them for letters now would tell their mailbox who
/// is watching.
#[tokio::test]
async fn a_story_from_the_phone_is_no_meeting() {
    let (_dir, a, b) = friends("story-meeting");
    publish(&a, &bytes(300_000));
    say(&a);
    carry(&a, &b);
    let (run, net) = (start(&a), online(&b).await);
    b.missed(1, None, b.sets_out());
    b.open_story(1, &theirs(&b).unwrap().id).unwrap();
    b.live().peer(1).next = None;
    b.live().arrived.clear();
    for _ in 0..200 {
        attachments::step(&b).await.unwrap();
        if matches!(state(&b), Some(Loaded::Ready(_))) {
            break;
        }
        // They are still on their way into the network.
        b.live().peer(1).next = None;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(matches!(state(&b), Some(Loaded::Ready(_))));
    {
        let mut live = b.live();
        let peer_waits = !live.peer(1).answered() && live.peer(1).next.is_none();
        assert!(live.arrived.is_empty() && peer_waits);
    }
    stop(run).await;
    stop(net).await;
}

/// A long video on its way to the mailbox does not silence what was published after it.
#[tokio::test]
async fn a_big_story_does_not_hold_up_the_next_one() {
    let (dir, a, _b) = friends("story-turn");
    let (_, post, link) = mailbox(&dir, 1);
    a.set_addresses(Some(&link), true).unwrap();
    let net = online(&a).await;
    let at = a.book().unwrap().mailbox.clone().unwrap();
    a.born(at.at, [1; 8]);
    publish(&a, &bytes(200_000));
    step(&a).await.unwrap();
    assert!(row(&a).1.lies == [at], "it is on its way there");
    publish(&a, &[1; 100]);
    let (key, s) = row(&a);
    a.db.write(|t| t.put(&key, &Story { time_ms: s.time_ms - ALONE_MS, ..s })).unwrap();
    assert!(step(&a).await.unwrap().is_none());
    let told: Vec<_> = a.my_stories().unwrap().iter().map(|s| s.told).collect();
    assert_eq!(told, [false, true]);
    stop(net).await;
    stop(post).await;
}

/// What has been seen is told of later, and nobody nearby learns the moment either.
#[test]
fn a_view_does_not_leave_early_with_a_neighbour() {
    let (_dir, a, b) = friends("story-early");
    publish(&a, &[1; 100]);
    say(&a);
    carry(&a, &b);
    let (key, s) = tale_row(&b);
    // As if it had been loaded, and then as if the disk had lost it.
    let blob = file(&b, &[1; 100], VIDEO).blob;
    b.db.write(|t| t.put(&key, &Tale { blob: Some(blob + 1), ..s.clone() })).unwrap();
    b.watch_story(1, &s.id).unwrap();
    assert!(!theirs(&b).unwrap().seen, "there was nothing to look at");
    b.db.write(|t| t.put(&key, &Tale { blob: Some(blob), ..s.clone() })).unwrap();
    b.watch_story(1, &s.id).unwrap();
    assert!(theirs(&b).unwrap().seen);
    let told = queue(&b).into_iter().rfind(|(_, i)| outbox::kind(i) == Some(WATCHED)).unwrap().1;
    assert!(told.next_ms > told.created_ms);
    // Nor does it send us to their mailbox at once.
    for (next_ms, goes) in [(now_ms() + 60_000, false), (now_ms(), true)] {
        b.live().outbox.values_mut().for_each(|i| i.next_ms = next_ms);
        assert_eq!(outbox::expects(&b.live(), 1), goes);
    }
    let due = |next_ms| {
        let mut all = queue(&b).into_iter();
        let (key, i) = all.rfind(|(_, i)| outbox::kind(i) == Some(WATCHED)).unwrap();
        b.db.write(|t| t.put(&key, &Outgoing { next_ms, ..i })).unwrap();
        carry(&b, &a);
        mine(&a).seen.len()
    };
    assert_eq!((due(now_ms() + 60_000), due(now_ms() - 1)), (0, 1));
}

/// A pause between two tries to put the story into the mailbox does not hold up those who are to hear of it. And when it is
/// over, only its name is left until the mailbox has let it go.
#[tokio::test]
async fn a_long_pause_does_not_silence_a_story() {
    let (dir, a, b) = friends("story-pause");
    let (_, post, link) = mailbox(&dir, 1);
    a.set_addresses(Some(&link), true).unwrap();
    let waits = |by: u64| {
        let (key, mut s) = row(&a);
        (s.file.tries, s.file.next_ms) = (30, now_ms() + 3_600_000);
        s.time_ms -= by;
        a.db.write(|t| t.put(&key, &s)).unwrap();
    };
    publish(&a, &[1; 100]);
    waits(0);
    assert!(step(&a).await.unwrap().is_some() && !mine(&a).told, "there is a mailbox");
    a.set_addresses(None, true).unwrap();
    waits(0);
    assert!(step(&a).await.unwrap().is_none() && mine(&a).told);

    let at = a.book().unwrap().former[0].mailbox.clone();
    let (key, mut s) = row(&a);
    s.lies = vec![at.clone()];
    a.db.write(|t| t.put(&key, &s)).unwrap();
    a.drop_story(s.file.id).unwrap();
    assert!(a.db.keys(&m::stories()).unwrap().is_empty());
    let (key, left) = a.db.scan::<Leaving>(&m::leaving_all()).unwrap().remove(0);
    assert_eq!(left.name, To::own(&at).unwrap().chunk_id(&s.file.key).unwrap());
    assert_eq!(step(&a).await.unwrap(), Some(PAUSE), "without a network nothing is to be done");
    assert!(!no_leavings(&a));
    let tired = Leaving { tries: 9, next_ms: now_ms() + 3_600_000, ..left.clone() };
    a.db.write(|t| t.put(&key, &tired)).unwrap();
    a.db.write(again).unwrap();
    assert_eq!(a.db.get::<Leaving>(&key).unwrap().unwrap().next_ms, 0, "the mailbox is back");
    a.db.write(|t| t.put(&key, &Leaving { until_ms: now_ms(), ..left })).unwrap();
    assert!(step(&a).await.unwrap().is_none() && no_leavings(&a), "forgotten there by itself");

    // Over before anybody has heard of it.
    publish(&a, &[1; 100]);
    waits(DAY_MS);
    assert!(step(&a).await.unwrap().is_some() && !row(&a).1.told);
    drop(b);
    stop(post).await;
}

/// The mailbox has started anew while the program was closed, and a story has ended.
#[tokio::test]
async fn what_has_happened_while_we_were_closed_is_noticed() {
    let (dir, a, _b) = friends("story-closed");
    let (_, post, link) = mailbox(&dir, 1);
    a.set_addresses(Some(&link), true).unwrap();
    let at = a.book().unwrap().mailbox.as_ref().unwrap().at;
    a.born(at, [1; 8]);
    a.born(msgr_net::net::onion(&Zeroizing::new([7; 32])), [2; 8]);
    a.send_text(1, "лежит в ящике").unwrap();
    let (key, item) = queue(&a).pop().unwrap();
    let far = Outgoing { ours: true, tries: 1, next_ms: now_ms() + 3_600_000, ..item };
    a.db.write(|t| t.put(&key, &far)).unwrap();
    publish(&a, &[1; 100]);
    let (story, s) = row(&a);
    a.db.write(|t| t.put(&story, &Story { time_ms: now_ms() - DAY_MS, ..s })).unwrap();
    drop(a);
    let a = Client::open(&dir.0.join("0"), "x", options(&dir)).unwrap();
    assert!(a.db.keys(&m::stories()).unwrap().is_empty());
    assert_eq!(a.live().born.len(), 1, "only of our own mailboxes");
    let next = || a.live().outbox[&m::seq_of(&key)].next_ms;
    a.born(at, [1; 8]);
    assert!(next() > now_ms(), "it is the same one");
    a.born(at, [3; 8]);
    assert!(next() <= now_ms());
    // Closed again before the letter has gone: the start is remembered, and nobody would tell of it once more.
    drop(a);
    let a = Client::open(&dir.0.join("0"), "x", options(&dir)).unwrap();
    assert!(a.live().outbox[&m::seq_of(&key)].next_ms <= now_ms());
    stop(post).await;
}

/// A photo from the disk of a computer. What was not published leaves nothing behind.
#[test]
fn a_photo_becomes_a_story_or_nothing() {
    let (_dir, a, _b) = friends("story-photo");
    let kind = Kind::Photo { width: 3, height: 4 };
    a.publish_photo(&[1; 100], kind, &a.who_sees().unwrap()).unwrap();
    assert_eq!(a.media(mine(&a).blob).unwrap().unwrap(), [1; 100]);
    // A long video goes in parts of a minute, all of them or none.
    let parts: Vec<_> = (0..MAX_ALIVE as u8).map(|i| file(&a, &[i], VIDEO)).collect();
    let all = |n: usize| a.publish_all(&parts[..n], None, &a.who_sees().unwrap());
    assert_eq!((all(MAX_ALIVE), a.my_stories().unwrap().len()), (Err(ClientError::TooMany), 1));
    all(3).unwrap();
    parts[3..].iter().for_each(|p| a.drop_file(p.blob).unwrap());
    let mine: Vec<_> = a.my_stories().unwrap().iter().map(|s| (s.seq, s.time_ms)).collect();
    assert!(mine.len() == 4 && mine.is_sorted_by(|a, b| a.0 < b.0 && a.1 < b.1), "in their order");
    assert_eq!(
        [mine[1].1, mine[3].1],
        [mine[2].1 - 1, mine[2].1 + 1],
        "whatever becomes of the clock"
    );
    for (seq, _) in &mine[1..] {
        a.drop_story(*seq).unwrap();
    }
    // While it was being prepared, everybody was chosen for the next one. Or nobody was.
    for (then, now) in [(false, true), (true, false)] {
        a.set_audience(then, &[], &[]).unwrap();
        let to = a.who_sees().unwrap();
        a.set_audience(now, &[], &[]).unwrap();
        assert_eq!(a.publish_photo(&[1; 100], kind, &to), Err(ClientError::NoReaders));
    }
    assert_eq!(a.db.keys(&m::blobs()).unwrap().len(), 1);
}

#[test]
fn a_story_cannot_be_asked_for_at_the_address_of_a_link() {
    let (_dir, a, _b) = friends("story-door");
    a.invite("Вера").unwrap();
    publish(&a, &bytes(100));
    let book = a.book().unwrap();
    let at = book.names.iter().filter(|(_, o)| matches!(o, Owner::Story(_)));
    assert_eq!(at.map(|((at, _), _)| *at).collect::<Vec<_>>(), [book.main.unwrap()]);
    assert_eq!(book.own.len(), 2);
}

/// What was under way when the person was blocked.
#[test]
fn a_block_stops_what_is_on_its_way_but_not_a_file() {
    let (_dir, a, b) = friends("blocked-way");
    let mut photo = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(99, 99).write_to(&mut photo, image::ImageFormat::Png).unwrap();
    b.set_photo(Some(&photo.into_inner())).unwrap();
    b.send_media(1, vec![7; 40_000], Kind::Voice { ms: 5 }).unwrap();
    let letters = || {
        for (key, i) in queue(&b) {
            let i = Outgoing { envelope: None, ..i };
            b.db.write::<_, DbError>(|t| t.put(&key, &i)).unwrap();
        }
        let mut all = crate::offline::parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        a.import_bundle(&crate::testkit::bundle(&all)).unwrap();
    };
    letters();
    assert!(contact(&a).card.coming.is_some());
    publish(&a, &[1; 100]);
    a.block(1, true).unwrap();
    // They never hear of our story, and their new photo is not shown.
    say(&a);
    assert!(queue(&a).iter().all(|(_, i)| outbox::kind(i) != Some(STORY)));
    assert!(row(&a).1.to.is_empty() && contact(&a).card.coming.is_none());
    // The file of a message that is in the chat still comes, and until then its sender keeps it.
    letters();
    carry(&a, &b);
    let sent = || b.messages(1, 1).unwrap()[0].status;
    assert_eq!(sent(), crate::model::MessageStatus::Waiting);
    carry(&b, &a);
    let file = a.messages(1, 1).unwrap().remove(0);
    assert!(matches!(file.body, crate::model::Body::Media { ready: true, .. }));
    carry(&a, &b);
    assert_eq!(sent(), crate::model::MessageStatus::Delivered);
    assert!(contact(&a).card.photo.is_none());
}

/// A file they did not want does not count as delivered because its sender has been blocked since.
#[test]
fn a_refused_file_stays_refused_after_a_block() {
    let (_dir, a, b) = friends("blocked-refused");
    b.send_media(1, vec![7; 40_000], Kind::Voice { ms: 5 }).unwrap();
    let letter = || {
        for (key, i) in queue(&b) {
            let i = Outgoing { envelope: None, ..i };
            b.db.write::<_, DbError>(|t| t.put(&key, &i)).unwrap();
        }
        let mut all = crate::offline::parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        a.import_bundle(&crate::testkit::bundle(&all)).unwrap();
    };
    letter();
    a.remove_message(1, a.messages(1, 1).unwrap()[0].seq).unwrap();
    a.block(1, true).unwrap();
    a.live().acks.clear();
    letter();
    assert!(a.live().acks.is_empty(), "nothing to confirm");
}
