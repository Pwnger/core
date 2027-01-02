//! Identity, contacts and settings: everything that does not need the network.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::sync::Arc;

mod common;

use common::*;
use msgr_core::client::{Client, ClientError, Event, Options};
use msgr_core::db::DbError;
use msgr_core::identity::{Seed, fingerprint};
use msgr_core::invite::Invite;
use msgr_core::model::{Kind, MessageStatus, Place};
use msgr_net::crypto::{IDPK, TAG};
use msgr_net::net::{Net, State};
use msgr_net::store::{ENVELOPE, SEALED, SMALL};
use msgr_net::tor::Rules;
use tokio::task::JoinHandle;

#[test]
fn passwords_and_recovery() {
    let dir = TempDir::new("password");
    let path = dir.0.join("a.db");
    let seed = Seed::generate().unwrap();
    let a = Client::create(&path, "старый", &seed, Options::default()).unwrap();
    let words = a.words("старый").unwrap();
    assert_eq!(*words, *seed.words().unwrap());
    assert_eq!(a.words("чужой").err(), Some(ClientError::Db(DbError::WrongPassword)));
    a.check_password("старый").unwrap();
    assert!(a.change_password("чужой", "новый").is_err());
    a.change_password("старый", "новый").unwrap();
    assert!(a.check_password("старый").is_err());
    let open = |p: &str| Client::open(&path, p, Options::default());
    assert_eq!(open("новый").err(), Some(ClientError::Db(DbError::Busy)));
    let who = a.fingerprint();
    drop(a);
    assert_eq!(open("старый").err(), Some(ClientError::Db(DbError::WrongPassword)));
    assert_eq!(open("новый").unwrap().fingerprint(), who);
    let again = Client::create(&path, "x", &seed, Options::default()).err();
    assert_eq!(again, Some(ClientError::Db(DbError::Exists)));
    let none = Client::open(&dir.0.join("нет"), "x", Options::default()).err();
    assert_eq!(none, Some(ClientError::Db(DbError::Missing)));

    // The words on another device give the same identity.
    let seed = Seed::from_words(&words).unwrap();
    let b = Client::create(&dir.0.join("b.db"), "y", &seed, Options::default()).unwrap();
    assert_eq!(b.fingerprint(), who);
}

/// A password given under duress opens another identity, and of the former one only the 24 words remain.
#[test]
fn duress_password() {
    let dir = TempDir::new("duress");
    let path = dir.0.join("a.db");
    let seed = Seed::generate().unwrap();
    let open = |p: &str| Client::open(&path, p, Options::default());
    let a = Client::create(&path, "настоящий", &seed, Options::default()).unwrap();
    a.invite("Вера").unwrap();
    let same = Some(ClientError::Db(DbError::SamePassword));
    assert_eq!(a.set_duress("настоящий", Some("настоящий")).err(), same);
    assert!(!a.has_duress().unwrap());
    a.set_duress("настоящий", Some("другой")).unwrap();
    // The direct route was forbidden only afterwards: the new identity must not use it either.
    let rules = Rules {
        bridges: vec!["192.0.2.66:9001 8C00000DFE0046ABCDFAD191144399CB520C29E8".into()],
        only_bridges: true,
        ..Rules::default()
    };
    a.set_rules(rules).unwrap();
    assert!(a.has_duress().unwrap() && !a.replaced());
    drop(a);

    let b = open("другой").unwrap();
    assert!(b.replaced() && b.contacts().unwrap().is_empty() && !b.has_duress().unwrap());
    assert_eq!(b.rules().unwrap(), Rules { only_bridges: true, ..Rules::default() });
    let words = b.words("другой").unwrap();
    assert_ne!(*words, *seed.words().unwrap());
    drop(b);
    assert_eq!(open("настоящий").err(), Some(ClientError::Db(DbError::WrongPassword)));

    // The same password instead of the real one where the words are asked to be shown.
    let c = open("другой").unwrap();
    assert!(!c.replaced());
    c.set_duress("другой", Some("третий")).unwrap();
    assert!(!c.is_erased());
    let erased = ClientError::Db(DbError::Erased);
    assert_eq!(c.words("третий").err(), Some(erased));
    assert_eq!(erased.text(), ClientError::Db(DbError::WrongPassword).text());
    assert!(c.is_erased() && c.contacts().is_err());
    assert_eq!(c.check_screen("третий").err(), Some(erased), "a locked window has to hear of it");
    drop(c);
    assert_ne!(*open("третий").unwrap().words("третий").unwrap(), *words);
}

#[test]
fn invites_that_must_not_work() {
    let dir = TempDir::new("invites");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    assert!(a.invite("\u{202e}").is_err(), "nothing of this name would be seen");
    let (_, link) = a.invite("Борис").unwrap();
    assert_eq!(a.join(&link, "я").err(), Some(ClientError::OwnInvite));
    assert_eq!(b.join("https://example.org", "x").err(), Some(ClientError::BadInput));
    let place = Place { number: 0, service: Some([1; 32]), mailbox: None };
    let old = Invite::new(fingerprint(&[0; IDPK]), 100, place).unwrap();
    assert_eq!(b.join(&old.encode(), "x").err(), Some(ClientError::Expired));
    let c = create(&dir.0, "c");
    let first = c.join(&link, "Анна").unwrap();
    assert_eq!(c.join(&link, "ещё раз").unwrap(), first, "a second insert of the same link");
    assert_eq!(c.contacts().unwrap().len(), 1);
    c.remove_contact(first).unwrap();
    assert_ne!(c.join(&link, "Анна").unwrap(), first, "a removed one can be added again");
    assert!(b.contacts().unwrap().is_empty());
    // All errors are understandable to a person in both languages and reveal nothing.
    let mut all = vec![
        ClientError::BadInput,
        ClientError::Expired,
        ClientError::NoNetwork,
        ClientError::NoAddress,
        ClientError::NoBridges,
        ClientError::OwnInvite,
        ClientError::TooLarge,
        ClientError::NotFound,
        ClientError::Internal,
    ];
    all.extend(
        [
            DbError::WrongPassword,
            DbError::SamePassword,
            DbError::Missing,
            DbError::Exists,
            DbError::Busy,
            DbError::Damaged,
            DbError::Io,
        ]
        .map(ClientError::Db),
    );
    for e in all {
        assert!(e.text().is_ascii());
        assert_eq!(e.to_string(), e.text());
    }
}

#[test]
fn contact_life() {
    let dir = TempDir::new("contacts");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let mut events = b.events();
    let (at_a, at_b) = pair(&a, &b);
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| e == Event::Contacts));

    a.rename(at_a, " Борис Иванович ").unwrap();
    a.set_verified(at_a, true).unwrap();
    let view = &a.contacts().unwrap()[0];
    assert_eq!((view.name.as_str(), view.verified), ("Борис Иванович", true));
    assert_eq!(a.rename(99, "x").err(), Some(ClientError::NotFound));
    assert_eq!(a.safety_code(99).err(), Some(ClientError::NotFound));

    // Removal erases the history, attachments and queue; on the other side everything stays.
    b.send_text(at_b, "до удаления").unwrap();
    b.send_media(at_b, vec![1; 20_000], Kind::Voice { ms: 100 }).unwrap();
    a.import_bundle(&b.export_bundle().unwrap()).unwrap();
    assert_eq!(texts(&a, at_a), ["до удаления"]);
    a.send_text(at_a, "не уйдёт").unwrap();
    assert_eq!(a.status().waiting, 1);
    a.remove_contact(at_a).unwrap();
    assert!(a.contacts().unwrap().is_empty() && a.messages(at_a, 10).unwrap().is_empty());
    assert_eq!(a.status().waiting, 0);
    assert_eq!(a.send_text(at_a, "x").err(), Some(ClientError::NotFound));
    a.import_bundle(&b.export_bundle().unwrap()).unwrap();
    assert!(a.contacts().unwrap().is_empty(), "letters of a removed contact are a stranger's");
    assert_eq!(b.messages(at_b, 10).unwrap().len(), 2);
    assert_eq!(b.messages(at_b, 10).unwrap()[0].status, MessageStatus::Waiting);
}

/// The other side lost their device and came with the same words: the contact is new, the identity the same.
#[test]
fn restored_peer_is_recognised() {
    let dir = TempDir::new("restored");
    let a = create(&dir.0, "a");
    let seed = Seed::generate().unwrap();
    let make = |n: &str| Client::create(&dir.0.join(n), "x", &seed, fast(&local(&dir.0))).unwrap();
    let (old, new) = (make("old"), make("new"));
    pair(&a, &old);
    pair(&a, &new);
    let all = a.contacts().unwrap();
    assert_eq!((all[0].same_as.as_deref(), all[1].same_as.as_deref()), (None, Some("Борис")));
}

fn records(bundle: &[u8]) -> Vec<Vec<u8>> {
    let (mut rest, mut out) = (&bundle[10..], Vec::new());
    while let Some(kind) = rest.first() {
        let size = if *kind == 1 { ENVELOPE } else { 32 + SEALED + SMALL + TAG };
        out.push(rest.split_off(..=size).unwrap().to_vec());
    }
    out
}

/// Of two long messages a part of the first was lost: the second arrives, the first after a resend.
#[test]
fn long_texts_overlap() {
    let dir = TempDir::new("overlap");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (at_a, at_b) = pair(&a, &b);
    a.import_bundle(&b.export_bundle().unwrap()).unwrap();
    let (first, second) = ("первое ".repeat(200), "второе ".repeat(200));
    let before = records(&a.export_bundle().unwrap());
    a.send_text(at_a, &first).unwrap();
    a.send_text(at_a, &second).unwrap();
    let all = a.export_bundle().unwrap();
    // Every part goes as a pair: the closed request for somebody's internet and the letter itself.
    let mut new = records(&all);
    new.retain(|r| !before.contains(r));
    assert!(new.len() >= 8 && new.iter().map(|r| r[0]).eq([2, 1].repeat(new.len() / 2)));
    // The first part of the first text is lost.
    let left = new.split_off(2);
    let lossy = [&all[..6], &(left.len() as u32).to_be_bytes(), &left.concat()];
    b.import_bundle(&lossy.concat()).unwrap();
    assert!(texts(&b, at_b) == [second.trim()]);
    b.import_bundle(&all).unwrap();
    assert_eq!(texts(&b, at_b).len(), 2);
}

/// Bridges and countries survive a restart. No network directory is needed: `run` is not called here.
#[test]
fn rules_of_the_network_are_kept() {
    let dir = TempDir::new("rules");
    let path = dir.0.join("a.db");
    let a = Client::create(&path, "pw", &Seed::generate().unwrap(), Options::default()).unwrap();
    assert_eq!(a.rules().unwrap(), Rules::default());
    let rules = Rules {
        bridges: vec!["192.0.2.1:443 0123456789012345678901234567890123456789".into()],
        only_bridges: true,
        avoid_entry: vec![*b"RU", *b"BY"],
        cover: true,
    };
    a.set_rules(rules.clone()).unwrap();
    assert_eq!(a.status().net, State::Off);
    drop(a);
    let a = Client::open(&path, "pw", Options::default()).unwrap();
    assert_eq!(a.rules().unwrap(), rules);
    let lab = Client::open(
        &path,
        "pw",
        Options { net: Some(Net::Local(local(&dir.0))), ..Options::default() },
    );
    assert!(lab.is_err(), "the database is busy");
}

/// Every parting moves us to a new address. After so many a copy made before knows none of those we
/// are looked for at.
fn move_away(a: &Client, other: &Client) {
    for _ in 0..5 {
        let (here, there) = pair(a, other);
        a.remove_contact(here).unwrap();
        other.remove_contact(there).unwrap();
    }
}

/// The phone was changed: the new one is raised from a backup, and the contact online does not even notice.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_reconnects_over_the_network() {
    let dir = TempDir::new("backup-net");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let (_, link) = a.invite("Борис").unwrap();
    b.join(&link, "Анна").unwrap();
    let (mut run_a, run_b) = (start(&a), start(&b));
    a.send_text(1, "до копии").unwrap();
    // A reply lost on the way holds a letter for `HELD`, 20 seconds: every wait here is longer.
    until("first letter", 40, || texts(&b, 1) == ["до копии"]).await;
    until("delivered", 40, || delivered(&a, 1)).await;
    let (copy, seed) = (dir.0.join("copy"), Seed::from_words(&a.words("pw").unwrap()).unwrap());
    a.export_backup(&copy).unwrap();
    move_away(&a, &create(&dir.0, "other"));
    a.send_text(1, "после копии").unwrap();
    until("second letter", 40, || texts(&b, 1).len() == 2).await;
    until("the new address is known", 40, || delivered(&a, 1)).await;
    run_a.abort();
    let _ = (&mut run_a).await;
    drop(a);
    b.send_text(1, "ты где?").unwrap();
    let net = local(&dir.0);
    let a = Client::restore(&dir.0.join("new.db"), "pw", &seed, &copy, fast(&net)).unwrap();
    let a = Arc::new(a);
    let run_a = start(&a);
    until("the letter that was waiting", 40, || texts(&a, 1) == ["ты где?"]).await;
    a.send_text(1, "на новом телефоне").unwrap();
    until("reply", 40, || texts(&b, 1).last().unwrap() == "на новом телефоне").await;
    until("delivered to them too", 40, || delivered(&b, 1)).await;
    run_a.abort();
    run_b.abort();
}

/// Both have lost their phones, and the copies are of different age: one of them is looked for where he
/// will never be again. It is he who has to answer the other's handshake.
#[tokio::test(flavor = "multi_thread")]
async fn two_backups_find_each_other() {
    let dir = TempDir::new("backups-net");
    let (mut a, mut b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    if a.fingerprint() < b.fingerprint() {
        (a, b) = (b, a);
    }
    let (at_a, at_b) = {
        let runs = [start(&a), start(&b)];
        let ids = befriend(&a, &b).await;
        for run in runs {
            run.abort();
            let _ = run.await;
        }
        ids
    };
    let seed = |c: &Client| Seed::from_words(&c.words("pw").unwrap()).unwrap();
    let (seeds, copy) = ([seed(&a), seed(&b)], |n: u8| dir.0.join(format!("copy{n}")));
    a.export_backup(&copy(0)).unwrap();
    move_away(&a, &create(&dir.0, "other"));
    let runs = [start(&a), start(&b)];
    a.send_text(at_a, "после переезда").unwrap();
    until("the new address is known", 20, || delivered(&a, at_a) && texts(&b, at_b).len() == 1)
        .await;
    b.export_backup(&copy(1)).unwrap();
    for run in runs {
        run.abort();
        let _ = run.await;
    }
    drop((a, b));
    let net = local(&dir.0);
    let back = |n: u8| {
        let (path, seed) = (dir.0.join(format!("new{n}")), &seeds[usize::from(n)]);
        Arc::new(Client::restore(&path, "pw", seed, &copy(n), fast(&net)).unwrap())
    };
    let (a, b) = (back(0), back(1));
    let runs = [start(&a), start(&b)];
    a.send_text(at_a, "я снова тут").unwrap();
    b.send_text(at_b, "и я").unwrap();
    until("both letters", 40, || {
        texts(&a, at_a) == ["и я"] && texts(&b, at_b).last().unwrap() == "я снова тут"
    })
    .await;
    runs.iter().for_each(JoinHandle::abort);
}
