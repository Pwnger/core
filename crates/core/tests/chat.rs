//! Direct chats: each side has its own service, there are no servers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use msgr_core::client::{Client, ClientError};
use msgr_core::db::DbError;
use msgr_core::model::{Attached, Body, Kind, Message, MessageStatus};
use msgr_net::net::State;

#[tokio::test(flavor = "multi_thread")]
async fn two_clients_talk() {
    let dir = TempDir::new("chat");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let tasks = [start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    let code = a.safety_code(at_a).unwrap().unwrap();
    assert_eq!(Some(code), b.safety_code(at_b).unwrap());
    until("connection", 10, || a.contacts().unwrap()[0].online && b.contacts().unwrap()[0].online)
        .await;

    let long = "Длинное сообщение. ".repeat(150);
    a.send_text(at_a, "привет").unwrap();
    a.send_text(at_a, &long).unwrap();
    b.send_text(at_b, "и тебе").unwrap();
    until("delivery", 30, || {
        texts(&b, at_b).len() == 2
            && texts(&a, at_a).len() == 1
            && delivered(&a, at_a)
            && delivered(&b, at_b)
    })
    .await;
    let mut got = texts(&b, at_b);
    got.sort_by_key(String::len);
    assert_eq!(got, ["привет", long.trim()]);
    assert_eq!(b.contacts().unwrap()[0].unread, 2);
    let shown = b.messages(at_b, 9).unwrap().iter().map(|m| m.seq).collect();
    b.mark_read(at_b, u64::MAX, u64::MAX, &shown).unwrap();
    assert_eq!(b.contacts().unwrap()[0].unread, 0);

    // The recipient takes the file from the sender themselves.
    let photo: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let kind = Kind::Photo { width: 640, height: 480 };
    a.send_media(at_a, photo.clone(), kind).unwrap();
    until("photo", 30, || file(&b, at_b).as_ref() == Some(&photo) && delivered(&a, at_a)).await;
    assert!(a.send_media(at_a, vec![0; 3 << 20], kind).is_err(), "over the limit");
    assert!(a.send_media(at_a, Vec::new(), kind).is_err());

    // A hundred letters from both sides at once.
    for i in 0..100 {
        a.send_text(at_a, format!("a{i}")).unwrap();
        b.send_text(at_b, format!("b{i}")).unwrap();
    }
    until("a hundred both ways", 60, || {
        texts(&a, at_a).len() == 101
            && texts(&b, at_b).len() == 102
            && delivered(&a, at_a)
            && delivered(&b, at_b)
    })
    .await;
    tasks.iter().for_each(|t| t.abort());
}

/// The task has just been stopped, and the file is closed a little later than the client is gone.
async fn reopen(dir: &Path, name: &str) -> Arc<Client> {
    let (path, net) = (dir.join(format!("{name}.db")), local(dir));
    loop {
        match Client::open(&path, "pw", fast(&net)) {
            Err(ClientError::Db(DbError::Busy)) => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            client => return Arc::new(client.unwrap()),
        }
    }
}

/// A letter waits at the sender, as in Briar, and survives the sender's restart.
#[tokio::test(flavor = "multi_thread")]
async fn letters_wait_for_both_to_be_online() {
    let dir = TempDir::new("restart");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;

    // The recipient is away, the sender writes, and the program is closed.
    tb.abort();
    let _ = tb.await;
    until("they left", 30, || !a.contacts().unwrap()[0].online).await;
    a.send_text(at_a, "из прошлого запуска").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        (a.messages(at_a, 1).unwrap()[0].status, a.status().waiting),
        (MessageStatus::Waiting, 1)
    );
    ta.abort();
    let _ = ta.await;
    // All exchanges break off together with `run`: nobody holds the database any more.
    let weak = Arc::downgrade(&a);
    drop(a);
    until("closing the database", 2, || weak.strong_count() == 0).await;

    let tb = start(&b);
    let a = reopen(&dir.0, "a").await;
    assert_eq!(a.messages(at_a, 10).unwrap()[0].status, MessageStatus::Waiting);
    let ta = start(&a);
    until("delivery", 30, || texts(&b, at_b) == ["из прошлого запуска"] && delivered(&a, at_a))
        .await;
    ta.abort();
    tb.abort();
}

/// The internet goes for one side, then for everyone, and comes back: the chat goes on by itself.
#[tokio::test(flavor = "multi_thread")]
async fn chat_survives_outages() {
    let dir = TempDir::new("outage");
    let ((a, net), (b, _)) = (person(&dir.0, "a"), person(&dir.0, "b"));
    let tasks = [start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    let all = dir.0.join("net/cut");
    let cuts: [(&str, &dyn Fn(bool)); 2] = [
        ("cut for one", &|on| net.cut(on)),
        ("cut for all", &|on| {
            if on { std::fs::write(&all, "").unwrap() } else { std::fs::remove_file(&all).unwrap() }
        }),
    ];
    for (n, (what, cut)) in cuts.iter().enumerate() {
        cut(true);
        until("no connection", 10, || a.status().net == State::Offline).await;
        a.send_text(at_a, format!("a{n}")).unwrap();
        b.send_text(at_b, format!("b{n}")).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!((texts(&a, at_a).len(), texts(&b, at_b).len()), (n, n));
        cut(false);
        until(what, 30, || {
            texts(&b, at_b).len() == n + 1
                && texts(&a, at_a).len() == n + 1
                && delivered(&a, at_a)
                && delivered(&b, at_b)
        })
        .await;
    }
    tasks.iter().for_each(|t| t.abort());
}

/// A second person came by the same link: they get nothing and do not get in the way of the first.
#[tokio::test(flavor = "multi_thread")]
async fn one_link_serves_one_person() {
    let dir = TempDir::new("twice");
    let (a, b, c) = (create(&dir.0, "a"), create(&dir.0, "b"), create(&dir.0, "c"));
    let (at_a, link) = a.invite("Борис").unwrap();
    let (at_b, at_c) = (b.join(&link, "Анна").unwrap(), c.join(&link, "Анна").unwrap());
    let tasks = [start(&a), start(&b), start(&c)];
    until("handshake", 30, || confirmed(&a, at_a)).await;
    a.send_text(at_a, "тебе").unwrap();
    until("delivery", 30, || delivered(&a, at_a)).await;
    let (first, second) = (texts(&b, at_b), texts(&c, at_c));
    assert!(first == ["тебе"] && second.is_empty() || first.is_empty() && second == ["тебе"]);
    assert!(confirmed(&b, at_b) != confirmed(&c, at_c));
    tasks.iter().for_each(|t| t.abort());
}

/// A film is bigger than anything that is loaded by itself: it comes when asked, survives a restart of
/// both sides in the middle and shows how far it has got.
#[tokio::test(flavor = "multi_thread")]
async fn a_film_goes_on_after_both_were_closed() {
    let dir = TempDir::new("film");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    let film: Vec<u8> = (0..20_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let blob = a.new_file().unwrap();
    for (i, part) in film.chunks(1 << 20).enumerate() {
        a.write_file(blob, (i << 20) as u32, part).unwrap();
    }
    let kind = Kind::Video { width: 1280, height: 720, ms: 60_000 };
    a.send_file(at_a, None, Attached { kind, blob, name: String::new(), once: false }).unwrap();
    let last = |c: &Client, at| c.messages(at, 1).unwrap().pop().unwrap();
    let here = || b.messages(at_b, 1).unwrap().pop().is_some_and(|m| m.held);
    until("letter about the film", 30, here).await;
    let share = |m: Message| m.progress.map_or(0, |(have, all)| have * 100 / all);
    assert_eq!(share(last(&b, at_b)), 0);
    b.hold_file(at_b, last(&b, at_b).seq, false).unwrap();
    until("start of the film", 60, || share(last(&b, at_b)) > 8 && share(last(&a, at_a)) > 4).await;
    ta.abort();
    tb.abort();
    let _ = (ta.await, tb.await);
    let before = share(last(&b, at_b));
    drop((a, b));
    let (a, b) = (reopen(&dir.0, "a").await, reopen(&dir.0, "b").await);
    let after = share(last(&b, at_b));
    // Pieces that were not on the disk yet are asked for again.
    assert!(before < 100 && after + 2 >= before, "{before} % before, {after} % after");
    let tasks = [start(&a), start(&b)];
    until("the whole film", 120, || delivered(&a, at_a)).await;
    let Body::Media { blob, ready: true, .. } = last(&b, at_b).body else { panic!("not complete") };
    assert!(b.media(blob).unwrap() == Some(film));
    tasks.iter().for_each(|t| t.abort());
}
