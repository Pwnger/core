use std::sync::Arc;

use msgr_net::crypto::h384;

use super::*;
use crate::content::Body as Wire;
use crate::media::encode_voice;
use crate::testkit::{carry, friends, people, texts};

const HOUR: u32 = 3600;

fn meet(a: &Client, b: &Client) {
    for _ in 0..3 {
        carry(a, b);
        carry(b, a);
    }
}

/// All terms became this many seconds older.
fn age(c: &Client, by: u32) {
    let shift = |t: &mut Tx<'_>| {
        for (key, f) in t.scan::<Fading>(&m::fading_all())? {
            let since = f.since.map(|at| at - u64::from(by) * 1000);
            t.put(&key, &Fading { since, ..f })?;
        }
        Ok(())
    };
    c.db.write::<_, DbError>(shift).unwrap();
}

/// How many database records still remember the letters of the chat.
fn traces(c: &Client, chat: u32) -> [usize; 4] {
    let all =
        [m::named_in(chat), m::fading_in(chat), m::reactions_in(chat), m::blob(0)[..1].to_vec()];
    c.db.write::<_, DbError>(|t| {
        let mut out = [0; 4];
        for (out, prefix) in out.iter_mut().zip(&all) {
            *out = t.keys(prefix)?.len();
        }
        // What only says that a letter has gone is not a trace of it.
        out[2] -= t.scan::<Reactions>(&all[2])?.iter().filter(|(_, r)| r.gone).count();
        Ok(out)
    })
    .unwrap()
}

fn say(c: &Client, body: Wire) {
    c.db.write(|t| c.enqueue(t, 1, vec![body])).unwrap();
}

fn timers(c: &Client, chat: u32) -> Vec<(bool, u32)> {
    let line = |m: Message| match m.body {
        Body::Timer(seconds) => Some((m.outgoing, seconds)),
        _ => None,
    };
    c.messages(chat, 100).unwrap().into_iter().filter_map(line).collect()
}

#[test]
fn letters_fade_once_read_and_delivered() {
    let (_dir, a, b) = friends("fading");
    b.send_text(1, "до срока").unwrap();
    meet(&a, &b);
    a.set_timer(1, HOUR).unwrap();
    meet(&a, &b);
    assert_eq!((a.timer(1).unwrap(), b.timer(1).unwrap()), (HOUR, HOUR));
    assert_eq!((timers(&a, 1), timers(&b, 1)), (vec![(true, HOUR)], vec![(false, HOUR)]));
    let timer: Timer = a.db.get(&m::timer(1)).unwrap().unwrap();
    assert!(timer.number.abs_diff(now_secs()) < 60, "after an old backup it must not repeat");
    assert_eq!(a.newest(1).unwrap().unwrap().fading, None);
    b.send_text(1, "исчезну").unwrap();
    b.react(1, b.messages(1, 1).unwrap()[0].seq, "🔥").unwrap();
    // The letter has not arrived yet: our own copy is needed for resends.
    age(&b, 2 * HOUR);
    sweep(&b).unwrap();
    assert_eq!(b.messages(1, 1).unwrap()[0].body, Body::Text("исчезну".into()));
    meet(&a, &b);
    let newest = a.newest(1).unwrap().unwrap();
    assert_eq!((newest.body, newest.fading.unwrap().seconds), (Body::Text("исчезну".into()), HOUR));
    assert!(sweep(&b).unwrap().is_none());
    assert!(matches!(b.messages(1, 1).unwrap()[0].body, Body::Timer(_)));
    assert_eq!(traces(&b, 1), [1, 0, 0, 0], "only the letter before the deadline remained");

    // Arrived after what was on the screen: neither read nor ageing.
    let mut seen: Vec<_> = a.messages(1, 9).unwrap().iter().map(|m| m.seq).collect();
    seen.sort_unstable();
    crate::testkit::read(&a, 1, seen[seen.len() - 2]);
    assert_eq!(a.contacts().unwrap()[0].unread, 1);
    assert_eq!(a.messages(1, 1).unwrap()[0].fading.unwrap().since, None);
    assert!(a.search("исчезну", None).unwrap().is_empty(), "found, it would be read for nothing");

    // Unread does not age.
    age(&a, 2 * HOUR);
    sweep(&a).unwrap();
    assert_eq!(texts(&a), ["до срока", "исчезну"]);
    crate::testkit::read(&a, 1, u64::MAX);
    assert_eq!(a.search("исчезну", None).unwrap().len(), 1);
    let due = sweep(&a).unwrap().unwrap();
    assert!((3_500_000..=3_600_000).contains(&due.saturating_sub(now_ms())));
    age(&a, HOUR);
    // It vanishes from the history at once, even if it has not been erased yet.
    assert_eq!(texts(&a), ["до срока"]);
    assert_eq!(traces(&a, 1), [2, 1, 1, 0]);
    sweep(&a).unwrap();
    assert_eq!(traces(&a, 1), [1, 0, 0, 0]);
    // A reaction that comes later than that.
    let late = crate::model::Reaction {
        peer: b.fingerprint(),
        said: crate::model::Said::Smile("👍".into()),
        time_ms: u64::MAX,
        id: [9; 16],
    };
    let put = |t: &mut Tx<'_>| {
        crate::reactions::put(t, 1, &newest.tag, late.clone(), false, &mut Default::default())
    };
    a.db.write(put).unwrap();
    assert_eq!(traces(&a, 1), [1, 0, 0, 0]);
    let left = a.db.scan::<Reactions>(&m::reactions_in(1)).unwrap();
    assert!(!left.is_empty() && left.iter().all(|(_, r)| r.gone && r.all.is_empty()));

    // Turned off: new letters stay.
    b.set_timer(1, 0).unwrap();
    meet(&a, &b);
    b.send_text(1, "останусь").unwrap();
    meet(&a, &b);
    crate::testkit::read(&a, 1, u64::MAX);
    assert_eq!((a.timer(1).unwrap(), traces(&a, 1)[1]), (0, 0));
    a.set_timer(1, 0).unwrap();
    assert_eq!(timers(&a, 1), [(true, HOUR), (false, 0)], "the same timer is not news");
    assert_eq!(a.set_timer(1, MIN_SECONDS - 1), Err(ClientError::BadInput));
    assert_eq!(a.set_timer(9, HOUR), Err(ClientError::NotFound));
}

/// A letter that was never handed to the addressee does not stay with us forever.
#[test]
fn undelivered_letter_fades_after_the_queue_gives_up() {
    let (_dir, a, _b) = friends("fading-stuck");
    a.set_timer(1, HOUR).unwrap();
    a.send_text(1, "никуда").unwrap();
    age(&a, HOUR + 1 + (GIVE_UP_MS / 1000) as u32);
    sweep(&a).unwrap();
    assert_eq!(traces(&a, 1), [0; 4]);
}

#[test]
fn other_side_cannot_cancel_or_abuse_the_timer() {
    let (_dir, a, b) = friends("fading-rogue");
    a.set_timer(1, HOUR).unwrap();
    let text = |s: &str| Wire::Text { part: 0, parts: 1, bytes: s.into() };
    say(&b, text("без срока"));
    say(&b, Wire::Fading { seconds: 1, body: Box::new(text("на миг")) });
    say(&b, Wire::Fading { seconds: 9 * HOUR, body: Box::new(text("надолго")) });
    meet(&a, &b);
    let spans: Vec<_> = a.messages(1, 9).unwrap().iter().filter_map(|m| m.fading).collect();
    assert_eq!(spans.iter().map(|f| f.seconds).collect::<Vec<_>>(), [HOUR, MIN_SECONDS, HOUR]);

    // The last number cannot be taken this way, and the one who is behind is reminded of the present term.
    say(&b, Wire::Timer { number: u32::MAX, seconds: 0 });
    say(&b, Wire::Timer { number: 0, seconds: 0 });
    b.db.write::<_, DbError>(|t| t.del(&m::timer(1))).unwrap();
    meet(&a, &b);
    assert_eq!((a.timer(1).unwrap(), b.timer(1).unwrap()), (HOUR, HOUR));
    // Changed at once: both end up with the same one.
    a.set_timer(1, 60).unwrap();
    b.set_timer(1, 120).unwrap();
    meet(&a, &b);
    assert_eq!(a.timer(1).unwrap(), b.timer(1).unwrap());
    // In one second it is the shorter one, else the last.
    let of = |c: &Client| c.db.get::<Timer>(&m::timer(1)).unwrap().unwrap();
    let stronger = a.timer(1).unwrap();
    // The letter about the winner has expired: the other side calls its own again, and is answered.
    let (won, lost) = if stronger == 60 { (&a, &b) } else { (&b, &a) };
    let mine = Timer { seconds: HOUR, ..of(won) };
    lost.db.write::<_, DbError>(|t| t.put(&m::timer(1), &mine)).unwrap();
    won.send_text(1, "у меня другой срок").unwrap();
    meet(&a, &b);
    meet(&a, &b);
    assert_eq!(of(lost).seconds, stronger);
}

/// One of the two restored from the words and does not remember the term: the very first letter will remind them.
#[test]
fn lost_timer_is_remembered_by_the_other() {
    let (_dir, a, b) = friends("fading-lost");
    a.set_timer(1, HOUR).unwrap();
    meet(&a, &b);
    let forget = |c: &Client| c.db.write::<_, DbError>(|t| t.del(&m::timer(1))).unwrap();
    for (lost, other) in [(&a, &b), (&b, &a), (&a, &a)] {
        forget(lost);
        lost.send_text(1, "как раньше?").unwrap();
        meet(&a, &b);
        if std::ptr::eq(lost, other) {
            break;
        }
        assert_eq!((a.timer(1).unwrap(), b.timer(1).unwrap()), (HOUR, HOUR));
        forget(lost);
        other.send_text(1, "как раньше").unwrap();
        meet(&a, &b);
        assert_eq!((a.timer(1).unwrap(), b.timer(1).unwrap()), (HOUR, HOUR));
    }
    // After two returns from one copy the same person has given one number out twice.
    for (n, times, agreed) in [(9, [HOUR, 2 * HOUR], HOUR), (10, [0, HOUR], HOUR), (11, [0, 0], 0)]
    {
        let number = now_secs() + n;
        for (c, seconds) in [&a, &b].into_iter().zip(times) {
            let timer = Timer { number, seconds };
            c.db.write::<_, DbError>(|t| t.put(&m::timer(1), &timer)).unwrap();
            c.send_text(1, "который час?").unwrap();
        }
        meet(&a, &b);
        meet(&a, &b);
        assert_eq!((a.timer(1).unwrap(), b.timer(1).unwrap()), (agreed, agreed));
    }
    // Reminders do not go in circles.
    for c in [&a, &b] {
        let mut left = crate::testkit::outbox(c);
        left.retain(|(_, item)| outbox::kind(item) == Some(TIMER));
        assert!(left.is_empty());
    }
}

/// Both have chosen at once and theirs holds: ours must not go out after it, nor in a file for the people nearby.
#[test]
fn a_timer_that_has_lost_is_not_sent() {
    let (_dir, a, b) = friends("lost-timer");
    a.set_timer(1, HOUR).unwrap();
    a.export_bundle().unwrap();
    let queued = || {
        let all = crate::testkit::outbox(&a);
        all.into_iter().map(|(_, i)| i).filter(|i| outbox::kind(i) == Some(TIMER)).collect()
    };
    let ours: Vec<crate::model::Outgoing> = queued();
    let kept = |hash: &[u8]| {
        let key = |t: &mut Tx<'_>| t.get::<crate::model::Known>(&m::known(&t.name(hash)?));
        a.db.write::<_, DbError>(key).unwrap().is_some_and(|k| k.seq.is_some())
    };
    assert!(!ours[0].copies.is_empty() && ours[0].copies.iter().all(|c| kept(c)));
    let number = a.db.get::<Timer>(&m::timer(1)).unwrap().unwrap().number;
    say(&b, Wire::Timer { number, seconds: 300 });
    carry(&b, &a);
    assert_eq!((a.timer(1).unwrap(), queued().len()), (300, 0));
    assert!(!ours[0].copies.iter().any(|c| kept(c)));
}

/// The sender gives the letter its name: another's with the same name does not spoil ours.
#[test]
fn namesake_leaves_the_first_letter_alone() {
    let (_dir, a, b) = friends("fading-name");
    a.send_text(1, "первое").unwrap();
    meet(&a, &b);
    let first = a.messages(1, 1).unwrap().remove(0);
    b.react(1, b.messages(1, 1).unwrap()[0].seq, "👍").unwrap();
    let text = Wire::Text { part: 0, parts: 1, bytes: "двойник".into() };
    let twin = Wire::Fading { seconds: HOUR, body: Box::new(text) };
    let mark = crate::client::Mark { id: first.id, ..b.mark(1).unwrap() };
    b.db.write(|t| b.enqueue_as(t, 1, vec![twin], &mark)).unwrap();
    meet(&a, &b);
    assert_eq!(texts(&a), ["двойник"]);
    crate::testkit::read(&a, 1, u64::MAX);
    age(&a, 2 * HOUR);
    sweep(&a).unwrap();
    let left = a.messages(1, 9).unwrap();
    assert_eq!((left.len(), left[0].reactions.len()), (1, 1));
    a.react(1, first.seq, "🔥").unwrap();
}

#[test]
fn file_fades_with_everything_it_left() {
    let (_dir, a, b) = friends("fading-file");
    a.set_timer(1, HOUR).unwrap();
    let (voice, kind) = encode_voice(&[7; 16_000]).unwrap();
    a.send_media(1, voice, kind).unwrap();
    carry(&a, &b);
    // While there is no file, there is nothing to show, and the term does not run.
    let half = |ready| {
        b.db.write::<_, DbError>(|t| {
            let (key, mut msg) = t.scan::<Message>(&m::messages(1))?.pop().unwrap();
            let Body::Media { ready: now, .. } = &mut msg.body else { panic!("not a file") };
            *now = ready;
            t.put(&key, &msg)?;
            let load = Download {
                story: false,
                contact: 1,
                chat: 1,
                id: msg.id,
                seen: b"i-test".to_vec(),
                message: msg.seq,
                blob: msg.seq,
                key: Default::default(),
                size: 1,
                hash: h384(&[]),
                have: vec![false],
                held: false,
                next_ms: 0,
                tries: 0,
                created_ms: now_ms(),
            };
            let key = m::download(msg.seq);
            if ready { t.del(&key) } else { t.put(&key, &load) }
        })
        .unwrap();
    };
    half(false);
    crate::testkit::read(&b, 1, u64::MAX);
    // A window reads the chat again at each event: without news there must be none.
    let mut events = b.events();
    crate::testkit::read(&b, 1, u64::MAX);
    assert!(events.try_recv().is_err());
    assert_eq!(b.messages(1, 1).unwrap()[0].fading.unwrap().since, None);
    // The file came damaged and will not get any better.
    let fail = |status| {
        let body = |t: &mut Tx<'_>| {
            let (key, msg) = t.scan::<Message>(&m::messages(1))?.pop().unwrap();
            t.del(&m::download(msg.seq))?;
            t.put(&key, &Message { status, ..msg })
        };
        b.db.write::<_, DbError>(body).unwrap();
    };
    fail(MessageStatus::Failed);
    crate::testkit::read(&b, 1, u64::MAX);
    assert!(b.messages(1, 1).unwrap()[0].fading.unwrap().since.is_some());
    fail(MessageStatus::Received);
    half(true);
    for c in [&a, &b] {
        age(c, HOUR + 1 + (GIVE_UP_MS / 1000) as u32);
        sweep(c).unwrap();
        assert_eq!(traces(c, 1), [0; 4]);
    }
}

#[test]
fn group_timer_belongs_to_the_leader() {
    let (_dir, all) = people("fading-group", 3);
    let all: Vec<Arc<Client>> = all;
    let round = || {
        for _ in 0..6 {
            for a in &all {
                for b in all.iter().filter(|b| !Arc::ptr_eq(a, b)) {
                    carry(a, b);
                }
            }
        }
    };
    for n in 1..3 {
        let (_, link) = all[0].invite("Гость").unwrap();
        all[n].join(&link, "Анна").unwrap();
    }
    round();
    let id = all[0].create_group("Поход", "Аня").unwrap();
    let there = |c: &Client| c.groups().unwrap()[0].id;
    let join = |n: usize| {
        all[0].invite_to_group(id, n as u32).unwrap();
        round();
        all[n].join_group(there(&all[n]), "Гость").unwrap();
        round();
    };
    join(1);
    all[0].set_timer(id, HOUR).unwrap();
    round();
    assert_eq!(all[1].timer(there(&all[1])).unwrap(), HOUR);
    assert_eq!(timers(&all[1], there(&all[1])), [(false, HOUR)]);
    assert_eq!(all[1].set_timer(there(&all[1]), 0), Err(ClientError::NotFound));
    // A new member learns the term together with the list, and it does not become news for them.
    join(2);
    assert_eq!(all[2].timer(there(&all[2])).unwrap(), HOUR);
    assert_eq!(timers(&all[2], there(&all[2])), []);
    all[1].send_text(there(&all[1]), "всем").unwrap();
    round();
    for c in &all {
        let last = c.messages(there(c), 1).unwrap().remove(0);
        assert_eq!((last.body, last.fading.unwrap().seconds), (Body::Text("всем".into()), HOUR));
        let g = &c.groups().unwrap()[0];
        assert!(!g.split && !g.stale);
    }
}

#[test]
fn usual_spans_are_allowed() {
    assert!(USUAL.iter().all(|s| *s == floor(*s)));
}

/// A reaction that has not gone yet would tell that its letter was here.
#[test]
fn a_reaction_goes_with_its_letter() {
    let (dir, a, b) = friends("fading-reaction");
    b.set_timer(1, HOUR).unwrap();
    b.send_text(1, "исчезну").unwrap();
    meet(&a, &b);
    let seq = a.newest(1).unwrap().unwrap().seq;
    a.react(1, seq, "🔥").unwrap();
    let waits = |c: &Client| {
        let all = c.db.scan::<Outgoing>(&m::outbox()).unwrap();
        all.iter().filter(|(_, i)| crate::reactions::target_of(i).is_some()).count()
    };
    assert_eq!(waits(&a), 1);
    let copy = dir.0.join("copy");
    a.export_backup(&copy).unwrap();
    let seed = crate::identity::Seed::from_words(&a.words("x").unwrap()).unwrap();
    let options = crate::testkit::options(&dir);
    let new = Client::restore(&dir.0.join("new"), "y", &seed, &copy, options).unwrap();
    assert_eq!(waits(&new), 0);
    crate::testkit::read(&a, 1, seq);
    age(&a, 2 * HOUR);
    sweep(&a).unwrap();
    assert_eq!(waits(&a), 0);

    // Deleted by hand, when a file with the reaction has been made already.
    b.send_text(1, "и я").unwrap();
    meet(&a, &b);
    let copies = || a.db.keys(&m::foreign_all()).unwrap().len();
    let (seq, before) = (a.newest(1).unwrap().unwrap().seq, copies());
    a.react(1, seq, "🔥").unwrap();
    a.export_bundle().unwrap();
    assert!(copies() > before);
    a.remove_message(1, seq).unwrap();
    assert_eq!((waits(&a), copies()), (0, before));
}

/// The clock was ahead when the letter was read: it must not stay for as long as the clock was wrong.
#[test]
fn a_clock_set_back_does_not_keep_a_letter() {
    let (_dir, a, b) = friends("fading-clock");
    a.set_timer(1, HOUR).unwrap();
    a.send_text(1, "на час").unwrap();
    meet(&a, &b);
    crate::testkit::read(&b, 1, u64::MAX);
    b.db.write::<_, DbError>(|t| {
        let (key, f) = t.scan::<Fading>(&m::fading_all())?.pop().unwrap();
        t.put(&key, &Fading { since: Some(now_ms() + 30 * 86_400_000), ..f })
    })
    .unwrap();
    assert!(sweep(&b).unwrap().unwrap() <= now_ms() + u64::from(HOUR) * 1000);
}

/// One term that cannot be read holds up neither the other letters nor the chat.
#[test]
fn a_spoiled_term_begins_anew() {
    let (dir, a, b) = friends("fading-spoiled");
    a.set_timer(1, HOUR).unwrap();
    for text in ["испорчено", "на час"] {
        a.send_text(1, text).unwrap();
    }
    meet(&a, &b);
    crate::testkit::read(&b, 1, u64::MAX);
    age(&b, HOUR + 1);
    let first = b.db.keys(&m::fading_all()).unwrap().remove(0);
    b.db.write(|t| t.put(&first, &())).unwrap();
    assert!(b.messages(1, 9).is_err());
    b.export_backup(&dir.0.join("copy")).unwrap();
    let due = sweep(&b).unwrap().unwrap();
    assert!(due > now_ms() && due <= now_ms() + u64::from(HOUR) * 1000);
    assert_eq!(texts(&b), ["испорчено"]);
    age(&b, HOUR + 1);
    sweep(&b).unwrap();
    assert!(texts(&b).is_empty());
}

/// Read in an answer or in the bar above the chat, it would never begin to disappear.
#[test]
fn what_has_not_been_seen_is_not_quoted() {
    let (_dir, a, b) = friends("fading-quote");
    b.set_timer(1, HOUR).unwrap();
    b.send_text(1, "тайна").unwrap();
    let asked = b.messages(1, 1).unwrap()[0].seq;
    b.answer_text(1, Some(asked), "вот").unwrap();
    b.pin_letter(1, asked, true).unwrap();
    meet(&a, &b);
    let seq = a.messages(1, 9).unwrap().into_iter().find(|m| m.body == Body::Text("тайна".into()));
    let seq = seq.unwrap().seq;
    let shown = |c: &Client| {
        let quote = c.messages(1, 9).unwrap().into_iter().find_map(|m| m.quote).unwrap();
        (quote.body, c.pinned(1).unwrap().remove(0).body)
    };
    let both = |text: &str| (Body::Text(text.into()), Body::Text(text.into()));
    assert_eq!((shown(&a), shown(&b)), (both("…"), both("тайна")));
    // Nor in another language.
    let made = m::Translation {
        from: "ru".into(),
        to: "en".into(),
        text: Some("secret".into()),
        original: false,
    };
    a.db.write(|t| {
        let msg: Message = t.get(&m::message(1, seq))?.unwrap();
        t.put(&m::message(1, seq), &Message { translation: Some(made), ..msg })
    })
    .unwrap();
    assert!(a.pinned(1).unwrap()[0].translated().is_none());
    crate::testkit::read(&a, 1, seq);
    assert_eq!(shown(&a), both("тайна"));
}

/// A page shorter than asked for means that there is nothing before it.
#[test]
fn letters_that_are_over_do_not_shorten_a_page() {
    let (_dir, a, _b) = friends("fading-page");
    let page = crate::client::OVERTAKEN + 1;
    for i in 0..page + 2 {
        a.send_text(1, i.to_string()).unwrap();
    }
    a.set_timer(1, HOUR).unwrap();
    for _ in 0..3 {
        a.send_text(1, "на час").unwrap();
    }
    age(&a, 30 * 86_400);
    let all = a.messages(1, page).unwrap();
    assert_eq!(all.len(), page);
    assert!(all.iter().all(|m| m.fading.is_none()));
}
