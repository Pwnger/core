use super::*;
use crate::db::DbError;
use crate::model::{Body, Checklist};
use crate::testkit::{carry, change, friends, outbox as queue};

fn seen(c: &Client) -> Vec<(String, usize, bool)> {
    let last = c.messages(1, 1).unwrap().remove(0);
    last.reactions.into_iter().map(|r| (r.emoji, r.count, r.mine)).collect()
}

fn one(emoji: &str, mine: bool) -> Vec<(String, usize, bool)> {
    vec![(emoji.into(), 1, mine)]
}

fn meet(a: &Client, b: &Client) {
    for _ in 0..3 {
        carry(a, b);
        carry(b, a);
    }
}

#[test]
fn reaction_is_set_changed_and_removed() {
    let (_dir, a, b) = friends("react");
    a.send_text(1, "едем?").unwrap();
    meet(&a, &b);
    let seq = |c: &Client| c.messages(1, 1).unwrap()[0].seq;
    b.react(1, seq(&b), "👍").unwrap();
    // Changed their mind before the first one left: there is no point in it going.
    b.react(1, seq(&b), "🔥").unwrap();
    assert_eq!(queue(&b).iter().filter(|(_, o)| !o.once && o.message.is_none()).count(), 1);
    meet(&a, &b);
    assert_eq!((seen(&a), seen(&b)), (one("🔥", false), one("🔥", true)));
    a.react(1, seq(&a), "🔥").unwrap();
    meet(&a, &b);
    assert_eq!((seen(&a), seen(&b)), (vec![("🔥".into(), 2, true)], vec![("🔥".into(), 2, true)]));
    b.react(1, seq(&b), "").unwrap();
    meet(&a, &b);
    assert_eq!((seen(&a), seen(&b)), (one("🔥", true), one("🔥", false)));
    assert_eq!(a.contacts().unwrap()[0].unread, 0, "a reaction is not a letter");
    assert_eq!(a.react(1, seq(&a), "нет"), Err(ClientError::BadInput));
    assert_eq!(a.react(1, 9999, "👍"), Err(ClientError::NotFound));
    let channel = a.create_channel("Новости").unwrap();
    a.send_text(channel, "запись").unwrap();
    let post = a.messages(channel, 1).unwrap()[0].seq;
    assert_eq!(a.react(channel, post, "👍"), Err(ClientError::NotFound));
}

/// People's clocks lie: one has theirs running fast, another set theirs back.
#[test]
fn clocks_do_not_revive_an_old_reaction() {
    let (_dir, a, b) = friends("react-clock");
    a.send_text(1, "едем?").unwrap();
    meet(&a, &b);
    let seq = b.messages(1, 1).unwrap()[0].seq;
    let to = b.messages(1, 1).unwrap()[0].tag;
    let send = |emoji: &str, time_ms| {
        let mark = Mark { time_ms, ..b.mark(1).unwrap() };
        let body = Wire::Reaction { to, emoji: emoji.into() };
        b.db.write(|t| b.enqueue_as(t, 1, vec![body], &mark)).unwrap();
        meet(&a, &b);
    };
    let ahead = now_ms() + 60_000;
    send("🔥", ahead + 1);
    send("👍", ahead);
    assert_eq!(seen(&a), one("🔥", false), "came earlier but was set later");
    send("💯", u64::MAX);
    send("🌹", now_ms() + AHEAD_MS + 5000);
    assert_eq!(seen(&a), one("🌹", false), "the far future does not win forever");

    let key = m::reactions(1, &b.db.name(&to).unwrap());
    b.db.write::<_, DbError>(|t| {
        let old = Reaction {
            peer: b.fingerprint(),
            said: Said::Smile("👀".into()),
            time_ms: ahead,
            id: to,
        };
        t.put(&key, &Reactions { all: vec![old], ..Default::default() })
    })
    .unwrap();
    b.react(1, seq, "👎").unwrap();
    assert_eq!(seen(&b), one("👎", true));
}

/// Two ticks by a clock that is ten minutes ahead, and the later one comes first.
#[test]
fn a_fast_clock_keeps_its_own_order() {
    let (_dir, a, b) = friends("react-fast");
    a.send_text(1, "едем?").unwrap();
    meet(&a, &b);
    let to = b.messages(1, 1).unwrap()[0].tag;
    let send = |emoji: &str, time_ms| {
        let mark = Mark { time_ms, ..b.mark(1).unwrap() };
        let body = Wire::Reaction { to, emoji: emoji.into() };
        b.db.write(|t| b.enqueue_as(t, 1, vec![body], &mark)).unwrap();
        meet(&a, &b);
    };
    let ahead = now_ms() + 600_000;
    send("🔥", ahead + 1);
    send("👍", ahead);
    assert_eq!(seen(&a), one("🔥", false));
}

/// Reactions overtake both each other and the letter itself.
#[test]
fn late_and_lost_reactions_do_no_harm() {
    let (_dir, a, b) = friends("react-order");
    let peer = b.fingerprint();
    let come = |to: u8, emoji: &str, time_ms, n: u8| {
        let mut id = [to; 16];
        id[15] = 0;
        let new = Reaction { peer, said: Said::Smile(emoji.into()), time_ms, id: [n; 16] };
        a.db.write(|t| put(t, 1, &id, new, false, &mut After::default())).unwrap();
    };
    let rows = || a.db.scan::<Reactions>(&m::reactions_in(1)).unwrap();
    come(1, "👍", 5, 1);
    come(1, "", 7, 2);
    come(1, "🔥", 6, 3);
    assert!(
        rows()[0].1.all[0].said == Said::Smile(String::new()),
        "the removed one did not come back"
    );
    come(1, "🎉", 7, 3);
    assert_eq!(
        rows()[0].1.all[0].said,
        Said::Smile("🎉".into()),
        "within one millisecond the number decides"
    );

    let mut msg = Message::new(77, now_ms(), Body::Text("вот оно".into()), None);
    msg.tag = [1; 16];
    msg.tag[15] = 0;
    a.db.write(|t| crate::fading::keep(t, 1, &msg, 0)).unwrap();
    assert_eq!((seen(&a), rows()[0].1.lost), (one("🎉", false), None));

    // Letters that are not there take little room and not for long.
    (2..200).for_each(|n| come(n, "👍", 5, 1));
    assert_eq!(rows().len(), 1 + MAX_LOST);
    // Another person's places are not taken by that.
    let other =
        Reaction {
            peer: a.fingerprint(), said: Said::Smile("🎉".into()), time_ms: 5, id: [9; 16]
        };
    a.db.write(|t| put(t, 1, &[250; 16], other, false, &mut After::default())).unwrap();
    assert_eq!(rows().len(), 2 + MAX_LOST);
    a.db.write::<_, DbError>(|t| t.del(&m::reactions(1, &t.name(&[250; 16])?))).unwrap();
    forget_old(&a).unwrap();
    assert_eq!(rows().len(), 1 + MAX_LOST);
    a.db.write::<_, DbError>(|t| {
        for (key, r) in t.scan::<Reactions>(&m::reactions_in(1))? {
            t.put(&key, &Reactions { lost: r.lost.map(|_| 1), ..r })?;
        }
        Ok(())
    })
    .unwrap();
    forget_old(&a).unwrap();
    assert_eq!(rows().len(), 1);
}

#[test]
fn only_emoji_are_reactions() {
    assert!(USUAL.iter().all(|e| is_emoji(e)));
    // And everything that can be chosen in the programs.
    let list =
        include_str!("../../../emoji/src/emoji.txt").lines().filter(|l| !l.starts_with("# "));
    for line in list {
        let mut of = line.split('\t');
        let (first, others) = (of.next().unwrap(), of.next().unwrap().split(' '));
        for e in others.filter(|e| !e.is_empty()).chain([first]) {
            assert!(is_emoji(e), "{e}");
        }
    }
    for good in ["Ⓜ️", "ℹ️", "1️⃣", "↔️", "👩🏻‍❤️‍💋‍👨🏼", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "🇺🇦", "☺️"]
    {
        assert!(is_emoji(good), "{good}");
    }
    let long = "👍".repeat(11);
    for bad in [
        "",
        "a",
        "👍!",
        "1",
        " 👍",
        "\u{202e}👍",
        "👍\u{202e}",
        "\u{200d}",
        "е\u{301}",
        "ⓐ",
        "①",
        &long,
    ] {
        assert!(!is_emoji(bad), "{bad:?}");
    }
}

fn list(title: &str, points: &[&str]) -> Checklist {
    Checklist { title: title.into(), points: points.iter().map(|p| (*p).into()).collect() }
}

/// Whose ticks stand at which points, as the program shows them.
fn ticked(c: &Client) -> Vec<(String, u32)> {
    let last = c.messages(1, 1).unwrap().remove(0);
    let name = |t: &Ticked| if t.mine { "я".into() } else { t.name.clone() };
    last.ticks.iter().map(|t| (name(t), t.marks)).collect()
}

#[test]
fn both_tick_a_list_and_nobody_touches_the_ticks_of_the_other() {
    let (_dir, a, b) = friends("list");
    let typed = list(" Покупки\n", &["хлеб", " ", "вода\u{202e}", "чай"]);
    a.draft_list(1, Some(typed.clone())).unwrap();
    assert_eq!(a.draft(1).unwrap().list.as_ref(), Some(&typed), "as it was typed");
    a.send_other_list(1, &list("", &["другой"])).unwrap();
    assert_eq!(a.draft(1).unwrap().list.as_ref(), Some(&typed), "it is another one that has gone");
    a.send_list(1, None, &typed).unwrap();
    assert_eq!(a.draft(1).unwrap(), crate::model::Draft::default());
    meet(&a, &b);
    let seq = |c: &Client| c.messages(1, 1).unwrap()[0].seq;
    for c in [&a, &b] {
        let body = c.messages(1, 1).unwrap().remove(0).body;
        assert_eq!(body, Body::List(list("Покупки", &["хлеб", "вода", "чай"])));
    }
    let me = |marks| (String::from("я"), marks);
    let they = |name: &str, marks| (name.to_owned(), marks);
    b.tick(1, seq(&b), 0, true).unwrap();
    b.tick(1, seq(&b), 2, true).unwrap();
    // Only the last word goes, and a smile does not take its place in the queue.
    b.react(1, seq(&b), "👍").unwrap();
    assert_eq!(queue(&b).iter().filter(|(_, o)| target_of(o).is_some()).count(), 2);
    meet(&a, &b);
    assert_eq!((ticked(&a), ticked(&b)), (vec![they("Борис", 0b101)], vec![me(0b101)]));
    assert_eq!((seen(&a), seen(&b)), (one("👍", false), one("👍", true)));
    a.tick(1, seq(&a), 0, true).unwrap();
    a.tick(1, seq(&a), 2, false).unwrap();
    meet(&a, &b);
    assert_eq!(ticked(&a), [they("Борис", 0b101), me(0b001)]);
    b.tick(1, seq(&b), 0, false).unwrap();
    b.tick(1, seq(&b), 2, false).unwrap();
    meet(&a, &b);
    assert_eq!((ticked(&a), ticked(&b)), (vec![me(0b001)], vec![they("Анна", 0b001)]));
    // Somebody without a name yet is not a stranger.
    change(&b, |c| c.name.clear());
    let tick = b.messages(1, 1).unwrap().remove(0).ticks.remove(0);
    assert_eq!((tick.name.as_str(), tick.contact), ("? 1", Some(1)));
    change(&b, |c| c.name = "Анна".into());

    assert_eq!(a.tick(1, seq(&a), 3, true), Err(ClientError::BadInput));
    assert_eq!(a.send_list(1, None, &list("пусто", &[" "])), Err(ClientError::BadInput));
    // What it answers may disappear while it is being written.
    a.send_list(1, Some(999), &list("ответ", &["раз"])).unwrap();
    let late = a.messages(1, 1).unwrap().pop().unwrap();
    assert!(late.reply.is_none() && matches!(late.body, Body::List(_)));
    a.remove_message(1, late.seq).unwrap();
    let long = vec!["я"; MAX_POINTS + 1];
    assert_eq!(a.send_list(1, None, &list("", &long)), Err(ClientError::TooLarge));
    // A tick at a point that is not there comes to nothing.
    let (to, mark) = (b.messages(1, 1).unwrap()[0].tag, b.mark(1).unwrap());
    let body = Wire::Ticks { to, marks: u32::MAX };
    b.db.write(|t| b.enqueue_as(t, 1, vec![body], &mark)).unwrap();
    meet(&a, &b);
    assert_eq!(ticked(&a), [me(0b001), they("Борис", 0b111)]);
    let found = a.search("ВОДА", None).unwrap();
    assert_eq!(found[0].excerpt, "Покупки хлеб вода чай");
    a.send_text(1, "не список").unwrap();
    assert_eq!(a.tick(1, seq(&a), 0, true), Err(ClientError::NotFound));
}

/// The longest list in the widest letters has to fit into one letter, to a group and with everything around it.
#[test]
fn the_longest_list_fits_into_a_letter() {
    let (_dir, a, b) = friends("list-long");
    let line = "😀".repeat(crate::content::POINT);
    let most = list(&line, &vec![line.as_str(); MAX_POINTS]);
    assert!(crate::content::split_list(&most.lines(), true).is_ok());
    a.set_timer(1, 3600).unwrap();
    a.send_list(1, None, &most).unwrap();
    (0..3).for_each(|_| meet(&a, &b));
    let got = b.messages(1, 1).unwrap().remove(0);
    assert_eq!(got.body, Body::List(most));
    b.tick(1, got.seq, MAX_POINTS - 1, true).unwrap();
    meet(&a, &b);
    assert_eq!(ticked(&a), [("Борис".into(), 1 << 31)]);
}

/// The pinned letters, and who has pinned or taken off what, as the lines of the chat say.
fn pins(c: &Client) -> (Vec<String>, Vec<(bool, bool)>) {
    let words = |m: Message| if let Body::Text(t) = m.body { t.plain() } else { String::new() };
    let lines = c.messages(1, 99).unwrap().into_iter().filter_map(|m| match m.body {
        Body::Pinned { on, .. } => Some((m.outgoing, on)),
        _ => None,
    });
    (c.pinned(1).unwrap().into_iter().map(words).collect(), lines.collect())
}

#[test]
fn a_letter_is_pinned_for_both_and_either_takes_it_off() {
    let (_dir, a, b) = friends("pin");
    a.send_text(1, "первое").unwrap();
    a.send_text(1, "второе").unwrap();
    meet(&a, &b);
    let seq = |c: &Client, text: &str| {
        let all = c.messages(1, 99).unwrap();
        all.iter().find(|m| matches!(&m.body, Body::Text(t) if t.plain() == text)).unwrap().seq
    };
    b.pin_letter(1, seq(&b, "второе"), true).unwrap();
    b.pin_letter(1, seq(&b, "первое"), true).unwrap();
    // Twice the same says nothing new.
    b.pin_letter(1, seq(&b, "первое"), true).unwrap();
    meet(&a, &b);
    let both = vec![String::from("первое"), "второе".into()];
    assert_eq!(pins(&a), (both.clone(), vec![(false, true); 2]));
    assert_eq!(pins(&b), (both, vec![(true, true); 2]));
    // Whoever takes it off need not have pinned it, and a clock that is behind does not stop them.
    a.db.write::<_, DbError>(|t| {
        for (key, mut row) in t.scan::<Reactions>(&m::reactions_in(1))? {
            row.all.iter_mut().for_each(|r| r.time_ms += 60_000);
            t.put(&key, &row)?;
        }
        Ok(())
    })
    .unwrap();
    a.pin_letter(1, seq(&a, "первое"), false).unwrap();
    meet(&a, &b);
    assert_eq!(pins(&b), (vec!["второе".into()], vec![(true, true), (true, true), (false, false)]));
    assert_eq!(pins(&a).1.last(), Some(&(true, false)));
    // Erased here, it is not at the top either.
    a.remove_message(1, seq(&a, "второе")).unwrap();
    assert_eq!((pins(&a).0.len(), pins(&b).0.len()), (0, 1));
    let line = a.messages(1, 1).unwrap()[0].seq;
    assert_eq!(a.pin_letter(1, line, true), Err(ClientError::NotFound));
}

/// A clock that runs ahead pins like any other: everybody keeps its own number, so anybody can take the pin off.
#[test]
fn a_clock_that_runs_ahead_does_not_keep_a_pin() {
    let now = now_ms();
    for (said, ahead, kept) in [
        (Said::Pin(true), 600_000, Some(600_000)),
        (Said::Pin(true), AHEAD_MS + 1, None),
        (Said::Ticks(1), 600_000, Some(600_000)),
        (Said::Ticks(1), AHEAD_MS + 1, Some(CUT_MS)),
    ] {
        assert_eq!(timely(&said, now + ahead, now), kept.map(|ahead| now + ahead));
    }
    let (_dir, a, b) = friends("pin-ahead");
    a.send_text(1, "адрес").unwrap();
    meet(&a, &b);
    let seq =
        |c: &Client| c.messages(1, 99).unwrap().iter().find(|m| m.body.is_letter()).unwrap().seq;
    let to = b.messages(1, 1).unwrap()[0].tag;
    // Ten minutes ahead.
    let pin = Wire::Pin { to, on: true };
    let mark = Mark { time_ms: now + 600_000, ..a.mark(1).unwrap() };
    let mine = Reaction {
        peer: a.fingerprint(),
        said: Said::Pin(true),
        time_ms: mark.time_ms,
        id: mark.id,
    };
    a.db.write(|t| {
        put(t, 1, &to, mine.clone(), true, &mut After::default())?;
        a.enqueue_as(t, 1, vec![pin.clone()], &mark)
    })
    .unwrap();
    meet(&a, &b);
    assert_eq!((pins(&a).0.len(), pins(&b).0.len()), (1, 1));
    // Only another pin has to come after it: a smile with such a time would be cut differently everywhere.
    b.react(1, seq(&b), "👍").unwrap();
    let rows = b.db.scan::<Reactions>(&m::reactions_in(1)).unwrap();
    let smile = rows[0].1.all.iter().find(|r| r.said == Said::Smile("👍".into())).unwrap();
    assert!(smile.time_ms <= now_ms());
    b.pin_letter(1, seq(&b), false).unwrap();
    meet(&a, &b);
    assert_eq!(pins(&a), (vec![], vec![(true, true), (false, false)]));
    assert_eq!(pins(&b), (vec![], vec![(false, true), (true, false)]));
}

/// Whoever pins and takes off all day long leaves one line, and it goes when the letters of the chat go.
#[test]
fn lines_about_pins_do_not_pile_up() {
    let (_dir, a, b) = friends("pin-lines");
    a.set_timer(1, 3600).unwrap();
    a.send_text(1, "адрес").unwrap();
    meet(&a, &b);
    let seq = a.messages(1, 1).unwrap()[0].seq;
    for on in [true, false, true, false, true] {
        a.pin_letter(1, seq, on).unwrap();
        meet(&a, &b);
    }
    assert_eq!((pins(&a).1, pins(&b).1), (vec![(true, true)], vec![(false, true)]));
    for c in [&a, &b] {
        assert_eq!(c.messages(1, 1).unwrap()[0].fading.map(|f| f.seconds), Some(3600));
    }
}

/// The pin overtakes its letter: the line comes with the letter.
#[test]
fn a_pin_waits_for_its_letter() {
    let (_dir, a, b) = friends("pin-early");
    let (to, peer) = ([7; 16], b.fingerprint());
    let new = |on, time_ms| Reaction { peer, said: Said::Pin(on), time_ms, id: [1; 16] };
    a.db.write(|t| put(t, 1, &to, new(true, 5), false, &mut After::default())).unwrap();
    assert_eq!(pins(&a), (vec![], vec![]));
    let mut msg = Message::new(900, now_ms(), Body::Text("поздно".into()), None);
    msg.tag = to;
    a.db.write(|t| crate::fading::keep(t, 1, &msg, 0)).unwrap();
    assert_eq!(pins(&a), (vec!["поздно".into()], vec![(false, true)]));
    // An older word changes nothing.
    a.db.write(|t| put(t, 1, &to, new(false, 4), false, &mut After::default())).unwrap();
    assert_eq!(pins(&a), (vec!["поздно".into()], vec![(false, true)]));
    // Of somebody who was blocked before the letter came nothing is shown.
    a.db.write(|t| put(t, 1, &[8; 16], new(true, 6), false, &mut After::default())).unwrap();
    a.block(1, true).unwrap();
    let late = Message { tag: [8; 16], seq: 901, ..msg };
    a.db.write(|t| crate::fading::keep(t, 1, &late, 0)).unwrap();
    assert_eq!(pins(&a), (vec!["поздно".into()], vec![(false, true)]));
}
