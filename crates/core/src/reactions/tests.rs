use super::*;
use crate::db::DbError;
use crate::model::Body;
use crate::testkit::{carry, friends, outbox as queue};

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
        let old = Reaction { peer: b.fingerprint(), emoji: "👀".into(), time_ms: ahead, id: to };
        t.put(&key, &Reactions { all: vec![old], ..Default::default() })
    })
    .unwrap();
    b.react(1, seq, "👎").unwrap();
    assert_eq!(seen(&b), one("👎", true));
}

/// Reactions overtake both each other and the letter itself.
#[test]
fn late_and_lost_reactions_do_no_harm() {
    let (_dir, a, b) = friends("react-order");
    let peer = b.fingerprint();
    let come = |to: u8, emoji: &str, time_ms, n: u8| {
        let mut id = [to; 16];
        id[15] = 0;
        let new = Reaction { peer, emoji: emoji.into(), time_ms, id: [n; 16] };
        a.db.write(|t| put(t, 1, &id, new, &mut After::default())).unwrap();
    };
    let rows = || a.db.scan::<Reactions>(&m::reactions_in(1)).unwrap();
    come(1, "👍", 5, 1);
    come(1, "", 7, 2);
    come(1, "🔥", 6, 3);
    assert!(rows()[0].1.all[0].emoji.is_empty(), "the removed one did not come back");
    come(1, "🎉", 7, 3);
    assert_eq!(rows()[0].1.all[0].emoji, "🎉", "within one millisecond the number decides");

    let mut msg = Message::new(77, now_ms(), Body::Text("вот оно".into()), None);
    msg.tag = [1; 16];
    msg.tag[15] = 0;
    a.db.write(|t| crate::fading::keep(t, 1, &msg, 0)).unwrap();
    assert_eq!((seen(&a), rows()[0].1.lost), (one("🎉", false), None));

    // Letters that are not there take little room and not for long.
    (2..200).for_each(|n| come(n, "👍", 5, 1));
    assert_eq!(rows().len(), 1 + MAX_LOST);
    // Another person's places are not taken by that.
    let other = Reaction { peer: a.fingerprint(), emoji: "🎉".into(), time_ms: 5, id: [9; 16] };
    a.db.write(|t| put(t, 1, &[250; 16], other, &mut After::default())).unwrap();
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
    for good in ["👩🏻‍❤️‍💋‍👨🏼", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "🇺🇦", "☺️"]
    {
        assert!(is_emoji(good), "{good}");
    }
    let long = "👍".repeat(11);
    for bad in
        ["", "a", "👍!", "1", " 👍", "\u{202e}👍", "👍\u{202e}", "\u{200d}", "е\u{301}", &long]
    {
        assert!(!is_emoji(bad), "{bad:?}");
    }
}
