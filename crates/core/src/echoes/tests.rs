use std::sync::Arc;

use futures_util::FutureExt;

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

#[tokio::test]
async fn whatever_readers_say_is_counted_once_and_within_bounds() {
    let (_dir, all, own, _) = channel("bounds");
    let a = &all[0];
    for n in 0..60 {
        a.send_text(own, format!("{n}")).unwrap();
    }
    a.set_channel_reactions(own, true).unwrap();
    let word = |number, once: u8, now| Word { number, once: [once; 8], seen: true, was: 0, now };
    // No longer counted; not there: what stands in no sum is not confirmed, and neither is what has come with it.
    assert!(!says(a, own, &[word(61, 1, 1), word(11, 2, 0)]) && !says(a, own, &[word(62, 3, 0)]));
    // Repeated because no answer came.
    assert!(says(a, own, &[word(61, 1, 1), word(61, 1, 1)]));
    assert!(says(a, own, &[word(61, 1, 1)]));
    count(a).unwrap();
    assert!(says(a, own, &[word(61, 1, 1)]));
    count(a).unwrap();
    assert_eq!(under(a, own), (1, vec![("👍".into(), 1, false)]));
    assert!(a.db.get::<Echo>(&m::echo(own, 62)).unwrap().is_none());
    assert_eq!(a.db.get::<Echo>(&m::echo(own, 11)).unwrap().unwrap().tally, Tally::default());
    // Confirmed while its post was the last but forty-nine, and then another one came.
    assert!(says(a, own, &[word(12, 8, 0)]));
    a.send_text(own, "ещё").unwrap();
    assert!(says(a, own, &[word(12, 8, 0)]), "only the answer was lost");
    count(a).unwrap();
    assert_eq!(a.db.get::<Echo>(&m::echo(own, 12)).unwrap().unwrap().tally.views, 1);
    a.remove_message(own, last(a, own).seq).unwrap();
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
    // The disk is full: they keep their place, and nothing comes beyond it.
    a.db.full.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(count(a).is_err() && !says(a, own, &flood(1)));
    a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
    let live = a.live();
    assert!(live.heard.words.len() == taken * 50 && live.heard.known.len() <= HEARD);
    drop(live);
    count(a).unwrap();
    assert_eq!(under(a, own).0, 1 + taken as u32 * 50);
    assert!(a.live().heard.words.is_empty());

    // Heard before the owner turned reactions off, it is there when they are on again. The last minute is not lost when the
    // program closes.
    let before = under(a, own);
    a.set_channel_reactions(own, false).unwrap();
    let mut running = Box::pin(run(a));
    assert!((&mut running).now_or_never().is_none());
    assert!(says(a, own, &[Word { number: 61, once: [5; 8], seen: false, was: 1, now: 2 }]));
    drop(running);
    assert_eq!(under(a, own), (before.0, vec![]));
    a.set_channel_reactions(own, true).unwrap();
    assert_eq!(under(a, own).1.iter().map(|(_, n, _)| n).sum::<usize>(), 2);
    assert_ne!(under(a, own).1, before.1);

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
    apply(b, there, &new, (false, now_ms())).unwrap();
    assert_eq!(load(b, there).pins, [2]);
    apply(b, there, &old, (false, now_ms())).unwrap();
    assert_eq!(load(b, there).pins, [2]);
    apply(b, there, &old, (true, now_ms())).unwrap();
    assert!(load(b, there).pins.is_empty() && load(b, there).version == old.version);
    // The same number, and another head: the owner has pinned anew after coming back from a backup.
    apply(b, there, &channels::Head { version: old.version, ..new }, (true, now_ms())).unwrap();
    assert_eq!(load(b, there).pins, [2]);
}

/// What a reader of sixty posts has to say: nothing that would tie one of their visits to another.
#[test]
fn a_reader_repeats_what_was_lost_and_nothing_beside_it() {
    let (_dir, all, _own, there) = channel("errands");
    let b = &all[1];
    b.db.write::<_, DbError>(|t| {
        for post in 1..=60 {
            let seq = 1000 + u64::from(post);
            let msg = Message::new(seq, 1, Body::Text("пост".into()), None);
            t.put(&m::message(there, seq), &Message { post, ..msg })?;
            t.put(&m::echo(there, post), &Echo { seq, ..Echo::default() })?;
        }
        t.put(&m::channel(there), &Channel { last: 60, reactions: true, ..load(b, there) })
    })
    .unwrap();
    let echo = |post| b.db.get::<Echo>(&m::echo(there, post)).unwrap().unwrap();
    let gather = |only| b.db.write(|t| gather(t, &load(b, there), only)).unwrap();
    let owed = || {
        b.reached(there);
        owed(b).unwrap()
    };
    let arrive = |words: &[Said]| {
        b.db.write(|t| words.iter().try_for_each(|(w, to)| arrived(t, there, w, *to))).unwrap();
    };
    let shown = |post| {
        let all = b.messages(there, 500).unwrap();
        all.into_iter().find(|msg| msg.post == post).unwrap()
    };
    // Translation is no look at them, and an old one is not counted: its sums have never come.
    b.set_chat_tongue(there, true).unwrap();
    assert!(owed().is_empty());
    b.on_screen(there, [1005, 1058, 1059]);
    assert!(!echo(5).said.0 && shown(5).echo.is_none() && shown(59).echo.unwrap().views == 1);
    b.react(there, 1060, "🔥").unwrap();
    assert_eq!(b.react(there, 1005, "🔥"), Err(ClientError::NotFound));
    // The reaction goes alone and at once says that the post has been seen.
    assert_eq!(owed(), [(there, Some(60)), (there, None)]);
    let hot = gather(Some(60));
    assert!(matches!(hot[..], [(Word { number: 60, seen: true, was: 0, .. }, (true, _))]));
    let lost = gather(None);
    assert_eq!(lost.iter().map(|(w, _)| w.number).collect::<Vec<_>>(), [58, 59]);
    b.on_screen(there, [1057]);
    assert_eq!(gather(None), lost, "the new view waits for an errand of its own");
    arrive(&lost);
    assert_eq!(gather(None).iter().map(|(w, _)| w.number).collect::<Vec<_>>(), [57]);

    // Deleted while the word was on its way: nobody takes the reaction back in our name.
    b.remove_message(there, 1060).unwrap();
    arrive(&hot);
    assert_eq!((echo(60).known, owed()), ((false, 0), vec![(there, None)]));
    // Not said in time, it is not in the sum; an owner who cannot be reached is not called for it again and again.
    b.react(there, 1058, "🔥").unwrap();
    let last = |last| {
        let c = Channel { last, ..load(b, there) };
        b.db.write::<_, DbError>(|t| t.put(&m::channel(there), &c)).unwrap();
    };
    assert_eq!(shown(58).reactions.len(), 1);
    b.db.write::<_, DbError>(|t| {
        let tally = Tally { views: 3, ..Tally::default() };
        t.put(&m::echo(there, 58), &Echo { tally, ..echo(58) })
    })
    .unwrap();
    // What has arrived stays, even if the owner had nothing else to tell of it.
    arrive(&gather(None));
    last(120);
    assert_eq!(shown(57).echo.unwrap().views, 1);
    assert!(shown(58).reactions.is_empty() && shown(58).echo.unwrap().views == 4);
    last(60);
    assert!(!owed().is_empty());
    b.live().peers.clear();
    assert!(super::owed(b).unwrap().is_empty());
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
    let heed = |echo: &mut Echo, tally: &Tally| heed(b, echo, tally, true, now_ms());
    let mut echo = Echo { tally: tally(5), known: (true, 0), told_ms: now_ms(), ..Echo::default() };
    assert!(!heed(&mut echo, &tally(6)) && echo.tally == tally(5), "it may be without ours");
    echo.told_ms -= 60_000;
    // Asked for before our word arrived: many posts have been read since.
    assert!(!super::heed(b, &mut echo, &tally(5), true, now_ms() - 90_000));
    assert!(heed(&mut echo, &tally(6)) && echo.counted == (true, 0));
    assert!(!heed(&mut echo, &tally(6)));
    // The answer has been lost: the sum may be with our word or without it.
    let mut lost = Echo { going: Some(([7; 8], (true, 2))), ..echo.clone() };
    assert!(!heed(&mut lost, &tally(7)) && lost.tally == tally(6));
    // Reactions are off and come as zeros: the last ones wait for the owner to turn them on again.
    let mut liked = Echo { known: (true, 1), ..echo.clone() };
    let full = Tally { kinds: [4; 24], ..tally(7) };
    assert!(heed(&mut liked, &full));
    liked.known.1 = 2;
    assert!(super::heed(b, &mut liked, &tally(8), false, now_ms()));
    assert!(liked.tally == Tally { views: 8, ..full } && liked.counted == (true, 1));
    // Once more: said with what was said, and the same until it is known to have arrived.
    let echo = Echo { said: (true, 3), known: (true, 1), ..echo };
    assert_eq!(echo.next(true), Some((None, (true, 3))));
    assert_eq!(echo.next(false), None);
    let going = Echo { going: Some(([7; 8], (true, 2))), ..echo };
    assert_eq!(going.next(false), Some((Some([7; 8]), (true, 2))));
}
