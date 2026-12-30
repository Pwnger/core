//! A mailbox: letters and files wait while the recipient is offline.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use msgr_core::client::{Client, ClientError};
use msgr_core::identity::Seed;
use msgr_core::model::{Kind, MessageStatus};
use msgr_net::crypto::Key;
use msgr_net::mailbox::Mailbox;
use msgr_net::net::{Net, onion};
use msgr_net::pass::{Terms, issue};
use msgr_net::text::encode_link;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

/// A mailbox with a key of identical bytes. Returns it and a link for owner number `serial`.
fn mailbox(dir: &Path, n: u8) -> (Arc<Mailbox>, JoinHandle<()>, impl Fn(u64) -> String) {
    let (key, address): (Key, Key) = (Zeroizing::new([n; 32]), Zeroizing::new([n + 100; 32]));
    let mailbox = Mailbox::new(key, 64 << 20);
    let (net, own) = (Net::Local(local(dir)), mailbox.clone());
    let task = tokio::spawn(async move {
        tokio::join!(net.run(), own.serve(&net, &address));
    });
    (mailbox, task, move |serial| pass(n, 50, serial))
}

/// The link to mailbox `n` for so many megabytes.
fn pass(n: u8, megabytes: u32, serial: u64) -> String {
    let (key, address): (Key, Key) = (Zeroizing::new([n; 32]), Zeroizing::new([n + 100; 32]));
    let pass = issue(&key, Terms { until: u32::MAX, megabytes, serial }).unwrap();
    encode_link("msgrbox:1:", Zeroizing::new([&onion(&address)[..], &pass].concat())).to_string()
}

/// The two are never online together, and letters still arrive.
#[tokio::test(flavor = "multi_thread")]
async fn mailbox_keeps_letters_and_files_while_the_owner_is_away() {
    let dir = TempDir::new("mailbox");
    let (store, task, link) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    b.set_addresses(Some(&link(1)), true).unwrap();
    until("the box works", 10, || b.status().mailbox == Some(true)).await;
    // Anna learns about the mailbox from a letter.
    b.send_text(at_b, "теперь у меня ящик").unwrap();
    until("news", 40, || b.status().waiting == 0).await;

    tb.abort();
    let _ = tb.await;
    let photo: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
    a.send_text(at_a, "пока тебя нет").unwrap();
    a.send_media(at_a, photo.clone(), Kind::Photo { width: 1, height: 1 }).unwrap();
    until("in the box", 30, || {
        let all = a.messages(at_a, 9).unwrap();
        all.iter().filter(|m| m.outgoing).all(|m| m.status == MessageStatus::Sent)
    })
    .await;
    ta.abort();
    let _ = ta.await;
    assert!(store.load().0 > 100_000);

    let tb = start(&b);
    until("letter and photo", 30, || {
        file(&b, at_b).as_ref() == Some(&photo) && texts(&b, at_b) == ["пока тебя нет"]
    })
    .await;
    // Only Boris's own confirmations are left: Anna will come for them.
    until("the box is freed", 10, || store.load().0 < 20_000).await;
    b.send_text(at_b, "получил").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let ta = start(&a);
    until("confirmations", 30, || delivered(&a, at_a) && texts(&a, at_a).len() == 2).await;
    [ta, tb, task].iter().for_each(JoinHandle::abort);
}

/// The recipient has no mailbox of their own, but the sender does: letters wait there.
#[tokio::test(flavor = "multi_thread")]
async fn sender_may_leave_letters_in_his_own_mailbox() {
    let dir = TempDir::new("own-mailbox");
    let (_, task, link) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    a.set_addresses(Some(&link(1)), true).unwrap();
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    until("connection", 10, || a.contacts().unwrap()[0].online).await;
    tb.abort();
    let _ = tb.await;
    let voice = vec![7; 50_000];
    a.send_text(at_a, "зайди за письмом").unwrap();
    a.send_media(at_a, voice.clone(), Kind::Voice { ms: 9000 }).unwrap();
    until("left there", 30, || {
        a.messages(at_a, 2).unwrap().iter().all(|m| m.status == MessageStatus::Sent)
    })
    .await;
    ta.abort();
    let _ = ta.await;
    let tb = start(&b);
    until("letter and voice", 30, || {
        file(&b, at_b).as_ref() == Some(&voice) && texts(&b, at_b) == ["зайди за письмом"]
    })
    .await;
    [tb, task].iter().for_each(JoinHandle::abort);
}

/// A phone that runs no service of its own: everything goes through mailboxes, even getting acquainted.
#[tokio::test(flavor = "multi_thread")]
async fn phones_live_on_mailboxes_alone() {
    let dir = TempDir::new("phones");
    let (store, task, link) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    assert_eq!(a.set_addresses(None, false).err(), Some(ClientError::NoAddress));
    assert_eq!(a.set_addresses(Some("msgrbox:1:x"), true).err(), Some(ClientError::BadInput));
    a.set_addresses(Some(&link(1)), false).unwrap();
    b.set_addresses(Some(&link(2)), false).unwrap();
    let (own, direct) = a.addresses().unwrap();
    assert!(own.unwrap().as_str() == link(1) && !direct);
    let tasks = [start(&a), start(&b), task];
    let (at_a, at_b) = befriend(&a, &b).await;
    a.send_text(at_a, "с телефона").unwrap();
    b.send_text(at_b, "на телефон").unwrap();
    let voice = vec![9; 40_000];
    b.send_media(at_b, voice.clone(), Kind::Voice { ms: 1 }).unwrap();
    until("conversation", 40, || {
        texts(&b, at_b) == ["с телефона"]
            && file(&a, at_a).as_ref() == Some(&voice)
            && delivered(&a, at_a)
            && delivered(&b, at_b)
    })
    .await;
    assert!(std::fs::read_dir(dir.0.join("net")).unwrap().count() == 1, "one address, the box one");
    until("the box is empty", 10, || store.load().1 == 0).await;
    tasks.iter().for_each(JoinHandle::abort);
}

/// Both give up their direct addresses while they are apart: neither has heard yet where the other reads now.
#[tokio::test(flavor = "multi_thread")]
async fn two_who_leave_for_mailboxes_on_the_same_day_find_each_other() {
    let dir = TempDir::new("same-day");
    let (first, second) = (mailbox(&dir.0, 1), mailbox(&dir.0, 2));
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    for task in [ta, tb] {
        task.abort();
        let _ = task.await;
    }
    a.set_addresses(Some(&first.2(1)), false).unwrap();
    b.set_addresses(Some(&second.2(2)), false).unwrap();
    let tasks = [start(&a), start(&b), first.1, second.1];
    a.send_text(at_a, "from a mailbox").unwrap();
    b.send_text(at_b, "from another").unwrap();
    // Left in our own mailbox before we met, a letter is given directly a minute later.
    until("both letters", 100, || {
        texts(&b, at_b) == ["from a mailbox"] && texts(&a, at_a) == ["from another"]
    })
    .await;
    let services = || std::fs::read_dir(dir.0.join("net")).unwrap().count();
    until("only the mailboxes are left", 100, || services() == 2).await;
    tasks.iter().for_each(JoinHandle::abort);
}

/// The sender has nothing but a small mailbox. The reader is here and takes the file directly.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_does_not_need_room_in_the_mailbox_of_the_sender() {
    let dir = TempDir::new("no-room");
    let (store, task, link) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    a.set_addresses(Some(&link(1)), false).unwrap();
    let tasks = [start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    until("they talk", 20, || b.status().waiting == 0 && a.contacts().unwrap()[0].online).await;
    task.abort();
    let voice = vec![9; 300_000];
    a.send_media(at_a, voice.clone(), Kind::Voice { ms: 1 }).unwrap();
    until("the file", 60, || file(&b, at_b).as_ref() == Some(&voice)).await;
    drop(store);
    tasks.iter().for_each(JoinHandle::abort);
}

/// The mailbox is gone or changed its key: this is visible, and letters wait at the sender.
#[tokio::test(flavor = "multi_thread")]
async fn broken_mailbox_is_noticed() {
    let dir = TempDir::new("broken-mailbox");
    let (_, task, link) = mailbox(&dir.0, 1);
    let (_, other, _) = mailbox(&dir.0, 2);
    let a = create(&dir.0, "a");
    let stranger = {
        // A pass from one mailbox, the address of another.
        let pass =
            issue(&Zeroizing::new([1; 32]), Terms { until: u32::MAX, megabytes: 1, serial: 1 });
        let at = onion(&Zeroizing::new([102; 32]));
        encode_link("msgrbox:1:", Zeroizing::new([&at[..], &pass.unwrap()].concat())).to_string()
    };
    a.set_addresses(Some(&stranger), true).unwrap();
    let run = start(&a);
    until("another's pass", 10, || a.status().mailbox == Some(false)).await;
    a.set_addresses(Some(&link(1)), true).unwrap();
    until("own box", 10, || a.status().mailbox == Some(true)).await;
    task.abort();
    until("the box is off", 10, || a.status().mailbox == Some(false)).await;
    a.set_addresses(None, true).unwrap();
    until("no box", 10, || a.status().mailbox.is_none()).await;
    [run, other].iter().for_each(JoinHandle::abort);
}

/// After the copy was made one of the two changed the addresses and has nothing but a mailbox now. The one who
/// came back knows nothing of it, or has the former mailbox: they have to look for the other side themselves.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_finds_phones_that_live_on_mailboxes() {
    // Who has only a mailbox: Boris, Anna or both.
    for (lost, both) in [(true, false), (false, false), (true, true)] {
        let dir = TempDir::new(&format!("mailbox-backup-{lost}-{both}"));
        let (first, second, third) = (mailbox(&dir.0, 1), mailbox(&dir.0, 2), mailbox(&dir.0, 3));
        // Boris is the one who comes back.
        let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
        let (ta, tb) = (start(&a), start(&b));
        let (at_a, at_b) = befriend(&a, &b).await;
        // A copy made before Anna has told her main address knows only that of the invitation, and it is closed soon.
        a.send_text(at_a, "hello").unwrap();
        b.send_text(at_b, "hello").unwrap();
        until("they know each other", 40, || delivered(&a, at_a) && delivered(&b, at_b)).await;
        if both {
            a.set_addresses(Some(&third.2(3)), false).unwrap();
            until("the third mailbox", 40, || a.status().mailbox == Some(true)).await;
            // If both gave up their direct addresses before either had heard of it, they would lose each other.
            a.send_text(at_a, "a mailbox").unwrap();
            until("the mailbox of Anna is known", 40, || delivered(&a, at_a)).await;
        }
        if lost {
            b.set_addresses(Some(&first.2(1)), false).unwrap();
            until("the first mailbox", 40, || b.status().mailbox == Some(true)).await;
        }
        b.send_text(at_b, "before").unwrap();
        until("all is told", 40, || b.status().waiting == 0 && a.status().waiting == 0).await;
        if both {
            // Only letters are counted there. Where Anna reads now goes to his mailbox when she stops waiting for him.
            tokio::time::sleep(Duration::from_secs(12)).await;
        }
        let copy = dir.0.join("copy");
        b.export_backup(&copy).unwrap();
        let (moved, at) = if lost { (&b, at_b) } else { (&a, at_a) };
        moved.set_addresses(Some(&second.2(2)), false).unwrap();
        until("the second mailbox", 40, || moved.status().mailbox == Some(true)).await;
        moved.send_text(at, "moved").unwrap();
        until("the new address is known", 40, || delivered(moved, at)).await;
        tb.abort();
        let _ = tb.await;
        let seed = Seed::from_words(&b.words("pw").unwrap()).unwrap();
        drop(b);
        let net = local(&dir.0);
        let b = Client::restore(&dir.0.join("new.db"), "pw", &seed, &copy, fast(&net)).unwrap();
        let b = Arc::new(b);
        let tb = start(&b);
        a.send_text(at_a, "are you there?").unwrap();
        b.send_text(at_b, "I am").unwrap();
        until("the answer", 30, || texts(&a, at_a).last().unwrap() == "I am").await;
        until("the question", 30, || texts(&b, at_b).last().is_some_and(|t| t == "are you there?"))
            .await;
        [ta, tb, first.1, second.1, third.1].iter().for_each(JoinHandle::abort);
    }
}

/// Both lived on mailboxes and changed them while they were apart: each writes to where the other read before.
#[tokio::test(flavor = "multi_thread")]
async fn two_who_change_their_mailboxes_find_each_other() {
    let dir = TempDir::new("both-move");
    let all = [1, 2, 3, 4].map(|n| mailbox(&dir.0, n));
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    a.set_addresses(Some(&all[0].2(1)), false).unwrap();
    b.set_addresses(Some(&all[1].2(2)), false).unwrap();
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, at_b) = befriend(&a, &b).await;
    until("all is told", 40, || a.status().waiting + b.status().waiting == 0).await;
    for task in [ta, tb] {
        task.abort();
        let _ = task.await;
    }
    a.set_addresses(Some(&all[2].2(3)), false).unwrap();
    b.set_addresses(Some(&all[3].2(4)), false).unwrap();
    let tasks = [start(&a), start(&b)];
    a.send_text(at_a, "from the third").unwrap();
    b.send_text(at_b, "from the fourth").unwrap();
    until("both letters", 100, || {
        texts(&b, at_b) == ["from the third"] && texts(&a, at_a) == ["from the fourth"]
    })
    .await;
    tasks.iter().chain(all.iter().map(|m| &m.1)).for_each(JoinHandle::abort);
}

/// Nobody will come for the pieces of a letter that was taken back: they must not take up room for two weeks.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_taken_back_leaves_the_mailbox() {
    let dir = TempDir::new("taken-back");
    let (store, task, link) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    b.set_addresses(Some(&link(1)), true).unwrap();
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, _) = befriend(&a, &b).await;
    until("all is told", 40, || a.status().waiting + b.status().waiting == 0).await;
    tb.abort();
    let _ = tb.await;
    a.send_media(at_a, vec![9; 100_000], Kind::Voice { ms: 1 }).unwrap();
    until("the pieces", 40, || store.load().0 > 100_000).await;
    let seq = a.messages(at_a, 1).unwrap()[0].seq;
    a.remove_message(at_a, seq).unwrap();
    until("only the letter is left", 20, || store.load().0 < 20_000).await;
    // The same with the whole contact, when the pieces lie in our own mailbox.
    let (ours, second, link) = mailbox(&dir.0, 2);
    a.set_addresses(Some(&link(1)), true).unwrap();
    let c = create(&dir.0, "c");
    let tc = start(&c);
    let (at_a, _) = befriend(&a, &c).await;
    until("all is told", 40, || c.status().waiting == 0).await;
    tc.abort();
    let _ = tc.await;
    a.send_media(at_a, vec![9; 100_000], Kind::Voice { ms: 1 }).unwrap();
    until("the pieces in ours", 60, || ours.load().0 > 100_000).await;
    a.remove_contact(at_a).unwrap();
    until("ours is free", 20, || ours.load().0 < 20_000).await;
    second.abort();
    [ta, task].iter().for_each(JoinHandle::abort);
}

/// A writer has a quarter of the mailbox: two files of the largest size do not fit there together.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_without_room_does_not_hold_up_a_smaller_one() {
    let dir = TempDir::new("no-room-for-two");
    let (store, task, _) = mailbox(&dir.0, 1);
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    b.set_addresses(Some(&pass(1, 16, 1)), true).unwrap();
    let (ta, tb) = (start(&a), start(&b));
    let (at_a, _) = befriend(&a, &b).await;
    until("all is told", 40, || a.status().waiting + b.status().waiting == 0).await;
    tb.abort();
    let _ = tb.await;
    let send = |size| a.send_media(at_a, vec![9; size], Kind::Voice { ms: 1 }).unwrap();
    let begun = store.load().0;
    send(2 << 20);
    until("the first big one", 60, || store.load().0 > begun + (2 << 20)).await;
    send(2 << 20);
    send(16_000);
    let last = || a.messages(at_a, 1).unwrap().remove(0);
    until("the small one", 60, || last().status == MessageStatus::Sent).await;
    let before = |n: usize| a.messages(at_a, n + 1).unwrap().remove(0).status;
    assert_eq!((before(2), before(1)), (MessageStatus::Sent, MessageStatus::Waiting));
    [ta, task].iter().for_each(JoinHandle::abort);
}

/// Their mailbox is gone for good, and both have nothing else: the letter waits in ours, where they look meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_mailbox_of_the_other_side_is_replaced_by_ours() {
    replaced("dead-mailbox", false).await;
}

/// It answers, but our pass does not open it any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_mailbox_that_refuses_is_replaced_by_ours() {
    replaced("refusing-mailbox", true).await;
}

async fn replaced(name: &str, refuses: bool) {
    let dir = TempDir::new(name);
    let (first, second) = (mailbox(&dir.0, 1), mailbox(&dir.0, 2));
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    a.set_addresses(Some(&first.2(1)), false).unwrap();
    b.set_addresses(Some(&second.2(2)), false).unwrap();
    let tasks = [start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    until("all is told", 40, || a.status().waiting + b.status().waiting == 0).await;
    second.1.abort();
    let _ = second.1.await;
    let other = refuses.then(|| {
        let (net, address) = (Net::Local(local(&dir.0)), Zeroizing::new([102; 32]));
        let other = Mailbox::new(Zeroizing::new([77; 32]), 64 << 20);
        tokio::spawn(async move {
            tokio::join!(net.run(), other.serve(&net, &address));
        })
    });
    until("it is gone", 40, || b.status().mailbox == Some(false)).await;
    let voice = vec![5; 60_000];
    a.send_text(at_a, "where are you?").unwrap();
    a.send_media(at_a, voice.clone(), Kind::Voice { ms: 1 }).unwrap();
    until("the letter and the voice", 90, || {
        texts(&b, at_b) == ["where are you?"] && file(&b, at_b).as_ref() == Some(&voice)
    })
    .await;
    tasks.iter().chain([&first.1]).chain(&other).for_each(JoinHandle::abort);
}
