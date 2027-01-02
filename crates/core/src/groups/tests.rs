use std::sync::Arc;

use super::*;
use crate::attachments;
use crate::content::{Content, Media, MediaKind};
use crate::db::DbError;
use crate::identity::Seed;
use msgr_net::crypto::Bytes;

use crate::model::{Attached, Download, Kind, MessageStatus, Place, Settings, Spot, Upload};
use crate::offline::parse_bundle;
use crate::testkit::{Dir, bundle, carry, contact, friends, options, outbox as queue, people};

const NAMES: [&str; 5] = ["Анна", "Борис", "Вера", "Глеб", "Дина"];

/// Everyone met everyone while there was something to pass on.
fn round(all: &[Arc<Client>]) {
    for _ in 0..4 {
        for a in all {
            for b in all {
                if !Arc::ptr_eq(a, b) {
                    carry(a, b);
                }
            }
        }
    }
}

/// Passes only what is meant for them: they do not carry others' letters with them.
fn direct(from: &Client, to: &Client) {
    let mut all = parse_bundle(&from.export_bundle().unwrap()).unwrap();
    all.retain(|r| r.kind != 1 || inbox::owner(to, &r.data).unwrap().is_some());
    all.retain(|r| r.kind != 2);
    to.import_bundle(&bundle(&all)).unwrap();
}

/// Anna knows everyone, the others do not know each other. Contact number `n` of hers is person `n`.
fn company(name: &str, count: usize) -> (Dir, Vec<Arc<Client>>) {
    let (dir, all) = people(name, count);
    for (n, other) in all.iter().enumerate().skip(1) {
        let (_, link) = all[0].invite(NAMES[n]).unwrap();
        other.join(&link, "Анна").unwrap();
        for _ in 0..4 {
            carry(&all[0], other);
            carry(other, &all[0]);
        }
    }
    (dir, all)
}

/// The same, plus a group everyone agreed to join. The acquaintance is still ahead.
fn group(name: &str, count: usize) -> (Dir, Vec<Arc<Client>>, u32) {
    let (dir, all) = company(name, count);
    let id = all[0].create_group("Поход", "Аня").unwrap();
    for n in 1..count {
        all[0].invite_to_group(id, n as u32).unwrap();
        carry(&all[0], &all[n]);
        let g = view(&all[n]);
        assert_eq!((g.standing, g.leader.as_str(), g.unread), (Standing::Invited, "Анна", 1));
        assert!(g.members.is_empty(), "the members are not shown before consent");
        all[n].mark_read(g.id, 0, 0, &HashSet::new()).unwrap();
        assert_eq!(view(&all[n]).unread, 0, "an invitation has no letter to be seen");
        all[n].join_group(g.id, NAMES[n]).unwrap();
    }
    (dir, all, id)
}

fn view(c: &Client) -> GroupView {
    c.groups().unwrap().remove(0)
}

/// The latest messages of the group: `name: text`, our own carry the word for "I" as the name, membership changes are `+` and `-`.
fn said(c: &Client) -> Vec<String> {
    let line = |m: Message| {
        let who = m.from.map_or_else(|| "я".to_owned(), |(_, name)| name);
        match m.body {
            Body::Text(text) => format!("{who}: {}", text.plain()),
            Body::Media { ready, .. } => format!("{who}: файл {ready}"),
            Body::Spot(spot) => format!("{who}: место ±{}", spot.accuracy),
            Body::List(list) => format!("{who}: {}", list.lines()),
            Body::Sticker(sticker) => format!("{who}: {}", sticker.emoji),
            Body::Joined => format!("+{who}"),
            Body::Left => format!("-{who}"),
            Body::Timer(seconds) => format!("{who}: срок {seconds}"),
            Body::Called(name) => format!("{who}: теперь {name}"),
            Body::Pinned { on, .. } => format!("{who}: закрепил {on}"),
        }
    };
    c.messages(view(c).id, 100).unwrap().into_iter().map(line).collect()
}

fn last(c: &Client) -> Message {
    c.messages(view(c).id, 1).unwrap().remove(0)
}

fn load(c: &Client) -> Group {
    c.db.get(&m::group(view(c).id)).unwrap().unwrap()
}

fn listed(c: &Client) -> Roster {
    c.db.write(|t| roster(t, &load(c))).unwrap()
}

fn change(c: &Client, f: impl FnOnce(&mut Group)) {
    let mut g = load(c);
    f(&mut g);
    c.db.write::<_, DbError>(|t| g.save(t)).unwrap();
}

/// The contact of `c` with person `of`, including a hidden one.
fn link(c: &Client, of: &Client) -> Option<Contact> {
    let contacts = c.db.write(|t| everyone(t)).unwrap();
    partner(&contacts, &of.fingerprint()).cloned()
}

#[test]
fn strangers_meet_through_the_leader_and_everyone_hears_everyone() {
    let (_dir, all, id) = group("group", 4);
    for c in &all[1..] {
        direct(c, &all[0]);
    }
    direct(&all[0], &all[1]);
    // Writes before getting acquainted with the others: the letters will wait for them.
    all[1].send_text(view(&all[1]).id, "я уже здесь").unwrap();
    round(&all);
    round(&all);
    for (n, c) in all.iter().enumerate() {
        let g = view(c);
        assert_eq!((g.standing, g.members.len(), g.leads), (Standing::Member, 4, n == 0));
        assert!(
            g.members.iter().all(|e| e.me || e.contact.is_some()),
            "{n}: not everyone knows each other"
        );
        assert!(!g.split && !g.stale && g.invited.is_empty());
        assert_eq!(
            c.contacts().unwrap().len(),
            if n == 0 { 3 } else { 1 },
            "no strangers in the list"
        );
        c.send_text(g.id, format!("это {n}")).unwrap();
    }
    round(&all);
    for (n, c) in all.iter().enumerate() {
        let mut got = said(c);
        got.retain(|line| !line.starts_with(['я', '+']));
        got.sort();
        let who = ["Анна: это 0", "Борис: это 1", "Вера: это 2", "Глеб: это 3"];
        let mut want: Vec<_> =
            who.iter().enumerate().filter(|(m, _)| *m != n).map(|(_, l)| l.to_string()).collect();
        if n != 1 {
            want.push("Борис: я уже здесь".into());
            want.sort();
        }
        assert_eq!(got, want, "{n}");
        let own: Vec<_> =
            c.messages(view(c).id, 100).unwrap().into_iter().filter(|m| m.outgoing).collect();
        assert!(own.iter().all(|m| m.status == MessageStatus::Delivered && m.missed == 0));
    }
    let spot = Spot { lat: 1, lon: -1, accuracy: 9 };
    all[3].send_spot(view(&all[3]).id, None, spot, false).unwrap();
    round(&all);
    assert!(all.iter().all(|c| said(c).iter().any(|line| line.ends_with("место ±9"))));
    // They wrote to the leader for the first time: our own name for a person is more important than the one they chose.
    all[0].rename(1, "Боря").unwrap();
    assert!(said(&all[0]).contains(&"Боря: это 1".to_owned()));
    crate::testkit::read(&all[0], id, u64::MAX);
    assert_eq!(view(&all[0]).unread, 0);
    assert!(load(&all[0]).guests.iter().all(|x| x.told == load(&all[0]).epoch));
}

/// Every list goes to every member: in a big group those who agree within a few minutes come with one list.
#[test]
fn a_crowd_is_let_in_together() {
    let (dir, mut all) = company("crowd", 4);
    // A slow machine needs longer for two invitations than a crowd waits in other tests.
    drop(all.remove(0));
    let slow = crate::client::Options { pause: Duration::from_secs(10), ..options(&dir) };
    all.insert(0, Arc::new(Client::open(&dir.0.join("0"), "x", slow).unwrap()));
    let (a, id) = (&all[0], all[0].create_group("Поход", "Аня").unwrap());
    let join = |n: usize| {
        a.invite_to_group(id, n as u32).unwrap();
        carry(a, &all[n]);
        all[n].join_group(view(&all[n]).id, NAMES[n]).unwrap();
        direct(&all[n], a);
    };
    join(1);
    assert_eq!(view(a).members.len(), 2, "a small one does not wait");
    change(a, |g| {
        let one = |n| Entry { peer: Bytes([n; 48]), leader: false, name: "Кто-то".into() };
        g.members.extend((0..CROWD as u8).map(one));
    });
    let epoch = load(a).epoch;
    join(2);
    join(3);
    let g = view(a);
    assert_eq!((g.members.len(), g.invited.len()), (CROWD + 2, 2), "they have agreed and wait");
    assert_eq!((load(a).epoch, view(&all[2]).standing), (epoch, Standing::Agreed));
    a.remove_member(id, &all[3].fingerprint()).unwrap();
    assert_eq!(load(a).coming.len(), 1);
    join(3);
    change(a, |g| g.given_ms -= 3_600_000);
    tend(a).unwrap();
    assert_eq!((view(a).members.len(), view(a).invited.len()), (CROWD + 4, 0));
    let lines = said(a);
    assert_eq!(lines[lines.len() - 2..], ["+Вера", "+Глеб"]);
    for n in [2, 3] {
        direct(a, &all[n]);
        assert_eq!(view(&all[n]).members.len(), CROWD + 4);
    }
    // The clock was ahead and has been put right: nobody waits for it.
    change(a, |g| (g.given_ms, g.coming) = (u64::MAX / 2, vec![g.members[0].clone()]));
    let peer = load(a).coming[0].peer;
    change(a, |g| g.members.retain(|e| e.peer != peer));
    tend(a).unwrap();
    assert!(load(a).coming.is_empty());

    // Two groups wait, each as long as it has to.
    let second = a.create_group("Дача", "Аня").unwrap();
    let wait = |id, ago: u64| {
        let mut g: Group = a.db.get(&m::group(id)).unwrap().unwrap();
        (g.given_ms, g.coming) = (now_ms() - ago, vec![g.members[0].clone()]);
        a.db.write::<_, DbError>(|t| g.save(t)).unwrap();
    };
    let round = (a.options.pause * ROUND).as_millis() as u64;
    wait(id, 0);
    let long = nearest(a).unwrap();
    wait(second, round / 2);
    let near = nearest(a).unwrap();
    assert!(near <= a.options.pause * ROUND / 2 && near < long, "{near:?} {long:?}");
    wait(second, round * 2);
    assert_eq!(nearest(a), Some(Duration::ZERO));
    // Nothing is left of the names when the group is gone.
    a.leave_group(second).unwrap();
    a.leave_group(id).unwrap();
    assert_eq!(nearest(a), None);
}

/// Its time has come while it was being looked at: nobody waits for another minute. Only what has failed does.
#[tokio::test]
async fn a_list_that_is_due_does_not_wait() {
    use futures_util::FutureExt;
    let (_dir, all, id) = group("due", 2);
    let a = &all[0];
    let look = |full| {
        change(a, |g| (g.given_ms, g.coming) = (now_ms() - 3_600_000, vec![g.members[0].clone()]));
        a.db.full.store(full, std::sync::atomic::Ordering::Relaxed);
        a.coming.notify_one();
        assert!(Box::pin(run(a)).now_or_never().is_none());
        a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
        a.db.get::<Group>(&m::group(id)).unwrap().unwrap().coming.len()
    };
    assert_eq!((look(true), look(false)), (1, 0));
}

/// The disk refuses the new list after it has taken the removal: the others do not write to the removed person for an hour.
#[tokio::test]
async fn a_list_that_was_refused_goes_out_soon() {
    let (_dir, all, id) = group("refused", 3);
    round(&all);
    round(&all);
    let (a, out) = (&all[0], all[2].fingerprint());
    let waiting = || a.db.scan::<Outgoing>(&m::outbox()).unwrap().len();
    let fails = async {
        // By now `run` has nothing to do and sleeps.
        tokio::time::sleep(a.options.pause * 3).await;
        // Somebody has a newer list than ours, and the first try to go beyond it is lost.
        change(a, |g| g.heard = g.epoch + 5);
        a.live().caught_up.clear();
        a.db.full.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(tend(a).is_err());
        a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(a.live().caught_up.is_empty());
        change(a, |g| {
            g.members.retain(|e| e.peer != out);
            g.guests.retain(|x| x.peer != out);
            (g.epoch, g.heard) = (g.epoch + 1, 0);
            g.guests.iter_mut().for_each(|x| x.told = 0);
        });
        let before = waiting();
        tokio::time::sleep(a.options.pause * 10).await;
        assert!(waiting() > before, "{id}: nobody hears of it");
    };
    tokio::select! {
        () = run(a) => panic!(),
        () = fails => {}
    }
}

/// The leader came back from a copy in which nobody had answered yet, and this person has to wait for the next list: what they
/// write meanwhile waits with them.
#[test]
fn a_member_who_waits_to_be_let_in_again_is_not_unheard() {
    let (_dir, all, id) = group("again", 3);
    round(&all);
    let (a, c) = (&all[0], &all[2]);
    let (me, own) = (c.fingerprint(), load(a).members[0].clone());
    change(a, |g| {
        g.coming.extend(g.members.extract_if(.., |e| e.peer == me));
        g.members.extend((0..CROWD as u8).map(|n| Entry { peer: Bytes([n; 48]), ..own.clone() }));
        g.guests.iter_mut().filter(|x| x.peer == me).for_each(|x| x.standing = Standing::Agreed);
        (g.epoch, g.given_ms) = (g.epoch + 100, now_ms());
    });
    c.send_text(view(c).id, "я здесь").unwrap();
    direct(c, a);
    tend(a).unwrap();
    assert!(!said(a).iter().any(|line| line.ends_with("я здесь")));
    change(a, |g| g.given_ms -= 3_600_000);
    tend(a).unwrap();
    assert!(said(a).iter().any(|line| line.ends_with("я здесь")), "{:?} {id}", said(a));
}

#[test]
fn removed_member_hears_nothing_more_and_loses_our_address() {
    let (_dir, all, id) = group("removed", 4);
    round(&all);
    round(&all);
    let out = all[3].fingerprint();
    assert_eq!(all[1].remove_member(view(&all[1]).id, &out), Err(ClientError::NotFound));
    all[0].remove_member(id, &out).unwrap();
    // The removed one learns last and still writes.
    round(&all[..3]);
    all[3].send_text(view(&all[3]).id, "вы меня слышите?").unwrap();
    all[0].send_text(id, "теперь без него").unwrap();
    all[1].send_text(view(&all[1]).id, "ага").unwrap();
    round(&all);
    for c in &all[..3] {
        assert_eq!(view(c).members.len(), 3);
        let said = said(c);
        assert!(said.contains(&"-Глеб".to_owned()));
        assert!(!said.iter().any(|l| l.contains("слышите")), "{said:?}");
    }
    let gone = view(&all[3]);
    assert_eq!(gone.standing, Standing::Out);
    assert!(!said(&all[3]).iter().any(|l| l.contains("без него") || l.contains("ага")));
    assert_eq!(all[3].send_text(gone.id, "эй"), Err(ClientError::NotFound));
    // Those acquainted only through the group are no longer needed by each other; the address changes once.
    let moves = |c: &Client| c.settings().unwrap().addresses.old.len();
    tend(&all[1]).unwrap();
    assert!(link(&all[1], &all[3]).is_some(), "already moved today");
    for c in &all[1..] {
        c.change_settings(|s| {
            s.addresses.moved -= 1;
            Ok(())
        })
        .unwrap();
        tend(c).unwrap();
    }
    assert!(link(&all[1], &all[3]).is_none() && link(&all[3], &all[2]).is_none());
    assert!(link(&all[1], &all[2]).is_some() && link(&all[3], &all[0]).is_some());
    assert_eq!((moves(&all[1]), moves(&all[2])), (1, 1));
    // The others go on talking, at the new addresses too.
    round(&all[..3]);
    all[2].send_text(view(&all[2]).id, "мы тут").unwrap();
    round(&all[..3]);
    assert!(said(&all[1]).contains(&"Вера: мы тут".to_owned()));
}

/// A letter overtook the list: it is not lost, not shown and not acknowledged until the list arrives.
#[test]
fn letter_waits_for_the_list_that_explains_it() {
    let (_dir, all, id) = group("early", 3);
    let (a, b, v) = (&all[0], &all[1], &all[2]);
    // Boris and Vera know each other by themselves, but Boris has not yet heard that Vera joined.
    let (_, invite) = b.invite("Вера").unwrap();
    v.join(&invite, "Борис").unwrap();
    for _ in 0..4 {
        direct(b, v);
        direct(v, b);
    }
    direct(b, a);
    direct(a, b);
    assert_eq!(view(b).members.len(), 2);
    direct(v, a);
    direct(a, v);
    v.send_text(view(v).id, "привет").unwrap();
    direct(v, b);
    direct(b, v);
    assert!(said(b).is_empty() && b.db.write(|t| t.keys(&m::held_all())).unwrap().len() == 1);
    assert_ne!(last(v).status, MessageStatus::Delivered);
    direct(a, b);
    // The clock of the sender puts the letter before the line about joining, but it is shown after it.
    assert_eq!(said(b), ["+Вера", "Вера: привет"]);
    assert!(b.db.write(|t| t.keys(&m::held_all())).unwrap().is_empty());
    round(&all);
    assert_eq!(last(v).status, MessageStatus::Delivered);
    // A made-up epoch breaks nothing: the letter lands and expires in time, the others go through.
    a.remove_member(id, &v.fingerprint()).unwrap();
    round(&all[..2]);
    change(v, |g| (g.epoch, g.standing) = (u32::MAX, Standing::Member));
    for n in 0..MAX_HELD + 3 {
        v.send_text(view(v).id, format!("пустите {n}")).unwrap();
    }
    v.send_text(link(v, b).unwrap().id, "лично").unwrap();
    carry(v, b);
    assert_eq!(b.db.write(|t| t.keys(&m::held_all())).unwrap().len(), MAX_HELD);
    assert_eq!(said(b), ["+Вера", "Вера: привет", "-Вера"]);
    let direct = b.messages(link(b, v).unwrap().id, 9).unwrap();
    assert!(matches!(&direct[0].body, Body::Text(t) if t == "лично"));
}

/// The leader showed people different lists: it shows from the very first letter.
#[test]
fn different_lists_are_noticed() {
    let (_dir, all, _) = group("split", 3);
    round(&all);
    round(&all);
    change(&all[1], |g| g.members[0].name.push('!'));
    let forged = h384(&[&listed(&all[1]).encode()]);
    change(&all[1], |g| g.list = forged);
    all[1].send_text(view(&all[1]).id, "раз").unwrap();
    carry(&all[1], &all[2]);
    assert!(view(&all[2]).split && !view(&all[2]).stale);
    // The leader hears of it too: after two returns from one copy it may have given a number out twice.
    round(&all);
    round(&all);
    assert!(all.iter().all(|c| !view(c).split && load(c).list == load(&all[0]).list));
    // As if an hour had passed.
    all[0].live().caught_up.clear();
    // A member has heard of a newer list than the one we have.
    change(&all[1], |g| g.epoch += 500);
    all[1].send_text(view(&all[1]).id, "два").unwrap();
    carry(&all[1], &all[2]);
    assert!(view(&all[2]).stale);
    // One between the two does not settle it.
    all[0].set_group_timer(load(&all[0]).id, 0).unwrap();
    direct(&all[0], &all[2]);
    assert!(view(&all[2]).stale && load(&all[2]).epoch == load(&all[0]).epoch);
    // The leader hears of it too and gives out one that is newer still: that settles both.
    round(&all);
    round(&all);
    assert!(all.iter().all(|c| !view(c).split && !view(c).stale));
    assert!(all.iter().all(|c| load(c).list == load(&all[0]).list));
    // An epoch from the far future is not taken up: the numbers would run out. Nor one so near the limit that the lists after
    // it would reach it.
    let epoch = load(&all[0]).epoch;
    for far in [now_secs() + MAX_AHEAD - 1000, u32::MAX - 1] {
        change(&all[1], |g| g.epoch = far);
        all[1].send_text(view(&all[1]).id, "три").unwrap();
        carry(&all[1], &all[0]);
        assert_eq!((load(&all[0]).epoch, load(&all[0]).heard < far), (epoch, true));
    }
    round(&all);
    assert_eq!(load(&all[0]).epoch, epoch);
    assert!(!view(&all[2]).stale, "and it would never catch up");
}

#[test]
fn only_the_leader_and_only_fresh_affairs_count() {
    let (_dir, all, id) = group("forged", 3);
    round(&all);
    round(&all);
    let (a, b, v) = (&all[0], &all[1], &all[2]);
    let to = |from: &Client, to: &Client, affair: Affair| {
        let (contact, g) = (link(from, to).unwrap().id, load(from));
        from.db.write(|t| say(from, t, contact, &g, affair)).unwrap();
        carry(from, to);
    };
    let before = view(v);
    // Boris is a member, but not the leader.
    let mut list = listed(b);
    list.epoch += 1;
    list.members.retain(|e| e.peer != a.fingerprint());
    let (contact, mark) = (link(b, v).unwrap().id, b.mark(1).unwrap());
    let parts = list.parts().unwrap();
    b.db.write(|t| b.enqueue_as(t, contact, parts, &mark)).unwrap();
    to(b, v, Affair::Leave { seat: load(v).seat });
    let invite = Zeroizing::new(vec![1; 200]);
    to(b, v, Affair::Introduce { peer: a.fingerprint(), invite: invite.clone() });
    to(b, v, Affair::Accept { seat: load(v).seat, name: "Я".into() });
    // A foreign invitation under a member's name and garbage instead of one do not pass, even from the leader.
    to(a, v, Affair::Introduce { peer: b.fingerprint(), invite });
    let other =
        Invite::new(a.fingerprint(), today(), Place { number: 0, ..link(v, a).unwrap().place })
            .unwrap();
    to(a, v, Affair::Introduce { peer: b.fingerprint(), invite: other.raw() });
    // Consent and leaving with the previous place: they were sent before the new invitation.
    to(v, a, Affair::Leave { seat: [7; 16] });
    to(v, a, Affair::Accept { seat: [7; 16], name: "Другое".into() });
    assert_eq!(view(v), before);
    assert_eq!(view(a).members.len(), 3);
    // One acquainted only through a group cannot invite us, and an acquaintance can no more than eight times.
    let own = b.create_group("Спам", "Борис").unwrap();
    assert!(b.invite_to_group(own, link(b, v).unwrap().id).is_ok());
    carry(b, v);
    assert_eq!(v.groups().unwrap().len(), 1);
    for n in 0..MAX_INVITES + 3 {
        let id = a.create_group(&format!("{n}"), "Аня").unwrap();
        a.invite_to_group(id, 2).unwrap();
    }
    carry(a, v);
    assert_eq!(v.groups().unwrap().len(), 1 + MAX_INVITES);
    assert_eq!(v.my_name().unwrap().as_deref(), Some("Вера"));
    assert_eq!(a.invite_to_group(id, 99), Err(ClientError::NotFound));
}

#[test]
fn photo_reaches_everyone_under_its_own_key() {
    let (_dir, all, id) = group("photo", 3);
    round(&all);
    round(&all);
    all[0].send_media(id, vec![7; 40_000], Kind::Voice { ms: 5 }).unwrap();
    let uploads: Vec<Upload> =
        all[0].db.scan(&m::uploads()).unwrap().into_iter().map(|(_, u)| u).collect();
    assert!(uploads.len() == 2 && uploads[0].blob == uploads[1].blob);
    assert!(uploads[0].key != uploads[1].key);
    round(&all);
    for c in &all[1..] {
        let Body::Media { blob, ready, .. } = last(c).body else { panic!() };
        assert!(ready && c.media(blob).unwrap() == Some(vec![7; 40_000]));
    }
    assert_eq!(last(&all[0]).status, MessageStatus::Delivered);
    assert!(all[0].db.scan::<Upload>(&m::uploads()).unwrap().is_empty());
}

#[test]
fn a_one_time_file_is_for_each_of_us_and_ours_waits_for_the_last() {
    let (_dir, all, id) = group("once", 3);
    round(&all);
    round(&all);
    let (kind, blob) = (Kind::Voice { ms: 5 }, all[0].new_file().unwrap());
    all[0].write_file(blob, 0, &[7; 40_000]).unwrap();
    let file = Attached { kind, blob, name: String::new(), once: true };
    all[0].send_file(id, None, file).unwrap();
    for (c, left) in [(&all[1], 1), (&all[2], 0)] {
        carry(&all[0], c);
        carry(c, &all[0]);
        assert_eq!(all[0].db.keys.all().len(), left);
        assert_eq!(last(&all[0]).spent, left == 0);
        let blob = c.open_once(view(c).id, last(c).seq).unwrap();
        assert_eq!(c.media(blob).unwrap(), Some(vec![7; 40_000]));
        c.drop_file(blob).unwrap();
        assert!(last(c).spent);
    }
}

#[test]
fn leaving_returning_and_dissolving() {
    let (_dir, all, id) = group("leave", 3);
    round(&all);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    b.leave_group(view(b).id).unwrap();
    round(&all);
    assert_eq!((view(a).members.len(), view(&all[2]).members.len()), (2, 2));
    // The letter about leaving was lost, the leader does not know about it: in reply to the list we say it again.
    a.invite_to_group(id, 1).unwrap();
    round(&all[..2]);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    round(&all);
    assert_eq!((view(b).standing, view(b).members.len()), (Standing::Member, 3));
    a.send_text(id, "с возвращением").unwrap();
    round(&all);
    let seat = load(b).seat;
    change(b, |g| g.standing = Standing::Out);
    a.remove_member(id, &all[2].fingerprint()).unwrap();
    round(&all[..2]);
    assert_eq!((view(a).members.len(), load(b).seat), (1, seat));
    assert_eq!(a.send_text(id, "есть кто?"), Err(ClientError::EmptyGroup));
    // Refusal: the leader sees that there is no answer to wait for anymore.
    a.invite_to_group(id, 1).unwrap();
    a.invite_to_group(id, 2).unwrap();
    round(&all);
    let invited: Vec<_> = view(a).invited.into_iter().map(|m| m.name).collect();
    assert_eq!(invited, ["Борис", "Вера"]);
    // Turning down one more invitation does not cost what was said before.
    assert!(!b.messages(view(b).id, 1).unwrap().is_empty());
    assert_eq!(b.decline_group(view(b).id), Ok(false));
    assert!(!b.messages(view(b).id, 1).unwrap().is_empty());
    all[2].join_group(view(&all[2]).id, "Вера").unwrap();
    round(&all);
    assert!(view(a).invited.is_empty() && view(a).members.len() == 2);
    a.send_text(id, "и снова привет").unwrap();
    // A removed group disappears for the leader and closes for the others; their messages are their own.
    a.remove_group(id).unwrap();
    assert!(a.groups().unwrap().is_empty() && a.messages(id, 9).unwrap().is_empty());
    round(&all);
    assert_eq!(view(&all[2]).standing, Standing::Out);
    all[2].remove_group(view(&all[2]).id).unwrap();
    assert!(all[2].groups().unwrap().is_empty());
    let other = a.create_group("Ещё одна", "Анна").unwrap();
    a.invite_to_group(other, 2).unwrap();
    round(&all);
    assert_eq!(all[2].decline_group(view(&all[2]).id), Ok(true));
    assert!(all[2].groups().unwrap().is_empty(), "nothing was said there");
}

/// The contact was removed, but a shared group remains: the messages are erased, the connection lives for the group.
#[test]
fn contact_from_a_shared_group_is_hidden_not_erased() {
    let (_dir, all, id) = group("shared", 3);
    round(&all);
    round(&all);
    let a = &all[0];
    a.send_text(1, "лично").unwrap();
    assert_eq!(a.shared_groups(1).unwrap(), ["Поход"]);
    // A hidden group is not given away by the questions of other screens.
    assert!(a.my_name().unwrap().is_some());
    a.hide(id, "тихий омут").unwrap();
    assert!(!a.conceal(), "it was not on display");
    assert_eq!((a.shared_groups(1).unwrap().len(), a.my_name().unwrap()), (0, None));
    assert!(a.reveal("тихий омут").unwrap());
    a.unhide(id).unwrap();
    a.remove_contact(1).unwrap();
    assert!(a.messages(1, 9).unwrap().is_empty());
    assert_eq!(a.contacts().unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), [2]);
    a.send_text(id, "всем").unwrap();
    round(&all);
    assert!(said(&all[1]).contains(&"Анна: всем".to_owned()));
    assert!(all[1].messages(1, 9).unwrap().is_empty(), "the private one did not leave");
    // Wrote personally, so an ordinary contact again; the person can also open it themselves. But we have deleted them and
    // not written since: no stories for them.
    all[1].send_text(1, "это я").unwrap();
    round(&all);
    let back = a.contacts().unwrap().into_iter().find(|c| c.id == 1).unwrap();
    assert_eq!((back.name.as_str(), back.via.as_deref()), ("Борис", Some("Поход")));
    a.set_verified(1, true).unwrap();
    // To look at the chat is not to write.
    a.show_contact(1).unwrap();
    let readers = || a.db.write(|t| crate::audience::readers(t)).unwrap().0;
    assert!(readers().iter().all(|c| c.id != 1));
    a.send_text(1, "рада слышать").unwrap();
    assert!(readers().iter().any(|c| c.id == 1));
    // The name of a hidden group must not stand next to them.
    let via = || a.contacts().unwrap().into_iter().find(|c| c.id == 1).unwrap().via;
    a.hide(id, "тихий омут").unwrap();
    assert_eq!(via(), None);
    a.reveal("тихий омут").unwrap();
    a.unhide(id).unwrap();
    assert!(via().is_some());
    let vera = link(&all[1], &all[2]).unwrap().id;
    all[1].show_contact(vera).unwrap();
    all[1].set_verified(vera, true).unwrap();
    assert!(all[1].contacts().unwrap().iter().any(|c| c.id == vera && c.verified));
    assert!(view(&all[1]).members.iter().any(|e| e.name == "Вера" && e.verified));
    a.remove_group(id).unwrap();
    assert_eq!(via(), None, "nor is a deleted one named");
}

/// Whoever deletes the leader right after leaving the group still says that they have left, and hears nothing more from
/// them meanwhile.
#[test]
fn leaving_is_told_even_when_the_leader_is_deleted() {
    let (_dir, all, _) = group("left-and-deleted", 3);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let vera = link(b, &all[2]).unwrap().id;
    b.show_contact(vera).unwrap();
    b.leave_group(view(b).id).unwrap();
    b.remove_contact(1).unwrap();
    a.send_text(1, "ты где?").unwrap();
    carry(a, b);
    assert_eq!(b.contacts().unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), [vera]);
    carry(b, a);
    assert_eq!(view(a).members.len(), 2);
    carry(a, b);
    b.db.write::<_, ClientError>(|t| {
        let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
        s.addresses.moved = 0;
        Ok(t.put(m::SETTINGS, &s)?)
    })
    .unwrap();
    // They have been sent away, so our former addresses close within a week and not in half a year, although Vera has not
    // heard of the new one.
    tend(b).unwrap();
    assert!(link(b, a).is_none(), "nothing keeps them any more");
    let old = b.db.get::<Settings>(m::SETTINGS).unwrap().unwrap().addresses.old;
    let week = crate::client::today() + 7;
    assert!(!old.is_empty() && old.iter().all(|(_, until)| *until <= week));
}

/// While we have not answered, the list of our former stay keeps nobody, and nobody is said to be there with us.
#[test]
fn an_invitation_back_keeps_no_former_members() {
    let (_dir, all, id) = group("former-list", 4);
    round(&all);
    let (a, b, v) = (&all[0], &all[1], &all[2]);
    let vera = link(b, v).unwrap().id;
    b.show_contact(vera).unwrap();
    assert_eq!(b.shared_groups(vera).unwrap(), ["Поход"]);
    b.leave_group(view(b).id).unwrap();
    round(&all);
    a.remove_member(id, &v.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    // Ours to them has not been answered either.
    assert!(a.shared_groups(1).unwrap().is_empty());
    carry(a, b);
    assert_eq!((view(b).standing, view(b).members.is_empty()), (Standing::Invited, false));
    assert!(b.shared_groups(vera).unwrap().is_empty() && b.shared_groups(1).unwrap().is_empty());
    b.remove_contact(vera).unwrap();
    assert!(link(b, v).is_none());
    // Nor does it keep those we knew only by it.
    assert!(link(b, &all[3]).is_some());
    b.db.write::<_, ClientError>(|t| {
        let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
        s.addresses.moved = 0;
        Ok(t.put(m::SETTINGS, &s)?)
    })
    .unwrap();
    tend(b).unwrap();
    assert!(link(b, &all[3]).is_none() && link(b, a).is_some());
}

/// One person has two chats here, their own and the one from the group. Deleted in the first, they are not ours in the
/// second either.
#[test]
fn a_deleted_person_does_not_return_through_the_contact_of_a_group() {
    let (_dir, all, _) = group("second-contact", 3);
    round(&all);
    let (b, v) = (&all[1], &all[2]);
    let (theirs, ours) = (link(v, b).unwrap().id, link(b, v).unwrap().id);
    let own = b.join(&v.invite("Боб").unwrap().1, "Вера").unwrap();
    round(&all);
    b.set_verified(own, true).unwrap();
    b.remove_contact(own).unwrap();
    // Nor by one more contact that some group may bring.
    let mut new = Contact { id: 99, dropped: false, ..link(b, v).unwrap() };
    b.db.write(|t| inbox::inherit_verification(t, &mut new)).unwrap();
    assert!(new.hidden && new.verified && new.dropped);
    v.show_contact(theirs).unwrap();
    v.send_text(theirs, "это я").unwrap();
    round(&all);
    assert!(b.contacts().unwrap().iter().any(|c| c.id == ours && c.verified));
    let readers = || b.db.write(|t| crate::audience::readers(t)).unwrap().0;
    assert!(readers().iter().all(|c| c.peer != Some(v.fingerprint())));
    b.send_text(ours, "рад слышать").unwrap();
    assert!(readers().iter().any(|c| c.id == ours));
}

/// What a deleted leader tells only once is not lost before they are erased: their profile, and that a file of the group
/// will not come any more.
#[test]
fn the_last_words_of_a_deleted_leader_are_kept() {
    let (_dir, all, id) = group("last-words", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    a.send_media(id, vec![7; 300_000], Kind::Voice { ms: 5 }).unwrap();
    // The letter about the file without the file.
    let mut letters = parse_bundle(&a.export_bundle().unwrap()).unwrap();
    letters.retain(|r| r.kind == 1);
    b.import_bundle(&bundle(&letters)).unwrap();
    let chat = view(b).id;
    let file = |msg: &Message| matches!(msg.body, Body::Media { .. });
    let state = || b.messages(chat, 9).unwrap().iter().find(|msg| file(msg)).unwrap().status;
    assert_ne!(state(), MessageStatus::Cancelled);
    a.remove_message(id, last(a).seq).unwrap();
    a.set_about("Новое").unwrap();
    b.leave_group(chat).unwrap();
    b.remove_contact(1).unwrap();
    direct(a, b);
    assert_eq!(state(), MessageStatus::Cancelled);
    b.show_contact(1).unwrap();
    assert_eq!(b.contacts().unwrap()[0].about, "Новое");
}

/// The contact stays for the group, and the file they are still sending goes with the chat.
#[test]
fn a_file_of_a_deleted_contact_is_never_confirmed() {
    let (_dir, all, _) = group("unwanted", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    b.send_media(1, vec![7; 60_000], Kind::Voice { ms: 9 }).unwrap();
    let letter = || {
        let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        a.import_bundle(&bundle(&all)).unwrap();
    };
    letter();
    assert_eq!(a.messages(1, 9).unwrap().len(), 1);
    a.set_draft(1, "пишу").unwrap();
    a.remove_contact(1).unwrap();
    assert_eq!(a.set_draft(1, "и дописал").err(), Some(ClientError::NotFound), "deleted meanwhile");
    // The letter about it comes once more in a new envelope.
    let (key, item) = queue(b).into_iter().find(|(_, i)| i.upload.is_some()).unwrap();
    b.db.write::<_, DbError>(|t| t.put(&key, &Outgoing { envelope: None, ..item })).unwrap();
    letter();
    round(&all);
    assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Failed);
}

/// The acquaintance failed: the invitation was lost or one of the two lost the database.
#[test]
fn lost_introduction_is_asked_for_again() {
    let (dir, mut all, id) = group("again", 3);
    round(&all);
    round(&all);
    // The one with the smaller fingerprint invites.
    let (small, big) = if all[1].fingerprint() < all[2].fingerprint() { (1, 2) } else { (2, 1) };
    let old = link(&all[small], &all[big]).unwrap().id;
    let (lost, name) = (link(&all[big], &all[small]).unwrap().id, format!("{big}-new"));
    // The older one restored from the words on a new device.
    let seed = Seed::stored(&all[big].db).unwrap();
    all[big] = Arc::new(Client::create(&dir.0.join(name), "x", &seed, options(&dir)).unwrap());
    assert!(lost > 0 && all[big].groups().unwrap().is_empty());
    all[small].send_text(view(&all[small]).id, "до встречи").unwrap();
    let (contact, invite) = all[0].invite("Он же").unwrap();
    all[big].join(&invite, "Анна").unwrap();
    round(&all);
    all[0].invite_to_group(id, contact).unwrap();
    round(&all);
    all[big].join_group(view(&all[big]).id, "Он").unwrap();
    round(&all);
    assert!(link(&all[big], &all[small]).is_none(), "the junior does not know it was forgotten");
    // An hour passed without an invitation: we ask ourselves.
    // As if it had been noted while the clock was a month ahead.
    let far = now_ms() + 30 * 24 * HOUR_MS;
    let due = |c: &Client| change(c, |g| g.asks.iter_mut().for_each(|(_, at)| *at = far));
    due(&all[big]);
    due(&all[small]);
    tend(&all[big]).unwrap();
    round(&all);
    round(&all);
    assert!(link(&all[small], &all[big]).unwrap().id > old);
    assert!(
        said(&all[big]).iter().any(|l| l.contains("до встречи")),
        "the letter passed to the new one"
    );
    all[big].send_text(view(&all[big]).id, "я вернулся").unwrap();
    round(&all);
    assert!(said(&all[small]).iter().any(|l| l.contains("вернулся")));
    // Substitution of the invitee: another cannot get in with an invitation meant for one.
    let vera = all[small].fingerprint();
    let thief = all[0].clone();
    let sealed = all[small].db.write(|t| {
        let prekey = Prekey::inviter(&all[small].identity, now_secs())?;
        let (mut c, invite) = all[small].invited(t, "x", prekey)?;
        (c.hidden, c.peer) = (true, Some(all[big].fingerprint()));
        c.save(t)?;
        Ok::<_, ClientError>((c.id, invite))
    });
    let (contact, invite) = sealed.unwrap();
    assert_eq!(invite.inviter, vera);
    thief.join(&invite.encode(), "вор").unwrap();
    round(&all);
    let c = all[small].db.get::<Contact>(&m::contact(contact)).unwrap();
    assert!(c.is_none_or(|c| matches!(c.stage, Stage::Invited { answered: None, .. })));
}

/// Two never got online: the letter reached the others, and this is said honestly.
#[test]
fn some_never_got_it() {
    let (_dir, all, id) = group("missed", 4);
    round(&all[..3]);
    round(&all[..3]);
    let late = |c: &Client| {
        for (key, mut item) in queue(c) {
            item.created_ms = item.created_ms.saturating_sub(15 * 86_400_000);
            c.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
        }
        let id = view(c).id;
        for mut msg in c.messages(id, 100).unwrap() {
            msg.time_ms -= 15 * 86_400_000;
            c.db.write::<_, DbError>(|t| t.put(&m::message(id, msg.seq), &msg)).unwrap();
        }
        outbox::expire(c).unwrap();
        tend(c).unwrap();
    };
    // Gleb agreed but never received the list.
    carry(&all[3], &all[0]);
    all[0].send_text(id, "длинное ".repeat(300)).unwrap();
    round(&all[..3]);
    all[1].send_text(view(&all[1]).id, "кто здесь").unwrap();
    round(&all[..3]);
    assert_eq!(last(&all[1]).status, MessageStatus::Waiting);
    late(&all[0]);
    late(&all[1]);
    let sent: Vec<_> = [&all[0], &all[1]].map(|c| last_own(c)).into();
    for m in sent {
        assert_eq!((m.status, m.people, m.missed), (MessageStatus::Delivered, 3, 1));
    }
    // The list, unlike letters, waits for the person as long as needed.
    assert!(queue(&all[0]).iter().any(|(_, i)| kind(i) == Some(ROSTER)));
    round(&all);
    assert_eq!(view(&all[3]).members.len(), 4);
}

fn last_own(c: &Client) -> Message {
    let all = c.messages(view(c).id, 100).unwrap();
    all.into_iter().rfind(|m| m.outgoing).unwrap()
}

#[test]
fn letters_carry_one_number_for_all() {
    let (_dir, all, id) = group("number", 3);
    round(&all);
    round(&all);
    all[0].send_text(id, "раз").unwrap();
    let ids: HashSet<_> = queue(&all[0])
        .into_iter()
        .filter_map(|(_, i)| match i.payload {
            Payload::Content { raw, .. } if i.message.is_some() => {
                Some(Content::decode(&raw).unwrap().id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 1);
    round(&all);
    assert_eq!(last(&all[1]).id, last(&all[0]).id);
}

/// A group affair that the program itself would not send.
fn forge(from: &Client, to: &Client, affair: Affair) {
    let (contact, g) = (link(from, to).unwrap().id, load(from));
    from.db.write(|t| say(from, t, contact, &g, affair)).unwrap();
    direct(from, to);
}

#[test]
fn repeated_or_late_affairs_change_nothing() {
    let (_dir, all, id) = group("late", 3);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    // The consent was repeated while the list was on the way: the others need no new list.
    let before = load(a);
    forge(b, a, Affair::Accept { seat: load(b).seat, name: "Другое имя".into() });
    let now = load(a);
    let lists = queue(a).iter().filter(|(_, i)| kind(i) == Some(ROSTER)).count();
    assert_eq!((now.epoch, now.list, lists), (before.epoch, before.list, 1));
    round(&all);

    // A seat out of all bounds would block every later list.
    forge(b, a, Affair::Leave { seat: [255; 16] });
    assert!(load(a).guests.iter().all(|x| x.seat != [255; 16]));
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    assert_eq!(view(b).standing, Standing::Member);
    // This is how a leader who has lost everything answers. Back from a backup, they invite us once more.
    forge(a, b, Affair::Leave { seat: [255; 16] });
    assert_eq!(view(b).standing, Standing::Out);
    a.remove_member(id, &b.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    assert_eq!(view(b).standing, Standing::Member);

    // An invitation withdrawn and sent again: the earlier one came last.
    let first = load(b).seat;
    a.remove_member(id, &b.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    let g = load(b);
    assert!(g.standing == Standing::Member && turn(&g.seat) > turn(&first));
    forge(a, b, Affair::Invite { seat: first, name: "Поход".into() });
    forge(a, b, Affair::Leave { seat: first });
    assert_eq!(load(b).standing, Standing::Member);

    // One withdrawn before the answer leaves no trace, and nobody can take another's group with their own invitation.
    let other = a.create_group("Другая", "Аня").unwrap();
    a.invite_to_group(other, 1).unwrap();
    direct(a, b);
    assert_eq!(b.groups().unwrap().len(), 2);
    a.remove_member(other, &b.fingerprint()).unwrap();
    direct(a, b);
    // Only its number stays: the invitation may come late, or after the letter that takes it back.
    let shown =
        |c: &Client| (c.groups().unwrap().len(), c.db.scan::<Group>(&m::groups()).unwrap().len());
    assert_eq!(shown(b), (1, 2));
    let tell = |g: &Group, affair| {
        a.db.write(|t| say(a, t, 1, g, affair)).unwrap();
        direct(a, b);
    };
    let gone: Group = a.db.get(&m::group(other)).unwrap().unwrap();
    tell(&gone, Affair::Invite { seat: gone.guests[0].seat, name: "Другая".into() });
    assert_eq!(shown(b), (1, 2));
    for n in 2..20_u8 {
        let group = group_id(&a.fingerprint(), &[n; 8]);
        let new = a.db.write(|t| blank(t, group, "Новая".into(), a.fingerprint())).unwrap();
        tell(&new, Affair::Leave { seat: [n; 16] });
        tell(&new, Affair::Invite { seat: [n; 16], name: "Новая".into() });
        assert_eq!(shown(b).0, 1);
    }
    assert_eq!(shown(b).1, 1 + MAX_INVITES, "and they do not pile up");
    // Removed and invited again, and then changed their mind: the messages stay.
    a.send_text(id, "до удаления").unwrap();
    round(&all);
    b.send_text(view(b).id, "не успеет").unwrap();
    a.remove_member(id, &b.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    assert_eq!((view(b).standing, last(b).status), (Standing::Invited, MessageStatus::Failed));
    a.remove_member(id, &b.fingerprint()).unwrap();
    direct(a, b);
    assert_eq!(view(b).standing, Standing::Out);
    assert!(said(b).contains(&"Анна: до удаления".to_owned()));

    a.db.write(|t| {
        let foreign =
            blank(t, group_id(&b.fingerprint(), &[1; 8]), "Чужая".into(), a.fingerprint());
        say(a, t, 1, &foreign?, Affair::Invite { seat: [1; 16], name: "Чужая".into() })
    })
    .unwrap();
    direct(a, b);
    assert_eq!(b.groups().unwrap().len(), 1);
}

/// The group was disbanded or the person removed, and the letter about it did not reach them.
#[test]
fn those_who_missed_the_end_are_told_again() {
    let (_dir, all, id) = group("missed-end", 3);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    a.leave_group(id).unwrap();
    let lost = queue(a).into_iter().map(|(key, _)| m::seq_of(&key)).collect::<Vec<_>>();
    a.db.write::<_, DbError>(|t| lost.iter().try_for_each(|seq| t.del(&m::out_item(*seq))))
        .unwrap();
    a.live().outbox.clear();
    b.send_text(view(b).id, "есть кто?").unwrap();
    direct(b, a);
    direct(a, b);
    assert_eq!(view(b).standing, Standing::Out);
    // What was not sent to the third is no longer needed.
    assert!(!queue(b).iter().any(|(_, i)| i.message.is_some()));

    // Left and removed the group at once: the leader learns about it anyway.
    let (_dir, all, _) = group("leave-remove", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let at_b = view(b).id;
    b.leave_group(at_b).unwrap();
    b.remove_group(at_b).unwrap();
    direct(b, a);
    assert_eq!(view(a).members.len(), 1);

    // The leader lost the database: the group is gone, and the member learns about it.
    let (_dir, all, _) = group("lost-leader", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let key = m::group(view(a).id);
    a.db.write::<_, DbError>(|t| t.del(&key)).unwrap();
    b.send_text(view(b).id, "ты где?").unwrap();
    direct(b, a);
    direct(a, b);
    assert_eq!(view(b).standing, Standing::Out);
}

/// The member lost the database: letters that came before the new invitation wait for them.
#[test]
fn letters_wait_for_a_member_who_lost_everything() {
    let (_dir, all, id) = group("lost-member", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let key = m::group(view(b).id);
    b.db.write::<_, DbError>(|t| t.del(&key)).unwrap();
    a.send_text(id, "ты тут?").unwrap();
    direct(a, b);
    direct(b, a);
    assert_eq!(last(a).status, MessageStatus::Waiting, "not shown means not confirmed");
    a.invite_to_group(id, 1).unwrap();
    a.send_text(id, "зову снова").unwrap();
    direct(a, b);
    assert_eq!(view(b).standing, Standing::Invited);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    let mut texts = said(b);
    texts.sort();
    assert_eq!(texts, ["Анна: зову снова", "Анна: ты тут?"]);
    assert_eq!(last(a).status, MessageStatus::Delivered);
}

/// Left without having got acquainted: letters that were waiting for the acquaintance will not leave anymore.
#[test]
fn nothing_waits_in_a_group_we_left() {
    let (_dir, all, _) = group("left", 3);
    let (a, b) = (&all[0], &all[1]);
    direct(b, a);
    direct(&all[2], a);
    direct(a, b);
    b.send_text(view(b).id, "зря").unwrap();
    b.remove_message(view(b).id, last(b).seq).unwrap();
    b.send_text(view(b).id, "привет").unwrap();
    assert_eq!((b.db.scan::<Later>(&m::later_all()).unwrap().len(), b.status().waiting), (1, 1));
    b.leave_group(view(b).id).unwrap();
    assert_eq!((b.db.scan::<Later>(&m::later_all()).unwrap().len(), b.status().waiting), (0, 0));
    assert_eq!((last(b).status, last(b).unacked), (MessageStatus::Failed, 0));
}

/// A file was announced, and we have left before it came. Announced again, it must not be taken from the sender by a receipt.
#[test]
fn a_file_of_the_group_we_have_left_stays_with_the_sender() {
    let (_dir, all, _) = group("left-file", 3);
    round(&all);
    round(&all);
    let (b, v) = (&all[1], &all[2]);
    b.send_media(view(b).id, vec![9; 50_000], Kind::Voice { ms: 1 }).unwrap();
    let announce = || {
        let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1 && inbox::owner(v, &r.data).unwrap().is_some());
        v.import_bundle(&bundle(&all)).unwrap();
    };
    announce();
    let uploads = || b.db.scan::<m::Upload>(&m::uploads()).unwrap().len();
    let before = uploads();
    v.leave_group(view(v).id).unwrap();
    // The same letter, in a new envelope and with the list that the sender has by then.
    let again = |epoch| {
        b.db.write::<_, ClientError>(|t| {
            for (key, mut item) in t.scan::<Outgoing>(&m::outbox())? {
                if let Payload::Content { raw, .. } = &mut item.payload {
                    let mut content = Content::decode(raw)?;
                    if let Wire::Group { epoch: of, .. } = &mut content.body {
                        *of += epoch;
                    }
                    *raw = content.encode()?;
                }
                t.put(&key, &Outgoing { envelope: None, relay: None, ..item })?;
            }
            Ok(())
        })
        .unwrap();
        announce();
        direct(v, b);
    };
    again(0);
    // They know of a newer list, and we do not hear them any more.
    v.block_person(&b.fingerprint(), true).unwrap();
    again(5);
    assert!(before > 0 && uploads() == before, "{before}");
    let file = || v.db.scan::<Download>(&m::downloads()).unwrap().pop().map(|(_, d)| d);
    let knows = || {
        let moved = |t: &mut Tx<'_>| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            s.addresses.moved = 0;
            t.put(m::SETTINGS, &s)
        };
        v.db.write::<_, DbError>(moved).unwrap();
        tend(v).unwrap();
        link(v, b).is_some()
    };
    // Put off, it may be asked for as long as the sender keeps it, and then there is nobody to ask.
    let d = Download { created_ms: now_ms() - GIVE_UP_MS + 60_000, ..file().unwrap() };
    v.db.write(|t| t.put(&m::download(d.blob), &d)).unwrap();
    v.hold_file(d.chat, d.message, true).unwrap();
    assert!(knows() && file().unwrap().created_ms == d.created_ms);
    // One that is whole is only being checked and does without the sender. Undone: see what follows.
    let whole = Download { have: vec![true; d.have.len()], ..file().unwrap() };
    let undone = v.db.write(|t| {
        t.put(&m::download(d.blob), &whole)?;
        v.erase(t, &[d.contact], &mut After::default())?;
        assert!(t.has(&m::download(d.blob))? && !t.has(&m::contact(d.contact))?);
        Err::<(), _>(ClientError::NotFound)
    });
    assert!(undone.is_err());
    let old = Download { created_ms: now_ms() - GIVE_UP_MS - 1, ..file().unwrap() };
    v.db.write(|t| t.put(&m::download(old.blob), &old)).unwrap();
    assert!(!knows() && file().is_none());
    let letter: Message = v.db.get(&m::message(old.chat, old.message)).unwrap().unwrap();
    assert_eq!(letter.status, MessageStatus::Failed);
}

/// The photo of a profile belongs to no group: one that never comes does not keep the connection.
#[test]
fn a_photo_on_its_way_does_not_keep_a_contact() {
    let (_dir, all, _) = group("left-photo", 3);
    round(&all);
    round(&all);
    let (b, v) = (&all[1], &all[2]);
    let c = link(v, b).unwrap();
    v.db.write::<_, ClientError>(|t| {
        let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
        s.addresses.moved = 0;
        t.put(m::SETTINGS, &s)?;
        let file = (Zeroizing::new([1; 32]), 9, Bytes([2; 48]));
        attachments::begin(t, Download::new((c.id, c.id), [3; 16], vec![4], file), false)?;
        Ok(())
    })
    .unwrap();
    v.leave_group(view(v).id).unwrap();
    round(&all);
    assert!(link(v, b).is_none());
}

/// Two copies of one letter: the first came while we were out of the group, the second one after our return.
#[test]
fn a_letter_dropped_while_we_were_out_stays_dropped() {
    let (_dir, all, id) = group("dropped", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    b.leave_group(view(b).id).unwrap();
    a.send_text(id, "без тебя").unwrap();
    let (key, item) = a.db.scan::<Outgoing>(&m::outbox()).unwrap().pop().unwrap();
    direct(a, b);
    round(&all);
    // Also when nothing of the group was to be left here.
    b.remove_group(view(b).id).unwrap();
    a.invite_to_group(id, 1).unwrap();
    round(&all);
    b.join_group(view(b).id, "Борис").unwrap();
    round(&all);
    a.db.write(|t| t.put(&key, &Outgoing { envelope: None, relay: None, ..item })).unwrap();
    a.send_text(id, "с возвращением").unwrap();
    round(&all);
    assert_eq!(said(b), ["Анна: с возвращением"]);
}

/// We have been in this group, and the marks of what came then lie under its number. A new invitation goes with its sender.
#[test]
fn a_second_invitation_goes_and_the_number_stays() {
    let (_dir, all, id) = group("number", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let own = view(b).id;
    b.remove_group(own).unwrap();
    round(&all);
    a.invite_to_group(id, 1).unwrap();
    round(&all);
    assert_eq!((view(b).id, view(b).standing), (own, Standing::Invited));
    b.remove_contact(1).unwrap();
    assert!(b.groups().unwrap().is_empty());
    let kept: Group = b.db.get(&m::group(own)).unwrap().unwrap();
    assert_eq!((kept.standing, kept.shown), (Standing::Out, false));
    // Acquainted again, they may repeat this very invitation.
    let guest = load(a).guests.remove(0);
    assert!(turn(&kept.seat) < turn(&guest.seat));
}

/// The first half of a letter goes with the group. Its mark goes too: invited again, we still get the whole.
#[test]
fn half_a_letter_goes_with_its_mark() {
    let (_dir, all, id) = group("half", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    a.send_text(id, "половина ".repeat(200)).unwrap();
    let mut records = parse_bundle(&a.export_bundle().unwrap()).unwrap();
    records.retain(|r| r.kind == 1);
    let halves = || b.db.scan::<Partial>(&m::partials_all()).unwrap();
    for r in records {
        if halves().is_empty() {
            b.import_bundle(&bundle(&[r])).unwrap();
        }
    }
    let [(_, half)] = &halves()[..] else { panic!("one is on its way") };
    let [(mark, id)] = &half.marks[..] else { panic!("one part has come") };
    assert!(b.db.has(mark).unwrap());
    // Not confirmed yet, it must not be confirmed any more.
    let owes = || b.db.get::<Contact>(&m::contact(1)).unwrap().unwrap().acks;
    b.db.write::<_, DbError>(|t| {
        let mut c = Contact::load(t, 1)?.unwrap();
        c.acks = vec![*id, [7; 16]];
        c.save(t)
    })
    .unwrap();
    b.remove_group(view(b).id).unwrap();
    assert!(halves().is_empty() && !b.db.has(mark).unwrap());
    assert_eq!(owes(), [[7; 16]]);
}

/// Right after a return from a backup no session works yet, but the leader still learns that we have left.
#[test]
fn leaving_right_after_a_return_from_a_backup() {
    let (dir, all, id) = group("left-restored", 3);
    round(&all);
    let (a, b, copy) = (&all[0], &all[1], dir.0.join("copy"));
    assert!(load(a).epoch.abs_diff(now_secs()) < 60, "after an old backup it must not repeat");
    b.export_backup(&copy).unwrap();
    let seed = Seed::from_words(&b.words("x").unwrap()).unwrap();
    let b = Client::restore(&dir.0.join("b2"), "x", &seed, &copy, options(&dir)).unwrap();
    b.remove_group(view(&b).id).unwrap();
    for _ in 0..4 {
        direct(&b, a);
        direct(a, &b);
    }
    let left = a.groups().unwrap().remove(0);
    assert_eq!((left.id, left.members.len()), (id, 2));
}

/// The members also got acquainted personally: what was not sent moves to the new contact whole and without repeats.
#[test]
fn letters_survive_a_change_of_contact() {
    let (_dir, all, _) = group("change", 3);
    round(&all);
    round(&all);
    let (b, v) = (&all[1], &all[2]);
    let old = link(b, v).unwrap().id;
    let long = "слово ".repeat(500);
    // Reactions, one of them taken back, have not gone yet either.
    v.send_text(view(v).id, "оцените").unwrap();
    v.send_text(view(v).id, "и это").unwrap();
    round(&all);
    let rated = b.messages(view(b).id, 2).unwrap();
    b.react(view(b).id, rated[0].seq, "👍").unwrap();
    round(&all);
    b.react(view(b).id, rated[0].seq, "").unwrap();
    b.react(view(b).id, rated[1].seq, "🔥").unwrap();
    b.send_text(view(b).id, "короткое").unwrap();
    b.send_text(view(b).id, long.trim()).unwrap();
    b.send_media(view(b).id, vec![5; 60_000], Kind::Voice { ms: 9 }).unwrap();
    // A short one, a part of a long one and the letter about a file arrived, but the acknowledgements are still on the way.
    let sent = queue(b).into_iter().filter(|(_, i)| i.contact == old && i.message.is_some());
    let mut sent: Vec<_> = sent.map(|(key, _)| m::seq_of(&key)).collect();
    assert!(sent.len() > 5);
    sent.remove(2);
    for seq in sent {
        let (item, _) = b.db.write(|t| outbox::seal(t, seq)).unwrap().unwrap();
        let at_v = link(v, b).unwrap().id;
        let found = inbox::receive(v, at_v, item.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(found, inbox::Found::New);
    }
    assert_eq!(said(v).last().unwrap(), "Борис: файл false");

    let (_, invite) = b.invite("Вера").unwrap();
    v.join(&invite, "Борис").unwrap();
    for _ in 0..5 {
        direct(b, v);
        direct(v, b);
    }
    assert!(link(b, v).unwrap().id > old && link(v, b).unwrap().id > link(v, &all[0]).unwrap().id);
    let got = said(v);
    let count = |what: &str| got.iter().filter(|s| s.contains(what)).count();
    assert_eq!((count("короткое"), count(long.trim()), count("файл true")), (1, 1, 1), "{got:?}");
    let ours = v.messages(view(v).id, 99).unwrap().into_iter().filter(|m| m.outgoing);
    assert_eq!(ours.map(|m| m.reactions.len()).collect::<Vec<_>>(), [0, 1]);
    round(&all);
    assert!(
        b.messages(view(b).id, 3).unwrap().iter().all(|m| m.status == MessageStatus::Delivered)
    );
}

/// Got acquainted twice at once, and the two have different last contacts: the letters still arrive, and a file moves
/// even into the contact with the smaller number.
#[test]
fn twins_do_not_lose_letters() {
    let (_dir, all, _) = group("twins", 3);
    round(&all);
    round(&all);
    let (b, v) = (&all[1], &all[2]);
    let first = (link(b, v).unwrap().id, link(v, b).unwrap().id);
    let (_, invite) = b.invite("Вера").unwrap();
    v.join(&invite, "Борис").unwrap();
    for _ in 0..4 {
        direct(b, v);
        direct(v, b);
    }
    tend(b).unwrap();
    // Vera was left with the previous contact as the last: as if she had made the personal one earlier.
    let second = link(v, b).unwrap();
    v.db.write::<_, ClientError>(|t| {
        t.del(&m::contact(second.id))?;
        let mut early = second.clone();
        early.id = first.1;
        let mut late = Contact::load(t, first.1)?.unwrap();
        late.id = second.id;
        std::mem::swap(&mut early.made, &mut late.made);
        early.save(t)?;
        Ok(late.save(t)?)
    })
    .unwrap();
    v.reread();
    assert!(link(b, v).unwrap().id > first.0);
    v.send_text(view(v).id, "по прежнему").unwrap();
    v.send_media(view(v).id, vec![5; 60_000], Kind::Voice { ms: 9 }).unwrap();
    b.send_media(view(b).id, vec![6; 60_000], Kind::Voice { ms: 9 }).unwrap();
    for _ in 0..4 {
        direct(b, v);
        direct(v, b);
    }
    assert_eq!(said(b).iter().filter(|s| *s == "Вера: по прежнему").count(), 1);
    assert_eq!(said(b).iter().filter(|s| *s == "Вера: файл true").count(), 1);
    assert_eq!(said(v).iter().filter(|s| *s == "Борис: файл true").count(), 1);
}

/// A file of a group is taken from the contact whose session was made last, whatever its number: a late letter from the other
/// one must not lead it back, for there its pieces may never come.
#[test]
fn a_file_is_taken_from_the_latest_session() {
    let (_dir, a, _) = friends("file-session");
    let old = Contact { id: 2, ..contact(&a) };
    let new = Contact { made: old.made + 1, ..contact(&a) };
    let media = |key: u8| Media {
        kind: MediaKind::Photo,
        once: false,
        key: Zeroizing::new([key; 32]),
        size: 9,
        hash: Bytes([7; 48]),
        duration_ms: 0,
        width: 1,
        height: 1,
        name: String::new(),
    };
    let from = |c: &Contact, key, tries| Download {
        contact: c.id,
        chat: 9,
        id: [1; 16],
        seen: vec![1],
        message: 1,
        blob: 1,
        key: media(key).key,
        size: 9,
        hash: Bytes([7; 48]),
        have: vec![false],
        story: false,
        held: false,
        next_ms: 0,
        tries,
        created_ms: 0,
    };
    a.db.write::<_, ClientError>(|t| {
        old.save(t)?;
        new.save(t)?;
        let mut moves = |d, c, key| attachments::redirect(t, d, c, &media(key));
        assert!(moves(from(&old, 2, 0), &new, 1)?);
        assert!(!moves(from(&new, 1, 0), &old, 2)?);
        assert!(moves(from(&new, 1, 1), &old, 2)?, "it was not found there");
        assert!(!moves(from(&new, 1, 1), &new, 1)?);
        assert!(moves(from(&new, 1, 0), &new, 3)?, "a new key");
        Ok(())
    })
    .unwrap();
}

/// Both contacts with one person come back from a copy at the same time, and the two sides finish them in another order: the
/// one the other side will write to is not taken for a spare one.
#[test]
fn a_contact_that_waits_for_the_first_letter_is_no_spare_one() {
    let (dir, all, _) = group("spare", 3);
    round(&all);
    round(&all);
    // If both come back at once, the one with the larger number answers.
    let larger = usize::from(all[1].fingerprint() > all[2].fingerprint());
    let (b, v) = (&all[1 + larger], &all[2 - larger]);
    let hidden = (link(b, v).unwrap().id, link(v, b).unwrap().id);
    let (_, invite) = b.invite("Вера").unwrap();
    v.join(&invite, "Борис").unwrap();
    for _ in 0..4 {
        direct(b, v);
        direct(v, b);
    }
    let own = link(b, v).unwrap().id;
    let copy = dir.0.join("copy");
    b.export_backup(&copy).unwrap();
    let seed = Seed::from_words(&b.words("x").unwrap()).unwrap();
    let b = Client::restore(&dir.0.join("b2"), "x", &seed, &copy, options(&dir)).unwrap();
    let only = |from: &Client, to: &Client, ids: &[u32]| {
        let mut all = parse_bundle(&from.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        all.retain(|r| inbox::owner(to, &r.data).unwrap().is_some_and(|id| ids.contains(&id)));
        to.import_bundle(&bundle(&all)).unwrap();
    };
    let v_own = link(v, &b).unwrap().id;
    assert!(own != hidden.0 && v_own != hidden.1);
    let made =
        || [own, hidden.0].map(|id| b.db.write(|t| Contact::load(t, id)).unwrap().unwrap().made);
    let before = made();
    only(&b, v, &[v_own, hidden.1]);
    only(v, &b, &[own, hidden.0]);
    let latest = before.into_iter().max();
    assert!(
        made().into_iter().all(|now| Some(now) > latest),
        "their answers have made two sessions"
    );
    only(&b, v, &[v_own]);
    only(&b, v, &[hidden.1]);
    assert_eq!(link(v, &b).unwrap().id, hidden.1, "finished last there");
    only(v, &b, &[own]);
    // Moved long ago: what is spare goes at once.
    let clear = || {
        b.db.write::<_, DbError>(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            s.addresses.moved = 0;
            t.put(m::SETTINGS, &s)
        })
        .unwrap();
        tend(&b).unwrap();
    };
    clear();
    assert_eq!(link(&b, v).unwrap().id, own, "the other one waits for their first letter");
    let waits = || b.db.write(|t| Contact::load(t, hidden.0)).unwrap();
    assert!(waits().as_ref().is_some_and(stepped), "they write to it");
    // They begin anew with a letter of long ago: that does not touch it either.
    let kept = v.db.write(|t| Contact::load(t, hidden.1)).unwrap().unwrap();
    let sent = parse_bundle(&v.export_bundle().unwrap()).unwrap();
    let knock = |t: &mut Tx<'_>| crate::backup::knock_again(v, t, &mut kept.clone());
    v.db.write(knock).unwrap();
    let mut new = parse_bundle(&v.export_bundle().unwrap()).unwrap();
    new.retain(|r| r.kind == 1 && sent.iter().all(|old| old.data != r.data));
    assert!(!new.is_empty());
    b.import_bundle(&bundle(&new)).unwrap();
    assert!(waits().as_ref().is_some_and(stepped), "it has not begun anew");
    v.db.write(|t| kept.save(t)).unwrap();
    // Not before two months are over: whoever begins anew throws the session away that they hold.
    let pass = |days| {
        b.db.write::<_, DbError>(|t| {
            let mut c = Contact::load(t, hidden.0)?.unwrap();
            c.created_day -= days;
            c.save(t)
        })
        .unwrap();
        crate::places::renew(&b, today()).unwrap();
        clear();
    };
    pass(PROOF_DAYS);
    assert!(waits().as_ref().is_some_and(stepped));
    // Its first letter comes at last, later than the session of another one was made: that one stays in use.
    let made = waits().unwrap().made;
    let set = |id, made| {
        b.db.write::<_, DbError>(|t| Contact { made, ..Contact::load(t, id)?.unwrap() }.save(t))
    };
    set(own, made + 1).unwrap();
    let late = b.db.write(|t| Contact::load(t, hidden.0)).unwrap();
    only(v, &b, &[hidden.0]);
    assert!(matches!(waits().unwrap().stage, Stage::Active));
    assert_eq!(link(&b, v).unwrap().id, own);
    b.db.write(|t| late.clone().unwrap().save(t)).unwrap();
    pass(1);
    assert!(waits().is_none());
    // Without our last step they have nothing to write with: it goes at once, whenever its session was made.
    let mut bare = Contact { made: u64::MAX, created_day: today(), ..late.unwrap() };
    let Stage::Invited { answered, .. } = &mut bare.stage else { panic!() };
    *answered = None;
    b.db.write(|t| bare.save(t)).unwrap();
    clear();
    assert!(waits().is_none());
}

/// They have asked for an acquaintance while ours was under way, and the request comes after our last step: they may be
/// writing to the contact already.
#[test]
fn a_late_request_does_not_undo_an_acquaintance() {
    let (_dir, all, _) = group("late-request", 3);
    round(&all);
    round(&all);
    let (small, big) = if all[1].fingerprint() < all[2].fingerprint() { (1, 2) } else { (2, 1) };
    let (small, big) = (&all[small], big);
    let peer = all[big].fingerprint();
    let of = || {
        let mut all = small.db.write(|t| everyone(t)).unwrap();
        all.retain(|c| c.peer == Some(peer));
        all
    };
    let [mut c] = <[_; 1]>::try_from(of()).ok().unwrap();
    let id = c.id;
    small
        .db
        .write::<_, ClientError>(|t| {
            let prekey = Prekey::inviter(&small.identity, now_secs())?;
            let secret = Default::default();
            c.stage = Stage::Invited { secret, prekey, answered: Some(h384(&[])) };
            Ok(c.save(t)?)
        })
        .unwrap();
    let invite = Zeroizing::new(Vec::new());
    let mut kept = None;
    for _ in 0..3 {
        change(small, |g| g.asks.clear());
        forge(&all[0], small, Affair::Introduce { peer, invite: invite.clone() });
        let (old, new): (Vec<_>, Vec<_>) = of().into_iter().partition(stepped);
        assert_eq!((old.len(), new.len(), old[0].id), (1, 1, id));
        // Another one each time would make void what is on its way.
        assert_eq!(*kept.get_or_insert(new[0].id), new[0].id);
        // Through the other leaders goes the one that they can still answer.
        assert_eq!(pending(&of(), &peer).unwrap().id, new[0].id);
    }
}

/// Whoever does not know the password cannot answer an invitation that was hidden, nor learn of it.
#[test]
fn a_hidden_invitation_is_not_there() {
    let (_dir, all) = company("hidden-invitation", 2);
    let id = all[0].create_group("Поход", "Аня").unwrap();
    all[0].invite_to_group(id, 1).unwrap();
    carry(&all[0], &all[1]);
    let theirs = view(&all[1]).id;
    all[1].hide(theirs, "тихий омут").unwrap();
    let before = crate::testkit::outbox(&all[1]).len();
    assert_eq!(all[1].join_group(theirs, "Bob"), Err(ClientError::NotFound));
    assert_eq!(all[1].leave_group(theirs), Err(ClientError::NotFound));
    assert_eq!(all[1].decline_group(theirs), Err(ClientError::NotFound));
    assert_eq!(crate::testkit::outbox(&all[1]).len(), before);
    all[1].reveal("тихий омут").unwrap();
    all[1].join_group(theirs, "Bob").unwrap();
    all[1].conceal();
    all[1].drop_hidden(&all[1].veiled().unwrap()).unwrap();
    assert!(!all[1].reveal("тихий омут").unwrap());
}

/// Without a name in it anybody would guess that there is somebody hidden.
#[test]
fn an_invitation_is_in_sight_only_with_the_one_who_sent_it() {
    let (_dir, all) = company("hidden-leader", 2);
    let (a, b) = (&all[0], &all[1]);
    let none = || b.groups().unwrap().is_empty();
    let there = || {
        let g = view(b);
        let hidden = b.contacts().unwrap()[0].hidden;
        (g.standing, g.leader.as_str(), g.hidden) == (Standing::Invited, "Анна", hidden)
    };
    let id = a.create_group("Поход", "Аня").unwrap();
    let again = || {
        a.remove_member(id, &b.fingerprint()).unwrap();
        carry(a, b);
        a.invite_to_group(id, 1).unwrap();
        carry(a, b);
    };
    a.invite_to_group(id, 1).unwrap();
    carry(a, b);
    assert!(there());
    b.hide(1, "тихий омут").unwrap();
    assert!(none() && b.reveal("тихий омут").unwrap() && there());
    let number = view(b).id;
    b.conceal();
    let refused = Some(ClientError::NotFound);
    assert_eq!(
        (b.join_group(number, "Bob").err(), b.decline_group(number).err()),
        (refused, refused)
    );
    again();
    assert!(none() && b.reveal("тихий омут").unwrap() && there());
    again();
    assert!(there());
    // Accepted, taken back and sent again before we knew who else is there.
    b.join_group(view(b).id, "Bob").unwrap();
    assert_eq!((view(b).standing, view(b).hidden), (Standing::Agreed, true));
    b.conceal();
    assert!(none(), "the group stays with the chat");
    a.remove_member(id, &b.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    carry(a, b);
    assert!(none() && b.my_name().unwrap().is_none());
    assert!(b.reveal("тихий омут").unwrap() && there());
    // It goes with the one it is from, and nothing keeps them.
    assert!(b.shared_groups(1).unwrap().is_empty());
    b.remove_contact(1).unwrap();
    assert!(none() && b.db.scan::<Group>(&m::groups()).unwrap().is_empty());
    assert!(b.db.scan::<Contact>(&m::contacts()).unwrap().is_empty());
}

/// The answer goes through the newest contact of the leader, so that one stays for it even when its chat is deleted.
#[test]
fn an_invitation_is_answered_through_a_deleted_twin() {
    let (_dir, all) = company("twin-invitation", 2);
    let (a, b) = (&all[0], &all[1]);
    let twin = b.join(&a.invite("Боб").unwrap().1, "Анна два").unwrap();
    for _ in 0..4 {
        carry(b, a);
        carry(a, b);
    }
    let id = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(id, 1).unwrap();
    carry(a, b);
    assert!(b.shared_groups(twin).unwrap().is_empty(), "we are not in the group yet");
    b.remove_contact(twin).unwrap();
    b.join_group(view(b).id, "Bob").unwrap();
    round(&all);
    round(&all);
    assert_eq!((view(b).standing, view(a).members.len()), (Standing::Member, 2));
}

/// The leader learns that we have left, and a letter on its way from them shows nothing in the open list.
#[test]
fn deleting_what_is_hidden_tells_the_leader_and_brings_nobody_back() {
    for turned in [false, true] {
        let (_dir, all, id) = group(&format!("hidden-both-{turned}"), 2);
        let (a, b) = (&all[0], &all[1]);
        round(&all);
        let mut chats = vec![1, view(b).id];
        chats.iter().for_each(|chat| b.hide(*chat, "тихий омут").unwrap());
        if turned {
            chats.reverse();
        }
        a.send_text(1, "ты где?").unwrap();
        b.drop_hidden(&chats).unwrap();
        b.drop_hidden(&b.veiled().unwrap()).unwrap();
        carry(a, b);
        assert!(b.contacts().unwrap().is_empty() && b.groups().unwrap().is_empty());
        carry(b, a);
        assert_eq!((view(a).id, view(a).members.len()), (id, 1));
    }
}

/// A member whom only the hidden group still needs goes with the group, also on a day when our address has moved already.
#[test]
fn deleting_what_is_hidden_leaves_no_member_behind() {
    let (_dir, all, _) = group("hidden-member", 3);
    round(&all);
    let b = &all[1];
    let member = link(b, &all[2]).unwrap().id;
    b.verify(member, true, Vec::new()).ok();
    b.show_contact(member).unwrap();
    let chats = vec![member, view(b).id];
    chats.iter().for_each(|chat| b.hide(*chat, "тихий омут").unwrap());
    b.drop_hidden(&chats).unwrap();
    assert!(b.db.get::<Contact>(&m::contact(member)).unwrap().is_none());
}

/// Agreed, but the list has not come, and the leader is deleted: a new invitation does not take the group out of sight.
#[test]
fn an_agreed_group_stays_when_its_deleted_leader_invites_again() {
    let (_dir, all, id) = group("agreed-again", 2);
    let (a, b) = (&all[0], &all[1]);
    b.remove_contact(1).unwrap();
    a.remove_member(id, &b.fingerprint()).unwrap();
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    assert_eq!(view(b).standing, Standing::Agreed);
    round(&all);
    assert_eq!((view(b).standing, view(a).members.len()), (Standing::Member, 2));
}

/// Hidden by hand and taken back, an invitation leaves only its mark, and that one can be deleted as well.
#[test]
fn the_mark_of_an_invitation_can_be_deleted() {
    let (_dir, all) = company("hidden-mark", 2);
    let (a, b) = (&all[0], &all[1]);
    let id = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(id, 1).unwrap();
    carry(a, b);
    b.hide(view(b).id, "тихий омут").unwrap();
    a.remove_member(id, &b.fingerprint()).unwrap();
    carry(a, b);
    let again = || {
        a.invite_to_group(id, 1).unwrap();
        carry(a, b);
        let seen = b.groups().unwrap().len();
        a.remove_member(id, &b.fingerprint()).unwrap();
        carry(a, b);
        seen
    };
    assert_eq!(again(), 0);
    b.drop_hidden(&b.veiled().unwrap()).unwrap();
    assert!(!b.reveal("тихий омут").unwrap());
    assert_eq!(again(), 1);
}

/// Its names and letters are ours already: an invitation back neither takes it away nor opens it.
#[test]
fn a_group_we_were_in_stays_where_it_is() {
    let (_dir, all, id) = group("hidden-back", 2);
    let (a, b) = (&all[0], &all[1]);
    round(&all);
    b.hide(1, "тихий омут").unwrap();
    let again = || {
        a.remove_member(id, &b.fingerprint()).unwrap();
        carry(a, b);
        a.invite_to_group(id, 1).unwrap();
        carry(a, b);
    };
    again();
    assert_eq!((view(b).standing, view(b).leader.as_str()), (Standing::Invited, "Аня"));
    b.hide(view(b).id, "свой омут").unwrap();
    assert!(b.reveal("тихий омут").unwrap());
    again();
    assert!(b.groups().unwrap().is_empty() && b.reveal("свой омут").unwrap());
    assert_eq!(view(b).standing, Standing::Invited);
}

/// The sender chooses the id of a letter, and a member may take one that somebody else has already used.
#[test]
fn a_letter_does_not_answer_for_another_with_its_id() {
    let (_dir, all, _) = group("same-id", 4);
    round(&all);
    round(&all);
    let [a, bad, r, v] = &all[..] else { panic!() };
    a.send_text(view(a).id, "в семь?").unwrap();
    direct(a, bad);
    direct(a, r);
    // The twin comes to `v` first.
    let (g, id) = (load(bad), last(bad).id);
    let text = Wire::Text { part: 0, parts: 1, bytes: "в пять!".into() };
    let twin = Wire::Group { group: g.group, epoch: g.epoch, list: g.list, body: Box::new(text) };
    let (to, mark) = (link(bad, v).unwrap().id, Mark { id, ..bad.mark(g.id).unwrap() });
    bad.db.write(|t| bad.enqueue_as(t, to, vec![twin], &mark)).unwrap();
    direct(bad, v);
    assert_eq!(last(v).body, Body::Text("в пять!".into()));
    let seq = last(r).seq;
    r.answer_text(view(r).id, Some(seq), "приду").unwrap();
    r.react(view(r).id, seq, "👍").unwrap();
    round(&all);
    let got = v.messages(view(v).id, 9).unwrap();
    let find = |text: &str| got.iter().find(|m| m.body == Body::Text(text.into())).unwrap();
    let quote = find("приду").quote.as_ref().unwrap();
    assert_eq!(quote.body, Body::Text("в семь?".into()));
    assert_eq!((find("в семь?").reactions.len(), find("в пять!").reactions.len()), (1, 0));
    v.react(view(v).id, find("в семь?").seq, "🔥").unwrap();
    round(&all);
    assert_eq!(last(a).body, Body::Text("приду".into()));
    let ours = a.messages(view(a).id, 9).unwrap().into_iter().find(|m| m.outgoing).unwrap();
    assert_eq!(ours.reactions.len(), 2);

    // Anybody pins a letter, the others see who, and anybody takes it off.
    r.pin_letter(view(r).id, seq, true).unwrap();
    round(&all);
    let top = v.pinned(view(v).id).unwrap();
    assert_eq!((top.len(), &top[0].body), (1, &Body::Text("в семь?".into())));
    let who = last(v).from.unwrap();
    assert_eq!((who.0, last(v).outgoing), (r.fingerprint(), false));
    assert!(
        !who.1.is_empty()
            && matches!(last(v).body, Body::Pinned { seq, on: true } if seq == top[0].seq)
    );
    v.pin_letter(view(v).id, top[0].seq, false).unwrap();
    round(&all);
    assert!(matches!(
        last(r),
        Message { outgoing: false, body: Body::Pinned { on: false, .. }, .. }
    ));
    assert!(all.iter().all(|c| c.pinned(view(c).id).unwrap().is_empty()));
}

/// Whoever has no name anywhere yet is called the same way in every place, and a name that was only ours goes with the chat.
#[test]
fn those_without_a_name_have_a_stand_in() {
    let (_dir, all) = company("nameless", 2);
    let (a, b) = (&all[0], &all[1]);
    let name = |c: &Client, name: &str| crate::testkit::change(c, |c| c.name = name.into());
    name(a, "");
    name(b, "");
    let id = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(id, 1).unwrap();
    carry(a, b);
    assert_eq!((view(b).leader.as_str(), view(a).invited[0].name.as_str()), ("? 1", "? 1"));
    name(b, "Анька с работы");
    assert_eq!(view(b).leader, "Анька с работы");
    // Deleted here before they have answered: the contact stays for the group.
    name(a, "Борис Долги");
    a.remove_contact(1).unwrap();
    assert_eq!(crate::testkit::contact(a).name, "");
    // They may put any sign into their name, but nobody sees one that is ours: it would look like a checked code.
    b.join_group(view(b).id, "Борис 🔒").unwrap();
    carry(b, a);
    assert!(view(a).members.iter().any(|e| e.name == "Борис"));
    a.remove_contact(1).unwrap();
    assert_eq!(crate::testkit::contact(a).name, "Борис");
}

/// Two who do not know each other yet have come into two groups at once.
#[test]
fn members_of_two_groups_meet_once() {
    let (_dir, all) = company("two-groups", 3);
    let groups = ["Поход", "Дача"].map(|name| all[0].create_group(name, "Аня").unwrap());
    for (n, other) in all.iter().enumerate().skip(1) {
        groups.iter().for_each(|g| all[0].invite_to_group(*g, n as u32).unwrap());
        carry(&all[0], other);
        let theirs = other.groups().unwrap();
        assert_eq!(theirs.len(), 2);
        // Nothing is left of such a name without our signs, and the two are introduced to each other all the same.
        let name = ["", "✔\u{fe0e}", "🔒\u{fe0f}\u{fe0f}"][n];
        theirs.iter().for_each(|g| other.join_group(g.id, name).unwrap());
    }
    for _ in 0..4 {
        round(&all);
    }
    for (one, two) in [(1, 2), (2, 1)] {
        let peer = all[two].fingerprint();
        let known = all[one].db.scan::<Contact>(&m::contacts()).unwrap();
        assert_eq!(known.iter().filter(|(_, c)| c.peer == Some(peer)).count(), 1);
        assert!(link(&all[one], &all[two]).is_some());
    }
    // One of them has lost the other, and both groups notice it at the same moment.
    let small = if all[1].fingerprint() < all[2].fingerprint() { 1 } else { 2 };
    let (one, peer) = (&all[small], all[3 - small].fingerprint());
    let id = link(one, &all[3 - small]).unwrap().id;
    one.db.write(|t| one.erase(t, &[id], &mut After::default())).unwrap();
    tend(one).unwrap();
    let known = one.db.scan::<Contact>(&m::contacts()).unwrap();
    assert_eq!(known.iter().filter(|(_, c)| c.peer == Some(peer)).count(), 1);
}

/// They share two groups, and the leader of one is away: the other introduces them with the same invitation.
#[test]
fn every_leader_they_share_introduces_them() {
    let (_dir, all) = company("two-leaders", 4);
    let [a, b, c, d] = &all[..] else { panic!() };
    for (who, name) in [(b, "Борис"), (c, "Вера")] {
        let (_, link) = d.invite(name).unwrap();
        who.join(&link, "Глеб").unwrap();
        for _ in 0..4 {
            carry(d, who);
            carry(who, d);
        }
    }
    for leader in [a, d] {
        let id = leader.create_group("Поход", "Ведущий").unwrap();
        for (who, name) in [(b, "Борис"), (c, "Вера")] {
            leader.invite_to_group(id, link(leader, who).unwrap().id).unwrap();
            carry(leader, who);
            let theirs = who.groups().unwrap();
            let asked = theirs.iter().find(|g| g.standing == Standing::Invited).unwrap().id;
            who.join_group(asked, name).unwrap();
        }
    }
    round(&all);
    let (one, two) = if b.fingerprint() < c.fingerprint() { (b, c) } else { (c, b) };
    let old = link(one, two).unwrap().id;
    for leader in [a, d] {
        one.db.write(|t| one.erase(t, &[old], &mut After::default())).unwrap();
        let met = one.db.scan::<Contact>(&m::contacts()).unwrap();
        let again = met.iter().find(|(_, c)| c.peer == Some(two.fingerprint())).map(|(_, c)| c.id);
        one.db.write(|t| one.erase(t, again.as_slice(), &mut After::default())).unwrap();
        // A day later.
        let forget = |t: &mut Tx<'_>| {
            super::all(t)?.into_iter().try_for_each(|g| Group { asks: Vec::new(), ..g }.save(t))?;
            Ok::<_, ClientError>(())
        };
        two.db.write(forget).unwrap();
        tend(one).unwrap();
        for _ in 0..3 {
            round(&[one.clone(), leader.clone(), two.clone()]);
        }
        assert!(link(one, two).is_some());
    }
    // The list of the second group comes when the invitation has gone through the first leader already.
    let known = link(one, two).unwrap().id;
    one.db.write(|t| one.erase(t, &[known], &mut After::default())).unwrap();
    let groups = one.db.write(|t| super::all(t)).unwrap();
    let [first, second] = &groups[..] else { panic!() };
    let stand = |standing| {
        one.db.write(|t| Group { standing, ..second.clone() }.save(t)).unwrap();
        tend(one).unwrap();
        let of = |g: &Group| {
            let boss = partner(&one.db.write(|t| everyone(t))?, &g.leader).unwrap().id;
            let all = one.db.write(|t| outbox::of(one, t, boss))?;
            let invites = all.iter().filter_map(|(_, i)| match about(i) {
                Some(Affair::Introduce { peer, invite }) if peer == two.fingerprint() => {
                    Some(invite)
                }
                _ => None,
            });
            Ok::<_, ClientError>(invites.collect::<Vec<_>>())
        };
        (of(first).unwrap(), of(second).unwrap())
    };
    let (sent, none) = stand(Standing::Invited);
    assert_eq!((sent.len(), none.len()), (1, 0));
    assert_eq!(stand(Standing::Member), (sent.clone(), sent.clone()));
    assert_eq!(stand(Standing::Member), (sent.clone(), sent), "and only once");
}

/// The leader cannot force us to get acquainted again endlessly.
#[test]
fn introductions_are_not_repeated_on_demand() {
    let (_dir, all, _) = group("flood", 3);
    round(&all);
    round(&all);
    let (small, big) = if all[1].fingerprint() < all[2].fingerprint() { (1, 2) } else { (2, 1) };
    let (small, big) = (&all[small], &all[big]);
    let contacts = |c: &Client| c.db.scan::<Contact>(&m::contacts()).unwrap().len();
    let before = contacts(big);
    for _ in 0..3 {
        let place = Place { number: 0, ..link(big, small).unwrap().place };
        let invite = Invite::new(small.fingerprint(), today(), place).unwrap();
        forge(&all[0], big, Affair::Introduce { peer: small.fingerprint(), invite: invite.raw() });
    }
    assert_eq!(contacts(big), before);
    // After a day it is allowed, but again once. An erased acquaintance leaves no traces.
    change(big, |g| g.asks.clear());
    let keys = |c: &Client| c.db.scan::<u32>(&m::joined_all()).unwrap().len();
    let used = keys(big);
    for _ in 0..2 {
        let place = Place { number: 0, ..link(big, small).unwrap().place };
        let invite = Invite::new(small.fingerprint(), today(), place).unwrap();
        forge(&all[0], big, Affair::Introduce { peer: small.fingerprint(), invite: invite.raw() });
    }
    assert_eq!((contacts(big), keys(big)), (before + 1, used + 1));
    let id = pending(&big.db.write(|t| everyone(t)).unwrap(), &small.fingerprint()).unwrap().id;
    big.db.write(|t| big.erase(t, &[id], &mut After::default())).unwrap();
    assert_eq!(keys(big), used);
}

#[test]
fn everyone_in_the_group_sees_a_reaction() {
    let (_dir, all, id) = group("group-react", 3);
    round(&all);
    round(&all);
    all[1].send_text(view(&all[1]).id, "кто берёт палатку?").unwrap();
    round(&all);
    all[2].react(view(&all[2]).id, last(&all[2]).seq, "👍").unwrap();
    all[0].react(id, last(&all[0]).seq, "👍").unwrap();
    round(&all);
    for (n, c) in all.iter().enumerate() {
        let r = &last(c).reactions;
        assert_eq!((r.len(), r[0].count, r[0].mine), (1, 2, n != 1), "{n}");
    }
    all[1].leave_group(view(&all[1]).id).unwrap();
    let late = all[1].react(view(&all[1]).id, last(&all[1]).seq, "👍");
    assert_eq!(late, Err(ClientError::NotFound));
}

#[test]
fn everyone_in_the_group_ticks_the_same_list() {
    let (_dir, all, id) = group("group-list", 3);
    round(&all);
    round(&all);
    let list = crate::model::Checklist {
        title: "Берём".into(),
        points: ["палатку", "котёл"].map(Into::into).into(),
    };
    all[1].send_list(view(&all[1]).id, None, &list).unwrap();
    round(&all);
    assert_eq!(said(&all[2]).last().unwrap(), "Борис: Берём\nпалатку\nкотёл");
    let tick = |n: usize, point, on| {
        let c = &all[n];
        c.tick(view(c).id, last(c).seq, point, on).unwrap();
        round(&all);
    };
    tick(2, 0, true);
    tick(0, 0, true);
    tick(0, 1, true);
    tick(2, 0, false);
    tick(2, 1, true);
    let ticks = |n: usize| {
        let who = |t: crate::model::Ticked| {
            let known = t.contact.is_some();
            (if t.mine { "я".into() } else { t.name }, known, t.marks)
        };
        last(&all[n]).ticks.into_iter().map(who).collect::<Vec<_>>()
    };
    let name = |n: usize| all[0].contacts().unwrap()[n].name.clone();
    assert_eq!(ticks(0), [("я".into(), false, 3), (name(1), true, 2)]);
    assert_eq!(ticks(1), [("Анна".into(), true, 3), ("Вера".into(), false, 2)]);
    // Whoever has left does not take along what is done.
    let list = last(&all[0]).seq;
    all[2].leave_group(view(&all[2]).id).unwrap();
    round(&all);
    let kept = all[0].letters(id, [list]).unwrap().remove(0).ticks;
    assert_eq!(kept.iter().map(|t| (t.mine, t.marks)).collect::<Vec<_>>(), [(true, 3), (false, 2)]);
    assert!(!kept[1].name.is_empty());
}

/// The copy was made before the invitation, or after an earlier parting: the group is not there or is long over,
/// and the leader goes on counting them in. They have to be asked again, without anybody's help.
#[test]
fn a_member_back_from_an_old_copy_is_invited_again() {
    for parted in [false, true] {
        let (dir, all) = company(&format!("old-copy-{parted}"), 2);
        let (a, b, copy) = (&all[0], &all[1], dir.0.join("copy"));
        let id = a.create_group("Поход", "Аня").unwrap();
        let join = || {
            a.invite_to_group(id, 1).unwrap();
            round(&all);
            b.join_group(view(b).id, "Борис").unwrap();
            round(&all);
            assert_eq!(view(b).standing, Standing::Member);
        };
        if parted {
            join();
            b.leave_group(view(b).id).unwrap();
            round(&all);
        }
        b.export_backup(&copy).unwrap();
        join();
        let seed = Seed::from_words(&b.words("x").unwrap()).unwrap();
        let b = Client::restore(&dir.0.join("b2"), "x", &seed, &copy, options(&dir)).unwrap();
        for _ in 0..5 {
            direct(&b, a);
            direct(a, &b);
        }
        assert_eq!(view(&b).standing, Standing::Invited);
        b.join_group(view(&b).id, "Борис").unwrap();
        for _ in 0..4 {
            direct(&b, a);
            direct(a, &b);
        }
        assert_eq!((view(&b).standing, view(&b).members.len()), (Standing::Member, 2));
        assert_eq!(view(a).members.len(), 2, "it is the same person");
    }
}

/// Before they have agreed again the list would be thrown away there and still be confirmed. And they may say it again while
/// it is on its way.
#[test]
fn whoever_is_asked_again_gets_one_list_after_the_answer() {
    let (_dir, all, _) = group("asked-again", 2);
    round(&all);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let (at_b, at_a) = (link(b, a).unwrap().id, link(a, b).unwrap());
    let lists = || {
        let mut all = queue(a);
        all.retain(|(_, i)| kind(i) == Some(ROSTER));
        all.into_iter().map(|(seq, _)| seq).collect::<Vec<_>>()
    };
    let mut g = load(a);
    g.guests[0].told = 0;
    a.db.write::<_, DbError>(|t| g.save(t)).unwrap();
    tend(a).unwrap();
    assert!(!lists().is_empty(), "one from before");
    a.db.write(|t| remind_again(a, t, &at_a, &mut After::default())).unwrap();
    tend(a).unwrap();
    assert!(lists().is_empty());
    let agree = || {
        let answer = Affair::Accept { seat: load(b).seat, name: "Боря".into() };
        b.db.write(|t| say(b, t, at_b, &load(b), answer)).unwrap();
        direct(b, a);
    };
    agree();
    let list = lists();
    assert!(!list.is_empty());
    agree();
    assert_eq!(lists(), list);
    // The question has run out on its way: they say nothing, and without the list would write to whoever is removed.
    let ask = |i: &Outgoing| matches!(about(i), Some(Affair::Invite { .. }));
    a.db.write::<_, ClientError>(|t| {
        remind_again(a, t, &at_a, &mut After::default())?;
        cancel(a, t, at_a.id, ask).map(drop)
    })
    .unwrap();
    tend(a).unwrap();
    let list = lists();
    assert!(!list.is_empty());
    tend(a).unwrap();
    assert_eq!(lists(), list);
    agree();
    assert!(
        !lists().is_empty() && lists().iter().all(|seq| !list.contains(seq)),
        "thrown away there"
    );
    // Too often for a new list to everybody: theirs goes at once all the same.
    a.db.write(|t| remind_again(a, t, &at_a, &mut After::default())).unwrap();
    After { caught_up: vec![load(a).id], ..After::default() }.done(a);
    change(b, |g| {
        let newer = turn(&g.seat) + 1;
        g.seat[..4].copy_from_slice(&newer.to_be_bytes());
    });
    assert!(lists().is_empty());
    agree();
    assert!(!lists().is_empty());
}

/// A group we were in keeps what was being written there, whatever we answer to a new invitation.
#[test]
fn a_draft_outlives_a_declined_invitation() {
    let (_dir, all, id) = group("declined-draft", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    let at_b = view(b).id;
    b.set_draft(at_b, "не дописано").unwrap();
    a.send_text(id, "раз").unwrap();
    a.send_text(id, "два").unwrap();
    round(&all);
    b.leave_group(at_b).unwrap();
    round(&all);
    a.invite_to_group(id, 1).unwrap();
    round(&all);
    assert_eq!((view(b).standing, view(b).unread), (Standing::Invited, 3));
    let two: Vec<u64> = b.messages(at_b, 2).unwrap().iter().map(|m| m.seq).collect();
    b.mark_read(at_b, two[0], two[1], &HashSet::from([two[0]])).unwrap();
    assert_eq!(view(b).unread, 2, "the last letter and the invitation");
    assert!(b.newest(at_b).unwrap().is_none(), "the news is the invitation");
    assert!(!b.decline_group(at_b).unwrap());
    assert_eq!(view(b).unread, 1, "it is answered, and the letter still waits");
    assert_eq!(b.draft(at_b).unwrap().text, "не дописано");
    // Deleted, it does not come back by a refusal or because the leader has changed their mind.
    for ours in [true, false] {
        b.remove_group(at_b).unwrap();
        round(&all);
        a.invite_to_group(id, 1).unwrap();
        round(&all);
        assert_eq!(view(b).standing, Standing::Invited);
        if ours {
            assert!(b.decline_group(at_b).unwrap());
        } else {
            a.remove_member(id, &b.fingerprint()).unwrap();
            round(&all);
        }
        assert!(b.groups().unwrap().is_empty());
        if ours {
            round(&all);
            a.invite_to_group(id, 1).unwrap();
            round(&all);
        }
    }
}

/// Neither the leader nor those who come back from a copy lose what is needed later.
#[test]
fn what_a_copy_brings_back_is_not_thrown_away() {
    let (_dir, all, id) = group("kept", 3);
    round(&all);
    round(&all);
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    let peer = c.fingerprint();
    // An introduction that has come before the invitation waits for it, but only from the leader.
    let gone = load(b);
    b.db.write::<_, DbError>(|t| t.del(&m::group(gone.id))).unwrap();
    let wire = |by: &[u8]| Affair::Introduce { peer, invite: Zeroizing::new(by.to_vec()) };
    let held = |from: &Client| {
        let from = link(b, from).unwrap();
        b.db.write(|t| early(b, t, &from, &Wire::Affair(gone.group, wire(&[])))).unwrap()
    };
    assert_eq!((held(a), held(c)), (true, false));
    // Nor is a letter lost by whose list we are in again, though the copy knows only of the parting.
    let mut out = gone.clone();
    out.standing = Standing::Out;
    b.db.write::<_, DbError>(|t| out.save(t)).unwrap();
    let waits = |epoch| {
        let body = Box::new(Wire::Unknown);
        let wire = Wire::Group { group: gone.group, epoch, list: gone.list, body };
        let from = link(b, c).unwrap();
        b.db.write(|t| early(b, t, &from, &wire)).unwrap()
    };
    assert_eq!((waits(gone.epoch), waits(gone.epoch + 1)), (false, true));
    assert_eq!((held(a), held(c)), (true, false));
    b.db.write::<_, DbError>(|t| gone.save(t)).unwrap();
    // A contact restored from a copy is no unfinished introduction: its letters wait there.
    let mut old = link(b, c).unwrap();
    let secret = Zeroizing::new([0; 32]);
    (old.stage, old.hidden) = (Stage::Joining { secret, inviter: peer, pending: None }, true);
    assert!(pending(&[old.clone()], &peer).is_some());
    old.restored = true;
    assert!(pending(&[old], &peer).is_none());
    // Taken out once more after a return from a copy: the older news of it does not count.
    a.remove_member(id, &peer).unwrap();
    change(a, |g| g.guests.iter_mut().for_each(|x| x.seat[0] ^= 0x80));
    let leaves = || {
        let leave = |x: &Affair| matches!(x, Affair::Leave { .. });
        let (to, group) = (link(a, c).unwrap().id, load(a).group);
        let found = queue(a).into_iter().filter(|(_, o)| {
            o.contact == to && affair_of(o).is_some_and(|(of, x)| of == group && leave(&x))
        });
        found.count()
    };
    let before = leaves();
    let to = link(a, c).unwrap();
    for _ in 0..2 {
        a.db.write(|t| remind(a, t, &to, &load(a))).unwrap();
        assert_eq!(leaves(), before + 1);
    }
}

/// The introduction of a third one is still in the queue when the second comes back and does not know the group.
#[test]
fn a_waiting_introduction_does_not_replace_the_invitation() {
    let (dir, all) = company("old-copy-introduced", 3);
    let (a, b, c, copy) = (&all[0], &all[1], &all[2], dir.0.join("copy"));
    b.export_backup(&copy).unwrap();
    let id = a.create_group("Поход", "Аня").unwrap();
    for (n, who, name) in [(1, b, "Борис"), (2, c, "Вера")] {
        let pair = [a.clone(), who.clone()];
        a.invite_to_group(id, n).unwrap();
        round(&pair);
        who.join_group(view(who).id, name).unwrap();
        round(&pair);
    }
    // Which of the two begins depends on their numbers.
    let invite = Zeroizing::new(Vec::new());
    let affair = Affair::Introduce { peer: c.fingerprint(), invite };
    a.db.write(|t| say(a, t, 1, &load(a), affair)).unwrap();
    let seed = Seed::from_words(&b.words("x").unwrap()).unwrap();
    let b = Client::restore(&dir.0.join("b2"), "x", &seed, &copy, options(&dir)).unwrap();
    for _ in 0..5 {
        direct(&b, a);
        direct(a, &b);
    }
    assert_eq!(view(&b).standing, Standing::Invited);
}

/// The leader came back from a copy. One of the members in it may have been removed since.
#[test]
fn nobody_is_introduced_before_the_list_has_been_looked_through() {
    let (dir, all, id) = group("unsure-introduced", 3);
    round(&all);
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    let invite = || Zeroizing::new(vec![1; 200]);
    let to_them = |c: &Client| {
        queue(c).iter().filter(|(_, i)| i.contact == 2 && introduces_somebody(i)).count()
    };
    let affair = Affair::Introduce { peer: b.fingerprint(), invite: invite() };
    a.db.write(|t| say(a, t, 2, &load(a), affair)).unwrap();
    assert_eq!(to_them(a), 1);
    let copy = dir.0.join("copy");
    a.export_backup(&copy).unwrap();
    let seed = Seed::from_words(&a.words("x").unwrap()).unwrap();
    let a = Client::restore(&dir.0.join("a2"), "x", &seed, &copy, options(&dir)).unwrap();
    assert!(load(&a).unsure && to_them(&a) == 0, "nor does one come with the copy");
    for _ in 0..3 {
        for x in [b, c] {
            direct(&a, x);
            direct(x, &a);
        }
    }
    forge(b, &a, Affair::Introduce { peer: c.fingerprint(), invite: invite() });
    assert_eq!(to_them(&a), 0);
    a.confirm_group(id).unwrap();
    forge(b, &a, Affair::Introduce { peer: c.fingerprint(), invite: invite() });
    assert_eq!(to_them(&a), 1);
}

/// In the copy a member is removed, and after it they were invited again: only the leader can tell, and looks first.
#[test]
fn nobody_is_sent_away_before_the_list_has_been_looked_through() {
    let (dir, all, id) = group("unsure-removed", 3);
    round(&all);
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    a.remove_member(id, &b.fingerprint()).unwrap();
    round(&all);
    assert_eq!(view(b).standing, Standing::Out);
    let copy = dir.0.join("copy");
    a.export_backup(&copy).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    a.invite_to_group(id, 1).unwrap();
    round(&all);
    b.join_group(view(b).id, NAMES[1]).unwrap();
    round(&all);
    assert_eq!(view(b).standing, Standing::Member);
    let seed = Seed::from_words(&a.words("x").unwrap()).unwrap();
    let a = Client::restore(&dir.0.join("a2"), "x", &seed, &copy, options(&dir)).unwrap();
    assert!(load(&a).unsure);
    let talk = || {
        for x in [b, c, b, c, b, c] {
            direct(&a, x);
            direct(x, &a);
        }
    };
    talk();
    b.send_text(view(b).id, "я здесь").unwrap();
    talk();
    assert_eq!(view(b).standing, Standing::Member);
    a.confirm_group(id).unwrap();
    b.send_text(view(b).id, "а теперь?").unwrap();
    talk();
    assert_eq!(view(b).standing, Standing::Out);
}

/// They have come back from a copy that knows neither the group nor a later contact with the leader, and the first question
/// runs out on its way.
#[test]
fn whoever_comes_back_is_asked_until_they_hear_it() {
    let (dir, all) = company("asked-on", 2);
    let (a, b, copy) = (&all[0], &all[1], dir.0.join("copy"));
    b.export_backup(&copy).unwrap();
    let id = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(id, 1).unwrap();
    round(&all);
    b.join_group(view(b).id, NAMES[1]).unwrap();
    round(&all);
    assert_eq!(view(b).standing, Standing::Member);
    let twin = Contact { id: 99, ..link(a, b).unwrap() };
    a.db.write::<_, DbError>(|t| twin.save(t)).unwrap();
    assert_eq!(link(a, b).unwrap().id, 99);
    let seed = Seed::from_words(&b.words("x").unwrap()).unwrap();
    let b = Client::restore(&dir.0.join("b2"), "x", &seed, &copy, options(&dir)).unwrap();
    let asks = || {
        let mut all = queue(a);
        all.retain(|(_, i)| matches!(about(i), Some(Affair::Invite { .. })));
        all
    };
    for _ in 0..5 {
        direct(&b, a);
        if !asks().is_empty() {
            break;
        }
        direct(a, &b);
    }
    let [(_, mut item)] = <[_; 1]>::try_from(asks()).ok().unwrap();
    assert_eq!((item.contact, link(a, &b).unwrap().id), (1, 1));
    // Stories go there too, and letters while neither of the two has a session again.
    let mut both = a.db.write(|t| everyone(t)).unwrap();
    both.retain(|c| c.peer == Some(b.fingerprint()));
    assert_eq!(both.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 99]);
    let all = crate::model::Audience { all: true, ..Default::default() };
    let readers = a.db.write(|t| {
        t.put(m::AUDIENCE, &all)?;
        crate::audience::readers(t)
    });
    assert_eq!(readers.unwrap().0.iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
    for c in &mut both {
        let stage =
            Stage::Joining { secret: Default::default(), inviter: b.fingerprint(), pending: None };
        (c.stage, c.restored) = (stage, true);
    }
    assert_eq!(reachable(&both, &b.fingerprint()).unwrap().id, 1);
    // Asked under both numbers, one after the other: one question stays, and the other number does not repeat it. Nor is that
    // one asked again when its first letter comes late.
    let one = link(a, &b).unwrap();
    a.db.write::<_, ClientError>(|t| {
        for (c, made) in [(&twin, one.made + 1), (&one, twin.made), (&twin, twin.made)] {
            Contact { made, ..twin.clone() }.save(t)?;
            remind_again(a, t, c, &mut After::default())?;
        }
        ask_on(a, t, &item)?;
        ask_on(a, t, &Outgoing { contact: 99, ..item.clone() })
    })
    .unwrap();
    assert_eq!(asks().iter().map(|(_, i)| i.contact).collect::<Vec<_>>(), [1]);
    let (key, _) = asks().remove(0);
    item.created_ms -= GIVE_UP_MS + 1;
    a.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
    // Also while they wait to be let in.
    change(a, |g| g.guests[0].standing = Standing::Agreed);
    outbox::expire(a).unwrap();
    change(a, |g| g.guests[0].standing = Standing::Member);
    tend(a).unwrap();
    assert!(asks().iter().all(|(new, i)| *new != key && i.contact == 1) && asks().len() == 1);
    for _ in 0..3 {
        direct(a, &b);
        direct(&b, a);
    }
    assert_eq!(view(&b).standing, Standing::Invited);
    b.join_group(view(&b).id, NAMES[1]).unwrap();
    for _ in 0..3 {
        direct(&b, a);
        direct(a, &b);
    }
    assert_eq!((view(&b).standing, view(&b).members.len()), (Standing::Member, 2));
}

/// Somebody has another list with the very number the new one gets: one more list is due.
#[test]
fn a_list_with_a_number_heard_before_is_made_anew() {
    let (_dir, all, _) = group("heard", 2);
    let mut g = load(&all[0]);
    g.epoch = now_secs() + 100;
    g.heard = g.epoch + 1;
    let mut next = || {
        all[0].db.write(|t| publish(t, &mut g)).unwrap();
        (g.epoch == g.heard, g.split)
    };
    assert_eq!((next(), next()), ((true, true), (false, false)));
}

/// Taken out of the group just before it was over: they must hear of it all the same.
#[test]
fn the_end_of_a_group_does_not_hide_a_removal() {
    let (_dir, all, id) = group("end", 3);
    round(&all);
    all[0].remove_member(id, &all[1].fingerprint()).unwrap();
    all[0].leave_group(id).unwrap();
    round(&all);
    for c in &all[1..] {
        assert_eq!(view(c).standing, Standing::Out);
    }
}

/// The list made before we left comes when we have been invited anew: it knows nothing of our new place.
#[test]
fn an_old_list_does_not_let_us_in_again() {
    let (_dir, all, id) = group("old-list", 2);
    let (a, b) = (&all[0], &all[1]);
    direct(b, a);
    // The list waits, and meanwhile they leave and are invited once more.
    let old = a.export_bundle().unwrap();
    b.leave_group(view(b).id).unwrap();
    direct(b, a);
    a.invite_to_group(id, 1).unwrap();
    direct(a, b);
    b.join_group(view(b).id, NAMES[1]).unwrap();
    b.import_bundle(&old).unwrap();
    assert_eq!(view(b).standing, Standing::Agreed, "nobody has read the new answer yet");
    // Nor is what somebody writes by the former list lost.
    let g = load(b);
    let wire =
        Wire::Group { group: g.group, epoch: g.epoch, list: g.list, body: Box::new(Wire::Unknown) };
    let from = link(b, a).unwrap();
    assert!(b.db.write(|t| early(b, t, &from, &wire)).unwrap());
    round(&all);
    assert_eq!((view(b).standing, view(a).members.len()), (Standing::Member, 2));
    // Their own later answer brings the new name to everybody.
    let seat = next_seat(load(a).guests.first(), load(a).epoch).unwrap();
    forge(b, a, Affair::Accept { seat, name: "Боря".into() });
    round(&all);
    assert!([a, b].iter().all(|c| load(c).members.iter().any(|e| e.name == "Боря")));
    assert_eq!(view(a).members.len(), 2);
}

/// The disk refuses the new name of a member, and the letter comes again within the hour.
#[test]
fn an_answer_that_was_not_saved_counts_when_it_comes_again() {
    let (_dir, all, _) = group("unsaved-answer", 2);
    let (a, b) = (&all[0], &all[1]);
    round(&all);
    a.live().caught_up.clear();
    let seat = next_seat(load(a).guests.first(), load(a).epoch).unwrap();
    let (at_b, at_a) = (link(b, a).unwrap().id, link(a, b).unwrap().id);
    let answer = Affair::Accept { seat, name: "Боря".into() };
    b.db.write(|t| say(b, t, at_b, &load(b), answer)).unwrap();
    let letters: Vec<_> =
        std::iter::from_fn(|| crate::outbox::hand(b, at_b, crate::outbox::Taker::Poll)).collect();
    assert!(!letters.is_empty());
    let take = || letters.iter().filter(|l| inbox::receive(a, at_a, l).is_err()).count();
    a.db.full.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(take() > 0);
    a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(take(), 0);
    round(&all);
    assert!(load(a).members.iter().any(|e| e.name == "Боря"));
}

/// Nothing from a blocked person is shown, and they are not told.
#[test]
fn a_blocked_person_is_not_heard() {
    let (_dir, all, id) = group("blocked", 3);
    round(&all);
    round(&all);
    let (a, b, v) = (&all[0], &all[1], &all[2]);
    let anna = contact(b).id;
    let silent = |c: &Client| (c.messages(anna, 9).unwrap().len(), said(c).len());
    a.send_text(1, "привет").unwrap();
    round(&all);
    let before = silent(b);
    assert!(matches!(b.block_person(&b.fingerprint(), true), Err(ClientError::BadInput)));
    b.block(anna, true).unwrap();
    b.block(anna, true).unwrap();
    let last = b.messages(anna, 1).unwrap()[0].seq;
    assert_eq!(b.send_text(anna, "и тебе"), Err(ClientError::Blocked));
    assert_eq!(b.react(anna, last, "👍"), Err(ClientError::Blocked));
    assert_eq!(b.set_timer(anna, 3600), Err(ClientError::Blocked));
    let third = b.create_group("Третья", "Боря").unwrap();
    assert_eq!(b.invite_to_group(third, anna), Err(ClientError::Blocked));
    b.remove_group(third).unwrap();
    assert!(b.contacts().unwrap()[0].blocked && b.readers().unwrap().is_empty());
    let marked = |c: &Client| -> Vec<bool> {
        let all = view(c).members.into_iter();
        all.map(|m| m.blocked && m.peer == a.fingerprint()).collect()
    };
    assert_eq!(marked(b).into_iter().filter(|m| *m).count(), 1);
    a.set_name("Анна-Мария").unwrap();
    a.send_text(1, "ты тут?").unwrap();
    // Nor what they say about the list of the group.
    let list = load(a).list;
    change(a, |g| g.list = h384(&[b"another"]));
    a.send_text(id, "все тут?").unwrap();
    change(a, |g| g.list = list);
    v.send_text(view(v).id, "я тут").unwrap();
    let other = a.create_group("Второй", "Аня").unwrap();
    a.invite_to_group(other, 1).unwrap();
    round(&all);
    assert_eq!(silent(b), (before.0, before.1 + 1), "only Vera is heard");
    assert!(!load(b).split && load(v).split);
    assert!(said(v).iter().any(|line| line.ends_with("все тут?")));
    assert_eq!(b.groups().unwrap().len(), 1, "nor do they invite anywhere");
    assert_eq!(b.contacts().unwrap()[0].calls, None, "nor are they called otherwise");
    let sent = a.messages(1, 1).unwrap().remove(0);
    assert_eq!(sent.status, MessageStatus::Delivered, "to them all is as before");
    // The list of the group is another matter: without it nobody would hear from anybody.
    a.remove_member(id, &v.fingerprint()).unwrap();
    round(&all);
    assert_eq!(view(b).members.len(), 2);
    b.block_person(&a.fingerprint(), false).unwrap();
    a.send_text(1, "а теперь?").unwrap();
    a.send_text(id, "и здесь").unwrap();
    round(&all);
    assert!(!b.contacts().unwrap()[0].blocked && !marked(b).contains(&true));
    assert_eq!(silent(b).0, before.0 + 1);
    assert!(said(b).iter().any(|line| line.ends_with("и здесь")));
}

/// A letter that waited for the list and a changed invitation do not get past it either.
#[test]
fn what_waits_does_not_get_past_the_block() {
    let (_dir, all, id) = group("blocked-held", 2);
    round(&all);
    let (a, b) = (&all[0], &all[1]);
    b.block(1, true).unwrap();
    change(b, |g| g.standing = Standing::Agreed);
    a.send_text(id, "все тут?").unwrap();
    round(&all);
    assert!(b.db.keys(&m::held(1)).unwrap().is_empty());
    let other = a.create_group("Второй", "Аня").unwrap();
    b.block(1, false).unwrap();
    change(b, |g| g.standing = Standing::Member);
    round(&all);
    assert!(!said(b).iter().any(|line| line.ends_with("все тут?")));
    a.invite_to_group(other, 1).unwrap();
    direct(a, b);
    let invited = || b.groups().unwrap().into_iter().find(|g| g.standing == Standing::Invited);
    assert_eq!(invited().unwrap().name, "Второй");
    b.block(1, true).unwrap();
    a.db.write(|t| {
        let g = Group::load(t, other)?.unwrap();
        let seat = next_seat(g.guests.first(), now_secs())?;
        say(a, t, 1, &g, Affair::Invite { seat, name: "Плохое имя".into() })
    })
    .unwrap();
    direct(a, b);
    assert!(invited().is_none(), "the former one is void");
    // They take us out of a group we are in and call us back: of that only the first is of any use.
    let seat = next_seat(load(a).guests.first(), now_secs()).unwrap();
    forge(a, b, Affair::Invite { seat, name: "Поход".into() });
    assert_eq!((view(b).standing, view(b).unread), (Standing::Out, 0));
}

/// The list of the blocked names everybody, except for those who are known only from what is hidden.
#[test]
fn the_blocked_are_listed_by_name() {
    let (_dir, all, _) = group("blocked-list", 3);
    round(&all);
    round(&all);
    let (b, anna) = (&all[1], contact(&all[1]).id);
    let listed = || b.blocked().unwrap().into_iter().map(|p| p.name).collect::<Vec<_>>();
    let vera = view(b).members.into_iter().find(|m| m.peer == all[2].fingerprint()).unwrap();
    b.block(anna, true).unwrap();
    b.block_person(&vera.peer, true).unwrap();
    b.rename(anna, "Аня с работы").unwrap();
    assert_eq!(listed(), [vera.name.clone(), "Аня с работы".into()]);
    // She is in the common group too, under the name she has chosen there.
    b.hide(anna, "тихий омут").unwrap();
    assert_eq!(listed(), [vera.name.clone(), view(b).leader]);
    b.hide(view(b).id, "тихий омут").unwrap();
    assert!(listed().is_empty(), "nothing tells of a hidden chat");
    b.reveal("тихий омут").unwrap();
    assert_eq!(listed(), [vera.name.clone(), "Аня с работы".into()]);
    // Nor once it has been deleted.
    b.remove_contact(anna).unwrap();
    b.unhide(view(b).id).unwrap();
    b.remove_group(view(b).id).unwrap();
    assert_eq!(b.blocked().unwrap().len(), 2, "both were in an open group");
    b.block_person(&all[0].fingerprint(), false).unwrap();
    assert_eq!(listed(), [vera.name]);
}

/// A name that goes with something else would tell that a hidden chat holds it too.
#[test]
fn nothing_else_takes_a_name_from_the_blocked() {
    let (_dir, all, _) = group("blocked-else", 3);
    round(&all);
    round(&all);
    let (a, b, anna) = (&all[0], &all[1], contact(&all[1]).id);
    let names = || b.blocked().unwrap().into_iter().map(|p| p.name).collect::<Vec<_>>();
    b.rename(anna, "Аня с работы").unwrap();
    b.block(anna, true).unwrap();
    let (secret, vera) = (view(b).id, all[2].fingerprint());
    b.hide(secret, "тихий омут").unwrap();
    b.remove_contact(anna).unwrap();
    let own = b.create_group("Дача", "Боря").unwrap();
    b.pin(own, true).unwrap();
    assert_eq!(names(), ["Аня с работы"]);
    b.reveal("тихий омут").unwrap();
    b.block_person(&a.fingerprint(), true).unwrap();
    b.block_person(&vera, true).unwrap();
    b.conceal();
    assert_eq!(names(), ["Аня с работы"]);

    // Seen in the open since then, she stays in the list when the group goes or when she leaves it.
    let open = |f: &dyn Fn(&mut Group)| {
        b.db.write(|t| {
            let mut g = Group::load(t, own)?.unwrap();
            f(&mut g);
            g.save(t)
        })
        .unwrap();
    };
    open(&|g| g.members.push(Entry { peer: vera, leader: false, name: "Вера".into() }));
    assert_eq!(names(), ["Вера", "Аня с работы"]);
    b.remove_group(own).unwrap();
    assert_eq!(names(), ["Вера", "Аня с работы"]);
}

/// Whoever was blocked can be found again, under the best name there is.
#[test]
fn a_guest_and_a_nameless_twin_among_the_blocked() {
    let (_dir, all) = company("blocked-guest", 3);
    let a = &all[0];
    let id = a.create_group("Поход", "Аня").unwrap();
    a.invite_to_group(id, 1).unwrap();
    a.remove_contact(1).unwrap();
    let guest = view(a).invited.remove(0);
    a.block_person(&guest.peer, true).unwrap();
    let names = || a.blocked().unwrap().into_iter().map(|p| p.name).collect::<Vec<_>>();
    assert_eq!(names(), [&*guest.name]);
    a.remove_member(id, &guest.peer).unwrap();
    assert_eq!(names(), [&*guest.name]);

    a.block(2, true).unwrap();
    let twin = |t: &mut Tx<'_>| {
        let c = Contact::load(t, 2)?.unwrap();
        Contact { id: 9, name: String::new(), ..c }.save(t)
    };
    a.db.write::<_, DbError>(twin).unwrap();
    assert_eq!(names(), [NAMES[2], &guest.name]);
}

#[test]
fn a_deleted_hidden_chat_leaves_no_name_among_the_blocked() {
    let (_dir, a, _b) = friends("blocked-hidden");
    a.rename(1, "Боря").unwrap();
    a.block(1, true).unwrap();
    a.hide(1, "тихий омут").unwrap();
    a.reveal("тихий омут").unwrap();
    assert_eq!(a.blocked().unwrap()[0].name, "Боря");
    a.remove_contact(1).unwrap();
    assert!(a.blocked().unwrap().is_empty() && a.readers().unwrap().is_empty());
}

#[test]
fn a_deleted_contact_is_still_listed_among_the_blocked() {
    let (_dir, a, _b) = friends("blocked-deleted");
    a.block(1, true).unwrap();
    a.rename(1, "Боря").unwrap();
    a.remove_contact(1).unwrap();
    let all = a.blocked().unwrap();
    assert_eq!(all.iter().map(|p| &*p.name).collect::<Vec<_>>(), ["Боря"]);
    a.block_person(&all[0].peer, false).unwrap();
    assert!(a.blocked().unwrap().is_empty());
}
