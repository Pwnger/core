//! §6: our addresses and queues. The address changes once a month and after a contact is removed: a former contact loses
//! sight of us. The queue changes once a week: whoever copied the database loses that. The later addresses they do know:
//! these come from the seed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use msgr_net::crypto::{Key, expand, random};
use msgr_net::net::{Onion, onion};
use msgr_net::pass::ticket;
use msgr_net::store::{ChunkId, Hint, MAX_BLOCKED, Ticket, Token};
use zeroize::Zeroizing;

use crate::client::{Client, ClientError, Result, now_ms, today};
use crate::content::{Body, PLACE, QUEUE};
use crate::db::{DbError, Tx};
use crate::envelope::Queue;
use crate::identity::Identity;
use crate::inbox::{KEEP_DAYS, expired};
use crate::invite::{Invite, InviteQueues};
use crate::model::{
    self as m, Addresses, Channel, Contact, Download, Former, Inbox, MailTo, Mailbox, Outgoing,
    Payload, Place, Settings, Stage, Story, Upload,
};
use crate::outbox;
use crate::{backup, cards, channels, groups};

const QUEUE_DAYS: u32 = 7;
const MOVE_DAYS: u32 = 30;
/// This long a former address waits for those who do not know the new one yet.
const OLD_DAYS: u32 = 30;
/// After an ordinary move much longer, and there is no next one until everybody knows: two people who use the program at
/// different hours would otherwise move once too often and never find each other again.
const SILENT_DAYS: u32 = 180;
/// Less after a contact is removed: at the former address they still see that we are online. Not right away: those who were
/// absent all this time would lose us.
const PARTED_DAYS: u32 = 7;
/// Former addresses at once: each one is one more service with its relays.
const MAX_OLD: usize = 3;
/// Former mailboxes at once: each is one more connection.
pub(crate) const MAX_FORMER: usize = 2;

impl Addresses {
    pub fn new() -> crate::Result<Self> {
        let mut new = Self {
            device: random()?,
            main: 0,
            moved: today(),
            old: Vec::new(),
            door: None,
            shut: Vec::new(),
            next: 1,
            number: 0,
        };
        new.renumber();
        Ok(new)
    }

    /// The number grows even when the database was brought back from an old copy: it has the time in it.
    fn renumber(&mut self) {
        let now = u32::try_from(now_ms() / 1000).unwrap_or(u32::MAX);
        self.number = now.max(self.number.saturating_add(1));
    }

    fn take(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// Those that are over must not take the place of those that are not.
    fn forget_old(&mut self) {
        self.old.retain(|(_, until)| *until > today());
    }

    fn move_out(&mut self, days: u32) {
        self.forget_old();
        let new = self.take();
        self.old.push((std::mem::replace(&mut self.main, new), today() + days));
        // Right after a restore there are more, and nobody knows yet which of them is in use: only one goes.
        if self.old.len() > MAX_OLD {
            // The oldest is known to everyone who has been away for long; the one to drop is the next after it.
            self.old.remove(1);
        }
        self.moved = today();
        self.renumber();
    }

    /// New links will name another address. Those that name this one are good until then.
    fn close_door(&mut self, until: u32) {
        self.shut.retain(|(_, until)| *until >= today());
        self.shut.extend(self.door.take().map(|door| (door, until)));
        // Each is one more service.
        let extra = self.shut.len().saturating_sub(MAX_OLD);
        self.shut.drain(..extra);
    }

    /// We were restored from a backup. We could have moved after it was made, and contacts look for us at the following
    /// addresses: their numbers go in a row.
    pub(crate) fn look_ahead(&mut self, direct: bool) {
        let until = today() + OLD_DAYS;
        self.forget_old();
        // The oldest is known to those who were away longest, the latest to those who have not heard of the present one.
        while self.old.len() >= MAX_OLD {
            self.old.remove(1);
        }
        let most = self.old.len() + MAX_OLD;
        if !direct {
            // Set apart for the day when direct delivery would be switched on again: that may have been after the copy.
            self.old.push((self.main, until));
        }
        while self.old.len() < most {
            let new = self.take();
            self.old.push((new, until));
        }
        if !direct {
            self.main = self.take();
        }
        self.renumber();
    }

    /// The addresses we answer at. Without direct delivery only the former ones, until everybody knows about it: whoever
    /// gave it up on the same day as we did has nowhere else to look for us.
    fn all(&self, direct: bool) -> impl Iterator<Item = u32> {
        let old = self.old.iter().chain(&self.shut).map(|(i, _)| *i);
        direct.then_some(self.main).into_iter().chain(old).chain(self.door)
    }

    /// Whether only links name this address.
    fn is_door(&self, index: u32) -> bool {
        self.door == Some(index) || self.shut.iter().any(|(door, _)| *door == index)
    }
}

impl Settings {
    fn secret(&self, me: &Identity, index: u32) -> Result<Key> {
        let label = [&b"msgr/v2/onion"[..], &self.addresses.device, &index.to_be_bytes()];
        Ok(me.derive(&label)?)
    }

    /// Where one who writes into our mailbox under this number should write to us.
    fn place(&self, me: &Identity, service: u32, number: u32, writer: u64) -> Result<Place> {
        let mail = |b: &Mailbox| {
            Ok::<_, ClientError>(MailTo {
                at: b.at,
                ticket: Zeroizing::new(ticket(&b.pass, writer)?),
            })
        };
        Ok(Place {
            number,
            service: if self.direct { Some(onion(&self.secret(me, service)?)) } else { None },
            mailbox: self.mailbox.as_ref().map(mail).transpose()?,
        })
    }

    /// The place for a link: the main address does not go into it.
    pub(crate) fn invite_place(&mut self, me: &Identity, writer: u64) -> Result<Place> {
        if !self.direct {
            return self.place(me, 0, 0, writer);
        }
        let door = match self.addresses.door {
            Some(door) => door,
            None => *self.addresses.door.insert(self.addresses.next),
        };
        self.addresses.next = self.addresses.next.max(door + 1);
        self.place(me, door, 0, writer)
    }
}

/// Changes what contacts must learn: a new number will make us write to them.
pub(crate) fn change(s: &mut Settings, mailbox: Option<Mailbox>, direct: bool) {
    let (until, last) = (today() + OLD_DAYS, s.addresses.number);
    if s.direct && !direct {
        let a = &mut s.addresses;
        // Those of links work to the last day, the others only up to it: see `renew`.
        a.old.iter_mut().for_each(|(_, last)| *last = until.min(*last));
        a.shut.iter_mut().for_each(|(_, last)| *last = (until - 1).min(*last));
        a.move_out(OLD_DAYS);
        // The one in links too: somebody who has answered may never confirm where we are, and it would stay for ever.
        a.close_door(until - 1);
    } else {
        s.addresses.renumber();
    }
    if s.mailbox != mailbox {
        // Two who changed their mailboxes while they were apart would otherwise write to each other where nobody looks.
        // Back at one of the former ones: whoever knew it then still does.
        let back = s.former.iter().position(|old| Some(&old.mailbox) == mailbox.as_ref());
        let back = back.map(|at| s.former.remove(at).named).unwrap_or_default();
        let mut named = std::mem::replace(&mut s.named, back);
        named.push((std::mem::replace(&mut s.since, s.addresses.number), last));
        // shortcut: whoever goes to and fro more often is found on the second try, see `mailboxes`.
        named.drain(..named.len().saturating_sub(8));
        // Those that are over must not take the place of those that are not.
        s.former.extend(s.mailbox.take().map(|old| Former { mailbox: old, until, named }));
        s.former.retain(|old| !old.over(today()));
        if s.former.len() > MAX_FORMER {
            // As with the addresses: the oldest is known to those who were away longest.
            s.former.remove(1);
        }
    }
    (s.mailbox, s.direct) = (mailbox, direct);
}

/// Contacts are removed: they must neither see that we are online nor write into our mailbox any more.
pub(crate) fn part(s: &mut Settings, all: &[Contact]) {
    // After a return from a copy nobody is active yet, and they know the address.
    if all.iter().any(|c| c.restored || matches!(c.stage, Stage::Active)) {
        let until = today() + PARTED_DAYS;
        // Whom we knew only through a group nobody has sent away: that is no reason to hurry the others.
        let days =
            if all.iter().all(|c| c.hidden && !c.dropped) { SILENT_DAYS } else { PARTED_DAYS };
        // The removed one also knows the addresses we have already moved from.
        let last = today() + days;
        let a = &mut s.addresses;
        a.old.iter_mut().chain(&mut a.shut).for_each(|(_, until)| *until = last.min(*until));
        a.forget_old();
        // The one that nobody was told of has no need to be left. And a group that changes every day must not push out the
        // addresses by which others still look for us.
        if s.direct && (days == PARTED_DAYS || s.addresses.old.len() < MAX_OLD) {
            s.addresses.move_out(days);
        }
        // They could have come by an invitation. Those who have not answered theirs yet will be in time: a link lives as long.
        s.addresses.close_door(until);
    }
    if s.mailbox.is_some() || !s.former.is_empty() {
        s.blocked.extend(all.iter().map(|c| c.writer));
        // The list goes with every mailbox poll. The oldest keep only their share of the room.
        let extra = s.blocked.len().saturating_sub(MAX_BLOCKED);
        s.blocked.drain(..extra);
    }
}

/// Once an hour and after changes: moves, new queues and letters about them.
pub(crate) fn renew(client: &Client, today: u32) -> Result<()> {
    let gone = client.db.write(|t| {
        let mut gone = Vec::new();
        let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
        let contacts: Vec<Contact> = t.scan(&m::contacts())?.into_iter().map(|(_, c)| c).collect();
        let a = &mut s.addresses;
        let told = |number| {
            // After a return from a copy nobody is active yet, and all of them still look for us.
            let ours = |c: &&Contact| c.restored || matches!(c.stage, Stage::Active);
            contacts.iter().filter(ours).all(|c| c.told >= number)
        };
        if s.direct && today >= a.moved + if told(a.number) { MOVE_DAYS } else { SILENT_DAYS } {
            a.move_out(SILENT_DAYS);
        }
        let told = told(a.number);
        a.old.retain(|(_, until)| !told && *until > today);
        let links = || contacts.iter().filter(|c| c.by_door && !expired(c));
        // An address is kept only for a link that names it, and not for one that names the mailbox alone.
        let named = |door: u32| links().any(|c| c.door == Some(door));
        // A link that nobody has answered yet may name it too.
        let linked = |old: &Former| links().any(|c| c.knows.is_some_and(|n| old.knew(n)));
        s.former.retain(|old| (!told || linked(old)) && !old.over(today));
        a.door = a.door.filter(|door| named(*door));
        // To the last day: a link is good for as long.
        a.shut.retain(|(door, until)| named(*door) && *until >= today);
        t.put(m::SETTINGS, &s)?;
        let spare: HashSet<u32> =
            contacts.iter().filter(|c| groups::spare(&contacts, c)).map(|c| c.id).collect();
        for mut c in contacts {
            let wait = match &c.stage {
                Stage::Invited { answered: Some(_), .. } => KEEP_DAYS,
                _ => backup::KNOCK_DAYS,
            };
            if c.restored && today >= c.created_day + wait && !spare.contains(&c.id) {
                gone.extend(backup::knock_again(client, t, &mut c)?);
                continue;
            }
            let queues = c.recv.len();
            forget(&mut c);
            if c.recv.len() != queues {
                c.save(t)?;
            }
            gone.extend(tell(client, t, &mut c)?);
            gone.extend(cards::tell(client, t, &c)?);
            if due(&c, today) {
                renew_queue(client, t, &mut c, today)?;
            }
        }
        Ok::<_, ClientError>(gone)
    })?;
    client.live().outbox.retain(|seq, _| !gone.contains(seq));
    client.reread();
    Ok(())
}

pub(crate) fn pending(
    client: &Client,
    t: &Tx<'_>,
    contact: u32,
    what: impl Fn(&[u8]) -> bool,
) -> Result<bool> {
    let ours = |o: &Outgoing| matches!(&o.payload, Payload::Content { raw, .. } if what(raw));
    Ok(outbox::of(client, t, contact)?.iter().any(|(_, o)| ours(o)))
}

/// Tells the contact where to look for us, if they have not confirmed it yet. Returns the letters it replaces.
pub(crate) fn tell(client: &Client, t: &mut Tx<'_>, c: &mut Contact) -> Result<Vec<u64>> {
    let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
    let number = s.addresses.number;
    let ready =
        matches!(c.stage, Stage::Active) && c.ratchet.as_ref().is_some_and(|r| r.can_send());
    // Where we are no more nobody has to look. One that has been sent stays: by the receipt for it we learn where they look.
    let stale = |raw: &[u8]| place_number(raw).is_some_and(|n| n != number);
    let old = |i: &Outgoing| matches!(&i.payload, Payload::Content { raw, .. } if i.sealed_ms == 0 && stale(raw));
    let gone = outbox::cancel(client, t, c.id, old)?;
    let same = |raw: &[u8]| place_number(raw) == Some(number);
    if !ready || c.told >= number || pending(client, t, c.id, same)? {
        return Ok(gone);
    }
    if c.knows.is_none() {
        // This is the first they hear of our mailbox. Should it be another one before they have confirmed this, they look here.
        c.knows = Some(number);
        c.save(t)?;
    }
    let place = s.place(&client.identity, s.addresses.main, number, c.writer)?;
    client.enqueue(t, c.id, vec![Body::Place(place)])?;
    Ok(gone)
}

/// The number of the place in the finished content of a letter.
pub(crate) fn place_number(raw: &[u8]) -> Option<u32> {
    let head = raw.first().filter(|k| **k == PLACE).and(raw.get(27..31))?;
    Some(u32::from_be_bytes(head.try_into().ok()?))
}

/// The contact confirmed that they know our place. `false` — they had confirmed this one or a later one before.
pub(crate) fn told(t: &mut Tx<'_>, contact: u32, number: u32) -> Result<bool> {
    let Some(mut c) = Contact::load(t, contact)? else { return Ok(false) };
    let news = c.told < number;
    c.told = c.told.max(number);
    c.knows = c.knows.max(Some(number));
    c.by_door = false;
    c.save(t)?;
    Ok(news)
}

fn due(c: &Contact, today: u32) -> bool {
    let waiting = c.recv.iter().rev().skip(1).any(|i| i.retired.is_none());
    let age = c.recv.last().map_or(0, |i| today.saturating_sub(i.created));
    let ready = c.ratchet.as_ref().is_some_and(|r| r.can_send());
    matches!(c.stage, Stage::Active) && ready && (waiting || age >= QUEUE_DAYS)
}

fn renew_queue(client: &Client, t: &mut Tx<'_>, c: &mut Contact, today: u32) -> Result<()> {
    if pending(client, t, c.id, |raw| raw.first() == Some(&QUEUE))? {
        return Ok(());
    }
    // The request could have expired without an answer: then we repeat that one instead of starting a third queue.
    if c.recv.iter().rev().skip(1).all(|i| i.retired.is_some()) {
        c.queue_number += 1;
        c.recv.push(Inbox::new(Queue::new(Zeroizing::new(random()?)), today));
        c.save(t)?;
    }
    let Some(last) = c.recv.last() else { return Ok(()) };
    let (number, secret) = (c.queue_number, last.queue.secret().clone());
    client.enqueue(t, c.id, vec![Body::Queue { number, secret }])
}

/// The other side accepted the request and does not write into the former queues any more.
pub(crate) fn confirmed(t: &mut Tx<'_>, contact: u32) -> Result<()> {
    let Some(mut c) = Contact::load(t, contact)? else { return Ok(()) };
    for i in c.recv.iter_mut().rev().skip(1) {
        i.retired.get_or_insert(today());
    }
    Ok(c.save(t)?)
}

/// Removes former queues for which nothing is left in mailboxes and with neighbors.
pub(crate) fn forget(c: &mut Contact) {
    c.recv.retain(|i| i.retired.is_none_or(|d| today() <= d + KEEP_DAYS));
}

/// The other side's request: from now on we write to them into the new queue. The caller saves the contact.
pub(crate) fn switch(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    number: u32,
    secret: Key,
) -> Result<()> {
    if number <= c.peer_queue_number {
        return Ok(());
    }
    c.peer_queue_number = number;
    c.send = Some(Queue::new(secret));
    outbox::reseal(client, t, c.id)
}

/// Whose name it is in a request to our service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// A contact takes their letters.
    Reads(u32),
    /// An invitee reads the handshake steps.
    Steps(u32),
    /// A contact writes to us.
    Writes(u32),
    /// A file chunk from this transfer.
    File(u64),
    /// A piece of a story of ours, for those who were shown it.
    Story(u64),
    /// A file we are waiting for: a sender without internet of their own brings it themselves.
    Wants(u64),
    /// The log of our channel.
    Log(u32),
}

/// How to look for a contact.
#[derive(Clone)]
pub(crate) struct Route {
    pub place: Place,
    /// The queue we write into: it also seals the requests that strangers carry.
    pub send: Option<Queue>,
    /// Queues we read from: the current one first.
    pub recv: Vec<Queue>,
    /// The former ones: their mailbox may still hold something for us there.
    pub late: Vec<Queue>,
    /// Here they will start the acquaintance over, if restored from a backup.
    pub knock: Option<InviteQueues>,
    /// They do not write to us with the common key yet, or we have come back from a copy and they may not know our
    /// address: we look for them even without a service of our own.
    pub joining: bool,
    /// They have confirmed nothing yet: they may have come back from a copy made in the middle of the handshake.
    pub unproven: bool,
    /// We invited and do not know their address yet.
    pub invited: bool,
    /// Needed only by a group: we keep no constant poll, otherwise a big group would have dozens of them.
    pub quiet: bool,
    /// See `Contact::knows`.
    pub knows: Option<u32>,
}

/// Everything the network tasks need from the database.
pub(crate) struct Book {
    pub own: Vec<(Key, Onion)>,
    /// Whether we announce a service of our own. `own` may still hold the former ones.
    pub direct: bool,
    pub main: Option<Onion>,
    pub mailbox: Option<Mailbox>,
    /// Letters still come there from those who have not heard of the present one.
    pub former: Vec<Former>,
    pub blocked: Vec<u64>,
    /// Whose name is on which of our addresses. Without the address an acquaintance would learn that a second address is ours
    /// too: they would take there a request made for the first.
    pub names: HashMap<(Onion, Token), Owner>,
    /// Keys of requests that strangers bring.
    pub hints: HashMap<(Onion, Hint), Key>,
    pub routes: HashMap<u32, Route>,
    /// The services of our channels. There are no contact names on them, and no channel names on the others: otherwise a reader
    /// who is an acquaintance would learn who the owner is.
    pub logs: Vec<(Key, Onion)>,
    /// Channels we read: where they are and what to seal a request with that strangers will carry.
    pub follows: HashMap<u32, (Onion, Queue)>,
    /// What `Db::settled` said before it was read.
    as_of: Option<u64>,
}

impl Book {
    fn read(client: &Client) -> Result<Self> {
        let as_of = client.db.settled();
        let s = client.settings()?;
        let contacts = client.db.scan::<Contact>(&m::contacts())?;
        let uploads = client.db.scan::<Upload>(&m::uploads())?.into_iter();
        let downloads = client.db.scan::<Download>(&m::downloads())?.into_iter();
        let (mut own, mut known, mut doors) = (Vec::new(), Vec::new(), HashMap::new());
        for index in s.addresses.all(s.direct) {
            let secret = s.secret(&client.identity, index)?;
            let at = onion(&secret);
            own.push((secret, at));
            if s.addresses.is_door(index) {
                doors.insert(index, at);
            } else {
                known.push(at);
            }
        }
        let mut guests = HashMap::new();
        let (mut names, mut hints, mut routes) = (HashMap::new(), HashMap::new(), HashMap::new());
        for (_, c) in contacts.into_iter().filter(|(_, c)| !expired(c)) {
            let steps = match &c.stage {
                Stage::Invited { secret, .. } => Some(Invite::queues(secret)?.from_inviter),
                _ => None,
            };
            let inboxes = c.inboxes()?;
            let knock = c.peer.map(|peer| c.knock(&peer)).transpose()?.flatten();
            let knock = knock.map(|secret| Invite::queues(&secret)).transpose()?;
            // Whoever came back from a copy asks here himself: we may know none of his present addresses.
            let theirs = knock.as_ref().filter(|_| c.greets(&client.fingerprint()));
            let link = c.link.as_ref().filter(|_| c.restored).map(Invite::queues).transpose()?;
            // Through people nearby they ask for it with the key of the queue they write to.
            let asks = link.as_ref().map(|q| q.to_inviter.clone());
            let steps = [steps, theirs.map(|q| q.to_inviter.clone()), link.map(|q| q.from_inviter)];
            // Whoever has only a link must not find out which main address belongs to it, nor an acquaintance that a link they
            // have seen is ours: each is known only where they were told to come.
            let door = c.door.filter(|_| c.by_door).and_then(|door| doors.get(&door)).copied();
            let stranger = c.by_door && !c.restored && matches!(c.stage, Stage::Invited { .. });
            let here = known.iter().copied().filter(|_| !stranger).chain(door);
            guests.extend(door.map(|door| (c.id, door)));
            for at in &here.collect::<Vec<_>>() {
                if let Some(q) = &asks {
                    let (key, hint) = q.errand(at)?;
                    hints.insert((*at, hint), key);
                }
                for queue in &inboxes {
                    names.insert((*at, queue.token(at)?), Owner::Writes(c.id));
                    let (key, hint) = queue.errand(at)?;
                    hints.insert((*at, hint), key);
                }
                if let Some(q) = &c.send {
                    names.insert((*at, q.token(at)?), Owner::Reads(c.id));
                }
                for q in steps.iter().flatten() {
                    names.insert((*at, q.token(at)?), Owner::Steps(c.id));
                }
            }
            let send = match &c.stage {
                Stage::Joining { secret, .. } => Some(Invite::queues(secret)?.to_inviter),
                Stage::Invited { secret, .. } if c.restored && c.send.is_none() => {
                    Some(Invite::queues(secret)?.from_inviter)
                }
                _ => c.send,
            };
            let (recv, late): (Vec<_>, Vec<_>) =
                c.recv.iter().rev().partition(|i| i.retired.is_none());
            routes.insert(
                c.id,
                Route {
                    send,
                    recv: recv.into_iter().map(|i| i.queue.clone()).collect(),
                    late: late.into_iter().map(|i| i.queue.clone()).collect(),
                    knock,
                    joining: matches!(c.stage, Stage::Joining { .. }) || c.restored,
                    unproven: matches!(c.stage, Stage::Active) && c.told == 0,
                    invited: matches!(c.stage, Stage::Invited { .. }) && !c.restored,
                    quiet: c.hidden,
                    knows: c.knows,
                    place: c.place,
                },
            );
        }
        let (mut logs, mut theirs, mut follows) = (Vec::new(), HashMap::new(), HashMap::new());
        for (_, c) in client.db.scan::<Channel>(&m::channels())? {
            let queue = Queue::new(c.read.clone());
            let Some(seed) = &c.seed else {
                follows.insert(c.id, (c.at, queue));
                continue;
            };
            let (key, hint) = queue.errand(&c.at)?;
            hints.insert((c.at, hint), key);
            names.insert((c.at, chunk_id(&c.read, &c.at)?), Owner::Log(c.id));
            logs.push((channels::service(seed)?, c.at));
            theirs.insert(c.id, c.at);
        }
        let files = uploads.map(|(_, u)| (u.key, u.contact, Owner::File(u.id)));
        // Nobody brings a file from a channel themselves, and all readers know its key: from the answer they would learn that
        // we read the channel too.
        // With a story it is the same.
        let wanted = downloads.filter(|(_, d)| !d.story && !follows.contains_key(&d.contact));
        let wanted = wanted.map(|(_, d)| (d.key, d.contact, Owner::Wants(d.blob)));
        let ours = client.db.scan::<Story>(&m::stories())?.into_iter();
        let ours = ours.map(|(_, s)| (s.file.key, s.file.contact, Owner::Story(s.file.id)));
        for (key, contact, owner) in files.chain(wanted).chain(ours) {
            let door = guests.get(&contact).copied();
            let all = theirs
                .get(&contact)
                .map_or_else(|| known.iter().copied().chain(door).collect(), |at| vec![*at]);
            for at in all {
                names.insert((at, chunk_id(&key, &at)?), owner);
            }
        }
        let main = own.first().map(|(_, at)| *at);
        let (direct, mailbox, blocked) = (s.direct, s.mailbox, s.blocked);
        Ok(Self {
            own,
            direct,
            main,
            mailbox,
            former: s.former,
            blocked,
            names,
            hints,
            routes,
            logs,
            follows,
            as_of,
        })
    }
}

impl Book {
    /// Which of our mailboxes this contact knows: they do not look into another.
    pub fn own_for(&self, route: &Route) -> Option<&Mailbox> {
        let theirs = |old: &&Former| route.knows.is_some_and(|n| old.knew(n));
        let (known, now) = (self.former.iter().find(theirs), self.mailbox.as_ref());
        // On the same service they are found with the present pass as well, and the former one may be over.
        known.map(|old| &old.mailbox).filter(|old| now.is_none_or(|now| now.at != old.at)).or(now)
    }
}

/// The name of a file on the service `at`, see `To::chunk_id` for mailboxes.
pub fn chunk_id(key: &Key, at: &Onion) -> Result<ChunkId> {
    Ok(*expand(&key[..], &[b"msgr/v2/chunk/id", at])?)
}

/// The same in a mailbox: the first 16 bytes of any ticket to it name the pass.
pub fn mailbox_chunk_id(key: &Key, at: &Onion, ticket: &Ticket) -> Result<ChunkId> {
    let (pass, _) = ticket.split_at(16);
    Ok(*expand(&key[..], &[b"msgr/v2/chunk/id", at, pass])?)
}

impl Client {
    /// Contacts, queues or settings have changed.
    pub(crate) fn reread(&self) {
        {
            let mut live = self.live();
            live.book = None;
            live.changes += 1;
        }
        self.wake.notify_waiters();
    }

    pub(crate) fn book(&self) -> Result<Arc<Book>> {
        let changes = {
            let live = self.live();
            if let Some(book) = &live.book {
                return Ok(book.clone());
            }
            live.changes
        };
        let book = Arc::new(Book::read(self)?);
        let mut live = self.live();
        // The database changed while we were reading: this book is good for one use, the next one reads anew.
        if live.changes == changes {
            live.book = Some(book.clone());
        }
        Ok(book)
    }

    /// Whose name it is. An unknown one may have just appeared: whoever got it from us can be here before the writer has
    /// reached `reread`, and a refusal would send them away for ten minutes. A stranger with invented names makes us
    /// read again only after a change.
    pub(crate) fn find<T>(&self, look: impl Fn(&Book) -> Option<T>) -> Option<T> {
        let book = self.book().ok()?;
        look(&book).or_else(|| {
            if book.as_of.is_some() && book.as_of == self.db.settled() {
                return None;
            }
            {
                // Whoever began to read before the change must not put the former one back.
                let mut live = self.live();
                (live.book, live.changes) = (None, live.changes + 1);
            }
            look(&*self.book().ok()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{carry, change, contact, friends, outbox, setup, texts};

    fn asked(c: &Client) -> Vec<Vec<u8>> {
        let ours =
            |o: &Outgoing| matches!(&o.payload, Payload::Content { raw, .. } if raw[0] == QUEUE);
        outbox(c).into_iter().filter(|(_, o)| ours(o)).map(|(k, _)| k).collect()
    }

    /// Whoever has the name may come before our memory hears of it.
    #[test]
    fn a_name_is_known_as_soon_as_it_is_saved() {
        let (_dir, a, _b) = friends("saved");
        let queue = Queue::new(Zeroizing::new([7; 32]));
        let at = a.book().unwrap().main.unwrap();
        let tok = queue.token(&at).unwrap();
        let whose = || a.find(|b| b.names.get(&(at, tok)).copied());
        assert_eq!(whose(), None);
        let before = a.book().unwrap();
        assert!(whose().is_none() && Arc::ptr_eq(&before, &a.book().unwrap()), "read for nothing");
        change(&a, |c| c.recv.push(Inbox::new(queue.clone(), today())));
        assert_eq!(whose(), Some(Owner::Writes(1)));
    }

    #[test]
    fn a_restored_client_waits_at_the_addresses_it_may_have_moved_to() {
        for direct in [true, false] {
            let (dir, a, b) = friends("ahead");
            let copy = dir.0.join("copy");
            let set = |f: &dyn Fn(&mut Settings)| {
                a.db.write(|t| {
                    let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                    f(&mut s);
                    t.put(m::SETTINGS, &s)
                })
                .unwrap();
                renew(&a, today()).unwrap();
            };
            let mailbox = || Some(Mailbox { at: [2; 32], pass: Zeroizing::new([1; 48]) });
            if !direct {
                set(&|s| super::change(s, mailbox(), false));
            }
            a.export_backup(&copy).unwrap();
            let seed = crate::identity::Seed::from_words(&a.words("x").unwrap()).unwrap();
            // They know the address after the one in the copy.
            set(&|s| {
                if direct {
                    s.addresses.move_out(PARTED_DAYS)
                } else {
                    super::change(s, mailbox(), true)
                }
            });
            carry(&a, &b);
            let known = contact(&b).place.service.unwrap();
            let options = crate::testkit::options(&dir);
            let new = Client::restore(&dir.0.join("new"), "x", &seed, &copy, options).unwrap();
            renew(&new, today()).unwrap();
            assert!(new.book().unwrap().own.iter().any(|(_, at)| *at == known), "{direct}");
        }
    }

    #[test]
    fn stolen_state_loses_the_queue() {
        let (_dir, b, a) = friends("files");
        let day = today();
        renew(&a, day + QUEUE_DAYS - 1).unwrap();
        assert_eq!(contact(&a).recv.len(), 1, "too early");
        let stolen = contact(&a).recv[0].queue.clone();
        renew(&a, day + QUEUE_DAYS).unwrap();
        renew(&a, day + 2 * QUEUE_DAYS).unwrap();
        assert_eq!((contact(&a).recv.len(), asked(&a).len()), (2, 1), "one request");
        let fresh = contact(&a).recv[1].queue.clone();

        // The request expired without an answer: it is repeated with the same queue.
        a.db.write::<_, DbError>(|t| t.del(&asked(&a)[0])).unwrap();
        renew(&a, day + 3 * QUEUE_DAYS).unwrap();
        assert_eq!((contact(&a).recv.len(), asked(&a).len()), (2, 1));
        assert!(contact(&a).recv[1].queue.secret() == fresh.secret());

        // An envelope ready before the request is encrypted anew, for the new queue.
        b.send_text(1, "до просьбы").unwrap();
        b.export_bundle().unwrap();
        carry(&a, &b);
        b.send_text(1, "после").unwrap();
        let bundle = b.export_bundle().unwrap();
        // Only what is written now: the bundle also carries old letters, whoever they are for.
        let envelopes: Vec<_> = outbox(&b).into_iter().filter_map(|(_, o)| o.envelope).collect();
        assert!(envelopes.len() >= 3);
        assert!(
            envelopes.iter().all(|e| stolen.open(e).is_err()),
            "the thief still sees the queue"
        );
        assert!(envelopes.iter().all(|e| fresh.open(e).is_ok()));
        a.import_bundle(&bundle).unwrap();
        assert_eq!(texts(&a), ["до просьбы", "после"]);
        assert_eq!(contact(&a).recv[0].retired, Some(today()));

        // A late request with an earlier number does not change the queue.
        let old = stolen.secret().clone();
        let mut c = contact(&b);
        b.db.write(|t| switch(&b, t, &mut c, 1, old)).unwrap();
        assert!(c.send.unwrap().secret() == fresh.secret());

        // The former queue lives while mailboxes may hold letters for it.
        let mut c = contact(&a);
        c.recv[0].retired = Some(today() - KEEP_DAYS);
        forget(&mut c);
        assert_eq!(c.recv.len(), 2);
        c.recv[0].retired = Some(today() - KEEP_DAYS - 1);
        forget(&mut c);
        assert!(c.recv.len() == 1 && c.recv[0].queue.secret() == fresh.secret());
    }

    fn service(c: &Client) -> Onion {
        c.book().unwrap().main.unwrap()
    }

    /// They get acquainted at the invitation address, and then tell the real one; it changes after a contact is removed and
    /// once a month.
    #[test]
    fn address_changes_and_friends_learn_the_new_one() {
        let (_dir, a, b) = setup("moving");
        let (id, link) = a.invite("Борис").unwrap();
        let shown = Invite::parse(&link, today()).unwrap().place.service.unwrap();
        let first = service(&a);
        assert_ne!(shown, first, "the main address is not in the link");
        let (second, link2) = a.invite("Вера").unwrap();
        assert_eq!(Invite::parse(&link2, today()).unwrap().place.service, Some(shown));
        assert_eq!(a.book().unwrap().own.len(), 2);
        // Whoever knows one address and has heard of the other must not find out that one person is behind both.
        let knows = |address: Onion, id: u32| {
            let named = |o: &Owner| matches!(o, Owner::Writes(c) | Owner::Reads(c) | Owner::Steps(c) if *c == id);
            a.book().unwrap().names.iter().any(|((at, _), o)| *at == address && named(o))
        };
        assert_eq!((knows(shown, id), knows(first, id)), (true, false));
        b.join(&link, "Анна").unwrap();
        for _ in 0..4 {
            carry(&a, &b);
            carry(&b, &a);
        }
        assert!(contact(&b).place.service == Some(first) && !contact(&a).by_door);
        assert_eq!(contact(&a).place.service, Some(service(&b)));
        assert_eq!(a.book().unwrap().own.len(), 2, "the second link is still awaited");
        assert_eq!((knows(shown, id), knows(first, id)), (false, true));
        assert_eq!((knows(shown, second), knows(first, second)), (true, false));
        a.remove_contact(second).unwrap();
        assert_eq!(a.book().unwrap().own.len(), 1, "the invitation address is closed");
        assert_eq!(service(&a), first, "an unanswered link needs no move");

        // The former address works until the other side confirms the new one.
        a.db.write::<_, ClientError>(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            s.addresses.moved = today() - MOVE_DAYS;
            Ok(t.put(m::SETTINGS, &s)?)
        })
        .unwrap();
        renew(&a, today()).unwrap();
        renew(&a, today()).unwrap();
        let moved = service(&a);
        assert!(moved != first && a.book().unwrap().own.iter().any(|(_, at)| *at == first));
        carry(&a, &b);
        assert_eq!(contact(&b).place.service, Some(moved));
        carry(&b, &a);
        renew(&a, today()).unwrap();
        assert_eq!(a.book().unwrap().own.len(), 1);

        // A late letter with the former place does not bring it back.
        let stale = Place { number: 1, service: Some(first), mailbox: None };
        change(&b, |c| c.recv[0].retired = None);
        a.db.write(|t| a.enqueue(t, id, vec![Body::Place(stale)])).unwrap();
        carry(&a, &b);
        assert_eq!(contact(&b).place.service, Some(moved));

        // A removed contact does not learn the address any more.
        a.remove_contact(id).unwrap();
        assert_ne!(service(&a), moved);
        assert_eq!(a.book().unwrap().own.len(), 1, "nobody to warn");
    }

    /// Two people who use the program at different hours have to find each other however many months pass.
    #[test]
    fn the_address_waits_for_those_who_have_not_heard_of_the_next() {
        let (_dir, a, _b) = friends("silent");
        let number = a.settings().unwrap().addresses.number;
        change(&a, |c| c.told = number);
        let known = service(&a);
        let listens = || a.book().unwrap().own.iter().any(|(_, at)| *at == known);
        renew(&a, today() + MOVE_DAYS).unwrap();
        let next = service(&a);
        assert!(next != known && listens());
        renew(&a, today() + 3 * MOVE_DAYS).unwrap();
        assert!(service(&a) == next && listens(), "one more move would lose them");
        renew(&a, today() + SILENT_DAYS + 1).unwrap();
        assert!(service(&a) != next && !listens(), "but not for ever");
    }

    /// We have moved more than once while they were away: only the last place is worth telling.
    #[test]
    fn a_place_of_the_past_is_not_told() {
        let (_dir, a, b) = friends("moved-twice");
        let move_out = || {
            a.db.write(|t| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                s.addresses.move_out(PARTED_DAYS);
                t.put(m::SETTINGS, &s)
            })
            .unwrap();
            renew(&a, today()).unwrap();
        };
        let told = || {
            let raw = |o: Outgoing| match o.payload {
                Payload::Content { raw, .. } => place_number(&raw),
                _ => None,
            };
            outbox(&a).into_iter().filter_map(|(_, o)| raw(o)).collect::<Vec<_>>()
        };
        move_out();
        move_out();
        assert_eq!(told(), [a.settings().unwrap().addresses.number]);
        carry(&a, &b);
        assert_eq!(contact(&b).place.service, Some(service(&a)));
        carry(&b, &a);

        // One that is on its way stays: the receipt for it tells where they look, and only the first time.
        move_out();
        let sent = a.settings().unwrap().addresses.number;
        carry(&a, &b);
        move_out();
        let now = a.settings().unwrap().addresses.number;
        assert_eq!(told(), [sent, now]);
        let news = |n| a.db.write(|t| super::told(t, 1, n)).unwrap();
        assert!(news(sent) && contact(&a).knows == Some(sent));
        assert!(!news(sent) && news(now) && !news(sent));
    }

    /// Whoever gave up direct delivery on the same day knows only our former address.
    #[test]
    fn the_former_address_works_until_everybody_knows_that_only_the_mailbox_is_left() {
        let (_dir, a, _b) = friends("given-up");
        // And somebody has answered a link of ours, but has never confirmed where we are.
        let (answered, link) = a.invite("Глеб").unwrap();
        let door = Invite::parse(&link, today()).unwrap().place.service.unwrap();
        a.db.write(|t| {
            let mut c = Contact::load(t, answered)?.unwrap();
            c.stage = Stage::Active;
            c.save(t)
        })
        .unwrap();
        change(&a, |c| c.told = 0);
        let (known, mailbox) =
            (service(&a), Mailbox { at: [2; 32], pass: Zeroizing::new([1; 48]) });
        a.db.write(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            super::change(&mut s, Some(mailbox), false);
            t.put(m::SETTINGS, &s)
        })
        .unwrap();
        renew(&a, today()).unwrap();
        let own = || a.book().unwrap().own.iter().map(|(_, at)| *at).collect::<Vec<_>>();
        assert_eq!(own(), [known, door]);
        let (waiting, link) = a.invite("Вера").unwrap();
        assert_eq!(Invite::parse(&link, today()).unwrap().place.service, None);
        assert_eq!(own(), [known, door], "no new services");
        change(&a, |c| c.told = u32::MAX);
        renew(&a, today()).unwrap();
        assert_eq!(own(), [known, door], "one of them still does not know");
        renew(&a, today() + OLD_DAYS).unwrap();
        assert!(own().is_empty());
        renew(&a, today() + MOVE_DAYS).unwrap();
        assert!(own().is_empty(), "nor does the monthly move open one");
        for id in [waiting, answered, 1] {
            a.remove_contact(id).unwrap();
        }
        assert!(own().is_empty());
    }

    /// A letter left where they do not look yet would wait for weeks.
    #[test]
    fn letters_wait_in_the_mailbox_the_contact_knows_of() {
        let (_dir, a, _b) = friends("knows");
        let mailbox = |n| Mailbox { at: [n; 32], pass: Zeroizing::new([n; 48]) };
        let to = |n| {
            let write = |t: &mut Tx<'_>| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                super::change(&mut s, Some(mailbox(n)), true);
                t.put(m::SETTINGS, &s)?;
                Ok::<_, DbError>(s.addresses.number)
            };
            let number = a.db.write(write).unwrap();
            a.reread();
            number
        };
        let own = || {
            let book = a.book().unwrap();
            book.own_for(&book.routes[&1]).unwrap().at[0]
        };
        let know = |n| {
            change(&a, |c| c.knows = Some(n));
            a.reread();
        };
        change(&a, |c| c.told = 0);
        know(to(1));
        assert_eq!(own(), 1);
        let second = to(2);
        assert_eq!(own(), 1, "they have not heard of the second yet");
        to(3);
        assert_eq!(own(), 1);
        know(second);
        assert_eq!(own(), 2);
        // There and back again: those who were away all the time still look into the second one.
        to(2);
        let third = to(3);
        assert_eq!(own(), 2);
        // And once more: each of them is known by the numbers of its own times only.
        to(2);
        know(third);
        assert_eq!(own(), 3);
        to(3);
        know(second);
        assert_eq!(own(), 2);
        // A new pass to the same service: the former one may be over.
        let write = |t: &mut Tx<'_>| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            let pass = Zeroizing::new([9; 48]);
            super::change(&mut s, Some(Mailbox { at: [2; 32], pass }), true);
            t.put(m::SETTINGS, &s)
        };
        a.db.write::<_, DbError>(write).unwrap();
        a.reread();
        let book = a.book().unwrap();
        assert_eq!(book.own_for(&book.routes[&1]).unwrap().pass[0], 9);
        to(3);
        // The former ones live until all of them know and nobody holds a link that names them.
        to(4);
        let link = a.invite("Вера").unwrap().0;
        to(5);
        a.invite("Глеб").unwrap();
        let former = || -> Vec<u8> {
            a.book().unwrap().former.iter().map(|old| old.mailbox.at[0]).collect()
        };
        assert_eq!(former().len(), 2);
        change(&a, |c| c.told = u32::MAX);
        renew(&a, today()).unwrap();
        assert_eq!(former(), [4], "the other one is named by no link");
        a.remove_contact(link).unwrap();
        renew(&a, today()).unwrap();
        assert!(a.book().unwrap().former.is_empty() && own() == 5);
    }

    /// Nobody has heard of the present address yet when the copy is made.
    #[test]
    fn the_latest_former_address_outlives_a_return_from_a_copy() {
        let (_dir, a, _b) = friends("latest-former");
        let mut s = a.settings().unwrap();
        let mut after = |days: [u32; 3]| {
            s.addresses.old = [70, 71, 72].into_iter().zip(days.map(|n| today() + n)).collect();
            s.addresses.look_ahead(true);
            s.addresses.old.iter().map(|(at, _)| *at).collect::<Vec<_>>()
        };
        let old = after([1, 1, 1]);
        assert!(old.starts_with(&[70, 72]) && old.len() == 2 + MAX_OLD, "{old:?}");
        assert!(after([0, 1, 2]).starts_with(&[71, 72]), "the first one is over");
    }

    #[test]
    fn what_is_over_does_not_take_the_place_of_what_is_not() {
        let (_dir, a, _b) = friends("over");
        let mut s = a.settings().unwrap();
        let pass = || Zeroizing::new([1; 48]);
        let at = |n| Mailbox { at: [n; 32], pass: pass() };
        let old = |n, days| Former { mailbox: at(n), until: today() + days, named: vec![] };
        (s.mailbox, s.former) = (Some(at(3)), vec![old(1, 0), old(2, 9)]);
        super::change(&mut s, Some(at(4)), true);
        assert_eq!(s.former.iter().map(|old| old.mailbox.at[0]).collect::<Vec<_>>(), [2, 3]);
        // The pass of the present one has run out: nobody is let in with it.
        let terms = msgr_net::pass::Terms { until: today() - 1, megabytes: 1, serial: 1 };
        s.mailbox.as_mut().unwrap().pass =
            Zeroizing::new(msgr_net::pass::issue(&Zeroizing::new([1; 32]), terms).unwrap());
        super::change(&mut s, Some(at(5)), true);
        assert_eq!(s.former.iter().map(|old| old.mailbox.at[0]).collect::<Vec<_>>(), [2, 3]);
        let doors = &mut s.addresses;
        doors.shut = vec![(60, today()), (61, today() - 1), (62, today() + 9)];
        doors.door = Some(63);
        doors.close_door(today() + 9);
        assert_eq!(doors.shut.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [60, 62, 63]);
        // Somebody known only from a group is gone: there is room again, and we move.
        s.addresses.old = vec![(70, today()), (71, today() + 9), (72, today() + 9)];
        let main = s.addresses.main;
        part(&mut s, &[Contact { hidden: true, ..contact(&a) }]);
        assert_eq!(s.addresses.old.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [71, 72, main]);
    }

    /// The removed one keeps a ticket to the mailbox but no place in it, and former addresses soon fall silent.
    #[test]
    fn the_removed_are_shut_out() {
        let (_dir, a, _b) = friends("parted");
        a.db.write::<_, ClientError>(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            let pass = Zeroizing::new([1; 48]);
            s.mailbox = Some(Mailbox { at: [2; 32], pass });
            s.addresses.old = vec![(77, today() + OLD_DAYS)];
            s.addresses.shut = vec![(78, today() + OLD_DAYS)];
            s.blocked = (0..MAX_BLOCKED as u64).collect();
            Ok(t.put(m::SETTINGS, &s)?)
        })
        .unwrap();
        let (gone, before) = (contact(&a), service(&a));
        let (c, link) = a.invite("Вера").unwrap();
        let door = |link: &str| Invite::parse(link, today()).unwrap().place.service;
        a.remove_contact(1).unwrap();
        let known = |at| a.book().unwrap().own.iter().any(|(_, own)| Some(*own) == at);
        assert!(known(door(&link)), "the old link still works");
        let fresh = a.invite("Глеб").unwrap();
        assert_ne!(door(&fresh.1), door(&link), "and the removed one does not learn the new ones");
        // One more is removed: both links that nobody has answered yet still work.
        a.db.write(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            part(&mut s, std::slice::from_ref(&gone));
            t.put(m::SETTINGS, &s)
        })
        .unwrap();
        a.reread();
        assert!(known(door(&link)) && known(door(&fresh.1)));
        let s = a.settings().unwrap();
        a.remove_contact(fresh.0).unwrap();
        assert_eq!((s.blocked.len(), s.blocked.last()), (MAX_BLOCKED, Some(&gone.writer)));
        assert_ne!(service(&a), before);
        let mut known_to_them = s.addresses.old.iter().chain(&s.addresses.shut);
        assert!(known_to_them.all(|(_, until)| *until <= today() + PARTED_DAYS));
        a.remove_contact(c).unwrap();
        assert_eq!(
            a.settings().unwrap().blocked.len(),
            MAX_BLOCKED,
            "and the one who did not answer"
        );
        assert!(!known(door(&link)), "nobody left to invite");
    }

    /// The same identity on another device gets another address, after a restart the same one.
    #[test]
    fn address_belongs_to_the_database() {
        let (dir, a, _) = setup("device");
        let words = a.words("x").unwrap();
        let seed = crate::identity::Seed::from_words(&words).unwrap();
        let options = crate::client::Options::default();
        let twin = Client::create(&dir.0.join("twin"), "x", &seed, options).unwrap();
        assert_eq!(twin.fingerprint(), a.fingerprint());
        assert_ne!(service(&twin), service(&a));
        let (before, options) = (service(&twin), crate::client::Options::default());
        drop(twin);
        assert_eq!(service(&Client::open(&dir.0.join("twin"), "x", options).unwrap()), before);
    }
}
