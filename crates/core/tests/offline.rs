//! Work without the internet: by file, nearby and through people who have internet.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::sync::Arc;

use common::*;
use msgr_core::client::{Client, Options};
use msgr_core::identity::Seed;
use msgr_core::model::{Body, Kind};
use msgr_core::nearby::Near;
use msgr_core::offline::Summary;
use msgr_net::net::State;
use msgr_net::store::CHUNK;

fn carry(from: &Client, to: &Client) -> Summary {
    to.import_bundle(&from.export_bundle().unwrap()).unwrap()
}

#[test]
fn everything_by_files() {
    let dir = TempDir::new("files");
    let (a, b, c) = (create(&dir.0, "a"), create(&dir.0, "b"), create(&dir.0, "c"));
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();

    // The handshake and the chat go through a third person who cannot read anything.
    let mut rounds = 0;
    while !(confirmed(&a, at_a) && confirmed(&b, at_b)) {
        rounds += 1;
        assert!(rounds < 6, "the handshake did not match");
        for (x, y) in [(&a, &c), (&c, &b), (&b, &c), (&c, &a)] {
            let sum = carry(x, y);
            if Arc::ptr_eq(y, &c) {
                assert_eq!(sum.own, 0, "the go-between must not open anything");
            }
        }
    }
    assert!(c.contacts().unwrap().is_empty());

    a.send_text(at_a, "из рук в руки ".repeat(200)).unwrap();
    let voice = vec![3; 40_000];
    a.send_media(at_a, voice.clone(), Kind::Voice { ms: 1000 }).unwrap();
    let bundle = a.export_bundle().unwrap();
    let sum = b.import_bundle(&bundle).unwrap();
    assert!(sum.own >= 3 + 1 + 3, "three text parts, a voice message, three chunks: {sum:?}");
    assert_eq!(b.import_bundle(&bundle).unwrap(), Summary::default(), "a repeat changes nothing");
    assert_eq!(texts(&b, at_b), ["из рук в руки ".repeat(200).trim()]);
    let msgs = b.messages(at_b, 10).unwrap();
    let Body::Media { blob, ready: true, .. } = msgs[1].body else { panic!("no voice") };
    assert_eq!(b.media(blob).unwrap().unwrap(), voice);
    carry(&b, &a);
    assert!(delivered(&a, at_a), "confirmations travel as a file too");

    for bad in [&bundle[..bundle.len() - 1], &bundle[..5], &[0; 100], b"MSGRB1\xff\xff\xff\xff"] {
        assert!(b.import_bundle(bad).is_err());
    }
    // A failed write does not touch what already lies under this name and leaves no garbage.
    let out = dir.0.join("out");
    std::fs::create_dir(&out).unwrap();
    let file = out.join("bundle");
    std::fs::write(&file, b"old").unwrap();
    a.export_file(&file).unwrap();
    assert!(b.import_file(&file).is_ok());
    std::fs::create_dir(out.join("busy")).unwrap();
    assert!(a.export_file(&out.join("busy")).is_err());
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
    let mut noise = bundle.clone();
    noise[2000] ^= 1;
    b.import_bundle(&noise).unwrap();
}

#[tokio::test]
async fn sync_over_a_stream() {
    let dir = TempDir::new("sync");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    let meet = async || {
        // A narrow channel: checks that opposite streams do not block each other.
        let (x, y) = tokio::io::duplex(1000);
        let (x, y) = tokio::join!(a.sync(x, Near::Lan, true), b.sync(y, Near::Lan, false));
        (x.unwrap(), y.unwrap())
    };
    for _ in 0..4 {
        meet().await;
    }
    assert!(confirmed(&a, at_a) && confirmed(&b, at_b));
    for i in 0..100 {
        a.send_text(at_a, format!("a{i}")).unwrap();
        b.send_text(at_b, format!("b{i}")).unwrap();
    }
    let (x, y) = meet().await;
    assert!(x.own >= 100 && y.own >= 100, "{x:?} {y:?}");
    // Receipts wait up to four pauses, so that a neighbour cannot tell whose the letters were.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    meet().await;
    assert!(delivered(&a, at_a) && delivered(&b, at_b));
    assert_eq!(texts(&a, at_a).len(), 100);
    // On a busy computer a receipt may still have been waiting. After that nothing goes round and round.
    let mut again = meet().await;
    for _ in 0..3 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        again = meet().await;
    }
    assert_eq!((again.0.own, again.1.own), (0, 0));

    // A foreign program and a break in the middle of an exchange.
    let (x, mut y) = tokio::io::duplex(1000);
    let talk = async {
        use tokio::io::AsyncWriteExt;
        y.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        drop(y);
    };
    assert!(tokio::join!(a.sync(x, Near::Lan, true), talk).0.is_err());
}

/// A slow channel that forgets everything on its way as soon as either side closes it: so does
/// Bluetooth on phones.
fn abrupt() -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    async fn pass(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin) {
        let (queue, mut way) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
        let carry = async {
            while let Some(part) = way.recv().await {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                let _ = to.write_all(&part).await;
            }
        };
        let take = async {
            let mut part = vec![0; 4096];
            while let Ok(n) = from.read(&mut part).await
                && n > 0
            {
                let _ = queue.send(part[..n].to_vec()).await;
            }
        };
        tokio::select! { () = take => {}, () = carry => {} }
    }
    let (near, a) = tokio::io::duplex(4096);
    let (b, far) = tokio::io::duplex(4096);
    let ((from_a, to_a), (from_b, to_b)) = (tokio::io::split(a), tokio::io::split(b));
    tokio::spawn(async move {
        tokio::select! { () = pass(from_a, to_b) => {}, () = pass(from_b, to_a) => {} }
    });
    (near, far)
}

/// Whoever is done first must not cut the other one off, whichever of them began.
#[tokio::test]
async fn both_get_everything_in_one_conversation() {
    let dir = TempDir::new("abrupt");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    [&a, &b].iter().for_each(|c| c.set_offline(true).unwrap());
    let talk = async |a_begins: bool| {
        let (x, y) = abrupt();
        let sync = |c: &Arc<Client>, s, first| {
            let c = c.clone();
            // Its own task: the channel closes the moment this side is done.
            tokio::spawn(async move { c.sync(s, Near::Bluetooth, first).await })
        };
        let (x, y) = (sync(&a, x, a_begins), sync(&b, y, !a_begins));
        let (x, y) = (x.await.unwrap(), y.await.unwrap());
        assert!(x.is_ok() && y.is_ok(), "{x:?} {y:?}");
        (x.unwrap(), y.unwrap())
    };
    talk(true).await;
    assert!(confirmed(&a, at_a) && confirmed(&b, at_b), "the whole handshake at once");
    assert_eq!((a.status().nearby, b.status().nearby), (1, 1), "both know of each other");
    for a_begins in [true, false] {
        // One has a lot to tell and the other almost nothing.
        a.send_media(at_a, vec![3; 200_000], Kind::Voice { ms: 1000 }).unwrap();
        a.send_text(at_a, "много").unwrap();
        b.send_text(at_b, "мало").unwrap();
        talk(a_begins).await;
        assert_eq!(texts(&b, at_b).last().unwrap(), "много");
        assert_eq!(texts(&a, at_a).last().unwrap(), "мало");
        // The receipts wait a little: named at once, they would tell a stranger whose the letters are.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        talk(a_begins).await;
        assert!(delivered(&a, at_a) && delivered(&b, at_b));
    }

    // Over Bluetooth a large attachment waits for a better way, and the rest does not wait for it.
    a.send_media(at_a, vec![4; 1_100_000], Kind::Voice { ms: 1000 }).unwrap();
    a.send_media(at_a, vec![5; 900_000], Kind::Voice { ms: 1000 }).unwrap();
    a.send_text(at_a, "сразу").unwrap();
    let sum = talk(true).await.0;
    assert!(sum.given * CHUNK < 600_000, "half a megabyte at a time: {sum:?}");
    assert_eq!(texts(&b, at_b).last().unwrap(), "сразу");
    let ready = || {
        let all = b.messages(at_b, 10).unwrap();
        let ready =
            |m: &msgr_core::model::Message| matches!(m.body, Body::Media { ready: true, .. });
        all.iter().rev().take(3).filter(|m| ready(m)).count()
    };
    assert_eq!(ready(), 0);
    talk(true).await;
    assert_eq!(ready(), 1, "the smaller one goes on from where it stopped");
    for _ in 0..3 {
        talk(true).await;
    }
    assert_eq!(ready(), 1);
    let (x, y) = tokio::io::duplex(100_000);
    let _ = tokio::join!(a.sync(x, Near::Lan, true), b.sync(y, Near::Lan, false));
    assert_eq!(ready(), 2);
}

/// Two clients find each other by the beacon in the local network of this computer.
#[tokio::test(flavor = "multi_thread")]
async fn neighbours_find_each_other() {
    let dir = TempDir::new("lan");
    let person = |name: &str| {
        let net = local(&dir.0);
        net.cut(true);
        let options = Options { lan_port: 27_183, ..fast(&net) };
        let path = dir.0.join(name);
        Arc::new(Client::create(&path, "pw", &Seed::generate().unwrap(), options).unwrap())
    };
    let (a, b) = (person("a"), person("b"));
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    a.send_text(at_a, "рядом").unwrap();
    let tasks = [start(&a), start(&b)];
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(a.status().nearby, 0, "no beacon without permission");
    a.set_offline(true).unwrap();
    b.set_offline(true).unwrap();
    until("exchange nearby", 80, || texts(&b, at_b) == ["рядом"] && delivered(&a, at_a)).await;
    // The neighbor could have started the exchange before we heard their beacon.
    until("neighbour's beacon", 20, || a.status().nearby > 0).await;
    #[cfg(unix)]
    {
        let lines: Vec<_> = if_addrs::get_if_addrs().unwrap().into_iter().map(|i| i.name).collect();
        until("the interface they talked over", 20, || lines.iter().any(|l| a.talks(l) > 0)).await;
    }
    assert_eq!(a.talks("p2p-wlan0-0"), 0);
    tasks.iter().for_each(|t| t.abort());
}

/// Anna gave the letter to a neighbor and left. When the neighbor gets internet, the letter goes by itself.
#[tokio::test(flavor = "multi_thread")]
async fn neighbour_with_internet_relays() {
    let dir = TempDir::new("relay");
    let ((a, _), (b, _), (c, net)) =
        (person(&dir.0, "a"), person(&dir.0, "b"), person(&dir.0, "c"));
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    // The neighbor has contacts of her own: the queue of another's letter comes due with them around too.
    c.invite("Кто-то").unwrap();
    c.set_offline(true).unwrap();

    // From here on Anna does not go online.
    ta.abort();
    let _ = ta.await;
    a.send_text(at_a, "через соседку").unwrap();
    assert!(carry(&a, &c).carried >= 2, "an envelope and a closed request");
    net.cut(true);
    let tc = start(&c);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    net.cut(false);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(texts(&b, at_b).is_empty(), "nothing of others travels without permission");
    c.set_share(true).unwrap();
    until("letter from the neighbour", 30, || texts(&b, at_b) == ["через соседку"]).await;
    tb.abort();
    tc.abort();
}

/// Anna is without the internet, then a chain of `between` people, only the last one has internet. Each sees only their
/// neighbors.
async fn through_people(between: usize) {
    let dir = TempDir::new(&format!("chain-{between}"));
    let ((a, cable), (b, _)) = (person(&dir.0, "a"), person(&dir.0, "b"));
    let mut tasks = vec![start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    until("all is said", 10, || a.contacts().unwrap()[0].online).await;
    let line: Vec<_> = (0..between)
        .map(|i| {
            let (client, net) = person(&dir.0, &format!("p{i}"));
            net.cut(i + 1 < between);
            client
        })
        .collect();
    let last = line.last().unwrap();
    for x in line.iter().chain([&a]) {
        x.set_offline(true).unwrap();
    }
    tasks.extend(line.iter().map(start));
    until("the last one has internet", 30, || last.status().net == State::Ready).await;

    cable.cut(true);
    until("connection lost", 10, || a.status().net == State::Offline).await;
    let row: Vec<_> = [&a].into_iter().chain(&line).cloned().collect();
    for pair in row.windows(2) {
        let (x, y) = (pair[0].clone(), pair[1].clone());
        tasks.push(tokio::spawn(async move {
            loop {
                let (l, r) = tokio::io::duplex(100_000);
                let _ = tokio::join!(x.sync(l, Near::Lan, true), y.sync(r, Near::Lan, false));
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }));
    }
    a.send_text(at_a, "из толпы").unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(texts(&b, at_b).is_empty(), "there was no permission yet");

    last.set_share(true).unwrap();
    until("there", 60, || texts(&b, at_b) == ["из толпы"]).await;
    b.send_text(at_b, "в толпу").unwrap();
    a.set_active(Some(at_a));
    until("back", 150, || texts(&a, at_a) == ["в толпу"]).await;
    assert!(a.status().carried && a.status().net != State::Ready);
    let photo: Vec<u8> = (0..300_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let voice: Vec<u8> = (0..50_000u32).map(|i| (i * 17 % 241) as u8).collect();
    b.send_media(at_b, voice.clone(), Kind::Voice { ms: 9000 }).unwrap();
    until("voice", 150, || file(&a, at_a).as_ref() == Some(&voice)).await;
    a.send_media(at_a, photo.clone(), Kind::Photo { width: 640, height: 480 }).unwrap();
    until("photo", 150, || file(&b, at_b).as_ref() == Some(&photo)).await;
    until("confirmations", 150, || delivered(&a, at_a) && delivered(&b, at_b)).await;
    // A channel is read the same way: the log pages and files are carried by the same people.
    let own = b.create_channel("Новости").unwrap();
    b.send_text(own, "света не будет до утра").unwrap();
    b.send_media(own, voice.clone(), Kind::Voice { ms: 9000 }).unwrap();
    let there = a.follow_channel(&b.channels().unwrap()[0].link).unwrap();
    until("news", 150, || texts(&a, there) == ["света не будет до утра"]).await;
    until("file from the channel", 150, || file(&a, there).as_ref() == Some(&voice)).await;
    assert!(a.status().net != State::Ready, "Anna never had a connection of her own");
    tasks.iter().for_each(|t| t.abort());
}

#[tokio::test(flavor = "multi_thread")]
async fn three_people_carry_everything_to_the_internet() {
    through_people(3).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn seven_people_carry_everything_to_the_internet() {
    through_people(7).await;
}
