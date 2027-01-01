use std::sync::Arc;

use super::*;
use crate::channels::tests::{channel, load, texts, until};
use crate::db::DbError;
use crate::model::Body;
use crate::testkit::{people, read};

fn last(c: &Client, chat: u32) -> Message {
    c.messages(chat, 500).unwrap().into_iter().rfind(|msg| msg.post != 0).unwrap()
}

/// What stands under the last post: views and reactions.
fn under(c: &Client, chat: u32) -> (u32, Vec<(String, usize, bool)>) {
    let msg = last(c, chat);
    let all = msg.reactions.into_iter().map(|r| (r.emoji, r.count, r.mine)).collect();
    (msg.echo.unwrap().views, all)
}

fn react(c: &Client, chat: u32, emoji: &str) -> Result<()> {
    c.react(chat, last(c, chat).seq, emoji)
}

/// Every change of the lines about pins: whether it went up, and whether it was ours.
fn lines(c: &Client, chat: u32) -> Vec<(bool, bool)> {
    let line = |msg: Message| match msg.body {
        Body::Pinned { on, .. } => Some((on, msg.outgoing)),
        _ => None,
    };
    c.messages(chat, 500).unwrap().into_iter().filter_map(line).collect()
}

fn pinned(c: &Client, chat: u32) -> Vec<String> {
    let text = |msg: Message| match msg.body {
        Body::Text(text) => text.plain(),
        _ => "?".into(),
    };
    c.pinned(chat).unwrap().into_iter().map(text).collect()
}

#[tokio::test]
async fn readers_are_counted_and_not_named() {
    let (_dir, all) = people("echoes", 3);
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    let own = a.create_channel("Новости").unwrap();
    let link = a.channels().unwrap()[0].link.clone();
    a.send_text(own, "привет").unwrap();
    let (at_b, at_c) = (b.follow_channel(&link).unwrap(), c.follow_channel(&link).unwrap());
    b.set_active(Some(at_b));
    c.set_active(Some(at_c));
    until(&all, || !texts(b, at_b).is_empty() && !texts(c, at_c).is_empty()).await;
    assert_eq!(under(a, own), (0, vec![]));
    // Nobody may react until the owner lets them.
    assert!(!last(b, at_b).echo.unwrap().open);
    assert_eq!(react(b, at_b, "👍"), Err(ClientError::NotFound));
    assert_eq!(b.set_channel_reactions(at_b, true), Err(ClientError::ReadOnly));
    a.set_channel_reactions(own, true).unwrap();
    until(&all, || b.channels().unwrap()[0].reactions && c.channels().unwrap()[0].reactions).await;

    // One has only looked, the other has an opinion at once: that is a view too.
    read(b, at_b, u64::MAX);
    assert_eq!(under(b, at_b), (1, vec![]));
    react(c, at_c, "🔥").unwrap();
    assert_eq!(react(c, at_c, "🦀"), Err(ClientError::BadInput));
    assert_eq!(under(c, at_c), (1, vec![("🔥".into(), 1, true)]));
    until(&all, || under(a, own) == (2, vec![("🔥".into(), 1, false)])).await;
    let both = (2, vec![("🔥".into(), 1, false)]);
    until(&all, || under(b, at_b) == both && under(c, at_c).0 == 2).await;
    assert_eq!(under(c, at_c).1, [("🔥".into(), 1, true)]);

    // The owner has an opinion too, and everybody may change theirs or take it back.
    react(a, own, "👍").unwrap();
    react(b, at_b, "👍").unwrap();
    react(c, at_c, "👍").unwrap();
    until(&all, || under(a, own) == (2, vec![("👍".into(), 3, true)])).await;
    react(b, at_b, "").unwrap();
    react(a, own, "").unwrap();
    until(&all, || under(a, own) == (2, vec![("👍".into(), 1, false)])).await;
    until(&all, || under(b, at_b) == (2, vec![("👍".into(), 1, false)])).await;

    // Without reactions the views go on.
    a.set_channel_reactions(own, false).unwrap();
    a.send_text(own, "ещё").unwrap();
    until(&all, || texts(b, at_b).len() == 2 && !b.channels().unwrap()[0].reactions).await;
    read(b, at_b, u64::MAX);
    until(&all, || under(a, own) == (1, vec![])).await;
    assert!(b.messages(at_b, 2).unwrap()[0].reactions.is_empty());
}

#[tokio::test]
async fn pinned_posts_reach_everybody() {
    let (_dir, mut all, own, there) = channel("pins");
    let seqs = |c: &Client, chat| -> Vec<u64> {
        c.messages(chat, 500).unwrap().into_iter().filter(|m| m.post != 0).map(|m| m.seq).collect()
    };
    for n in 0..60 {
        all[0].send_text(own, format!("{n}")).unwrap();
    }
    let (a, b) = (all[0].clone(), all[1].clone());
    b.set_active(Some(there));
    a.pin_letter(own, seqs(&a, own)[0], true).unwrap();
    // What was pinned before they came stands first, and nothing says that it has just been done.
    until(&all, || load(&b, there).version != 0).await;
    assert_eq!((texts(&b, there).len(), texts(&b, there)[0].as_str()), (51, "0"));
    assert_eq!((pinned(&b, there), lines(&b, there)), (vec!["0".to_owned()], vec![]));
    assert_eq!(b.channels().unwrap()[0].unread, 51);
    assert_eq!(b.pin_letter(there, seqs(&b, there)[0], false), Err(ClientError::ReadOnly));

    // An earlier one than they have read comes now, one of the latest is here already.
    a.pin_letter(own, seqs(&a, own)[5], true).unwrap();
    a.pin_letter(own, seqs(&a, own)[59], true).unwrap();
    until(&all, || pinned(&b, there).len() == 3).await;
    assert_eq!(pinned(&a, own), ["0", "5", "59"]);
    assert_eq!(lines(&b, there), [(true, false); 2]);
    assert!(load(&b, there).last == 61 && !load(&b, there).broken);

    // A reader who has deleted a post does not get it again, and the owner who has deleted one takes it off.
    b.remove_message(there, seqs(&b, there)[0]).unwrap();
    a.remove_message(own, seqs(&a, own)[59]).unwrap();
    until(&all, || load(&b, there).pins == [2, 7]).await;
    assert_eq!(
        (pinned(&b, there), pinned(&a, own)),
        (vec!["5".to_owned()], vec!["0".into(), "5".into()])
    );
    a.pin_letter(own, seqs(&a, own)[5], false).unwrap();
    until(&all, || pinned(&b, there).is_empty()).await;
    assert_eq!(lines(&b, there).last(), Some(&(false, false)));
    for seq in &seqs(&a, own)[1..MAX_PINS] {
        a.pin_letter(own, *seq, true).unwrap();
    }
    assert_eq!(a.pin_letter(own, seqs(&a, own)[40], true), Err(ClientError::TooMany));
    all.truncate(1);
}

/// One word of a reader, as it comes to the service.
fn says(a: &Arc<Client>, own: u32, words: &[Word]) -> bool {
    let body = seal_words(&load(a, own).read, [1; 12], words).unwrap();
    hear(a, own, [1; 12], &body).is_some()
}

#[test]
fn whatever_readers_say_is_counted_once_and_within_bounds() {
    let (_dir, all, own, _) = channel("bounds");
    let a = &all[0];
    for n in 0..60 {
        a.send_text(own, format!("{n}")).unwrap();
    }
    a.set_channel_reactions(own, true).unwrap();
    let word = |number, once: u8, now| Word { number, once: [once; 8], seen: true, was: 0, now };
    // Repeated because no answer came; no longer counted; not there.
    assert!(says(a, own, &[word(61, 1, 1), word(61, 1, 1), word(11, 2, 0), word(62, 3, 0)]));
    assert!(says(a, own, &[word(61, 1, 1)]));
    count(a).unwrap();
    assert!(says(a, own, &[word(61, 1, 1)]));
    count(a).unwrap();
    assert_eq!(under(a, own), (1, vec![("👍".into(), 1, false)]));
    assert!(a.db.get::<Echo>(&m::echo(own, 62)).unwrap().is_none());
    assert_eq!(a.db.get::<Echo>(&m::echo(own, 11)).unwrap().unwrap().tally, Tally::default());
    // Nothing falls below zero.
    assert!(says(a, own, &[Word { number: 61, once: [4; 8], seen: false, was: 2, now: 1 }]));
    count(a).unwrap();
    assert_eq!(under(a, own), (1, vec![("👍".into(), 2, false)]));
    // A flood is refused and costs no more than its memory.
    let flood = |from: u32| -> Vec<Word> {
        let one = |n| Word { once: u64::from(from + n).to_be_bytes(), ..word(61, 0, 0) };
        (0..50).map(one).collect()
    };
    let taken = (1..200).take_while(|n| says(a, own, &flood(n * 50))).count();
    assert_eq!(taken, HEARD / 50);
    let live = a.live();
    assert!(live.heard.words.len() <= HEARD && live.heard.known.len() <= HEARD);
    drop(live);
    count(a).unwrap();
    assert_eq!(under(a, own).0, 1 + taken as u32 * 50);

    let read = load(a, own).read;
    let good = seal_words(&read, [1; 12], &[word(61, 9, 24)]).unwrap();
    assert!(good.len() == MARKS && open_words(&read, [1; 12], &good).unwrap() == [word(61, 9, 24)]);
    assert!(open_words(&read, [2; 12], &good).is_err() && hear(a, own, [2; 12], &good).is_none());
    assert!(hear(a, own + 9, [1; 12], &good).is_none());
    for bad in [word(1, 0, 25), Word { seen: false, ..word(1, 0, 0) }] {
        assert!(open_words(&read, [1; 12], &seal_words(&read, [1; 12], &[bad]).unwrap()).is_err());
    }
    assert!(seal_words(&read, [1; 12], &[word(1, 0, 0); 51]).is_err());
}

/// Somebody nearby carries a head they have kept: pins and counts do not go back. From the service itself it is believed: the
/// owner may have come back from a backup.
#[test]
fn an_old_head_changes_nothing_unless_it_comes_from_the_service() {
    let (_dir, all, own, there) = channel("old-head");
    let (a, b) = (&all[0], &all[1]);
    a.send_text(own, "раз").unwrap();
    let head = || {
        let c = load(a, own);
        let page = channels::page(a, own, 0).unwrap();
        channels::open_head(&c.read, &c.print, &page).unwrap().1
    };
    let old = head();
    a.pin_letter(own, last(a, own).seq, true).unwrap();
    let new = head();
    assert!(new.version > old.version);
    let c = load(a, own);
    b.db.write::<_, DbError>(|t| {
        t.put(&m::channel(there), &Channel { last: c.last, hash: c.hash, ..load(b, there) })
    })
    .unwrap();
    apply(b, there, &new, false).unwrap();
    assert_eq!(load(b, there).pins, [2]);
    apply(b, there, &old, false).unwrap();
    assert_eq!(load(b, there).pins, [2]);
    apply(b, there, &old, true).unwrap();
    assert!(load(b, there).pins.is_empty() && load(b, there).version == old.version);
    // The same place, another post.
    let other = channels::Head { hash: msgr_net::crypto::Bytes([9; 48]), ..old };
    apply(b, there, &other, true).unwrap();
    assert!(load(b, there).broken);
}

#[test]
fn big_counts_are_short_and_not_exact() {
    let shown = [
        0,
        1,
        100,
        999,
        1_000,
        1_099,
        1_100,
        10_499,
        99_999,
        100_999,
        999_999,
        1_000_000,
        2_350_000,
        u32::MAX,
    ];
    let words = [
        "0", "1", "100", "999", "1k", "1k", "1.1k", "10.4k", "99.9k", "100k", "999k", "1M", "2.3M",
        "4294M",
    ];
    for (count, word) in shown.into_iter().zip(words) {
        assert_eq!(brief(count), word);
        assert_eq!(brief(rough(count)), word, "the readers see the same");
        assert!(rough(count) <= count && rough(rough(count)) == rough(count));
    }
}

/// Our own word is in the count at once, and no fresh head takes it back or counts it twice.
#[test]
fn our_own_word_does_not_flicker() {
    let (_dir, all, _own, _) = channel("flicker");
    let b = &all[1];
    let tally = |views| Tally { views, ..Tally::default() };
    let mut echo = Echo { tally: tally(5), known: (true, 0), told_ms: now_ms(), ..Echo::default() };
    assert!(!heed(b, &mut echo, &tally(6)) && echo.tally == tally(5), "it may be without ours");
    echo.told_ms -= 60_000;
    assert!(heed(b, &mut echo, &tally(6)) && echo.counted == (true, 0));
    assert!(!heed(b, &mut echo, &tally(6)));
    // Once more: said with what was said, and the same until it is known to have arrived.
    let echo = Echo { said: (true, 3), known: (true, 1), ..echo };
    assert_eq!(echo.next(true), Some((None, (true, 3))));
    assert_eq!(echo.next(false), None);
    let going = Echo { going: Some(([7; 8], (true, 2))), ..echo };
    assert_eq!(going.next(false), Some((Some([7; 8]), (true, 2))));
}
