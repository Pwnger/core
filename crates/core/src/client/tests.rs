use super::*;
use crate::model::{Attached, Outgoing};
use crate::offline::parse_bundle;
use crate::testkit::{Dir, bundle, carry, friends, options, outbox, people, setup, texts};

fn seed(c: &Client) -> Seed {
    Seed::from_words(&c.words("x").unwrap()).unwrap()
}

fn letter(c: &Client, text: &str) -> Message {
    let all = c.messages(1, 99).unwrap();
    all.into_iter().find(|m| matches!(&m.body, Body::Text(t) if t == text)).unwrap()
}

/// Three letters that came the other way round.
fn overtaken(name: &str, before: impl Fn(&Client)) -> (Dir, Arc<Client>, Arc<Client>) {
    let (dir, a, b) = friends(name);
    before(&b);
    for text in ["раз", "два", "три"] {
        b.send_text(1, text).unwrap();
        std::thread::sleep(Duration::from_millis(3));
    }
    let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
    all.retain(|r| r.kind == 1);
    all.reverse();
    a.import_bundle(&bundle(&all)).unwrap();
    assert_eq!(texts(&a), ["раз", "два", "три"]);
    (dir, a, b)
}

/// What stands below the last letter seen is unread, whatever came first.
#[test]
fn a_chat_is_read_as_it_is_shown() {
    let (_dir, a, _b) = overtaken("read-shown", |_| ());
    let unread = |to: &str| {
        crate::testkit::read(&a, 1, letter(&a, to).seq);
        a.contacts().unwrap()[0].unread
    };
    assert_eq!((unread("раз"), unread("два"), unread("три")), (2, 1, 0));

    // The first one came last, when the screen had been drawn already.
    let (_dir, a, _b) = overtaken("read-drawn", |_| ());
    let on_screen = ["два", "три"].map(|t| letter(&a, t).seq);
    let first = letter(&a, "раз").seq;
    let read = |newest| {
        a.mark_read(1, letter(&a, "три").seq, newest, &on_screen.into()).unwrap();
        a.contacts().unwrap()[0].unread
    };
    assert_eq!((read(first - 1), read(first)), (1, 0), "until it has been on the screen too");
    assert_eq!(a.newest(1).unwrap().unwrap().seq, first);
    assert!(a.is_here(1, first).unwrap());
    // It has arrived: there is nothing to cancel.
    a.cancel_sending(1, first).unwrap();
    assert!(a.is_here(1, first).unwrap());
    a.remove_message(1, first).unwrap();
    assert!(!a.is_here(1, first).unwrap());
    a.send_text(1, "зря").unwrap();
    a.cancel_sending(1, letter(&a, "зря").seq).unwrap();
    assert!(crate::testkit::outbox(&a).iter().all(|(_, i)| i.message.is_none()));

    // The last one seen is gone: nobody knows what stood below it.
    let (_dir, a, _b) = overtaken("read-gone", |_| ());
    let seen = letter(&a, "раз").seq;
    a.remove_message(1, seen).unwrap();
    let read = |shown: &HashSet<u64>| {
        a.mark_read(1, seen, u64::MAX, shown).unwrap();
        a.contacts().unwrap()[0].unread
    };
    // Except for those that were on the screen beside it.
    assert_eq!((read(&HashSet::new()), read(&[letter(&a, "два").seq].into())), (2, 1));

    // One whose time is over is not on the screen, and does not stand between those that are.
    let (_dir, a, _b) = overtaken("read-over", |b| b.set_timer(1, 3600).unwrap());
    let [first, second, third] = ["раз", "два", "три"].map(|t| letter(&a, t).seq);
    crate::testkit::read(&a, 1, first);
    a.db.write::<_, DbError>(|t| {
        let key = m::fading(1, first);
        let f: Fading = t.get(&key)?.unwrap();
        t.put(&key, &Fading { since: Some(1), ..f })
    })
    .unwrap();
    let left = |c: &Client, seen| {
        let left = c.db.write(|t| below(t, 1, (seen, &HashSet::new()), u64::MAX)).unwrap();
        left.iter().filter(|m| m.body.is_letter()).map(|m| m.seq).collect::<Vec<_>>()
    };
    assert_eq!((left(&a, second), left(&a, first)), (vec![third], vec![second, third]));

    // One of those on the screen has just gone: the others keep their places there.
    let (_dir, a, _b) = overtaken("read-torn", |_| ());
    let [first, second, third] = ["раз", "два", "три"].map(|t| letter(&a, t).seq);
    a.remove_message(1, second).unwrap();
    a.mark_read(1, first, u64::MAX, &[first, second, third].into()).unwrap();
    assert_eq!(a.contacts().unwrap()[0].unread, 0);

    // Many of them, in the opposite order: all but one stand below the one that came last.
    let (_dir, a, b) = friends("read-many");
    let many = 0..=2 * OVERTAKEN;
    for n in many.clone() {
        b.send_text(1, n.to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
    all.retain(|r| r.kind == 1);
    all.reverse();
    a.import_bundle(&bundle(&all)).unwrap();
    crate::testkit::read(&a, 1, letter(&a, "0").seq);
    assert_eq!(a.contacts().unwrap()[0].unread as usize, 2 * OVERTAKEN);

    let (_dir, a, _b) = overtaken("fade-shown", |b| b.set_timer(1, 3600).unwrap());
    let ages =
        |c: &Client| ["раз", "два", "три"].map(|t| letter(c, t).fading.unwrap().since.is_some());
    crate::testkit::read(&a, 1, letter(&a, "два").seq);
    assert_eq!(ages(&a), [true, true, false]);

    // Older ones that the screen has not loaded are read too, but nobody has seen them.
    let (_dir, a, _b) = overtaken("fade-above", |b| b.set_timer(1, 3600).unwrap());
    let last = a.newest(1).unwrap().unwrap().seq;
    a.mark_read(1, letter(&a, "три").seq, last, &[last].into()).unwrap();
    assert_eq!(a.contacts().unwrap()[0].unread, 0);
    assert_eq!(ages(&a).iter().filter(|since| **since).count(), 1);
}

/// The same secret in a link of somebody else: the link was replaced on the way.
#[test]
fn a_link_with_a_known_secret_and_another_person_is_refused() {
    let (_dir, all) = people("swapped", 3);
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    let (_, link) = a.invite("Борис").unwrap();
    let real = Invite::parse(&link, today()).unwrap();
    let forged = Invite { inviter: c.fingerprint(), ..Invite::parse(&link, today()).unwrap() };
    b.join(&forged.encode(), "Анна").unwrap();
    assert_eq!(b.join(&link, "Анна").err(), Some(ClientError::Swapped));
    assert_eq!(b.contacts().unwrap().len(), 1);
    assert_eq!(real.inviter, a.fingerprint());
    b.join(&forged.encode(), "Анна").unwrap();
}

/// The old database stays whole beside the new one, and where it was if the new one is not made.
#[test]
fn a_new_database_takes_the_place_of_the_old_one() {
    let (dir, a, b) = setup("replace");
    let (path, copy) = (dir.0.join("0"), dir.0.join("copy"));
    b.export_backup(&copy).unwrap();
    let blob = a.new_file().unwrap();
    a.write_file(blob, 0, b"voice").unwrap();
    let id = a.create_channel("Вести").unwrap();
    a.attach(id, Some(Attached { kind: Kind::File, blob, name: "x".into(), once: false })).unwrap();
    let (old, new) = (seed(&a), seed(&b));
    let busy = Client::replace(&path, "y", &new, None, options(&dir));
    assert_eq!(busy.err(), Some(ClientError::Db(DbError::Busy)), "it is still open");
    drop(a);
    // Copies of the keys without a database, from an attempt that was interrupted.
    let stray = dir.0.join("0.old7.keys1");
    std::fs::write(&stray, "ключи").unwrap();
    let whole = |path: &Path| {
        let c = Client::open(path, "x", options(&dir)).unwrap();
        let file = c.draft(id).unwrap().file.unwrap();
        assert_eq!(c.read_file(file.blob, 0, 9).unwrap(), b"voice", "with the keys beside it");
        assert!(c.fingerprint() == Identity::from_seed(&old).unwrap().fingerprint());
        assert!(!stray.exists());
    };
    // The words of another person.
    let made = Client::replace(&path, "y", &old, Some(&copy), options(&dir));
    assert_eq!(made.err(), Some(ClientError::BadBackup));
    whole(&path);
    let c = Client::replace(&path, "y", &new, Some(&copy), options(&dir)).unwrap();
    assert_eq!(c.fingerprint(), b.fingerprint());
    drop(c);
    whole(&dir.0.join("0.old1"));
    let c = Client::replace(&path, "z", &new, None, options(&dir)).unwrap();
    assert!(c.contacts().unwrap().is_empty() && dir.0.join("0.old2").exists());
    // And where there was nothing.
    Client::replace(&dir.0.join("empty"), "z", &new, None, options(&dir)).unwrap();
}

/// Files are saved through a draft beside them, and never over the open database.
#[test]
fn nothing_is_saved_over_the_database() {
    let (dir, a, _b) = friends("save");
    let whole: Vec<u8> = (0..700_000_u32).map(|i| (i % 251) as u8).collect();
    let file = |once| {
        let blob = a.new_file().unwrap();
        a.write_file(blob, 0, &whole).unwrap();
        let kind = if once { Kind::Voice { ms: 9 } } else { Kind::File };
        Attached { kind, blob, name: "x".into(), once }
    };
    let (sent, once) = (file(false), file(true));
    a.send_file(1, None, sent.clone()).unwrap();
    let to = dir.0.join("saved");
    std::fs::write(&to, "прежний").unwrap();
    a.save_file(sent.blob, &to).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), whole);
    a.send_file(1, None, once.clone()).unwrap();
    assert_eq!(a.save_file(once.blob, &to).err(), Some(ClientError::NotFound));
    assert_eq!(std::fs::read(&to).unwrap(), whole, "what was there stays");

    let db = dir.0.join("0");
    let keys = crate::keyring::beside(&db);
    let before = std::fs::metadata(&db).unwrap().len();
    for path in [&db, &dir.0.join("net/../0"), &keys[0], &keys[1]] {
        let refused = Some(ClientError::BadInput);
        assert_eq!(a.save_file(sent.blob, path).err(), refused);
        assert_eq!((a.export_file(path).err(), a.export_backup(path).err()), (refused, refused));
    }
    assert_eq!(std::fs::metadata(&db).unwrap().len(), before);
    let left =
        std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    assert!(!left.into_iter().any(|name| name.ends_with(".part")));
}

/// All the settings of the network at once or none of them.
#[test]
fn a_wrong_mailbox_does_not_change_the_countries() {
    let (_dir, a, _b) = setup("network");
    let rules = Rules { avoid_entry: vec![*b"de"], ..Rules::default() };
    assert_eq!(
        a.set_network(rules.clone(), Some("msgrbox:1:?"), true).err(),
        Some(ClientError::BadInput)
    );
    assert_eq!(a.set_network(rules.clone(), None, false).err(), Some(ClientError::NoAddress));
    assert_eq!(a.rules().unwrap(), Rules::default());
    let closed = Rules { only_bridges: true, ..Rules::default() };
    // With a helper on this computer the built-in bridges would do.
    let none = msgr_net::tor::no_way(&closed);
    assert_eq!(a.set_network(closed, None, true).err(), none.then_some(ClientError::NoBridges));
    a.set_network(Rules::default(), None, true).unwrap();
    a.set_network(rules.clone(), None, true).unwrap();
    assert_eq!(a.rules().unwrap(), rules);

    // It ran out while it was the only way to us: the direct address can still be turned on, a new one like it
    // cannot be taken.
    let link = |until| {
        let key = Zeroizing::new([1; 32]);
        let pass = pass::issue(&key, pass::Terms { until, megabytes: 1, serial: 1 }).unwrap();
        encode_link(MAILBOX, Zeroizing::new([&[2; 32][..], &pass[..]].concat()))
    };
    let mailbox = read_mailbox(&link(1)).unwrap();
    a.db.write(|t| {
        let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
        (s.mailbox, s.direct) = (Some(mailbox), false);
        t.put(m::SETTINGS, &s)
    })
    .unwrap();
    assert_eq!(a.set_addresses(Some(&link(2)), true).err(), Some(ClientError::Expired));
    a.set_addresses(Some(&link(1)), true).unwrap();
    assert!(a.settings().unwrap().direct);
    // Nor may the mailbox that is over become the only way.
    assert_eq!(a.set_addresses(Some(&link(1)), false).err(), Some(ClientError::Expired));
}

#[test]
fn emphasis_reaches_the_other_side_and_disturbs_nothing() {
    use crate::styled::{BOLD, Run, Styled};
    let (dir, a, b) = friends("emphasis");
    // Longer than one piece, and the bold part lies across the place where it is cut.
    let plain = format!("{}Митя{}", "я".repeat(480), "ю".repeat(480));
    let bold = Run { start: 480 * 2 + 4, end: 1100, style: BOLD };
    let text = Styled::new(&plain, &[bold]);
    a.set_draft(1, text.clone()).unwrap();
    // The same words without emphasis are another draft.
    a.set_draft(1, &plain).unwrap();
    assert!(a.draft(1).unwrap().text.runs().is_empty());
    a.set_draft(1, text.clone()).unwrap();
    a.send_text(1, text.clone()).unwrap();
    assert!(a.draft(1).unwrap().text.is_empty());
    carry(&a, &b);
    let Body::Text(got) = b.messages(1, 1).unwrap().remove(0).body else { panic!() };
    assert_eq!((&got, got.plain(), got.runs()), (&text, plain, vec![bold]));
    // The word is found though its middle is bold, and nothing but letters is shown.
    let found = b.search("митя", None).unwrap();
    assert!(found.len() == 1 && !found[0].excerpt.contains(char::is_control));
    drop(dir);
}

/// Killed right after sending, the program must not offer the same words again.
#[test]
fn what_is_sent_leaves_the_draft_with_it() {
    let (_dir, a, _b) = friends("sent-draft");
    a.set_draft(1, "привет ").unwrap();
    a.send_text(1, "привет").unwrap();
    assert_eq!(a.draft(1).unwrap(), Draft::default());
    a.set_draft(1, "другое").unwrap();
    a.send_text(1, "привет").unwrap();
    assert_eq!(a.draft(1).unwrap().text, "другое");
    // A circle cut shorter is another file, and the recording it is made of goes with it.
    let file = |data: &[u8]| {
        let blob = a.new_file().unwrap();
        a.write_file(blob, 0, data).unwrap();
        Attached { kind: Kind::Voice { ms: 9 }, blob, name: String::new(), once: false }
    };
    let (whole, cut) = (file(b"long voice"), file(b"voice"));
    a.attach(1, Some(whole.clone())).unwrap();
    a.send_made(1, None, cut, Some(whole.blob)).unwrap();
    assert_eq!(a.draft(1).unwrap(), Draft { text: "другое".into(), ..Draft::default() });
    assert!(a.file_size(whole.blob).is_err());
}

/// Whoever takes no visitors cannot give a big file to anybody.
#[test]
fn a_big_file_needs_a_service_of_our_own() {
    let (_dir, a, _b) = friends("home");
    let file = |size: usize| {
        let blob = a.new_file().unwrap();
        a.write_file(blob, 0, &vec![7; size]).unwrap();
        Attached { kind: Kind::File, blob, name: "x".into(), once: false }
    };
    let only_mailbox = || {
        let pass = pass::Terms { until: u32::MAX, megabytes: 1, serial: 1 };
        let pass = pass::issue(&Zeroizing::new([1; 32]), pass).unwrap();
        let link = encode_link(MAILBOX, Zeroizing::new([&[2; 32][..], &pass[..]].concat()));
        a.set_addresses(Some(&link), false)
    };
    // While somebody is taking one it cannot be given up either.
    a.send_file(1, None, file(files::SMALL + 1)).unwrap();
    assert_eq!(only_mailbox().err(), Some(ClientError::NeedsDirect));
    a.remove_message(1, a.messages(1, 1).unwrap()[0].seq).unwrap();
    only_mailbox().unwrap();
    assert_eq!(a.send_file(1, None, file(files::SMALL + 1)).err(), Some(ClientError::NeedsDirect));
    let small = files::SMALL as u64;
    let sizes = [0, small, small + 1, u64::MAX].map(|size| a.fits(1, size).err());
    let why = [ClientError::Empty, ClientError::NeedsDirect, ClientError::TooLarge].map(Some);
    assert_eq!((&sizes[1], [&sizes[0], &sizes[2], &sizes[3]]), (&None, why.each_ref()));
    a.send_file(1, None, file(files::SMALL)).unwrap();
}

/// The sender takes a file back while we delete its letter, and either may come first.
#[test]
fn a_file_nobody_wants_is_never_confirmed() {
    let (_dir, a, b) = friends("unwanted");
    let send = |data: &[u8]| {
        let blob = a.new_file().unwrap();
        a.write_file(blob, 0, data).unwrap();
        let file = Attached { kind: Kind::File, blob, name: "x".into(), once: false };
        a.send_file(1, None, file).unwrap();
        let raw = parse_bundle(&a.export_bundle().unwrap()).unwrap();
        raw.into_iter().filter(|r| r.kind == 1).collect::<Vec<_>>()
    };
    let first = send(b"one");
    b.import_bundle(&bundle(&first)).unwrap();
    b.remove_message(1, b.messages(1, 1).unwrap()[0].seq).unwrap();
    // The letter about it comes once more in a new envelope.
    let (key, item) = outbox(&a).pop().unwrap();
    a.db.write::<_, DbError>(|t| t.put(&key, &Outgoing { envelope: None, ..item })).unwrap();
    let again = parse_bundle(&a.export_bundle().unwrap()).unwrap();
    b.import_bundle(&bundle(&again.into_iter().filter(|r| r.kind == 1).collect::<Vec<_>>()))
        .unwrap();
    assert!(crate::testkit::contact(&b).acks.is_empty() && b.messages(1, 9).unwrap().is_empty());
    carry(&b, &a);
    assert_eq!(a.messages(1, 1).unwrap()[0].status, MessageStatus::Failed);

    // Taken back at once, and the news of that is quicker than the letter itself.
    let late = send(b"two");
    a.remove_message(1, a.messages(1, 1).unwrap()[0].seq).unwrap();
    let news = parse_bundle(&a.export_bundle().unwrap()).unwrap();
    let old: HashSet<Hash> = late.iter().map(crate::offline::Record::hash).collect();
    let news: Vec<_> =
        news.into_iter().filter(|r| r.kind == 1 && !old.contains(&r.hash())).collect();
    b.import_bundle(&bundle(&news)).unwrap();
    b.import_bundle(&bundle(&late)).unwrap();
    assert!(b.messages(1, 9).unwrap().is_empty() && b.db.keys(&m::downloads()).unwrap().is_empty());
}

#[test]
fn a_name_is_not_empty_once_cleaned() {
    assert!(clean_name("\u{200b} \u{200b}").is_err());
    assert!(clean_name("\u{3164}\u{2800}\u{e0061}").is_err());
    assert_eq!(clean_name(" \u{200b} Анна ").unwrap(), "Анна");
    // Whatever a list of a group says, it is a name or nothing.
    let late = format!("\u{fe0f}{}А", " ".repeat(63));
    assert_eq!(["Анна ✔", "🔒\u{fe0f}", &late].map(member_name), ["Анна", "", ""]);
}

/// The letters nobody has read are known one by one: a late one stands above those already read.
#[test]
fn a_late_letter_is_unread_until_it_is_seen_or_deleted() {
    let (_dir, a, b) = friends("late-unread");
    let (mut bundles, mut before) = (Vec::new(), HashSet::new());
    for text in ["раз", "два", "три"] {
        b.send_text(1, text).unwrap();
        std::thread::sleep(Duration::from_millis(3));
        let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1 && before.insert(r.data.clone()));
        bundles.push(bundle(&all));
    }
    let unread = || a.contacts().unwrap()[0].unread;
    a.import_bundle(&bundles[1]).unwrap();
    a.import_bundle(&bundles[2]).unwrap();
    crate::testkit::read(&a, 1, letter(&a, "два").seq);
    assert_eq!(unread(), 1);
    a.import_bundle(&bundles[0]).unwrap();
    assert_eq!(unread(), 2);
    a.remove_message(1, letter(&a, "три").seq).unwrap();
    assert_eq!(unread(), 1, "it is gone together with its number");
    a.remove_message(1, letter(&a, "два").seq).unwrap();
    assert_eq!(unread(), 1, "that one was read");
    a.remove_message(1, letter(&a, "раз").seq).unwrap();
    assert_eq!(unread(), 0);
}

/// Nothing of a deleted chat is sent any more, the news of its timer included.
#[test]
fn a_deleted_chat_says_nothing_more() {
    let (_dir, a, _b) = friends("deleted-timer");
    a.set_timer(1, 3600).unwrap();
    let timers = || {
        let timer = Some(crate::content::TIMER);
        outbox(&a).iter().filter(|(_, o)| crate::outbox::kind(o) == timer).count()
    };
    assert_eq!(timers(), 1);
    crate::testkit::change(&a, |c| c.hidden = true);
    assert_eq!(a.send_text(1, "поздно"), Err(ClientError::NotFound));
    crate::testkit::change(&a, |c| c.hidden = false);
    a.remove_contact(1).unwrap();
    assert_eq!(timers(), 0);
}

/// Whoever has joined by a link finds the contact by it again, however old it is.
#[test]
fn an_old_link_opens_the_contact_it_has_made() {
    let (_dir, a, b) = setup("old-link");
    let (_, link) = a.invite("Борис").unwrap();
    let mut old = Invite::parse(&link, today()).unwrap();
    old.day -= 30;
    let old = old.encode().to_string();
    assert_eq!(b.join(&old, "Анна").err(), Some(ClientError::Expired));
    let id = b.join(&link, "Анна").unwrap();
    assert_eq!(b.join(&old, "Анна").unwrap(), id);
    // Of a hidden one the link says nothing, and the acquaintance goes on there.
    b.hide(id, "тихий омут").unwrap();
    let new = b.join(&link, "Анна").unwrap();
    assert!(new != id && b.contacts().unwrap().iter().map(|c| c.id).eq([new]));
    for _ in 0..4 {
        carry(&a, &b);
        carry(&b, &a);
    }
    assert!(b.reveal("тихий омут").unwrap());
    let done = |id| b.contacts().unwrap().iter().any(|c| c.id == id && c.confirmed);
    assert!(done(id) && !done(new));
}

/// Somebody deleted stays for a group we are both in, and a link must not lead to a chat nobody can see.
#[test]
fn a_link_brings_back_somebody_kept_for_a_group() {
    let (_dir, a, b) = setup("kept-link");
    let (_, link) = a.invite("Борис").unwrap();
    let id = b.join(&link, "Анна").unwrap();
    let talk = || {
        for _ in 0..4 {
            carry(&a, &b);
            carry(&b, &a);
        }
    };
    talk();
    let group = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(group, 1).unwrap();
    talk();
    b.join_group(b.groups().unwrap()[0].id, "Боря").unwrap();
    talk();
    b.remove_contact(id).unwrap();
    assert!(b.contacts().unwrap().is_empty());
    assert_eq!(b.join(&link, "Аня").unwrap(), id);
    let back = b.contacts().unwrap().remove(0);
    assert!(back.confirmed && back.name == "Аня" && back.via.is_none());
    b.send_text(id, "это снова я").unwrap();
    talk();
    assert_eq!(texts(&a), ["это снова я"]);
}

/// What is out of date cannot be thrown away when there is no room: that is no reason to keep the person out.
#[test]
fn a_full_disk_lets_in() {
    let (dir, a, _b) = crate::testkit::friends("full-login");
    let a_name = a.db.name(b"long ago").unwrap();
    let old = || m::seen(&[1], &a_name);
    a.db.write::<_, DbError>(|t| t.put(&old(), &1u64)).unwrap();
    drop(a);
    let db = Db::open(&dir.0.join("0"), "x", stand_in).unwrap();
    db.full.store(true, std::sync::atomic::Ordering::Relaxed);
    let a = Client::load(db, crate::testkit::options(&dir)).unwrap();
    assert!(a.db.has(&old()).unwrap());
    a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
    a.tidy().unwrap();
    assert!(!a.db.has(&old()).unwrap());
}
